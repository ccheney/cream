use crate::events::{
    AlpacaErrorCode, CoverageChangedEvent, FeedError, FeedGapEvent, MarketEvent,
    OrderTradeUpdateEvent, parse_occ_symbol,
};
use chrono::{DateTime, Utc};
use cream_core::domain::Instrument;
use cream_core::money::Money;
use cream_core::policy::CoverageLevel;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

pub const ALPACA_PAPER_TRADING_WS_URL: &str = "wss://paper-api.alpaca.markets/stream";
pub const ALPACA_LIVE_TRADING_WS_URL: &str = "wss://api.alpaca.markets/stream";

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedTradingFrame {
    Authorization { status: String, action: String },
    Listening { streams: Vec<String> },
    TradeUpdate(Box<OrderTradeUpdateEvent>),
    Unknown { stream: String },
}

#[derive(Debug, Deserialize)]
struct WireTradingEnvelope {
    stream: String,
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct WireAuthData {
    #[serde(default)]
    status: String,
    #[serde(default)]
    action: String,
}

#[derive(Debug, Deserialize)]
struct WireListeningData {
    #[serde(default)]
    streams: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WireTradeUpdateData {
    event: String,
    #[serde(default)]
    price: Option<serde_json::Value>,
    #[serde(default)]
    qty: Option<serde_json::Value>,
    #[serde(default)]
    position_qty: Option<serde_json::Value>,
    #[serde(default)]
    execution_id: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    order: WireOrder,
}

#[derive(Debug, Deserialize)]
struct WireOrder {
    id: String,
    #[serde(default)]
    client_order_id: String,
    symbol: String,
    #[serde(default)]
    asset_class: String,
    #[serde(default)]
    side: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    qty: Option<serde_json::Value>,
    #[serde(default)]
    filled_qty: Option<serde_json::Value>,
    #[serde(default)]
    filled_avg_price: Option<serde_json::Value>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
}

fn parse_opt_f64(val: &Option<serde_json::Value>) -> Option<f64> {
    match val.as_ref()? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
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

/// Decodes a trading WebSocket frame from EITHER a UTF-8 `Text` frame or a `Binary` frame
/// (Alpaca paper trading `/stream` sends JSON payloads inside WebSocket Binary frames!).
pub fn decode_trading_ws_message(msg: &Message) -> Result<Option<DecodedTradingFrame>, FeedError> {
    match msg {
        Message::Text(text) => decode_trading_bytes(text.as_bytes()).map(Some),
        Message::Binary(bytes) => decode_trading_bytes(bytes).map(Some),
        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Ok(None),
        Message::Close(c) => Err(FeedError::WebSocket(format!(
            "trading stream closed: {c:?}"
        ))),
    }
}

/// Decodes raw UTF-8 JSON bytes from Alpaca `/stream` (`authorization`, `listening`, `trade_updates`).
pub fn decode_trading_bytes(bytes: &[u8]) -> Result<DecodedTradingFrame, FeedError> {
    let env: WireTradingEnvelope =
        serde_json::from_slice(bytes).map_err(|e| FeedError::Decode(e.to_string()))?;

    match env.stream.as_str() {
        "authorization" => {
            let auth: WireAuthData = serde_json::from_value(env.data)
                .map_err(|e| FeedError::Decode(e.to_string()))?;
            Ok(DecodedTradingFrame::Authorization {
                status: auth.status,
                action: auth.action,
            })
        }
        "listening" => {
            let listening: WireListeningData = serde_json::from_value(env.data)
                .map_err(|e| FeedError::Decode(e.to_string()))?;
            Ok(DecodedTradingFrame::Listening {
                streams: listening.streams,
            })
        }
        "trade_updates" => {
            let tu: WireTradeUpdateData = serde_json::from_value(env.data)
                .map_err(|e| FeedError::Decode(e.to_string()))?;
            let instrument = if tu.order.asset_class.eq_ignore_ascii_case("us_option") {
                parse_occ_symbol(&tu.order.symbol)
                    .map(Instrument::Option)
                    .unwrap_or_else(|| Instrument::Equity {
                        symbol: tu.order.symbol.clone(),
                    })
            } else if tu.order.symbol.len() >= 16 {
                parse_occ_symbol(&tu.order.symbol)
                    .map(Instrument::Option)
                    .unwrap_or_else(|| Instrument::Equity {
                        symbol: tu.order.symbol.clone(),
                    })
            } else {
                Instrument::Equity {
                    symbol: tu.order.symbol.clone(),
                }
            };

            let ts = parse_opt_utc(
                tu.timestamp
                    .as_deref()
                    .or(tu.order.updated_at.as_deref())
                    .or(tu.order.created_at.as_deref()),
            );

            Ok(DecodedTradingFrame::TradeUpdate(Box::new(
                OrderTradeUpdateEvent {
                    event: tu.event,
                    order_id: tu.order.id,
                    client_order_id: tu.order.client_order_id,
                    symbol: tu.order.symbol,
                    instrument,
                    side: tu.order.side,
                    order_status: tu.order.status,
                    qty: parse_opt_f64(&tu.order.qty),
                    filled_qty: parse_opt_f64(&tu.order.filled_qty),
                    filled_avg_price: parse_opt_money(&tu.order.filled_avg_price),
                    event_qty: parse_opt_f64(&tu.qty),
                    event_price: parse_opt_money(&tu.price),
                    position_qty: parse_opt_f64(&tu.position_qty),
                    execution_id: tu.execution_id,
                    timestamp: ts,
                },
            )))
        }
        other => Ok(DecodedTradingFrame::Unknown {
            stream: other.to_string(),
        }),
    }
}

#[derive(Clone)]
pub struct TradingStreamConfig {
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
    pub auth_timeout: Duration,
}

impl std::fmt::Debug for TradingStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TradingStreamConfig")
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("auth_timeout", &self.auth_timeout)
            .finish()
    }
}

impl TradingStreamConfig {
    pub fn paper_from_env() -> Result<Self, FeedError> {
        Self::from_env_with_url(ALPACA_PAPER_TRADING_WS_URL)
    }

    pub fn live_from_env() -> Result<Self, FeedError> {
        Self::from_env_with_url(ALPACA_LIVE_TRADING_WS_URL)
    }

    pub fn from_env_with_url(url: impl Into<String>) -> Result<Self, FeedError> {
        let api_key = std::env::var("ALPACA_KEY")
            .or_else(|_| std::env::var("APCA_API_KEY_ID"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_KEY not set".into()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .or_else(|_| std::env::var("APCA_API_SECRET_KEY"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_SECRET not set".into()))?;
        Ok(Self {
            url: url.into(),
            api_key,
            api_secret,
            auth_timeout: Duration::from_secs(AlpacaErrorCode::AUTH_TIMEOUT_SECS),
        })
    }
}

/// WebSocket client for Alpaca paper/live `/stream` listening on `trade_updates`,
/// decoding both Text and Binary WebSocket frames.
pub struct AlpacaTradingStream {
    config: TradingStreamConfig,
}

impl AlpacaTradingStream {
    pub fn new(config: TradingStreamConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &TradingStreamConfig {
        &self.config
    }

    pub async fn run_once(&self, tx: &mpsc::Sender<MarketEvent>) -> Result<(), FeedError> {
        let channel = "alpaca_trading_updates";
        let (ws_stream, _) = connect_async(&self.config.url)
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        let (mut write, mut read) = ws_stream.split();

        let auth_payload = json!({
            "action": "auth",
            "key": self.config.api_key,
            "secret": self.config.api_secret,
        });
        write
            .send(Message::Text(auth_payload.to_string().into()))
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;

        let auth_res = tokio::time::timeout(self.config.auth_timeout, async {
            while let Some(frame) = read.next().await {
                let msg = frame.map_err(|e| FeedError::WebSocket(e.to_string()))?;
                if let Message::Ping(p) = &msg {
                    write
                        .send(Message::Pong(p.clone()))
                        .await
                        .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                    continue;
                }
                if let Some(DecodedTradingFrame::Authorization { status, .. }) =
                    decode_trading_ws_message(&msg)?
                {
                    if status.eq_ignore_ascii_case("authorized") {
                        return Ok(());
                    }
                    return Err(FeedError::AlpacaProtocol {
                        code: AlpacaErrorCode::AuthFailed,
                        message: format!("trading stream auth status: {status}"),
                    });
                }
            }
            Err(FeedError::WebSocket("trading stream ended during auth".into()))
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
                        reason: format!("trading auth timed out after {secs}s"),
                        error_code: Some(AlpacaErrorCode::AuthTimeout),
                        recovered: false,
                        detected_at: Utc::now(),
                    }))
                    .await;
                return Err(FeedError::AuthTimeout(secs));
            }
        }

        let listen_payload = json!({
            "action": "listen",
            "data": { "streams": ["trade_updates"] }
        });
        write
            .send(Message::Text(listen_payload.to_string().into()))
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;

        info!(url = %self.config.url, "Alpaca trading stream listening on trade_updates");

        while let Some(frame) = read.next().await {
            let msg = match frame {
                Ok(m) => m,
                Err(e) => {
                    let _ = tx
                        .send(MarketEvent::FeedGap(FeedGapEvent {
                            channel: channel.into(),
                            reason: format!("trading stream read error: {e}"),
                            error_code: None,
                            recovered: false,
                            detected_at: Utc::now(),
                        }))
                        .await;
                    return Err(FeedError::WebSocket(e.to_string()));
                }
            };
            if let Message::Ping(p) = &msg {
                write
                    .send(Message::Pong(p.clone()))
                    .await
                    .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                continue;
            }
            match decode_trading_ws_message(&msg) {
                Ok(Some(DecodedTradingFrame::Listening { streams })) => {
                    if !streams.iter().any(|s| s == "trade_updates") {
                        return Err(FeedError::SubscriptionMismatch {
                            channel: channel.into(),
                            missing: vec!["trade_updates".into()],
                        });
                    }
                    tx.send(MarketEvent::CoverageChanged(CoverageChangedEvent {
                        channel: channel.into(),
                        coverage: CoverageLevel::FullSip,
                        subscribed_count: streams.len(),
                        reason: "trade_updates listening verified".into(),
                        timestamp: Utc::now(),
                    }))
                    .await
                    .map_err(|_| FeedError::ChannelClosed)?;
                }
                Ok(Some(DecodedTradingFrame::TradeUpdate(update))) => {
                    tx.send(MarketEvent::OrderTradeUpdate(*update))
                        .await
                        .map_err(|_| FeedError::ChannelClosed)?;
                }
                Ok(Some(DecodedTradingFrame::Authorization { .. }))
                | Ok(Some(DecodedTradingFrame::Unknown { .. }))
                | Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, "Alpaca trading stream closed or decode error");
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
            }
        }

        let _ = tx
            .send(MarketEvent::FeedGap(FeedGapEvent {
                channel: channel.into(),
                reason: "trading stream ended".into(),
                error_code: None,
                recovered: false,
                detected_at: Utc::now(),
            }))
            .await;
        Err(FeedError::WebSocket("trading stream ended".into()))
    }
}
