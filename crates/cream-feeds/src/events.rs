use chrono::{DateTime, Utc};
use cream_core::domain::{Instrument, OptionContract, OptionRight};
use cream_core::money::Money;
use cream_core::policy::CoverageLevel;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

/// Documented Alpaca WebSocket / market data stream error codes plus local protocol timeouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlpacaErrorCode {
    /// 400: Invalid syntax in client frame.
    InvalidSyntax,
    /// 401: Not authenticated before sending subscription.
    NotAuthenticated,
    /// 402: Authentication failed (invalid key/secret).
    AuthFailed,
    /// 403: Already authenticated on this connection.
    AlreadyAuthenticated,
    /// 404: Authentication timeout (Alpaca enforces a 10-second auth window).
    AuthTimeout,
    /// 405: Symbol limit / subscription capacity exceeded.
    CapacityExceeded,
    /// 406: Connection limit / connection ownership conflict.
    ConnectionOwnershipConflict,
    /// 407: Slow consumer / server-side queue lag disconnect.
    SlowConsumer,
    /// 408: Market data v2 not enabled.
    V2NotEnabled,
    /// 409: Insufficient subscription / entitlement.
    InsufficientEntitlement,
    /// 410: Invalid subscribe action.
    InvalidSubscribeAction,
    /// 411: Insufficient scope.
    InsufficientScope,
    /// 413: Quote wildcard (`*`) forbidden (OPRA requires explicit OCC contracts).
    QuoteWildcardForbidden,
    /// 500: Upstream internal error.
    InternalError,
    /// Any other numeric Alpaca error code.
    Unknown(u16),
}

impl AlpacaErrorCode {
    /// Documented Alpaca authentication handshake timeout in seconds.
    pub const AUTH_TIMEOUT_SECS: u64 = 10;

    pub fn from_code(code: u16) -> Self {
        match code {
            400 => Self::InvalidSyntax,
            401 => Self::NotAuthenticated,
            402 => Self::AuthFailed,
            403 => Self::AlreadyAuthenticated,
            404 => Self::AuthTimeout,
            405 => Self::CapacityExceeded,
            406 => Self::ConnectionOwnershipConflict,
            407 => Self::SlowConsumer,
            408 => Self::V2NotEnabled,
            409 => Self::InsufficientEntitlement,
            410 => Self::InvalidSubscribeAction,
            411 => Self::InsufficientScope,
            413 => Self::QuoteWildcardForbidden,
            500 => Self::InternalError,
            other => Self::Unknown(other),
        }
    }

    pub fn code(self) -> u16 {
        match self {
            Self::InvalidSyntax => 400,
            Self::NotAuthenticated => 401,
            Self::AuthFailed => 402,
            Self::AlreadyAuthenticated => 403,
            Self::AuthTimeout => 404,
            Self::CapacityExceeded => 405,
            Self::ConnectionOwnershipConflict => 406,
            Self::SlowConsumer => 407,
            Self::V2NotEnabled => 408,
            Self::InsufficientEntitlement => 409,
            Self::InvalidSubscribeAction => 410,
            Self::InsufficientScope => 411,
            Self::QuoteWildcardForbidden => 413,
            Self::InternalError => 500,
            Self::Unknown(c) => c,
        }
    }

    /// True if this error represents an unrecoverable auth/entitlement issue that should not hot-loop.
    pub fn is_fatal_entitlement(self) -> bool {
        matches!(
            self,
            Self::AuthFailed
                | Self::V2NotEnabled
                | Self::InsufficientEntitlement
                | Self::InsufficientScope
        )
    }

    /// True if receiving this error implies missed events / stream discontinuity and requires a `FeedGap`.
    pub fn triggers_feed_gap(self) -> bool {
        matches!(
            self,
            Self::AuthTimeout
                | Self::ConnectionOwnershipConflict
                | Self::SlowConsumer
                | Self::InternalError
        )
    }

    /// True if the client may reconnect with backoff after handling this error.
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::AuthTimeout
                | Self::ConnectionOwnershipConflict
                | Self::SlowConsumer
                | Self::InternalError
        )
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::InvalidSyntax => "invalid frame syntax",
            Self::NotAuthenticated => "not authenticated",
            Self::AuthFailed => "authentication failed",
            Self::AlreadyAuthenticated => "already authenticated",
            Self::AuthTimeout => "authentication timeout (10s limit exceeded)",
            Self::CapacityExceeded => "subscription capacity exceeded",
            Self::ConnectionOwnershipConflict => "connection limit / ownership conflict",
            Self::SlowConsumer => "slow consumer lag disconnect",
            Self::V2NotEnabled => "v2 market data not enabled",
            Self::InsufficientEntitlement => "insufficient subscription entitlement",
            Self::InvalidSubscribeAction => "invalid subscribe action",
            Self::InsufficientScope => "insufficient API scope",
            Self::QuoteWildcardForbidden => "quote wildcard (*) is forbidden on OPRA",
            Self::InternalError => "upstream internal server error",
            Self::Unknown(_) => "unknown Alpaca stream error",
        }
    }
}

#[derive(Debug, Error)]
pub enum FeedError {
    #[error("Alpaca protocol error {code:?} ({numeric}): {message}", numeric = code.code())]
    AlpacaProtocol {
        code: AlpacaErrorCode,
        message: String,
    },
    #[error("authentication timed out after {0}s")]
    AuthTimeout(u64),
    #[error("subscription mismatch on channel {channel}: missing {missing:?}")]
    SubscriptionMismatch {
        channel: String,
        missing: Vec<String>,
    },
    #[error("WebSocket transport error: {0}")]
    WebSocket(String),
    #[error("HTTP transport error: {0}")]
    Http(String),
    #[error("frame decode error: {0}")]
    Decode(String),
    #[error("URL error: {0}")]
    Url(String),
    #[error("missing credentials: {0}")]
    MissingCredentials(String),
    #[error("channel closed")]
    ChannelClosed,
}

/// Converts a floating-point price from a market data feed into an exact 4dp `Money` value.
pub fn money_from_f64(value: f64) -> Money {
    if !value.is_finite() {
        return Money::ZERO;
    }
    let formatted = format!("{value:.4}");
    Money::parse(&formatted).unwrap_or_else(|_| Money::from_cents((value * 100.0).round() as i64))
}

/// Parses an OCC 21-character (or standard trimmed) option symbol such as `KELN270108C00026000`
/// into an `OptionContract`.
pub fn parse_occ_symbol(occ: &str) -> Option<OptionContract> {
    let trimmed = occ.trim();
    if trimmed.len() < 16 {
        return None;
    }
    let split_idx = trimmed.len() - 15;
    let underlying = trimmed[..split_idx].trim().to_string();
    if underlying.is_empty() || !underlying.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
        return None;
    }
    let rest = &trimmed[split_idx..];
    let yy: u32 = rest[0..2].parse().ok()?;
    let mm: u32 = rest[2..4].parse().ok()?;
    let dd: u32 = rest[4..6].parse().ok()?;
    if !(1..=12).contains(&mm) || !(1..=31).contains(&dd) {
        return None;
    }
    let right = match &rest[6..7] {
        "C" | "c" => OptionRight::Call,
        "P" | "p" => OptionRight::Put,
        _ => return None,
    };
    let strike_millis: i64 = rest[7..15].parse().ok()?;
    let strike_str = format!("{}.{:03}", strike_millis / 1000, strike_millis % 1000);
    let strike = Money::parse(&strike_str).ok()?;
    Some(OptionContract {
        underlying,
        occ_symbol: trimmed.to_string(),
        expiry: format!("20{yy:02}-{mm:02}-{dd:02}"),
        strike,
        right,
        multiplier: 100,
    })
}

/// Flexible deserializer for timestamps that may arrive as RFC3339 strings or Unix epoch numbers.
pub(crate) fn deserialize_flexible_timestamp<'de, D>(
    deserializer: D,
) -> Result<DateTime<Utc>, D::Error>
where
    D: Deserializer<'de>,
{
    struct TsVisitor;

    impl<'de> serde::de::Visitor<'de> for TsVisitor {
        type Value = DateTime<Utc>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("RFC3339 timestamp string or Unix epoch integer/float")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            DateTime::parse_from_rfc3339(v)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(E::custom)
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            timestamp_from_epoch_i64(v).ok_or_else(|| E::custom("invalid epoch timestamp"))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            timestamp_from_epoch_i64(v as i64).ok_or_else(|| E::custom("invalid epoch timestamp"))
        }

        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let secs = v.trunc() as i64;
            let nanos = ((v.fract()).abs() * 1_000_000_000.0).round() as u32;
            DateTime::from_timestamp(secs, nanos.min(999_999_999))
                .ok_or_else(|| E::custom("invalid float epoch timestamp"))
        }
    }

    deserializer.deserialize_any(TsVisitor)
}

fn timestamp_from_epoch_i64(v: i64) -> Option<DateTime<Utc>> {
    let abs = v.unsigned_abs();
    if abs >= 1_000_000_000_000_000_000 {
        // Nanoseconds
        let secs = v.div_euclid(1_000_000_000);
        let nanos = v.rem_euclid(1_000_000_000) as u32;
        DateTime::from_timestamp(secs, nanos)
    } else if abs >= 1_000_000_000_000_000 {
        // Microseconds
        let secs = v.div_euclid(1_000_000);
        let nanos = (v.rem_euclid(1_000_000) * 1_000) as u32;
        DateTime::from_timestamp(secs, nanos)
    } else if abs >= 1_000_000_000_000 {
        // Milliseconds
        let secs = v.div_euclid(1_000);
        let nanos = (v.rem_euclid(1_000) * 1_000_000) as u32;
        DateTime::from_timestamp(secs, nanos)
    } else {
        // Seconds
        DateTime::from_timestamp(v, 0)
    }
}

/// Flexible deserializer accepting either a single condition string (`"a"`) or a sequence (`["@", "I"]`).
pub(crate) fn deserialize_conditions<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct CondVisitor;

    impl<'de> serde::de::Visitor<'de> for CondVisitor {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a string, null, or array of condition codes")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            if v.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![v.to_string()])
            }
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some(item) = seq.next_element::<String>()? {
                out.push(item);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_any(CondVisitor)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeEvent {
    pub symbol: String,
    pub trade_id: u64,
    pub exchange: String,
    pub price: Money,
    pub size: u64,
    pub conditions: Vec<String>,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeCorrectionEvent {
    pub symbol: String,
    pub exchange: String,
    pub original_trade_id: u64,
    pub original_price: Money,
    pub original_size: u64,
    pub original_conditions: Vec<String>,
    pub corrected_trade_id: u64,
    pub corrected_price: Money,
    pub corrected_size: u64,
    pub corrected_conditions: Vec<String>,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeCancelEvent {
    pub symbol: String,
    pub trade_id: u64,
    pub exchange: String,
    pub price: Money,
    pub size: u64,
    pub action: String,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuoteEvent {
    pub symbol: String,
    pub bid_exchange: String,
    pub bid_price: Money,
    pub bid_size: u64,
    pub ask_exchange: String,
    pub ask_price: Money,
    pub ask_size: u64,
    pub conditions: Vec<String>,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

impl QuoteEvent {
    pub fn is_valid_two_sided(&self) -> bool {
        self.bid_price.is_positive()
            && self.ask_price.is_positive()
            && self.ask_price >= self.bid_price
            && self.bid_size > 0
            && self.ask_size > 0
    }

    pub fn mid_price(&self) -> Option<Money> {
        if !self.is_valid_two_sided() {
            return None;
        }
        Some(money_from_f64(
            (self.bid_price.as_f64() + self.ask_price.as_f64()) * 0.5,
        ))
    }

    pub fn spread_bps(&self) -> Option<i64> {
        let mid = self.mid_price()?.as_f64();
        if mid <= 0.0 {
            return None;
        }
        let spread = self.ask_price.as_f64() - self.bid_price.as_f64();
        Some(((spread / mid) * 10_000.0).round() as i64)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarEvent {
    pub symbol: String,
    pub open: Money,
    pub high: Money,
    pub low: Money,
    pub close: Money,
    pub volume: u64,
    pub trade_count: u64,
    pub vwap: Option<Money>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradingStatusEvent {
    pub symbol: String,
    pub status_code: String,
    pub status_message: String,
    pub reason_code: String,
    pub reason_message: String,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

impl TradingStatusEvent {
    /// True when the exchange status code indicates a halt, pause, or no-open state.
    pub fn is_halted(&self) -> bool {
        matches!(
            self.status_code.as_str(),
            "H" | "M" | "P" | "S" | "D" | "HALT" | "PAUSED"
        )
    }

    /// True when the status indicates regular quotation/trading resumption.
    pub fn is_resumed(&self) -> bool {
        matches!(self.status_code.as_str(), "T" | "Q" | "R" | "TRADING")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LuldBandEvent {
    pub symbol: String,
    pub limit_up: Money,
    pub limit_down: Money,
    pub indicator: String,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImbalanceEvent {
    pub symbol: String,
    pub price: Money,
    pub tape: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionTradeEvent {
    pub occ_symbol: String,
    pub underlying: String,
    pub contract: Option<OptionContract>,
    pub exchange: String,
    pub price: Money,
    pub size: u64,
    pub condition: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionQuoteEvent {
    pub occ_symbol: String,
    pub underlying: String,
    pub contract: Option<OptionContract>,
    pub bid_exchange: String,
    pub bid_price: Money,
    pub bid_size: u64,
    pub ask_exchange: String,
    pub ask_price: Money,
    pub ask_size: u64,
    pub condition: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewsEvent {
    pub id: String,
    pub headline: String,
    pub summary: String,
    pub author: String,
    pub source: String,
    pub url: String,
    pub symbols: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorporateActionKind {
    ForwardSplit,
    ReverseSplit,
    SymbolChange,
    CashDividend,
    StockDividend,
    Spinoff,
    Merger,
    Redemption,
    Other(String),
}

impl CorporateActionKind {
    pub fn from_wire(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "forward_split" | "split" => Self::ForwardSplit,
            "reverse_split" => Self::ReverseSplit,
            "symbol_change" | "name_change" => Self::SymbolChange,
            "cash_dividend" | "dividend" => Self::CashDividend,
            "stock_dividend" => Self::StockDividend,
            "spinoff" => Self::Spinoff,
            "merger" | "cash_merger" | "stock_merger" => Self::Merger,
            "redemption" => Self::Redemption,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn invalidates_price_baseline(&self) -> bool {
        matches!(
            self,
            Self::ForwardSplit
                | Self::ReverseSplit
                | Self::SymbolChange
                | Self::Spinoff
                | Self::Merger
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorporateActionEvent {
    pub cursor_id: String,
    pub action_id: String,
    pub kind: CorporateActionKind,
    pub symbol: String,
    pub new_symbol: Option<String>,
    pub old_rate: Option<f64>,
    pub new_rate: Option<f64>,
    pub cash_amount: Option<Money>,
    pub ex_date: Option<String>,
    pub process_date: Option<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderTradeUpdateEvent {
    pub event: String,
    pub order_id: String,
    pub client_order_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: String,
    pub order_status: String,
    pub qty: Option<f64>,
    pub filled_qty: Option<f64>,
    pub filled_avg_price: Option<Money>,
    pub event_qty: Option<f64>,
    pub event_price: Option<Money>,
    pub position_qty: Option<f64>,
    pub execution_id: Option<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityPostingEvent {
    pub cursor_id: String,
    pub activity_id: String,
    pub activity_type: String,
    pub symbol: Option<String>,
    pub side: Option<String>,
    pub qty: Option<f64>,
    pub price: Option<Money>,
    pub net_amount: Option<Money>,
    pub order_id: Option<String>,
    pub transaction_time: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedGapEvent {
    pub channel: String,
    pub reason: String,
    pub error_code: Option<AlpacaErrorCode>,
    pub recovered: bool,
    pub detected_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageChangedEvent {
    pub channel: String,
    pub coverage: CoverageLevel,
    pub subscribed_count: usize,
    pub reason: String,
    pub timestamp: DateTime<Utc>,
}

/// Canonical normalized market, news, broker, corporate action, and feed health event stream
/// shared identically across live WebSocket/SSE adapters and deterministic synthetic replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event_type", rename_all = "snake_case")]
pub enum MarketEvent {
    Trade(TradeEvent),
    TradeCorrection(TradeCorrectionEvent),
    TradeCancel(TradeCancelEvent),
    Quote(QuoteEvent),
    Bar(BarEvent),
    UpdatedBar(BarEvent),
    DailyBar(BarEvent),
    TradingStatus(TradingStatusEvent),
    LuldBand(LuldBandEvent),
    Imbalance(ImbalanceEvent),
    OptionTrade(OptionTradeEvent),
    OptionQuote(OptionQuoteEvent),
    News(NewsEvent),
    CorporateAction(CorporateActionEvent),
    OrderTradeUpdate(OrderTradeUpdateEvent),
    ActivityPosting(ActivityPostingEvent),
    FeedGap(FeedGapEvent),
    CoverageChanged(CoverageChangedEvent),
}

impl MarketEvent {
    /// Returns the primary underlying symbol if this event targets a single symbol.
    pub fn primary_symbol(&self) -> Option<&str> {
        match self {
            MarketEvent::Trade(e) => Some(&e.symbol),
            MarketEvent::TradeCorrection(e) => Some(&e.symbol),
            MarketEvent::TradeCancel(e) => Some(&e.symbol),
            MarketEvent::Quote(e) => Some(&e.symbol),
            MarketEvent::Bar(e) | MarketEvent::UpdatedBar(e) | MarketEvent::DailyBar(e) => {
                Some(&e.symbol)
            }
            MarketEvent::TradingStatus(e) => Some(&e.symbol),
            MarketEvent::LuldBand(e) => Some(&e.symbol),
            MarketEvent::Imbalance(e) => Some(&e.symbol),
            MarketEvent::OptionTrade(e) => Some(&e.underlying),
            MarketEvent::OptionQuote(e) => Some(&e.underlying),
            MarketEvent::News(e) => e.symbols.first().map(String::as_str),
            MarketEvent::CorporateAction(e) => Some(&e.symbol),
            MarketEvent::OrderTradeUpdate(e) => Some(e.instrument.underlying()),
            MarketEvent::ActivityPosting(e) => e.symbol.as_deref(),
            MarketEvent::FeedGap(_) | MarketEvent::CoverageChanged(_) => None,
        }
    }

    /// Event-time UTC timestamp for deterministic rolling windows and replay ordering.
    pub fn event_time(&self) -> DateTime<Utc> {
        match self {
            MarketEvent::Trade(e) => e.timestamp,
            MarketEvent::TradeCorrection(e) => e.timestamp,
            MarketEvent::TradeCancel(e) => e.timestamp,
            MarketEvent::Quote(e) => e.timestamp,
            MarketEvent::Bar(e) | MarketEvent::UpdatedBar(e) | MarketEvent::DailyBar(e) => {
                e.timestamp
            }
            MarketEvent::TradingStatus(e) => e.timestamp,
            MarketEvent::LuldBand(e) => e.timestamp,
            MarketEvent::Imbalance(e) => e.timestamp,
            MarketEvent::OptionTrade(e) => e.timestamp,
            MarketEvent::OptionQuote(e) => e.timestamp,
            MarketEvent::News(e) => e.created_at,
            MarketEvent::CorporateAction(e) => e.timestamp,
            MarketEvent::OrderTradeUpdate(e) => e.timestamp,
            MarketEvent::ActivityPosting(e) => e.transaction_time,
            MarketEvent::FeedGap(e) => e.detected_at,
            MarketEvent::CoverageChanged(e) => e.timestamp,
        }
    }
}
