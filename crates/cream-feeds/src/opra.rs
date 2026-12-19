use crate::events::{
    AlpacaErrorCode, CoverageChangedEvent, FeedError, FeedGapEvent, MarketEvent, OptionQuoteEvent,
    OptionTradeEvent, deserialize_flexible_timestamp, money_from_f64, parse_occ_symbol,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cream_core::policy::CoverageLevel;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

pub const ALPACA_OPRA_WS_URL: &str = "wss://stream.data.alpaca.markets/v1beta1/opra";
pub const OPRA_MAX_QUOTE_SLOTS: usize = 1_000;
pub const OPRA_DEFAULT_RESERVED_POSITION_SLOTS: usize = 100;

/// Subscription priority tier for OPRA quote slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpraPriority {
    /// Held option positions or working option orders (highest priority; draws from reserved budget).
    HeldOrWorking,
    /// Option contracts attached to a proposal currently under panel/risk review.
    PlanUnderReview,
    /// Option contracts for ranked underlyings (ordered by `rank_score`, higher is better).
    RankedUnderlying { rank_score: i64 },
}

impl OpraPriority {
    fn tier_rank(self) -> (u8, i64) {
        match self {
            Self::HeldOrWorking => (3, i64::MAX),
            Self::PlanUnderReview => (2, 0),
            Self::RankedUnderlying { rank_score } => (1, rank_score),
        }
    }

    pub fn is_held_or_working(self) -> bool {
        matches!(self, Self::HeldOrWorking)
    }
}

impl Ord for OpraPriority {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.tier_rank().cmp(&other.tier_rank())
    }
}

impl PartialOrd for OpraPriority {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpraSlotState {
    PendingSubscribe,
    Active,
    PendingRemoval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpraSlotEntry {
    pub occ_symbol: String,
    pub priority: OpraPriority,
    pub state: OpraSlotState,
    pub subscribed_at: DateTime<Utc>,
    pub last_updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpraSlotCommands {
    pub subscribe_quotes: Vec<String>,
    pub unsubscribe_quotes: Vec<String>,
}

impl OpraSlotCommands {
    pub fn is_empty(&self) -> bool {
        self.subscribe_quotes.is_empty() && self.unsubscribe_quotes.is_empty()
    }
}

/// Manages Alpaca OPRA's strict 1,000-slot quote subscription budget:
/// - Rejects quote wildcards (`*`) with Alpaca error 413 (`QuoteWildcardForbidden`)
/// - Reserves slots first for held & working contracts, then plans under review, then ranked underlyings
/// - Enforces minimum dwell time before evicting active subscriptions
/// - Waits for explicit OPRA `subscription` removal acknowledgment before reusing a freed slot
#[derive(Debug, Clone)]
pub struct OpraSlotManager {
    max_slots: usize,
    reserved_position_slots: usize,
    min_dwell: ChronoDuration,
    slots: BTreeMap<String, OpraSlotEntry>,
    deferred: BTreeMap<String, OpraPriority>,
}

impl OpraSlotManager {
    pub fn new(
        max_slots: usize,
        reserved_position_slots: usize,
        min_dwell: Duration,
    ) -> Self {
        Self {
            max_slots,
            reserved_position_slots: reserved_position_slots.min(max_slots),
            min_dwell: ChronoDuration::from_std(min_dwell)
                .unwrap_or_else(|_| ChronoDuration::seconds(30)),
            slots: BTreeMap::new(),
            deferred: BTreeMap::new(),
        }
    }

    pub fn default_budget() -> Self {
        Self::new(
            OPRA_MAX_QUOTE_SLOTS,
            OPRA_DEFAULT_RESERVED_POSITION_SLOTS,
            Duration::from_secs(30),
        )
    }

    pub fn max_slots(&self) -> usize {
        self.max_slots
    }

    pub fn reserved_position_slots(&self) -> usize {
        self.reserved_position_slots
    }

    /// Total occupied slots on the wire (including `PendingSubscribe` and `PendingRemoval` awaiting ack).
    pub fn used_slots(&self) -> usize {
        self.slots.len()
    }

    pub fn active_count(&self) -> usize {
        self.slots
            .values()
            .filter(|s| s.state == OpraSlotState::Active)
            .count()
    }

    pub fn pending_removal_count(&self) -> usize {
        self.slots
            .values()
            .filter(|s| s.state == OpraSlotState::PendingRemoval)
            .count()
    }

    pub fn deferred_count(&self) -> usize {
        self.deferred.len()
    }

    pub fn slot(&self, occ_symbol: &str) -> Option<&OpraSlotEntry> {
        self.slots.get(occ_symbol)
    }

    pub fn non_held_used_slots(&self) -> usize {
        self.slots
            .values()
            .filter(|s| !s.priority.is_held_or_working())
            .count()
    }

    fn non_held_limit(&self) -> usize {
        self.max_slots.saturating_sub(self.reserved_position_slots)
    }

    /// Requests quote subscription for a contract at the specified priority.
    /// Rejects `"*"` with `AlpacaErrorCode::QuoteWildcardForbidden` (413).
    pub fn request_quote(
        &mut self,
        occ_symbol: &str,
        priority: OpraPriority,
        now: DateTime<Utc>,
    ) -> Result<OpraSlotCommands, FeedError> {
        let sym = occ_symbol.trim();
        if sym == "*" || sym.contains('*') {
            return Err(FeedError::AlpacaProtocol {
                code: AlpacaErrorCode::QuoteWildcardForbidden,
                message: "OPRA quote wildcard '*' is forbidden (413); subscribe explicit OCC contracts".into(),
            });
        }
        if sym.is_empty() {
            return Err(FeedError::AlpacaProtocol {
                code: AlpacaErrorCode::InvalidSyntax,
                message: "empty OCC symbol".into(),
            });
        }

        // If already tracked on the wire, upgrade/refresh priority (and cancel pending removal if needed).
        if let Some(existing) = self.slots.get_mut(sym) {
            existing.priority = priority.max(existing.priority);
            existing.last_updated_at = now;
            if existing.state == OpraSlotState::PendingRemoval {
                // Wait for the in-flight removal ack before re-subscribing so state stays deterministic.
                self.deferred.insert(sym.to_string(), existing.priority);
            }
            return Ok(OpraSlotCommands::default());
        }

        let mut cmds = OpraSlotCommands::default();
        if self.can_allocate_immediately(priority) {
            self.slots.insert(
                sym.to_string(),
                OpraSlotEntry {
                    occ_symbol: sym.to_string(),
                    priority,
                    state: OpraSlotState::PendingSubscribe,
                    subscribed_at: now,
                    last_updated_at: now,
                },
            );
            self.deferred.remove(sym);
            cmds.subscribe_quotes.push(sym.to_string());
            return Ok(cmds);
        }

        // Queue in deferred list and attempt to evict a lower-priority, dwell-satisfied slot
        // only if in-flight removals do not already cover queued deferred demand.
        let entry = self.deferred.entry(sym.to_string()).or_insert(priority);
        if priority > *entry {
            *entry = priority;
        }

        if self.pending_removal_count() < self.deferred.len()
            && let Some(victim) = self.select_eviction_victim(priority, now)
            && let Some(slot) = self.slots.get_mut(&victim)
        {
            slot.state = OpraSlotState::PendingRemoval;
            slot.last_updated_at = now;
            cmds.unsubscribe_quotes.push(victim);
        }

        Ok(cmds)
    }

    /// Explicitly releases a contract (e.g., position closed or review completed), moving it to
    /// `PendingRemoval` until OPRA confirms its removal in a `subscription` ack frame.
    pub fn release_quote(
        &mut self,
        occ_symbol: &str,
        now: DateTime<Utc>,
    ) -> OpraSlotCommands {
        let mut cmds = OpraSlotCommands::default();
        self.deferred.remove(occ_symbol);
        if let Some(slot) = self.slots.get_mut(occ_symbol)
            && slot.state != OpraSlotState::PendingRemoval
        {
            slot.state = OpraSlotState::PendingRemoval;
            slot.last_updated_at = now;
            cmds.unsubscribe_quotes.push(occ_symbol.to_string());
        }
        cmds
    }

    /// Re-evaluates deferred candidates against active slots whose dwell time may now have elapsed.
    pub fn rebalance(&mut self, now: DateTime<Utc>) -> OpraSlotCommands {
        let mut cmds = OpraSlotCommands::default();
        let mut candidates: Vec<(String, OpraPriority)> = self
            .deferred
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        // Highest priority first
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut unallocated_covered_by_removals = self.pending_removal_count();

        for (sym, prio) in candidates {
            if self.slots.contains_key(&sym) {
                continue;
            }
            if self.can_allocate_immediately(prio) {
                self.deferred.remove(&sym);
                self.slots.insert(
                    sym.clone(),
                    OpraSlotEntry {
                        occ_symbol: sym.clone(),
                        priority: prio,
                        state: OpraSlotState::PendingSubscribe,
                        subscribed_at: now,
                        last_updated_at: now,
                    },
                );
                cmds.subscribe_quotes.push(sym);
            } else if unallocated_covered_by_removals > 0 {
                // An unsubscribe is already in flight awaiting ack for this demand; do not over-evict.
                unallocated_covered_by_removals -= 1;
            } else if let Some(victim) = self.select_eviction_victim(prio, now)
                && let Some(slot) = self.slots.get_mut(&victim)
            {
                slot.state = OpraSlotState::PendingRemoval;
                slot.last_updated_at = now;
                cmds.unsubscribe_quotes.push(victim);
            }
        }
        cmds
    }

    /// Processes an authoritative OPRA `subscription` acknowledgment frame containing the server's
    /// active `quotes` list. Only contracts confirmed absent from `acked_quotes` are freed from
    /// `PendingRemoval`, after which queued `deferred` contracts may be promoted into freed slots.
    pub fn apply_subscription_ack(
        &mut self,
        acked_quotes: &[String],
        now: DateTime<Utc>,
    ) -> OpraSlotCommands {
        let ack_set: BTreeSet<&str> = acked_quotes.iter().map(String::as_str).collect();

        // 1. Confirm PendingSubscribe -> Active
        for slot in self.slots.values_mut() {
            if slot.state == OpraSlotState::PendingSubscribe
                && ack_set.contains(slot.occ_symbol.as_str())
            {
                slot.state = OpraSlotState::Active;
                slot.subscribed_at = now;
                slot.last_updated_at = now;
            }
        }

        // 2. Confirm PendingRemoval -> actually freed ONLY once absent from server ack
        let freed: Vec<String> = self
            .slots
            .iter()
            .filter(|(sym, slot)| {
                slot.state == OpraSlotState::PendingRemoval && !ack_set.contains(sym.as_str())
            })
            .map(|(sym, _)| sym.clone())
            .collect();
        for sym in freed {
            self.slots.remove(&sym);
        }

        // 3. Promote deferred requests into newly freed slots
        self.rebalance(now)
    }

    fn can_allocate_immediately(&self, priority: OpraPriority) -> bool {
        if self.used_slots() >= self.max_slots {
            return false;
        }
        if priority.is_held_or_working() {
            true
        } else {
            self.non_held_used_slots() < self.non_held_limit()
        }
    }

    fn select_eviction_victim(
        &self,
        incoming_priority: OpraPriority,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let mut eligible: Vec<&OpraSlotEntry> = self
            .slots
            .values()
            .filter(|slot| {
                slot.state == OpraSlotState::Active
                    && !slot.priority.is_held_or_working()
                    && slot.priority < incoming_priority
                    && (now - slot.subscribed_at) >= self.min_dwell
            })
            .collect();

        // Evict lowest priority first; break ties by oldest subscription time
        eligible.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.subscribed_at.cmp(&b.subscribed_at))
                .then_with(|| a.occ_symbol.cmp(&b.occ_symbol))
        });

        eligible.first().map(|s| s.occ_symbol.clone())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpraSubscriptionAck {
    #[serde(default)]
    pub trades: Vec<String>,
    #[serde(default)]
    pub quotes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedOpraFrame {
    Success { msg: String },
    Error { code: AlpacaErrorCode, msg: String },
    Subscription(OpraSubscriptionAck),
    Event(Box<MarketEvent>),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "T")]
enum WireOpraItem {
    #[serde(rename = "success")]
    Success { msg: String },
    #[serde(rename = "error")]
    Error { code: u16, msg: String },
    #[serde(rename = "subscription")]
    Subscription {
        #[serde(default)]
        trades: Vec<String>,
        #[serde(default)]
        quotes: Vec<String>,
    },
    #[serde(rename = "t")]
    Trade {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
        #[serde(rename = "p")]
        price: f64,
        #[serde(rename = "s")]
        size: u64,
        #[serde(rename = "x", default)]
        exchange: String,
        #[serde(rename = "c", default)]
        condition: String,
    },
    #[serde(rename = "q")]
    Quote {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
        #[serde(rename = "bx", default)]
        bid_exchange: String,
        #[serde(rename = "bp")]
        bid_price: f64,
        #[serde(rename = "bs")]
        bid_size: u64,
        #[serde(rename = "ax", default)]
        ask_exchange: String,
        #[serde(rename = "ap")]
        ask_price: f64,
        #[serde(rename = "as")]
        ask_size: u64,
        #[serde(rename = "c", default)]
        condition: String,
    },
}

/// Decodes an Alpaca `/v1beta1/opra` MessagePack binary frame (array of tagged maps) via `rmp-serde`.
pub fn decode_opra_msgpack(bytes: &[u8]) -> Result<Vec<DecodedOpraFrame>, FeedError> {
    let items: Vec<WireOpraItem> =
        rmp_serde::from_slice(bytes).map_err(|e| FeedError::Decode(e.to_string()))?;
    convert_opra_items(items)
}

/// Decodes an Alpaca `/v1beta1/opra` JSON frame (useful for diagnostics or JSON fallback frames).
pub fn decode_opra_json(payload: &str) -> Result<Vec<DecodedOpraFrame>, FeedError> {
    let items: Vec<WireOpraItem> =
        serde_json::from_str(payload).map_err(|e| FeedError::Decode(e.to_string()))?;
    convert_opra_items(items)
}

fn convert_opra_items(items: Vec<WireOpraItem>) -> Result<Vec<DecodedOpraFrame>, FeedError> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let frame = match item {
            WireOpraItem::Success { msg } => DecodedOpraFrame::Success { msg },
            WireOpraItem::Error { code, msg } => DecodedOpraFrame::Error {
                code: AlpacaErrorCode::from_code(code),
                msg,
            },
            WireOpraItem::Subscription { trades, quotes } => {
                DecodedOpraFrame::Subscription(OpraSubscriptionAck { trades, quotes })
            }
            WireOpraItem::Trade {
                symbol,
                timestamp,
                price,
                size,
                exchange,
                condition,
            } => {
                let contract = parse_occ_symbol(&symbol);
                let underlying = contract
                    .as_ref()
                    .map(|c| c.underlying.clone())
                    .unwrap_or_else(|| symbol.clone());
                DecodedOpraFrame::Event(Box::new(MarketEvent::OptionTrade(OptionTradeEvent {
                    occ_symbol: symbol,
                    underlying,
                    contract,
                    exchange,
                    price: money_from_f64(price),
                    size,
                    condition,
                    timestamp,
                })))
            }
            WireOpraItem::Quote {
                symbol,
                timestamp,
                bid_exchange,
                bid_price,
                bid_size,
                ask_exchange,
                ask_price,
                ask_size,
                condition,
            } => {
                let contract = parse_occ_symbol(&symbol);
                let underlying = contract
                    .as_ref()
                    .map(|c| c.underlying.clone())
                    .unwrap_or_else(|| symbol.clone());
                DecodedOpraFrame::Event(Box::new(MarketEvent::OptionQuote(OptionQuoteEvent {
                    occ_symbol: symbol,
                    underlying,
                    contract,
                    bid_exchange,
                    bid_price: money_from_f64(bid_price),
                    bid_size,
                    ask_exchange,
                    ask_price: money_from_f64(ask_price),
                    ask_size,
                    condition,
                    timestamp,
                })))
            }
        };
        out.push(frame);
    }
    Ok(out)
}

/// Encodes an OPRA client action (auth / subscribe / unsubscribe) as MessagePack bytes.
pub fn encode_opra_msgpack<T: Serialize>(value: &T) -> Result<Vec<u8>, FeedError> {
    rmp_serde::to_vec_named(value).map_err(|e| FeedError::Decode(e.to_string()))
}

#[derive(Clone)]
pub struct OpraStreamConfig {
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
    pub trade_symbols: Vec<String>,
    pub auth_timeout: Duration,
}

impl std::fmt::Debug for OpraStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpraStreamConfig")
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("trade_symbols", &self.trade_symbols)
            .field("auth_timeout", &self.auth_timeout)
            .finish()
    }
}

impl OpraStreamConfig {
    pub fn from_env() -> Result<Self, FeedError> {
        let api_key = std::env::var("ALPACA_KEY")
            .or_else(|_| std::env::var("APCA_API_KEY_ID"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_KEY not set".into()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .or_else(|_| std::env::var("APCA_API_SECRET_KEY"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_SECRET not set".into()))?;
        Ok(Self {
            url: ALPACA_OPRA_WS_URL.to_string(),
            api_key,
            api_secret,
            trade_symbols: vec!["*".to_string()],
            auth_timeout: Duration::from_secs(AlpacaErrorCode::AUTH_TIMEOUT_SECS),
        })
    }
}

/// Live WebSocket client for Alpaca `/v1beta1/opra` (MessagePack binary frames) coordinated with
/// an `OpraSlotManager` for bounded 1,000-slot quote subscriptions.
pub struct AlpacaOpraStream {
    config: OpraStreamConfig,
}

impl AlpacaOpraStream {
    pub fn new(config: OpraStreamConfig) -> Self {
        Self { config }
    }

    pub async fn run_once(
        &self,
        slot_manager: &mut OpraSlotManager,
        mut slot_cmd_rx: mpsc::Receiver<OpraSlotCommands>,
        tx: &mpsc::Sender<MarketEvent>,
    ) -> Result<(), FeedError> {
        let channel = "alpaca_opra";
        let (ws_stream, _) = connect_async(&self.config.url)
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        let (mut write, mut read) = ws_stream.split();

        let auth_bytes = encode_opra_msgpack(&json!({
            "action": "auth",
            "key": self.config.api_key,
            "secret": self.config.api_secret,
        }))?;

        let auth_res = tokio::time::timeout(self.config.auth_timeout, async {
            let mut auth_sent = false;
            while let Some(frame) = read.next().await {
                let msg = frame.map_err(|e| FeedError::WebSocket(e.to_string()))?;
                let decoded = match msg {
                    Message::Binary(b) => decode_opra_msgpack(&b)?,
                    Message::Text(t) => decode_opra_json(&t)?,
                    Message::Ping(p) => {
                        write
                            .send(Message::Pong(p))
                            .await
                            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                        continue;
                    }
                    Message::Close(_) => {
                        return Err(FeedError::WebSocket("OPRA closed during auth".into()));
                    }
                    _ => continue,
                };
                for item in decoded {
                    match item {
                        DecodedOpraFrame::Success { msg } if msg == "connected" && !auth_sent => {
                            write
                                .send(Message::Binary(auth_bytes.clone().into()))
                                .await
                                .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                            auth_sent = true;
                        }
                        DecodedOpraFrame::Success { msg } if msg == "authenticated" => {
                            return Ok(());
                        }
                        DecodedOpraFrame::Error { code, msg } => {
                            return Err(FeedError::AlpacaProtocol { code, message: msg });
                        }
                        _ => {}
                    }
                }
            }
            Err(FeedError::WebSocket("OPRA stream ended during auth".into()))
        })
        .await;

        match auth_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = tx
                    .send(MarketEvent::FeedGap(FeedGapEvent {
                        channel: channel.into(),
                        reason: e.to_string(),
                        error_code: None,
                        recovered: false,
                        detected_at: Utc::now(),
                    }))
                    .await;
                return Err(e);
            }
            Err(_) => {
                let secs = self.config.auth_timeout.as_secs();
                let _ = tx
                    .send(MarketEvent::FeedGap(FeedGapEvent {
                        channel: channel.into(),
                        reason: format!("OPRA auth timed out after {secs}s"),
                        error_code: Some(AlpacaErrorCode::AuthTimeout),
                        recovered: false,
                        detected_at: Utc::now(),
                    }))
                    .await;
                return Err(FeedError::AuthTimeout(secs));
            }
        }

        if !self.config.trade_symbols.is_empty() {
            let sub = encode_opra_msgpack(&json!({
                "action": "subscribe",
                "trades": self.config.trade_symbols,
            }))?;
            write
                .send(Message::Binary(sub.into()))
                .await
                .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        }

        info!(url = %self.config.url, "Alpaca OPRA stream authenticated");

        loop {
            tokio::select! {
                Some(cmds) = slot_cmd_rx.recv() => {
                    if !cmds.unsubscribe_quotes.is_empty() {
                        let unsub = encode_opra_msgpack(&json!({
                            "action": "unsubscribe",
                            "quotes": cmds.unsubscribe_quotes,
                        }))?;
                        write
                            .send(Message::Binary(unsub.into()))
                            .await
                            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                    }
                    if !cmds.subscribe_quotes.is_empty() {
                        let sub = encode_opra_msgpack(&json!({
                            "action": "subscribe",
                            "quotes": cmds.subscribe_quotes,
                        }))?;
                        write
                            .send(Message::Binary(sub.into()))
                            .await
                            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                    }
                }
                maybe_frame = read.next() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    let msg = frame.map_err(|e| FeedError::WebSocket(e.to_string()))?;
                    let decoded = match msg {
                        Message::Binary(b) => decode_opra_msgpack(&b)?,
                        Message::Text(t) => decode_opra_json(&t)?,
                        Message::Ping(p) => {
                            write
                                .send(Message::Pong(p))
                                .await
                                .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                            continue;
                        }
                        Message::Close(_) => break,
                        _ => continue,
                    };

                    for item in decoded {
                        match item {
                            DecodedOpraFrame::Subscription(ack) => {
                                let follow_up = slot_manager.apply_subscription_ack(&ack.quotes, Utc::now());
                                if !follow_up.subscribe_quotes.is_empty() {
                                    let sub = encode_opra_msgpack(&json!({
                                        "action": "subscribe",
                                        "quotes": follow_up.subscribe_quotes,
                                    }))?;
                                    write
                                        .send(Message::Binary(sub.into()))
                                        .await
                                        .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                                }
                                tx.send(MarketEvent::CoverageChanged(CoverageChangedEvent {
                                    channel: channel.into(),
                                    coverage: CoverageLevel::FullSip,
                                    subscribed_count: ack.quotes.len(),
                                    reason: "OPRA subscription ack applied".into(),
                                    timestamp: Utc::now(),
                                }))
                                .await
                                .map_err(|_| FeedError::ChannelClosed)?;
                            }
                            DecodedOpraFrame::Error { code, msg } => {
                                warn!(code = code.code(), msg = %msg, "Alpaca OPRA error");
                                if code.triggers_feed_gap() {
                                    let _ = tx.send(MarketEvent::FeedGap(FeedGapEvent {
                                        channel: channel.into(),
                                        reason: msg.clone(),
                                        error_code: Some(code),
                                        recovered: false,
                                        detected_at: Utc::now(),
                                    })).await;
                                }
                                return Err(FeedError::AlpacaProtocol { code, message: msg });
                            }
                            DecodedOpraFrame::Success { msg } => {
                                debug!(msg = %msg, "OPRA control message");
                            }
                            DecodedOpraFrame::Event(ev) => {
                                tx.send(*ev).await.map_err(|_| FeedError::ChannelClosed)?;
                            }
                        }
                    }
                }
            }
        }

        let _ = tx
            .send(MarketEvent::FeedGap(FeedGapEvent {
                channel: channel.into(),
                reason: "OPRA stream disconnected".into(),
                error_code: None,
                recovered: false,
                detected_at: Utc::now(),
            }))
            .await;
        Err(FeedError::WebSocket("OPRA stream disconnected".into()))
    }
}
