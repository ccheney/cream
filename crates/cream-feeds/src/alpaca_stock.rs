use crate::events::{
    AlpacaErrorCode, BarEvent, CoverageChangedEvent, FeedError, FeedGapEvent, ImbalanceEvent,
    LuldBandEvent, MarketEvent, QuoteEvent, TradeCancelEvent, TradeCorrectionEvent, TradeEvent,
    TradingStatusEvent, deserialize_conditions, deserialize_flexible_timestamp, money_from_f64,
};
use chrono::{DateTime, Utc};
use cream_core::policy::CoverageLevel;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

pub const ALPACA_STOCK_SIP_URL: &str = "wss://stream.data.alpaca.markets/v2/sip";
pub const ALPACA_STOCK_TEST_URL: &str = "wss://stream.data.alpaca.markets/v2/test";
pub const FAKEPACA_SYMBOL: &str = "FAKEPACA";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockFeedTier {
    Sip,
    TestFakepaca,
}

impl StockFeedTier {
    pub fn default_url(self) -> &'static str {
        match self {
            Self::Sip => ALPACA_STOCK_SIP_URL,
            Self::TestFakepaca => ALPACA_STOCK_TEST_URL,
        }
    }

    pub fn coverage_level(self) -> CoverageLevel {
        match self {
            Self::Sip => CoverageLevel::FullSip,
            Self::TestFakepaca => CoverageLevel::TestFakepaca,
        }
    }

    pub fn channel_name(self) -> &'static str {
        match self {
            Self::Sip => "alpaca_stock_sip",
            Self::TestFakepaca => "alpaca_stock_test_fakepaca",
        }
    }
}

/// Desired Alpaca Stock Stream v2 channel subscriptions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockSubscription {
    #[serde(default)]
    pub trades: Vec<String>,
    #[serde(default)]
    pub quotes: Vec<String>,
    #[serde(default)]
    pub bars: Vec<String>,
    #[serde(default, rename = "updatedBars")]
    pub updated_bars: Vec<String>,
    #[serde(default, rename = "dailyBars")]
    pub daily_bars: Vec<String>,
    #[serde(default)]
    pub statuses: Vec<String>,
    #[serde(default)]
    pub lulds: Vec<String>,
    #[serde(default)]
    pub imbalances: Vec<String>,
}

impl StockSubscription {
    /// Wildcard full-SIP subscription for Algo Trader Plus.
    pub fn full_sip_wildcard() -> Self {
        let star = vec!["*".to_string()];
        Self {
            trades: star.clone(),
            quotes: star.clone(),
            bars: star.clone(),
            updated_bars: star.clone(),
            daily_bars: star.clone(),
            statuses: star.clone(),
            lulds: star.clone(),
            imbalances: star,
        }
    }

    /// Standard FAKEPACA test-socket subscription (`wss://stream.data.alpaca.markets/v2/test`).
    pub fn fakepaca() -> Self {
        let sym = vec![FAKEPACA_SYMBOL.to_string()];
        Self {
            trades: sym.clone(),
            quotes: sym.clone(),
            bars: sym.clone(),
            updated_bars: sym.clone(),
            daily_bars: sym.clone(),
            statuses: sym.clone(),
            lulds: sym,
            imbalances: Vec::new(),
        }
    }

    pub fn to_subscribe_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("action".into(), json!("subscribe"));
        if !self.trades.is_empty() {
            map.insert("trades".into(), json!(self.trades));
        }
        if !self.quotes.is_empty() {
            map.insert("quotes".into(), json!(self.quotes));
        }
        if !self.bars.is_empty() {
            map.insert("bars".into(), json!(self.bars));
        }
        if !self.updated_bars.is_empty() {
            map.insert("updatedBars".into(), json!(self.updated_bars));
        }
        if !self.daily_bars.is_empty() {
            map.insert("dailyBars".into(), json!(self.daily_bars));
        }
        if !self.statuses.is_empty() {
            map.insert("statuses".into(), json!(self.statuses));
        }
        if !self.lulds.is_empty() {
            map.insert("lulds".into(), json!(self.lulds));
        }
        if !self.imbalances.is_empty() {
            map.insert("imbalances".into(), json!(self.imbalances));
        }
        serde_json::Value::Object(map)
    }

    pub fn total_symbol_count(&self) -> usize {
        self.trades
            .iter()
            .chain(&self.quotes)
            .chain(&self.bars)
            .chain(&self.updated_bars)
            .chain(&self.daily_bars)
            .chain(&self.statuses)
            .chain(&self.lulds)
            .chain(&self.imbalances)
            .collect::<BTreeSet<_>>()
            .len()
    }
}

/// Server-reported subscription acknowledgment frame (`T: "subscription"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockSubscriptionAck {
    #[serde(default)]
    pub trades: Vec<String>,
    #[serde(default)]
    pub quotes: Vec<String>,
    #[serde(default)]
    pub bars: Vec<String>,
    #[serde(default, rename = "updatedBars")]
    pub updated_bars: Vec<String>,
    #[serde(default, rename = "dailyBars")]
    pub daily_bars: Vec<String>,
    #[serde(default)]
    pub statuses: Vec<String>,
    #[serde(default)]
    pub lulds: Vec<String>,
    #[serde(default)]
    pub imbalances: Vec<String>,
    #[serde(default)]
    pub corrections: Vec<String>,
    #[serde(default, rename = "cancelErrors")]
    pub cancel_errors: Vec<String>,
}

/// Comparison result between desired and server-acknowledged subscriptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionVerification {
    pub matched: bool,
    pub missing_by_channel: Vec<(String, Vec<String>)>,
    pub acknowledged_symbol_count: usize,
}

impl SubscriptionVerification {
    /// Checks that every desired symbol on every channel is covered by the ack
    /// (either explicitly or via `"*"`).
    pub fn verify(desired: &StockSubscription, actual: &StockSubscriptionAck) -> Self {
        let mut missing_by_channel = Vec::new();
        let pairs: [(&str, &[String], &[String]); 8] = [
            ("trades", &desired.trades, &actual.trades),
            ("quotes", &desired.quotes, &actual.quotes),
            ("bars", &desired.bars, &actual.bars),
            ("updatedBars", &desired.updated_bars, &actual.updated_bars),
            ("dailyBars", &desired.daily_bars, &actual.daily_bars),
            ("statuses", &desired.statuses, &actual.statuses),
            ("lulds", &desired.lulds, &actual.lulds),
            ("imbalances", &desired.imbalances, &actual.imbalances),
        ];

        for (name, want, got) in pairs {
            if want.is_empty() {
                continue;
            }
            let got_set: BTreeSet<&str> = got.iter().map(String::as_str).collect();
            let has_wildcard = got_set.contains("*");
            let missing: Vec<String> = want
                .iter()
                .filter(|sym| {
                    if sym.as_str() == "*" {
                        !has_wildcard
                    } else {
                        !has_wildcard && !got_set.contains(sym.as_str())
                    }
                })
                .cloned()
                .collect();
            if !missing.is_empty() {
                missing_by_channel.push((name.to_string(), missing));
            }
        }

        let acknowledged_symbol_count = actual
            .trades
            .iter()
            .chain(&actual.quotes)
            .chain(&actual.bars)
            .chain(&actual.updated_bars)
            .chain(&actual.daily_bars)
            .chain(&actual.statuses)
            .chain(&actual.lulds)
            .chain(&actual.imbalances)
            .collect::<BTreeSet<_>>()
            .len();

        Self {
            matched: missing_by_channel.is_empty(),
            missing_by_channel,
            acknowledged_symbol_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedStockFrame {
    Success { msg: String },
    Error { code: AlpacaErrorCode, msg: String },
    Subscription(StockSubscriptionAck),
    Event(MarketEvent),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "T")]
enum WireStockItem {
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
        #[serde(default)]
        bars: Vec<String>,
        #[serde(default, rename = "updatedBars")]
        updated_bars: Vec<String>,
        #[serde(default, rename = "dailyBars")]
        daily_bars: Vec<String>,
        #[serde(default)]
        statuses: Vec<String>,
        #[serde(default)]
        lulds: Vec<String>,
        #[serde(default)]
        imbalances: Vec<String>,
        #[serde(default)]
        corrections: Vec<String>,
        #[serde(default, rename = "cancelErrors")]
        cancel_errors: Vec<String>,
    },
    #[serde(rename = "t")]
    Trade {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "i")]
        trade_id: u64,
        #[serde(rename = "x", default)]
        exchange: String,
        #[serde(rename = "p")]
        price: f64,
        #[serde(rename = "s")]
        size: u64,
        #[serde(rename = "c", default, deserialize_with = "deserialize_conditions")]
        conditions: Vec<String>,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "q")]
    Quote {
        #[serde(rename = "S")]
        symbol: String,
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
        #[serde(rename = "c", default, deserialize_with = "deserialize_conditions")]
        conditions: Vec<String>,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "b")]
    Bar {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "o")]
        open: f64,
        #[serde(rename = "h")]
        high: f64,
        #[serde(rename = "l")]
        low: f64,
        #[serde(rename = "c")]
        close: f64,
        #[serde(rename = "v")]
        volume: u64,
        #[serde(rename = "n", default)]
        trade_count: u64,
        #[serde(rename = "vw", default)]
        vwap: Option<f64>,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "u")]
    UpdatedBar {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "o")]
        open: f64,
        #[serde(rename = "h")]
        high: f64,
        #[serde(rename = "l")]
        low: f64,
        #[serde(rename = "c")]
        close: f64,
        #[serde(rename = "v")]
        volume: u64,
        #[serde(rename = "n", default)]
        trade_count: u64,
        #[serde(rename = "vw", default)]
        vwap: Option<f64>,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "d")]
    DailyBar {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "o")]
        open: f64,
        #[serde(rename = "h")]
        high: f64,
        #[serde(rename = "l")]
        low: f64,
        #[serde(rename = "c")]
        close: f64,
        #[serde(rename = "v")]
        volume: u64,
        #[serde(rename = "n", default)]
        trade_count: u64,
        #[serde(rename = "vw", default)]
        vwap: Option<f64>,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "s")]
    TradingStatus {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "sc", default)]
        status_code: String,
        #[serde(rename = "sm", default)]
        status_message: String,
        #[serde(rename = "rc", default)]
        reason_code: String,
        #[serde(rename = "rm", default)]
        reason_message: String,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "l")]
    LuldBand {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "u")]
        limit_up: f64,
        #[serde(rename = "d")]
        limit_down: f64,
        #[serde(rename = "i", default)]
        indicator: String,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "i")]
    Imbalance {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "p")]
        price: f64,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "c")]
    TradeCorrection {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "x", default)]
        exchange: String,
        #[serde(rename = "oi")]
        original_trade_id: u64,
        #[serde(rename = "op")]
        original_price: f64,
        #[serde(rename = "os")]
        original_size: u64,
        #[serde(rename = "oc", default, deserialize_with = "deserialize_conditions")]
        original_conditions: Vec<String>,
        #[serde(rename = "ci")]
        corrected_trade_id: u64,
        #[serde(rename = "cp")]
        corrected_price: f64,
        #[serde(rename = "cs")]
        corrected_size: u64,
        #[serde(rename = "cc", default, deserialize_with = "deserialize_conditions")]
        corrected_conditions: Vec<String>,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
    #[serde(rename = "x")]
    TradeCancel {
        #[serde(rename = "S")]
        symbol: String,
        #[serde(rename = "i")]
        trade_id: u64,
        #[serde(rename = "x", default)]
        exchange: String,
        #[serde(rename = "p")]
        price: f64,
        #[serde(rename = "s")]
        size: u64,
        #[serde(rename = "a", default)]
        action: String,
        #[serde(rename = "z", default)]
        tape: String,
        #[serde(rename = "t", deserialize_with = "deserialize_flexible_timestamp")]
        timestamp: DateTime<Utc>,
    },
}

/// Decodes a batched Alpaca v2 stock WebSocket JSON array frame into normalized events and control frames.
pub fn decode_stock_batch(payload: &str) -> Result<Vec<DecodedStockFrame>, FeedError> {
    let items: Vec<WireStockItem> =
        serde_json::from_str(payload).map_err(|e| FeedError::Decode(e.to_string()))?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let decoded = match item {
            WireStockItem::Success { msg } => DecodedStockFrame::Success { msg },
            WireStockItem::Error { code, msg } => DecodedStockFrame::Error {
                code: AlpacaErrorCode::from_code(code),
                msg,
            },
            WireStockItem::Subscription {
                trades,
                quotes,
                bars,
                updated_bars,
                daily_bars,
                statuses,
                lulds,
                imbalances,
                corrections,
                cancel_errors,
            } => DecodedStockFrame::Subscription(StockSubscriptionAck {
                trades,
                quotes,
                bars,
                updated_bars,
                daily_bars,
                statuses,
                lulds,
                imbalances,
                corrections,
                cancel_errors,
            }),
            WireStockItem::Trade {
                symbol,
                trade_id,
                exchange,
                price,
                size,
                conditions,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::Trade(TradeEvent {
                symbol,
                trade_id,
                exchange,
                price: money_from_f64(price),
                size,
                conditions,
                tape,
                timestamp,
            })),
            WireStockItem::Quote {
                symbol,
                bid_exchange,
                bid_price,
                bid_size,
                ask_exchange,
                ask_price,
                ask_size,
                conditions,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::Quote(QuoteEvent {
                symbol,
                bid_exchange,
                bid_price: money_from_f64(bid_price),
                bid_size,
                ask_exchange,
                ask_price: money_from_f64(ask_price),
                ask_size,
                conditions,
                tape,
                timestamp,
            })),
            WireStockItem::Bar {
                symbol,
                open,
                high,
                low,
                close,
                volume,
                trade_count,
                vwap,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::Bar(BarEvent {
                symbol,
                open: money_from_f64(open),
                high: money_from_f64(high),
                low: money_from_f64(low),
                close: money_from_f64(close),
                volume,
                trade_count,
                vwap: vwap.map(money_from_f64),
                timestamp,
            })),
            WireStockItem::UpdatedBar {
                symbol,
                open,
                high,
                low,
                close,
                volume,
                trade_count,
                vwap,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::UpdatedBar(BarEvent {
                symbol,
                open: money_from_f64(open),
                high: money_from_f64(high),
                low: money_from_f64(low),
                close: money_from_f64(close),
                volume,
                trade_count,
                vwap: vwap.map(money_from_f64),
                timestamp,
            })),
            WireStockItem::DailyBar {
                symbol,
                open,
                high,
                low,
                close,
                volume,
                trade_count,
                vwap,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::DailyBar(BarEvent {
                symbol,
                open: money_from_f64(open),
                high: money_from_f64(high),
                low: money_from_f64(low),
                close: money_from_f64(close),
                volume,
                trade_count,
                vwap: vwap.map(money_from_f64),
                timestamp,
            })),
            WireStockItem::TradingStatus {
                symbol,
                status_code,
                status_message,
                reason_code,
                reason_message,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::TradingStatus(TradingStatusEvent {
                symbol,
                status_code,
                status_message,
                reason_code,
                reason_message,
                tape,
                timestamp,
            })),
            WireStockItem::LuldBand {
                symbol,
                limit_up,
                limit_down,
                indicator,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::LuldBand(LuldBandEvent {
                symbol,
                limit_up: money_from_f64(limit_up),
                limit_down: money_from_f64(limit_down),
                indicator,
                tape,
                timestamp,
            })),
            WireStockItem::Imbalance {
                symbol,
                price,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::Imbalance(ImbalanceEvent {
                symbol,
                price: money_from_f64(price),
                tape,
                timestamp,
            })),
            WireStockItem::TradeCorrection {
                symbol,
                exchange,
                original_trade_id,
                original_price,
                original_size,
                original_conditions,
                corrected_trade_id,
                corrected_price,
                corrected_size,
                corrected_conditions,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::TradeCorrection(TradeCorrectionEvent {
                symbol,
                exchange,
                original_trade_id,
                original_price: money_from_f64(original_price),
                original_size,
                original_conditions,
                corrected_trade_id,
                corrected_price: money_from_f64(corrected_price),
                corrected_size,
                corrected_conditions,
                tape,
                timestamp,
            })),
            WireStockItem::TradeCancel {
                symbol,
                trade_id,
                exchange,
                price,
                size,
                action,
                tape,
                timestamp,
            } => DecodedStockFrame::Event(MarketEvent::TradeCancel(TradeCancelEvent {
                symbol,
                trade_id,
                exchange,
                price: money_from_f64(price),
                size,
                action,
                tape,
                timestamp,
            })),
        };
        out.push(decoded);
    }

    Ok(out)
}

/// Configuration for `AlpacaStockStream`. Credentials are never logged or included in `Debug`.
#[derive(Clone)]
pub struct StockStreamConfig {
    pub url: String,
    pub tier: StockFeedTier,
    pub api_key: String,
    pub api_secret: String,
    pub subscription: StockSubscription,
    pub auth_timeout: Duration,
    pub lag_threshold: Duration,
}

impl std::fmt::Debug for StockStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StockStreamConfig")
            .field("url", &self.url)
            .field("tier", &self.tier)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("subscription", &self.subscription)
            .field("auth_timeout", &self.auth_timeout)
            .field("lag_threshold", &self.lag_threshold)
            .finish()
    }
}

impl StockStreamConfig {
    pub fn from_env(tier: StockFeedTier) -> Result<Self, FeedError> {
        let api_key = std::env::var("ALPACA_KEY")
            .or_else(|_| std::env::var("APCA_API_KEY_ID"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_KEY not set".into()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .or_else(|_| std::env::var("APCA_API_SECRET_KEY"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_SECRET not set".into()))?;

        let subscription = match tier {
            StockFeedTier::Sip => StockSubscription::full_sip_wildcard(),
            StockFeedTier::TestFakepaca => StockSubscription::fakepaca(),
        };

        Ok(Self {
            url: tier.default_url().to_string(),
            tier,
            api_key,
            api_secret,
            subscription,
            auth_timeout: Duration::from_secs(AlpacaErrorCode::AUTH_TIMEOUT_SECS),
            lag_threshold: Duration::from_secs(2),
        })
    }
}

/// Live WebSocket client for Alpaca Market Data Stock Stream (`/v2/sip` and `/v2/test` FAKEPACA).
pub struct AlpacaStockStream {
    config: StockStreamConfig,
}

impl AlpacaStockStream {
    pub fn new(config: StockStreamConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &StockStreamConfig {
        &self.config
    }

    /// Connects, authenticates within the 10-second auth window, subscribes, verifies the
    /// subscription acknowledgment against desired channels, and pumps normalized `MarketEvent`s
    /// into `tx`. Emits `FeedGap` and `CoverageChanged` on disconnect, lag, or protocol errors.
    pub async fn run_once(&self, tx: &mpsc::Sender<MarketEvent>) -> Result<(), FeedError> {
        let channel = self.config.tier.channel_name().to_string();
        let (ws_stream, _) = connect_async(&self.config.url)
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        let (mut write, mut read) = ws_stream.split();

        let auth_payload = json!({
            "action": "auth",
            "key": self.config.api_key,
            "secret": self.config.api_secret,
        });

        let auth_result = tokio::time::timeout(self.config.auth_timeout, async {
            let mut auth_sent = false;
            while let Some(frame) = read.next().await {
                let msg = frame.map_err(|e| FeedError::WebSocket(e.to_string()))?;
                let text = match msg {
                    Message::Text(t) => t.to_string(),
                    Message::Binary(b) => {
                        String::from_utf8(b.to_vec()).map_err(|e| FeedError::Decode(e.to_string()))?
                    }
                    Message::Ping(p) => {
                        write
                            .send(Message::Pong(p))
                            .await
                            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                        continue;
                    }
                    Message::Close(_) => {
                        return Err(FeedError::WebSocket(
                            "closed before authentication completed".into(),
                        ));
                    }
                    _ => continue,
                };

                for decoded in decode_stock_batch(&text)? {
                    match decoded {
                        DecodedStockFrame::Success { msg } if msg == "connected" && !auth_sent => {
                            write
                                .send(Message::Text(auth_payload.to_string().into()))
                                .await
                                .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                            auth_sent = true;
                        }
                        DecodedStockFrame::Success { msg } if msg == "authenticated" => {
                            return Ok(());
                        }
                        DecodedStockFrame::Error { code, msg } => {
                            return Err(FeedError::AlpacaProtocol { code, message: msg });
                        }
                        _ => {}
                    }
                }
            }
            Err(FeedError::WebSocket(
                "stream ended during authentication".into(),
            ))
        })
        .await;

        match auth_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let code = match &err {
                    FeedError::AlpacaProtocol { code, .. } => Some(*code),
                    _ => None,
                };
                let _ = self
                    .emit_gap(tx, &channel, err.to_string(), code)
                    .await;
                return Err(err);
            }
            Err(_) => {
                let secs = self.config.auth_timeout.as_secs();
                let _ = self
                    .emit_gap(
                        tx,
                        &channel,
                        format!("authentication timed out after {secs}s"),
                        Some(AlpacaErrorCode::AuthTimeout),
                    )
                    .await;
                return Err(FeedError::AuthTimeout(secs));
            }
        }

        let sub_payload = self.config.subscription.to_subscribe_json();
        write
            .send(Message::Text(sub_payload.to_string().into()))
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;

        info!(channel = %channel, url = %self.config.url, "Alpaca stock stream authenticated and subscribed");

        let mut verified = false;
        while let Some(frame) = read.next().await {
            let msg = match frame {
                Ok(m) => m,
                Err(e) => {
                    let _ = self
                        .emit_gap(tx, &channel, format!("websocket read error: {e}"), None)
                        .await;
                    let _ = self
                        .emit_coverage(tx, &channel, CoverageLevel::Disconnected, 0, "disconnect")
                        .await;
                    return Err(FeedError::WebSocket(e.to_string()));
                }
            };

            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => {
                    String::from_utf8(b.to_vec()).map_err(|e| FeedError::Decode(e.to_string()))?
                }
                Message::Ping(p) => {
                    write
                        .send(Message::Pong(p))
                        .await
                        .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                    continue;
                }
                Message::Close(reason) => {
                    let why = format!("websocket closed: {reason:?}");
                    let _ = self.emit_gap(tx, &channel, why.clone(), None).await;
                    let _ = self
                        .emit_coverage(tx, &channel, CoverageLevel::Disconnected, 0, &why)
                        .await;
                    return Err(FeedError::WebSocket(why));
                }
                _ => continue,
            };

            let batch = decode_stock_batch(&text)?;
            for decoded in batch {
                match decoded {
                    DecodedStockFrame::Subscription(ack) => {
                        let check = SubscriptionVerification::verify(&self.config.subscription, &ack);
                        if !check.matched {
                            warn!(
                                channel = %channel,
                                missing = ?check.missing_by_channel,
                                "Alpaca stock subscription acknowledgment mismatch"
                            );
                            let _ = self
                                .emit_coverage(
                                    tx,
                                    &channel,
                                    CoverageLevel::LimitedQuotes,
                                    check.acknowledged_symbol_count,
                                    "subscription ack missing requested channels",
                                )
                                .await;
                            let missing_flat: Vec<String> = check
                                .missing_by_channel
                                .into_iter()
                                .flat_map(|(ch, syms)| {
                                    syms.into_iter().map(move |s| format!("{ch}:{s}"))
                                })
                                .collect();
                            return Err(FeedError::SubscriptionMismatch {
                                channel,
                                missing: missing_flat,
                            });
                        }
                        verified = true;
                        self.emit_coverage(
                            tx,
                            &channel,
                            self.config.tier.coverage_level(),
                            check.acknowledged_symbol_count,
                            "subscription verified",
                        )
                        .await?;
                    }
                    DecodedStockFrame::Error { code, msg } => {
                        warn!(channel = %channel, code = code.code(), msg = %msg, "Alpaca stock stream error");
                        if code.triggers_feed_gap() {
                            let _ = self
                                .emit_gap(tx, &channel, msg.clone(), Some(code))
                                .await;
                            let _ = self
                                .emit_coverage(
                                    tx,
                                    &channel,
                                    CoverageLevel::DegradedGap,
                                    0,
                                    code.description(),
                                )
                                .await;
                        }
                        return Err(FeedError::AlpacaProtocol { code, message: msg });
                    }
                    DecodedStockFrame::Success { msg } => {
                        debug!(channel = %channel, msg = %msg, "Alpaca stock control frame");
                    }
                    DecodedStockFrame::Event(event) => {
                        let send_started = std::time::Instant::now();
                        tx.send(event).await.map_err(|_| FeedError::ChannelClosed)?;
                        if send_started.elapsed() > self.config.lag_threshold {
                            let _ = self
                                .emit_gap(
                                    tx,
                                    &channel,
                                    format!(
                                        "downstream consumer lag exceeded {}ms",
                                        self.config.lag_threshold.as_millis()
                                    ),
                                    Some(AlpacaErrorCode::SlowConsumer),
                                )
                                .await;
                        }
                    }
                }
            }
        }

        let why = if verified {
            "stock stream ended unexpectedly"
        } else {
            "stock stream ended before subscription ack"
        };
        let _ = self.emit_gap(tx, &channel, why.to_string(), None).await;
        let _ = self
            .emit_coverage(tx, &channel, CoverageLevel::Disconnected, 0, why)
            .await;
        Err(FeedError::WebSocket(why.to_string()))
    }

    async fn emit_gap(
        &self,
        tx: &mpsc::Sender<MarketEvent>,
        channel: &str,
        reason: String,
        error_code: Option<AlpacaErrorCode>,
    ) -> Result<(), FeedError> {
        tx.send(MarketEvent::FeedGap(FeedGapEvent {
            channel: channel.to_string(),
            reason,
            error_code,
            recovered: false,
            detected_at: Utc::now(),
        }))
        .await
        .map_err(|_| FeedError::ChannelClosed)
    }

    async fn emit_coverage(
        &self,
        tx: &mpsc::Sender<MarketEvent>,
        channel: &str,
        coverage: CoverageLevel,
        subscribed_count: usize,
        reason: &str,
    ) -> Result<(), FeedError> {
        tx.send(MarketEvent::CoverageChanged(CoverageChangedEvent {
            channel: channel.to_string(),
            coverage,
            subscribed_count,
            reason: reason.to_string(),
            timestamp: Utc::now(),
        }))
        .await
        .map_err(|_| FeedError::ChannelClosed)
    }
}
