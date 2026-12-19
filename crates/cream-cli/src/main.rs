mod admin_client;
mod admin_tui;
mod replay;
mod swing_replay;
mod tape_replay;

use crate::admin_client::send_admin_command;
use crate::admin_tui::run_admin_tui;
use crate::replay::run_replay_verification;
use crate::swing_replay::{SwingReplayOptions, spawn_live_swing_engine, spawn_swing_replay};
use crate::tape_replay::{TapeReplayOptions, run_tape_dry_check, spawn_live_tape_replay};
use clap::{Parser, Subcommand, ValueEnum};
use cream_core::policy::{AdminCommand, AdminResponse, EngineMode};
use cream_server::config::ServerConfig;
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Replay,
    Observe,
    Paper,
    Live,
}

impl From<CliMode> for EngineMode {
    fn from(m: CliMode) -> Self {
        match m {
            CliMode::Replay => EngineMode::Replay,
            CliMode::Observe => EngineMode::Observe,
            CliMode::Paper => EngineMode::Paper,
            CliMode::Live => EngineMode::Live,
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "cream", version, about = "Cream · Agentic Alpha engine, replay verifier, and local terminal admin")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the Cream engine, PostgreSQL 19 journal, read-only WASM dashboard, and 0600 Unix admin socket
    Serve {
        #[arg(long, value_enum, default_value_t = CliMode::Replay)]
        mode: CliMode,
        #[arg(long)]
        bind: Option<SocketAddr>,
        #[arg(long)]
        origin: Option<String>,
        #[arg(long)]
        web_dist: Option<PathBuf>,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Stream a captured real Alpaca SIP market-hours tape in real time instead of static mocks
        #[arg(long)]
        tape: Option<PathBuf>,
        /// Stream a compressed 30-day 6-segment real Alpaca swing dataset with live External Intel, Tier 1 Researcher LLM, and Tier 2 Committee
        #[arg(long)]
        swing_tape: Option<PathBuf>,
        /// Run the live Monday-ready 180-symbol 6-segment Alpaca SIP + News swing engine
        #[arg(long, default_value_t = false)]
        live_swing: bool,
        /// Seconds per simulated trading day during --swing-tape playback (day clock pauses while live intel/voting streams)
        #[arg(long, default_value_t = 5.0)]
        secs_per_day: f64,
        /// Hard maximum new swing trades per trading day (0-5/day selective policy)
        #[arg(long, default_value_t = 5)]
        max_trades_per_day: usize,
        /// Maximum standout candidates sent to live Tier 1 Researcher per simulated trading day (quiet days send 0)
        #[arg(long, default_value_t = 1)]
        max_candidates_per_day: usize,
        /// Dispatch live OpenRouter POST /api/v1/decisions calls for detected tape setups
        #[arg(long, default_value_t = true)]
        live_models: bool,
        /// Also dispatch the 2 shadow OpenRouter models (Microsoft Decision + Liquid d1.3) in parallel
        #[arg(long, default_value_t = true)]
        shadow_five: bool,
        /// Tape playback speed multiplier (1.0 = exact 1:1 real-time 5-minute stream)
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Protective horizon time-stop in seconds during tape replay (default 120s so exits happen live within 5m)
        #[arg(long, default_value_t = 120)]
        horizon_secs: u32,
        /// Brief delay before tape playback begins after server binds
        #[arg(long, default_value_t = 4)]
        start_delay_secs: u64,
        /// Optional: clip leading quiet tape so the first real scanner detection fires after N seconds
        #[arg(long)]
        clip_lead_secs: Option<u64>,
        /// Daily OpenRouter spend cap in USD for this tape session
        #[arg(long, default_value_t = 0.50)]
        max_spend_usd: f64,
    },
    /// Fast offline dry-run checking which real setups fire on a captured Alpaca SIP tape (zero API spend)
    TapeCheck {
        #[arg(long)]
        tape: PathBuf,
    },
    /// Run the deterministic 100-case replay + fault-injection verification suite
    Replay {
        /// Also connect to wss://stream.data.alpaca.markets/v2/test to verify FAKEPACA socket framing
        #[arg(long, default_value_t = false)]
        verify_fakepaca: bool,
        /// Also send the synthetic ALYN-031 ballot to live OpenRouter POST /api/v1/decisions (requires OPENROUTER_API_KEY)
        #[arg(long, default_value_t = false)]
        verify_openrouter: bool,
    },
    /// Local operator administration over the owner-only Unix domain socket (never exposed via HTTP)
    Admin {
        #[arg(long, default_value = "/tmp/cream-admin.sock")]
        socket: PathBuf,
        #[command(subcommand)]
        action: Option<AdminSubcommand>,
    },
}

#[derive(Subcommand, Debug)]
enum AdminSubcommand {
    /// Launch interactive ratatui terminal admin console (default)
    Tui,
    /// Print live engine health, policy version, exclusive lease, and WS client count
    Status,
    /// Atomically pause new entries (open position supervision continues)
    Pause {
        #[arg(long, default_value = "operator")]
        reason: String,
    },
    /// Atomically resume new entries
    Resume,
    /// Atomically update risk limits
    Risk {
        #[arg(long)]
        max_quote_age_ms: Option<u64>,
        #[arg(long)]
        max_spread_bps: Option<i64>,
        #[arg(long)]
        max_open_positions: Option<usize>,
    },
    /// Cancel working entry orders without flattening existing positions
    CancelEntries,
    /// Separately confirmed emergency flatten (requires --confirm FLATTEN-CONFIRM)
    Flatten {
        #[arg(long)]
        confirm: String,
    },
    /// Push a synthetic live mark tick to connected dashboards (Replay verification)
    InjectTick {
        symbol: String,
        #[arg(allow_hyphen_values = true)]
        delta_cents: i64,
    },
    /// Toggle simulated SIP feed gap (inhibits entries & pushes coverage alert to dashboards)
    Gap {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Inspect configured credentials & route capabilities without printing secret values
    TestRoutes,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _ = dotenvy::dotenv();
    let cli = Cli::parse();

    // Only emit tracing to stderr when not launching interactive TUI
    let is_tui = matches!(
        cli.command,
        Commands::Admin {
            action: None | Some(AdminSubcommand::Tui),
            ..
        }
    );
    if !is_tui {
        tracing_subscriber::fmt()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
            )
            .with_target(false)
            .init();
    }

    match cli.command {
        Commands::Serve {
            mode,
            bind,
            origin,
            web_dist,
            socket,
            tape,
            swing_tape,
            live_swing,
            secs_per_day,
            max_trades_per_day,
            max_candidates_per_day,
            live_models,
            shadow_five,
            speed,
            horizon_secs,
            start_delay_secs,
            clip_lead_secs,
            max_spend_usd,
        } => {
            let mut cfg = ServerConfig::from_env(mode.into());
            if let Some(b) = bind {
                cfg.bind_addr = b;
                if origin.is_none() {
                    cfg.public_origin = format!("http://localhost:{}", b.port());
                }
            }
            if let Some(o) = origin {
                cfg.public_origin = o;
            }
            if std::env::var("GOOGLE_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty()).is_none() {
                cfg.google_redirect_uri = format!(
                    "{}/api/auth/callback/google",
                    cfg.public_origin.trim_end_matches('/')
                );
            }
            if let Some(d) = web_dist {
                cfg.web_dist_dir = d;
            }
            if let Some(s) = socket {
                cfg.admin_socket_path = s;
            }
            if let Some(swing_path) = swing_tape {
                let opts = SwingReplayOptions {
                    tape_path: swing_path,
                    secs_per_day,
                    start_delay_secs,
                    shadow_five,
                    max_trades_per_day,
                    max_spend_usd,
                    max_candidates_per_day,
                };
                cream_server::run_server_with_startup(cfg, false, true, move |state| {
                    spawn_swing_replay(state, opts);
                })
                .await?;
            } else if live_swing {
                cream_server::run_server_with_startup(cfg, false, false, move |state| {
                    spawn_live_swing_engine(state, max_trades_per_day, max_spend_usd);
                })
                .await?;
            } else if let Some(tape_path) = tape {
                let opts = TapeReplayOptions {
                    tape_path,
                    live_models,
                    shadow_five,
                    speed,
                    horizon_seconds: horizon_secs,
                    start_delay_secs,
                    clip_lead_secs,
                    max_spend_usd,
                };
                cream_server::run_server_with_startup(cfg, false, true, move |state| {
                    spawn_live_tape_replay(state, opts);
                })
                .await?;
            } else {
                cream_server::run_server(cfg).await?;
            }
        }
        Commands::TapeCheck { tape } => {
            run_tape_dry_check(&tape)?;
        }
        Commands::Replay {
            verify_fakepaca,
            verify_openrouter,
        } => {
            let cfg = ServerConfig::from_env(EngineMode::Replay);
            run_replay_verification(&cfg.writer_db_url, verify_fakepaca, verify_openrouter).await?;
        }
        Commands::Admin { socket, action } => match action {
            None | Some(AdminSubcommand::Tui) => {
                run_admin_tui(&socket).await?;
            }
            Some(sub) => {
                let actor = std::env::var("USER").unwrap_or_else(|_| "operator".to_string());
                let cmd = match sub {
                    AdminSubcommand::Tui => unreachable!(),
                    AdminSubcommand::Status => AdminCommand::Status,
                    AdminSubcommand::Pause { reason } => AdminCommand::PauseEntries { actor, reason },
                    AdminSubcommand::Resume => AdminCommand::ResumeEntries { actor },
                    AdminSubcommand::Risk {
                        max_quote_age_ms,
                        max_spread_bps,
                        max_open_positions,
                    } => AdminCommand::UpdateRiskLimits {
                        actor,
                        max_quote_age_ms,
                        max_spread_bps,
                        max_open_positions,
                    },
                    AdminSubcommand::CancelEntries => AdminCommand::CancelWorkingEntries { actor },
                    AdminSubcommand::Flatten { confirm } => AdminCommand::EmergencyFlatten {
                        actor,
                        confirmation_token: confirm,
                    },
                    AdminSubcommand::InjectTick {
                        symbol,
                        delta_cents,
                    } => AdminCommand::InjectSyntheticTick {
                        symbol,
                        delta_cents,
                    },
                    AdminSubcommand::Gap { state } => AdminCommand::SimulateFeedGap {
                        active: state == "on",
                    },
                    AdminSubcommand::TestRoutes => AdminCommand::TestRoutes,
                };
                let resp = send_admin_command(&socket, &cmd).await?;
                print_admin_response(&resp);
                if matches!(resp, AdminResponse::Error { .. }) {
                    std::process::exit(1);
                }
            }
        },
    }

    Ok(())
}

fn print_admin_response(resp: &AdminResponse) {
    match resp {
        AdminResponse::Ok {
            message,
            health,
            policy,
            routes,
        } => {
            println!("{message}");
            if let Some(h) = health {
                println!(
                    "  Mode: {:?} | Entries paused: {} | Policy v{} | Coverage: {} | Lease: {} | Cursor: #{} | WS clients: {}",
                    h.mode,
                    h.entries_paused,
                    h.policy_version,
                    h.overall_coverage.label(),
                    if h.exclusive_lease_held { "HELD" } else { "LOST" },
                    h.durable_cursor,
                    h.active_ws_clients
                );
            }
            if let Some(p) = policy {
                println!(
                    "  Risk: quote <= {}ms | spread <= {}bps | max_pos {} | daily_budget ${:.2}",
                    p.risk.max_quote_age_ms,
                    p.risk.max_spread_bps,
                    p.risk.max_open_positions,
                    p.daily_inference_budget_usd
                );
            }
            if let Some(rs) = routes {
                for r in rs {
                    println!(
                        "  [{}] {:24} -> {} ({})",
                        if r.configured { "OK " } else { "OFF" },
                        r.name,
                        r.target,
                        r.status
                    );
                }
            }
        }
        AdminResponse::Error { code, message } => {
            eprintln!("Error [{code}]: {message}");
        }
    }
}
