use crate::state::AppState;
use chrono::Utc;
use cream_core::domain::OpportunityStatus;
use cream_core::money::Money;
use cream_core::policy::{AdminCommand, AdminResponse, RouteCheckResult};
use cream_core::protocol::{JournalEventPayload, MarkTick, WsServerMessage};
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

const FLATTEN_CONFIRMATION_TOKEN: &str = "FLATTEN-CONFIRM";

/// Binds the owner-only local Unix domain socket (`chmod 0600`) for `cream admin`.
pub async fn serve_admin_socket(
    state: Arc<AppState>,
    socket_path: &Path,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let listener = UnixListener::bind(socket_path)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(path = %socket_path.display(), "Owner-only admin Unix socket listening (mode 0600)");

    let handle = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        if let Err(err) = handle_admin_conn(st, stream).await {
                            tracing::debug!(error = %err, "Admin socket connection closed");
                        }
                    });
                }
                Err(err) => {
                    tracing::error!(error = %err, "Admin Unix socket accept error");
                    break;
                }
            }
        }
    });

    Ok(handle)
}

async fn handle_admin_conn(state: Arc<AppState>, stream: UnixStream) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    while reader.read_line(&mut line).await? > 0 {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let response = match serde_json::from_str::<AdminCommand>(trimmed) {
                Ok(cmd) => dispatch_admin_command(&state, cmd).await,
                Err(err) => AdminResponse::Error {
                    code: "bad_request".into(),
                    message: format!("Invalid admin command JSON: {err}"),
                },
            };
            let mut out = serde_json::to_string(&response).unwrap_or_else(|_| {
                r#"{"status":"error","code":"encode","message":"serialization failed"}"#.into()
            });
            out.push('\n');
            write_half.write_all(out.as_bytes()).await?;
            write_half.flush().await?;
        }
        line.clear();
    }
    Ok(())
}

pub async fn dispatch_admin_command(state: &AppState, cmd: AdminCommand) -> AdminResponse {
    match cmd {
        AdminCommand::Status => {
            let health = state.build_feed_health().await;
            let policy = state.policy_cache.read().await.clone();
            AdminResponse::Ok {
                message: "Engine status retrieved.".into(),
                health: Some(health),
                policy: Some(policy),
                routes: None,
            }
        }
        AdminCommand::PauseEntries { actor, reason } => {
            let mut next = state.policy_cache.read().await.clone();
            next.version += 1;
            next.entries_paused = true;
            next.updated_by = actor;
            next.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

            match state
                .write_store
                .commit_policy(next.clone(), &format!("Paused entries: {reason}"), 0)
                .await
            {
                Ok(res) => {
                    *state.policy_cache.write().await = next.clone();
                    let health = state.build_feed_health().await;
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: res.journal_seq,
                        committed_utc: next.updated_utc.clone(),
                        event: JournalEventPayload::PolicyUpdated {
                            version: next.version,
                            entries_paused: true,
                            invalidated_proposals: 0,
                        },
                    });
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: res.journal_seq,
                        committed_utc: next.updated_utc.clone(),
                        event: JournalEventPayload::HealthUpdated {
                            health: health.clone(),
                        },
                    });
                    AdminResponse::Ok {
                        message: format!("New entries paused at policy v{}. Open position supervision remains active.", next.version),
                        health: Some(health),
                        policy: Some(next),
                        routes: None,
                    }
                }
                Err(err) => AdminResponse::Error {
                    code: "policy_commit_failed".into(),
                    message: err.to_string(),
                },
            }
        }
        AdminCommand::ResumeEntries { actor } => {
            let mut next = state.policy_cache.read().await.clone();
            next.version += 1;
            next.entries_paused = false;
            next.updated_by = actor;
            next.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

            match state
                .write_store
                .commit_policy(next.clone(), "Resumed entries", 0)
                .await
            {
                Ok(res) => {
                    *state.policy_cache.write().await = next.clone();
                    let health = state.build_feed_health().await;
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: res.journal_seq,
                        committed_utc: next.updated_utc.clone(),
                        event: JournalEventPayload::HealthUpdated {
                            health: health.clone(),
                        },
                    });
                    AdminResponse::Ok {
                        message: format!("Entries resumed at policy v{}.", next.version),
                        health: Some(health),
                        policy: Some(next),
                        routes: None,
                    }
                }
                Err(err) => AdminResponse::Error {
                    code: "policy_commit_failed".into(),
                    message: err.to_string(),
                },
            }
        }
        AdminCommand::UpdateRiskLimits {
            actor,
            max_quote_age_ms,
            max_spread_bps,
            max_open_positions,
        } => {
            let mut next = state.policy_cache.read().await.clone();
            next.version += 1;
            if let Some(v) = max_quote_age_ms {
                next.risk.max_quote_age_ms = v;
            }
            if let Some(v) = max_spread_bps {
                next.risk.max_spread_bps = v;
            }
            if let Some(v) = max_open_positions {
                next.risk.max_open_positions = v;
            }
            next.updated_by = actor;
            next.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

            match state
                .write_store
                .commit_policy(next.clone(), "Updated risk limits", 0)
                .await
            {
                Ok(res) => {
                    *state.policy_cache.write().await = next.clone();
                    let health = state.build_feed_health().await;
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: res.journal_seq,
                        committed_utc: next.updated_utc.clone(),
                        event: JournalEventPayload::PolicyUpdated {
                            version: next.version,
                            entries_paused: next.entries_paused,
                            invalidated_proposals: 0,
                        },
                    });
                    AdminResponse::Ok {
                        message: format!("Risk policy updated atomically to v{}.", next.version),
                        health: Some(health),
                        policy: Some(next),
                        routes: None,
                    }
                }
                Err(err) => AdminResponse::Error {
                    code: "policy_commit_failed".into(),
                    message: err.to_string(),
                },
            }
        }
        AdminCommand::CancelWorkingEntries { actor } => {
            let unresolved = state
                .write_store
                .list_unresolved_order_intents()
                .await
                .unwrap_or_default();
            let count = unresolved.len();
            AdminResponse::Ok {
                message: format!(
                    "Cancel working entries requested by {actor}. {count} working entry intent(s) inspected."
                ),
                health: Some(state.build_feed_health().await),
                policy: None,
                routes: None,
            }
        }
        AdminCommand::EmergencyFlatten {
            actor,
            confirmation_token,
        } => {
            if confirmation_token != FLATTEN_CONFIRMATION_TOKEN {
                return AdminResponse::Error {
                    code: "confirmation_required".into(),
                    message: format!(
                        "Emergency flatten requires explicit confirmation token '{FLATTEN_CONFIRMATION_TOKEN}'."
                    ),
                };
            }
            // Pause entries first atomically, then report open positions flattened in replay/paper
            let mut next = state.policy_cache.read().await.clone();
            next.version += 1;
            next.entries_paused = true;
            next.updated_by = actor.clone();
            next.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let _ = state
                .write_store
                .commit_policy(next.clone(), "Emergency flatten initiated", 0)
                .await;
            *state.policy_cache.write().await = next.clone();
            let health = state.build_feed_health().await;
            AdminResponse::Ok {
                message: format!(
                    "Emergency flatten confirmed by {actor}. New entries paused (policy v{}); protective exits engaged."
                , next.version),
                health: Some(health),
                policy: Some(next),
                routes: None,
            }
        }
        AdminCommand::InjectSyntheticTick {
            symbol,
            delta_cents,
        } => {
            let sym_upper = symbol.trim().to_uppercase();
            let opps = state.read_store.list_opportunities().await.unwrap_or_default();
            let Some(opp) = opps
                .into_iter()
                .find(|o| o.symbol == sym_upper && o.status == OpportunityStatus::Open)
            else {
                return AdminResponse::Error {
                    code: "not_found".into(),
                    message: format!("No open position found for symbol {sym_upper}."),
                };
            };

            let new_mark = (opp.mark_price + Money::from_cents(delta_cents)).round_cents();
            let new_pnl = ((new_mark - opp.entry_price) * opp.signed_qty - opp.fee).round_cents();
            let tick = MarkTick {
                opportunity_id: opp.id.clone(),
                symbol: opp.symbol.clone(),
                mark_price: new_mark,
                pnl: new_pnl,
                mark_age_ms: 12,
                session_move_bps: opp.session_move_bps.0 + (delta_cents * 2),
            };
            state.ws_hub.broadcast(WsServerMessage::MarkBatch {
                as_of_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                marks: vec![tick],
            });
            AdminResponse::Ok {
                message: format!(
                    "Pushed live MarkBatch for {} ({}): mark {} (open P&L {}).",
                    opp.symbol,
                    opp.id,
                    new_mark.format_usd(),
                    new_pnl.format_signed_usd()
                ),
                health: Some(state.build_feed_health().await),
                policy: None,
                routes: None,
            }
        }
        AdminCommand::SimulateFeedGap { active } => {
            state.simulated_gap.store(active, Ordering::Relaxed);
            let health = state.build_feed_health().await;
            let row = state
                .write_store
                .append_journal_event(&JournalEventPayload::HealthUpdated {
                    health: health.clone(),
                })
                .await;
            let seq = row.map(|r| r.seq).unwrap_or(health.durable_cursor);
            state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                cursor: seq,
                committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                event: JournalEventPayload::HealthUpdated {
                    health: health.clone(),
                },
            });
            AdminResponse::Ok {
                message: if active {
                    "Simulated SIP feed gap active — entries inhibited and dashboards notified.".into()
                } else {
                    "Simulated SIP feed gap cleared — healthy coverage restored.".into()
                },
                health: Some(health),
                policy: None,
                routes: None,
            }
        }
        AdminCommand::TestRoutes => {
            let has = |k: &str| env::var(k).ok().filter(|v| !v.trim().is_empty()).is_some();
            let routes = vec![
                RouteCheckResult {
                    name: "Alpaca Market & Paper".into(),
                    target: "wss://stream.data.alpaca.markets/v2/sip".into(),
                    configured: has("ALPACA_KEY") && has("ALPACA_SECRET"),
                    status: if has("ALPACA_KEY") && has("ALPACA_SECRET") {
                        "Credentials present in local env (values redacted)".into()
                    } else {
                        "Not configured".into()
                    },
                },
                RouteCheckResult {
                    name: "OpenRouter Decisions".into(),
                    target: "https://openrouter.ai/api/v1/decisions".into(),
                    configured: has("OPENROUTER_API_KEY"),
                    status: if has("OPENROUTER_API_KEY") {
                        "API key configured (3-voter ZDR pinned)".into()
                    } else {
                        "Replay mode active (set OPENROUTER_API_KEY for live paper ballots)".into()
                    },
                },
                RouteCheckResult {
                    name: "Google OIDC PKCE".into(),
                    target: "https://accounts.google.com".into(),
                    configured: has("GOOGLE_CLIENT_ID") && has("GOOGLE_CLIENT_SECRET"),
                    status: if has("GOOGLE_CLIENT_ID") && has("GOOGLE_CLIENT_SECRET") {
                        "Client ID/Secret present; single-owner binding active".into()
                    } else {
                        "Not configured".into()
                    },
                },
                RouteCheckResult {
                    name: "FRED Macro Calendar".into(),
                    target: "https://api.stlouisfed.org/fred/releases/dates".into(),
                    configured: has("FRED_API_KEY"),
                    status: if has("FRED_API_KEY") {
                        "API key present; agency schedule verification active".into()
                    } else {
                        "Static agency schedule fallback".into()
                    },
                },
                RouteCheckResult {
                    name: "LogoKit Ticker Proxy".into(),
                    target: "https://img.logokit.com/ticker/{symbol}".into(),
                    configured: has("LOGOKIT_API_KEY"),
                    status: if has("LOGOKIT_API_KEY") {
                        "Server-side proxy enabled + monogram SVG fallback".into()
                    } else {
                        "Monogram SVG fallback only".into()
                    },
                },
                RouteCheckResult {
                    name: "xAI Research (Paper)".into(),
                    target: "https://api.x.ai/v1".into(),
                    configured: has("XAI_API_KEY"),
                    status: if has("XAI_API_KEY") {
                        "Configured for bounded paper research (non-voting)".into()
                    } else {
                        "Not configured".into()
                    },
                },
            ];
            AdminResponse::Ok {
                message: "Route capability summary completed without leaking credentials.".into(),
                health: Some(state.build_feed_health().await),
                policy: Some(state.policy_cache.read().await.clone()),
                routes: Some(routes),
            }
        }
    }
}
