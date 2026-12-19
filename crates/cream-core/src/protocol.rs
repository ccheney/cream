use crate::accounting::PortfolioSummary;
use crate::domain::{NewsItem, Opportunity};
use crate::money::Money;
use crate::policy::{EngineMode, FeedHealth};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUser {
    pub subject: String,
    pub issuer: String,
    pub email: String,
    pub display_name: String,
    pub auth_method: String,
    pub expires_utc: String,
}

/// Transactionally consistent initial snapshot delivered on WebSocket connect at durable cursor `cursor`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub cursor: i64,
    pub mode: EngineMode,
    pub owner: SessionUser,
    pub health: FeedHealth,
    pub portfolio: PortfolioSummary,
    pub opportunities: Vec<Opportunity>,
    pub news: Vec<NewsItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkTick {
    pub opportunity_id: String,
    pub symbol: String,
    pub mark_price: Money,
    pub pnl: Money,
    pub mark_age_ms: u64,
    pub session_move_bps: i64,
}

/// One live-monitored symbol row streamed in `WsServerMessage::TapeTicker` during real-time market replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TapeTickerRow {
    pub symbol: String,
    pub sector: String,
    pub last_price: Money,
    pub session_move_bps: i64,
    pub spread_bps: i64,
    pub turnover_multiple: f64,
    pub has_catalyst: bool,
    pub state_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JournalEventPayload {
    OpportunityUpsert {
        opportunity: Box<Opportunity>,
    },
    NewsPublished {
        item: NewsItem,
    },
    PortfolioUpdated {
        portfolio: Box<PortfolioSummary>,
    },
    HealthUpdated {
        health: FeedHealth,
    },
    PolicyUpdated {
        version: u64,
        entries_paused: bool,
        invalidated_proposals: usize,
    },
}

/// Messages pushed from the Axum server to the signed-in WASM dashboard over `/ws`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum WsServerMessage {
    Snapshot {
        snapshot: Box<DashboardSnapshot>,
    },
    JournalDelta {
        cursor: i64,
        committed_utc: String,
        event: JournalEventPayload,
    },
    MarkBatch {
        as_of_utc: String,
        marks: Vec<MarkTick>,
    },
    TapeTicker {
        tape_date: String,
        tape_time_et: String,
        elapsed_secs: u64,
        duration_secs: u64,
        events_processed: u64,
        news_processed: u64,
        finished: bool,
        #[serde(default)]
        trades_today: usize,
        #[serde(default)]
        max_trades_per_day: usize,
        tickers: Vec<TapeTickerRow>,
    },
    Heartbeat {
        cursor: i64,
        server_utc: String,
    },
    SessionRevoked {
        reason: String,
    },
}

/// Read-only client messages allowed over `/ws` (never any order or policy mutations).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Resume { after_cursor: i64 },
    Ping,
}
