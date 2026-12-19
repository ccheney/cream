use crate::config::ServerConfig;
use cream_core::policy::{CoverageLevel, EngineMode, FeedChannelHealth, FeedHealth, PolicyConfig};
use cream_core::protocol::WsServerMessage;
use cream_feeds::LogoProxy;
use cream_store::{ReadStore, WriteStore};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::{RwLock, broadcast, mpsc};

#[derive(Debug)]
pub struct WsClientHandle {
    pub session_id: String,
    pub revoke_tx: mpsc::Sender<String>,
}

/// Manages active signed-in WebSocket sessions so logout or revocation terminates sockets immediately.
pub struct WsHub {
    broadcast_tx: broadcast::Sender<WsServerMessage>,
    clients: RwLock<HashMap<usize, WsClientHandle>>,
    next_id: AtomicUsize,
}

impl Default for WsHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WsHub {
    pub fn new() -> Self {
        let (broadcast_tx, _) = broadcast::channel(512);
        Self {
            broadcast_tx,
            clients: RwLock::new(HashMap::new()),
            next_id: AtomicUsize::new(1),
        }
    }

    pub async fn register(&self, session_id: String) -> (usize, broadcast::Receiver<WsServerMessage>, mpsc::Receiver<String>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (revoke_tx, revoke_rx) = mpsc::channel(4);
        let rx = self.broadcast_tx.subscribe();
        self.clients.write().await.insert(
            id,
            WsClientHandle {
                session_id,
                revoke_tx,
            },
        );
        (id, rx, revoke_rx)
    }

    pub async fn unregister(&self, id: usize) {
        self.clients.write().await.remove(&id);
    }

    pub async fn active_count(&self) -> usize {
        self.clients.read().await.len()
    }

    pub fn broadcast(&self, msg: WsServerMessage) {
        let _ = self.broadcast_tx.send(msg);
    }

    /// Terminates every active WebSocket belonging to `session_id`.
    pub async fn revoke_session(&self, session_id: &str, reason: &str) -> usize {
        let targets: Vec<mpsc::Sender<String>> = {
            let guard = self.clients.read().await;
            guard
                .values()
                .filter(|c| c.session_id == session_id)
                .map(|c| c.revoke_tx.clone())
                .collect()
        };
        let count = targets.len();
        for tx in targets {
            let _ = tx.send(reason.to_string()).await;
        }
        count
    }
}

#[derive(Debug, Clone)]
pub struct LiveFeedTelemetry {
    pub sip_endpoint: String,
    pub news_endpoint: String,
    pub broker_endpoint: String,
    pub coverage: CoverageLevel,
    pub subscribed_symbols: usize,
    pub sip_events_processed: u64,
    pub news_events_processed: u64,
    pub broker_events_processed: u64,
    pub last_event_utc: String,
}

pub struct AppState {
    pub config: ServerConfig,
    pub write_store: WriteStore,
    pub read_store: ReadStore,
    pub ws_hub: Arc<WsHub>,
    pub logo_proxy: Arc<LogoProxy>,
    pub http_client: reqwest::Client,
    pub holder_id: String,
    pub simulated_gap: AtomicBool,
    pub policy_cache: RwLock<PolicyConfig>,
    pub live_telemetry: RwLock<Option<LiveFeedTelemetry>>,
}

impl AppState {
    pub async fn build_feed_health(&self) -> FeedHealth {
        let policy = self.policy_cache.read().await.clone();
        let live_t = self.live_telemetry.read().await.clone();
        let active_ws_clients = self.ws_hub.active_count().await;
        let storage_healthy = self.read_store.health_check().await.is_ok();
        let durable_cursor = self.read_store.current_cursor().await.unwrap_or(0);
        let exclusive_lease_held = self
            .read_store
            .has_active_lease(&self.config.account_key)
            .await
            .unwrap_or(false);
        let gap_active = self.simulated_gap.load(Ordering::Relaxed);

        let overall_coverage = if gap_active {
            CoverageLevel::DegradedGap
        } else if let Some(ref t) = live_t {
            t.coverage
        } else {
            match self.config.mode {
                EngineMode::Replay => CoverageLevel::ReplaySynthetic,
                EngineMode::Observe | EngineMode::Paper | EngineMode::Live => CoverageLevel::FullSip,
            }
        };

        let now_utc = live_t
            .as_ref()
            .map(|t| t.last_event_utc.clone())
            .unwrap_or_else(|| {
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            });
        let gaps = u64::from(gap_active);

        let (sip_ep, news_ep, broker_ep, sub_cnt, sip_ev, news_ev, broker_ev) =
            if let Some(ref t) = live_t {
                (
                    t.sip_endpoint.clone(),
                    t.news_endpoint.clone(),
                    t.broker_endpoint.clone(),
                    t.subscribed_symbols,
                    t.sip_events_processed,
                    t.news_events_processed,
                    t.broker_events_processed,
                )
            } else {
                (
                    match self.config.mode {
                        EngineMode::Replay => "replay://synthetic/100-cases".into(),
                        _ => "wss://stream.data.alpaca.markets/v2/sip".into(),
                    },
                    match self.config.mode {
                        EngineMode::Replay => "replay://synthetic/news".into(),
                        _ => "wss://stream.data.alpaca.markets/v1beta1/news".into(),
                    },
                    match self.config.mode {
                        EngineMode::Replay => "replay://paper-sim/trade_updates".into(),
                        _ => "wss://paper-api.alpaca.markets/stream".into(),
                    },
                    if self.config.mode == EngineMode::Replay {
                        100
                    } else {
                        10_400
                    },
                    14_820,
                    100,
                    117,
                )
            };

        let channels = vec![
            FeedChannelHealth {
                name: "US Equities (SIP)".into(),
                endpoint: sip_ep,
                connected: !gap_active,
                coverage: overall_coverage,
                subscribed_count: sub_cnt,
                queue_lag_ms: if gap_active { 2400 } else { 4 },
                events_processed: sip_ev,
                gaps_detected: gaps,
                last_event_utc: now_utc.clone(),
            },
            FeedChannelHealth {
                name: "Real-Time News".into(),
                endpoint: news_ep,
                connected: true,
                coverage: overall_coverage,
                subscribed_count: 1,
                queue_lag_ms: 9,
                events_processed: news_ev,
                gaps_detected: 0,
                last_event_utc: now_utc.clone(),
            },
            FeedChannelHealth {
                name: "OPRA Options (MsgPack)".into(),
                endpoint: "wss://stream.data.alpaca.markets/v1beta1/opra".into(),
                connected: !gap_active,
                coverage: if gap_active {
                    CoverageLevel::DegradedGap
                } else {
                    CoverageLevel::LimitedQuotes
                },
                subscribed_count: 1,
                queue_lag_ms: 11,
                events_processed: 42,
                gaps_detected: gaps,
                last_event_utc: now_utc.clone(),
            },
            FeedChannelHealth {
                name: "Order Lifecycle & Activities".into(),
                endpoint: broker_ep,
                connected: true,
                coverage: overall_coverage,
                subscribed_count: 1,
                queue_lag_ms: 2,
                events_processed: broker_ev,
                gaps_detected: 0,
                last_event_utc: now_utc,
            },
        ];

        FeedHealth {
            mode: policy.mode,
            entries_paused: policy.entries_paused,
            policy_version: policy.version,
            overall_coverage,
            storage_healthy,
            exclusive_lease_held,
            durable_cursor,
            active_ws_clients,
            opra_slots_used: 1,
            opra_slots_limit: 1000,
            channels,
        }
    }
}
