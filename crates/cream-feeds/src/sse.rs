use crate::events::{
    ActivityPostingEvent, CorporateActionEvent, CorporateActionKind, FeedError, FeedGapEvent,
    MarketEvent,
};
use chrono::{DateTime, Utc};
use cream_core::money::Money;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use url::Url;

pub const ALPACA_CORPORATE_ACTIONS_SSE_URL: &str =
    "https://data.alpaca.markets/v1beta1/events/corporate-actions";
pub const ALPACA_PAPER_ACTIVITIES_SSE_URL: &str =
    "https://paper-api.alpaca.markets/v2beta1/events/activities";
pub const ALPACA_LIVE_ACTIVITIES_SSE_URL: &str =
    "https://api.alpaca.markets/v2beta1/events/activities";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SseFeedKind {
    CorporateActions,
    AccountActivities,
}

impl SseFeedKind {
    pub fn channel_name(self) -> &'static str {
        match self {
            Self::CorporateActions => "alpaca_corporate_actions_sse",
            Self::AccountActivities => "alpaca_activities_sse",
        }
    }
}

/// Raw Server-Sent Event frame parsed from chunked HTTP response bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSseEvent {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
    pub retry_ms: Option<u64>,
}

/// Incremental SSE wire parser compliant with the W3C EventSource spec (LF/CRLF, multi-line `data:`).
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    cur_id: Option<String>,
    cur_event: Option<String>,
    cur_data: Vec<String>,
    cur_retry: Option<u64>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw UTF-8 chunk bytes and returns any completed SSE events.
    pub fn feed_chunk(&mut self, chunk: &[u8]) -> Vec<RawSseEvent> {
        let text = String::from_utf8_lossy(chunk);
        self.buffer.push_str(&text);

        let mut events = Vec::new();
        while let Some(pos) = self.buffer.find('\n') {
            let mut line = self.buffer[..pos].to_string();
            self.buffer.drain(..=pos);
            if line.ends_with('\r') {
                line.pop();
            }

            if line.is_empty() {
                if !self.cur_data.is_empty() {
                    events.push(RawSseEvent {
                        id: self.cur_id.clone(),
                        event: self.cur_event.take(),
                        data: self.cur_data.join("\n"),
                        retry_ms: self.cur_retry.take(),
                    });
                    self.cur_data.clear();
                } else {
                    self.cur_event = None;
                }
                continue;
            }

            if line.starts_with(':') {
                // Keepalive comment line
                continue;
            }

            let (field, raw_value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_str(), ""),
            };

            match field {
                "id" => {
                    if !raw_value.contains('\0') && !raw_value.is_empty() {
                        self.cur_id = Some(raw_value.to_string());
                    }
                }
                "event" => {
                    self.cur_event = Some(raw_value.to_string());
                }
                "data" => {
                    self.cur_data.push(raw_value.to_string());
                }
                "retry" => {
                    if let Ok(ms) = raw_value.parse::<u64>() {
                        self.cur_retry = Some(ms);
                    }
                }
                _ => {}
            }
        }
        events
    }
}

/// Persisted cursor + inclusive-boundary deduplication state for SSE reconnects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SseCursorState {
    pub cursor_id: Option<String>,
    seen_order: VecDeque<String>,
    #[serde(skip)]
    seen_set: HashSet<String>,
    max_seen_cache: usize,
    pub duplicates_skipped: u64,
}

impl SseCursorState {
    pub fn new(initial_cursor: Option<String>, max_seen_cache: usize) -> Self {
        let mut state = Self {
            cursor_id: initial_cursor.clone(),
            seen_order: VecDeque::new(),
            seen_set: HashSet::new(),
            max_seen_cache: max_seen_cache.max(16),
            duplicates_skipped: 0,
        };
        if let Some(id) = initial_cursor {
            state.record_seen(&id);
        }
        state
    }

    /// Rebuilds the in-memory hash index after deserializing persisted cursor state.
    pub fn rebuild_index(&mut self) {
        self.seen_set.clear();
        for id in &self.seen_order {
            self.seen_set.insert(id.clone());
        }
        if let Some(ref c) = self.cursor_id {
            self.seen_set.insert(c.clone());
        }
    }

    /// Checks whether `event_id` has already been processed (including exact inclusive-boundary
    /// match against `since_id`), and if fresh, advances `cursor_id` and remembers `event_id`.
    /// Returns `true` if the event is NEW (should be emitted), `false` if duplicate.
    pub fn accept_id(&mut self, event_id: &str) -> bool {
        if self.seen_set.is_empty() && (!self.seen_order.is_empty() || self.cursor_id.is_some()) {
            self.rebuild_index();
        }
        if self.cursor_id.as_deref() == Some(event_id) || self.seen_set.contains(event_id) {
            self.duplicates_skipped += 1;
            return false;
        }
        self.record_seen(event_id);
        self.cursor_id = Some(event_id.to_string());
        true
    }

    fn record_seen(&mut self, event_id: &str) {
        if self.seen_set.insert(event_id.to_string()) {
            self.seen_order.push_back(event_id.to_string());
            while self.seen_order.len() > self.max_seen_cache {
                if let Some(oldest) = self.seen_order.pop_front()
                    && self.cursor_id.as_deref() != Some(oldest.as_str())
                {
                    self.seen_set.remove(&oldest);
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct WireCorporateAction {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ca_type: Option<String>,
    #[serde(default, rename = "type")]
    action_type: Option<String>,
    #[serde(default)]
    initiating_symbol: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    target_symbol: Option<String>,
    #[serde(default)]
    new_symbol: Option<String>,
    #[serde(default)]
    old_rate: Option<serde_json::Value>,
    #[serde(default)]
    new_rate: Option<serde_json::Value>,
    #[serde(default)]
    cash: Option<serde_json::Value>,
    #[serde(default)]
    ex_date: Option<String>,
    #[serde(default)]
    process_date: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireActivityPosting {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    activity_type: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    qty: Option<serde_json::Value>,
    #[serde(default)]
    price: Option<serde_json::Value>,
    #[serde(default)]
    net_amount: Option<serde_json::Value>,
    #[serde(default)]
    order_id: Option<String>,
    #[serde(default)]
    transaction_time: Option<String>,
    #[serde(default)]
    date: Option<String>,
}

fn parse_opt_f64(val: &Option<serde_json::Value>) -> Option<f64> {
    match val.as_ref()? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) if !s.trim().is_empty() => s.trim().parse().ok(),
        _ => None,
    }
}

fn parse_opt_money(val: &Option<serde_json::Value>) -> Option<Money> {
    match val.as_ref()? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Money::parse(s.trim()).ok(),
        serde_json::Value::Number(n) => {
            let f = n.as_f64()?;
            Money::parse(&format!("{f:.4}")).ok()
        }
        _ => None,
    }
}

fn parse_opt_utc(ts: Option<&str>) -> DateTime<Utc> {
    ts.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(Utc::now)
}

#[derive(Clone)]
pub struct SseStreamConfig {
    pub kind: SseFeedKind,
    pub base_url: String,
    pub api_key: String,
    pub api_secret: String,
}

impl std::fmt::Debug for SseStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SseStreamConfig")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

impl SseStreamConfig {
    pub fn corporate_actions_from_env() -> Result<Self, FeedError> {
        Self::from_env(SseFeedKind::CorporateActions, ALPACA_CORPORATE_ACTIONS_SSE_URL)
    }

    pub fn paper_activities_from_env() -> Result<Self, FeedError> {
        Self::from_env(SseFeedKind::AccountActivities, ALPACA_PAPER_ACTIVITIES_SSE_URL)
    }

    pub fn live_activities_from_env() -> Result<Self, FeedError> {
        Self::from_env(SseFeedKind::AccountActivities, ALPACA_LIVE_ACTIVITIES_SSE_URL)
    }

    pub fn from_env(kind: SseFeedKind, base_url: impl Into<String>) -> Result<Self, FeedError> {
        let api_key = std::env::var("ALPACA_KEY")
            .or_else(|_| std::env::var("APCA_API_KEY_ID"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_KEY not set".into()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .or_else(|_| std::env::var("APCA_API_SECRET_KEY"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_SECRET not set".into()))?;
        Ok(Self {
            kind,
            base_url: base_url.into(),
            api_key,
            api_secret,
        })
    }
}

/// Cursor-tracked SSE stream client for Alpaca Corporate Actions and Account Activities
/// with persisted `since_id` resume and inclusive-boundary deduplication.
pub struct SseCursorStream {
    config: SseStreamConfig,
    cursor: SseCursorState,
    http: reqwest::Client,
}

impl SseCursorStream {
    pub fn new(config: SseStreamConfig, initial_cursor: Option<String>) -> Self {
        Self {
            config,
            cursor: SseCursorState::new(initial_cursor, 4096),
            http: reqwest::Client::new(),
        }
    }

    pub fn cursor_id(&self) -> Option<&str> {
        self.cursor.cursor_id.as_deref()
    }

    pub fn cursor_state(&self) -> &SseCursorState {
        &self.cursor
    }

    pub fn duplicates_skipped(&self) -> u64 {
        self.cursor.duplicates_skipped
    }

    /// Builds the SSE request URL attaching `since_id=<cursor>` when a cursor exists.
    pub fn build_request_url(&self) -> Result<Url, FeedError> {
        let mut url = Url::parse(&self.config.base_url)
            .map_err(|e| FeedError::Url(e.to_string()))?;
        if let Some(ref since_id) = self.cursor.cursor_id {
            url.query_pairs_mut().append_pair("since_id", since_id);
        }
        Ok(url)
    }

    /// Decodes and deduplicates a single `RawSseEvent`. Returns `Ok(None)` when the event is a
    /// duplicate on an inclusive `since_id` reconnect boundary.
    pub fn process_raw_event(
        &mut self,
        raw: &RawSseEvent,
    ) -> Result<Option<MarketEvent>, FeedError> {
        match self.config.kind {
            SseFeedKind::CorporateActions => {
                let wire: WireCorporateAction = serde_json::from_str(&raw.data)
                    .map_err(|e| FeedError::Decode(e.to_string()))?;
                let cursor_id = raw
                    .id
                    .clone()
                    .or_else(|| wire.id.clone())
                    .ok_or_else(|| FeedError::Decode("corporate action missing id".into()))?;
                if !self.cursor.accept_id(&cursor_id) {
                    debug!(cursor_id = %cursor_id, "deduplicated inclusive-boundary corporate action");
                    return Ok(None);
                }
                let kind_str = wire
                    .ca_type
                    .as_deref()
                    .or(wire.action_type.as_deref())
                    .unwrap_or("other");
                let symbol = wire
                    .initiating_symbol
                    .or(wire.symbol)
                    .unwrap_or_default();
                let event = CorporateActionEvent {
                    cursor_id: cursor_id.clone(),
                    action_id: wire.id.unwrap_or(cursor_id),
                    kind: CorporateActionKind::from_wire(kind_str),
                    symbol,
                    new_symbol: wire.target_symbol.or(wire.new_symbol),
                    old_rate: parse_opt_f64(&wire.old_rate),
                    new_rate: parse_opt_f64(&wire.new_rate),
                    cash_amount: parse_opt_money(&wire.cash),
                    ex_date: wire.ex_date,
                    process_date: wire.process_date,
                    timestamp: parse_opt_utc(wire.timestamp.as_deref()),
                };
                Ok(Some(MarketEvent::CorporateAction(event)))
            }
            SseFeedKind::AccountActivities => {
                let wire: WireActivityPosting = serde_json::from_str(&raw.data)
                    .map_err(|e| FeedError::Decode(e.to_string()))?;
                let cursor_id = raw
                    .id
                    .clone()
                    .or_else(|| wire.id.clone())
                    .ok_or_else(|| FeedError::Decode("account activity missing id".into()))?;
                if !self.cursor.accept_id(&cursor_id) {
                    debug!(cursor_id = %cursor_id, "deduplicated inclusive-boundary account activity");
                    return Ok(None);
                }
                let event = ActivityPostingEvent {
                    cursor_id: cursor_id.clone(),
                    activity_id: wire.id.unwrap_or(cursor_id),
                    activity_type: wire.activity_type.unwrap_or_else(|| "UNKNOWN".into()),
                    symbol: wire.symbol,
                    side: wire.side,
                    qty: parse_opt_f64(&wire.qty),
                    price: parse_opt_money(&wire.price),
                    net_amount: parse_opt_money(&wire.net_amount),
                    order_id: wire.order_id,
                    transaction_time: parse_opt_utc(
                        wire.transaction_time.as_deref().or(wire.date.as_deref()),
                    ),
                };
                Ok(Some(MarketEvent::ActivityPosting(event)))
            }
        }
    }

    /// Connects to the SSE endpoint with `since_id` + `Last-Event-ID`, parses chunked frames,
    /// deduplicates inclusive-boundary replays, and forwards events to `tx`.
    pub async fn run_once(&mut self, tx: &mpsc::Sender<MarketEvent>) -> Result<(), FeedError> {
        let channel = self.config.kind.channel_name();
        let url = self.build_request_url()?;

        let mut req = self
            .http
            .get(url.clone())
            .header("Accept", "text/event-stream")
            .header("APCA-API-KEY-ID", &self.config.api_key)
            .header("APCA-API-SECRET-KEY", &self.config.api_secret);

        if let Some(ref cursor) = self.cursor.cursor_id {
            req = req.header("Last-Event-ID", cursor);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| FeedError::Http(e.to_string()))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let reason = format!("SSE HTTP status {status}");
            let _ = tx
                .send(MarketEvent::FeedGap(FeedGapEvent {
                    channel: channel.into(),
                    reason: reason.clone(),
                    error_code: None,
                    recovered: false,
                    detected_at: Utc::now(),
                }))
                .await;
            return Err(FeedError::Http(reason));
        }

        info!(channel = %channel, cursor = ?self.cursor.cursor_id, "SSE stream connected");

        let mut parser = SseParser::new();
        let mut byte_stream = resp.bytes_stream();
        while let Some(chunk_res) = byte_stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(e) => {
                    warn!(channel = %channel, error = %e, "SSE stream read error");
                    let _ = tx
                        .send(MarketEvent::FeedGap(FeedGapEvent {
                            channel: channel.into(),
                            reason: format!("SSE read error: {e}"),
                            error_code: None,
                            recovered: false,
                            detected_at: Utc::now(),
                        }))
                        .await;
                    return Err(FeedError::Http(e.to_string()));
                }
            };

            for raw in parser.feed_chunk(&chunk) {
                if let Some(event) = self.process_raw_event(&raw)? {
                    tx.send(event).await.map_err(|_| FeedError::ChannelClosed)?;
                }
            }
        }

        let _ = tx
            .send(MarketEvent::FeedGap(FeedGapEvent {
                channel: channel.into(),
                reason: "SSE stream closed".into(),
                error_code: None,
                recovered: false,
                detected_at: Utc::now(),
            }))
            .await;
        Err(FeedError::Http("SSE stream closed".into()))
    }
}
