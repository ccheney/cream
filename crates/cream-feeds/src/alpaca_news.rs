use crate::events::{
    AlpacaErrorCode, CoverageChangedEvent, FeedError, FeedGapEvent, MarketEvent, NewsEvent,
    deserialize_flexible_timestamp,
};
use chrono::{DateTime, Utc};
use cream_core::policy::CoverageLevel;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

pub const ALPACA_NEWS_WS_URL: &str = "wss://stream.data.alpaca.markets/v1beta1/news";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewsSubscriptionAck {
    #[serde(default)]
    pub news: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedNewsFrame {
    Success { msg: String },
    Error { code: AlpacaErrorCode, msg: String },
    Subscription(NewsSubscriptionAck),
    Event(Box<MarketEvent>),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "T")]
enum WireNewsItem {
    #[serde(rename = "success")]
    Success { msg: String },
    #[serde(rename = "error")]
    Error { code: u16, msg: String },
    #[serde(rename = "subscription")]
    Subscription {
        #[serde(default)]
        news: Vec<String>,
    },
    #[serde(rename = "n")]
    News {
        id: serde_json::Value,
        #[serde(default)]
        headline: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        author: String,
        #[serde(default)]
        source: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        symbols: Vec<String>,
        #[serde(deserialize_with = "deserialize_flexible_timestamp")]
        created_at: DateTime<Utc>,
        #[serde(default, deserialize_with = "deserialize_opt_timestamp")]
        updated_at: Option<DateTime<Utc>>,
    },
}

fn deserialize_opt_timestamp<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => deserialize_flexible_timestamp(v)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

/// Decodes a batched Alpaca `/v1beta1/news` WebSocket JSON array frame.
pub fn decode_news_batch(
    payload: &str,
    received_at: DateTime<Utc>,
) -> Result<Vec<DecodedNewsFrame>, FeedError> {
    let items: Vec<WireNewsItem> =
        serde_json::from_str(payload).map_err(|e| FeedError::Decode(e.to_string()))?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let frame = match item {
            WireNewsItem::Success { msg } => DecodedNewsFrame::Success { msg },
            WireNewsItem::Error { code, msg } => DecodedNewsFrame::Error {
                code: AlpacaErrorCode::from_code(code),
                msg,
            },
            WireNewsItem::Subscription { news } => {
                DecodedNewsFrame::Subscription(NewsSubscriptionAck { news })
            }
            WireNewsItem::News {
                id,
                headline,
                summary,
                author,
                source,
                url,
                symbols,
                created_at,
                updated_at,
            } => {
                let id_str = match id {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Number(n) => n.to_string(),
                    other => other.to_string(),
                };
                DecodedNewsFrame::Event(Box::new(MarketEvent::News(NewsEvent {
                    id: id_str,
                    headline,
                    summary,
                    author,
                    source,
                    url,
                    symbols,
                    created_at,
                    updated_at: updated_at.unwrap_or(created_at),
                    received_at,
                })))
            }
        };
        out.push(frame);
    }
    Ok(out)
}

#[derive(Clone)]
pub struct NewsStreamConfig {
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
    pub symbols: Vec<String>,
    pub auth_timeout: Duration,
}

impl std::fmt::Debug for NewsStreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewsStreamConfig")
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("symbols", &self.symbols)
            .field("auth_timeout", &self.auth_timeout)
            .finish()
    }
}

impl NewsStreamConfig {
    pub fn from_env() -> Result<Self, FeedError> {
        let api_key = std::env::var("ALPACA_KEY")
            .or_else(|_| std::env::var("APCA_API_KEY_ID"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_KEY not set".into()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .or_else(|_| std::env::var("APCA_API_SECRET_KEY"))
            .map_err(|_| FeedError::MissingCredentials("ALPACA_SECRET not set".into()))?;
        Ok(Self {
            url: ALPACA_NEWS_WS_URL.to_string(),
            api_key,
            api_secret,
            symbols: vec!["*".to_string()],
            auth_timeout: Duration::from_secs(AlpacaErrorCode::AUTH_TIMEOUT_SECS),
        })
    }

    pub fn subscribe_payload(&self) -> serde_json::Value {
        json!({
            "action": "subscribe",
            "news": self.symbols,
        })
    }
}

/// WebSocket client for Alpaca `/v1beta1/news`, subscribing `{"action":"subscribe","news":["*"]}`.
pub struct AlpacaNewsStream {
    config: NewsStreamConfig,
}

impl AlpacaNewsStream {
    pub fn new(config: NewsStreamConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &NewsStreamConfig {
        &self.config
    }

    pub async fn run_once(&self, tx: &mpsc::Sender<MarketEvent>) -> Result<(), FeedError> {
        let channel = "alpaca_news";
        let (ws_stream, _) = connect_async(&self.config.url)
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        let (mut write, mut read) = ws_stream.split();

        let auth_payload = json!({
            "action": "auth",
            "key": self.config.api_key,
            "secret": self.config.api_secret,
        });

        let auth_res = tokio::time::timeout(self.config.auth_timeout, async {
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
                        return Err(FeedError::WebSocket("news stream closed during auth".into()));
                    }
                    _ => continue,
                };
                for decoded in decode_news_batch(&text, Utc::now())? {
                    match decoded {
                        DecodedNewsFrame::Success { msg } if msg == "connected" && !auth_sent => {
                            write
                                .send(Message::Text(auth_payload.to_string().into()))
                                .await
                                .map_err(|e| FeedError::WebSocket(e.to_string()))?;
                            auth_sent = true;
                        }
                        DecodedNewsFrame::Success { msg } if msg == "authenticated" => {
                            return Ok(());
                        }
                        DecodedNewsFrame::Error { code, msg } => {
                            return Err(FeedError::AlpacaProtocol { code, message: msg });
                        }
                        _ => {}
                    }
                }
            }
            Err(FeedError::WebSocket("news stream ended during auth".into()))
        })
        .await;

        match auth_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let code = match &e {
                    FeedError::AlpacaProtocol { code, .. } => Some(*code),
                    _ => None,
                };
                let _ = tx
                    .send(MarketEvent::FeedGap(FeedGapEvent {
                        channel: channel.into(),
                        reason: e.to_string(),
                        error_code: code,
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
                        reason: format!("news auth timed out after {secs}s"),
                        error_code: Some(AlpacaErrorCode::AuthTimeout),
                        recovered: false,
                        detected_at: Utc::now(),
                    }))
                    .await;
                return Err(FeedError::AuthTimeout(secs));
            }
        }

        write
            .send(Message::Text(self.config.subscribe_payload().to_string().into()))
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;

        info!(url = %self.config.url, "Alpaca news stream subscribed");

        while let Some(frame) = read.next().await {
            let msg = match frame {
                Ok(m) => m,
                Err(e) => {
                    let _ = tx
                        .send(MarketEvent::FeedGap(FeedGapEvent {
                            channel: channel.into(),
                            reason: format!("news stream read error: {e}"),
                            error_code: None,
                            recovered: false,
                            detected_at: Utc::now(),
                        }))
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
                Message::Close(c) => {
                    let why = format!("news websocket closed: {c:?}");
                    let _ = tx
                        .send(MarketEvent::FeedGap(FeedGapEvent {
                            channel: channel.into(),
                            reason: why.clone(),
                            error_code: None,
                            recovered: false,
                            detected_at: Utc::now(),
                        }))
                        .await;
                    return Err(FeedError::WebSocket(why));
                }
                _ => continue,
            };

            let received_at = Utc::now();
            for decoded in decode_news_batch(&text, received_at)? {
                match decoded {
                    DecodedNewsFrame::Subscription(ack) => {
                        let missing: Vec<String> = self
                            .config
                            .symbols
                            .iter()
                            .filter(|s| !ack.news.contains(s) && !ack.news.iter().any(|a| a == "*"))
                            .cloned()
                            .collect();
                        if !missing.is_empty() {
                            return Err(FeedError::SubscriptionMismatch {
                                channel: channel.into(),
                                missing,
                            });
                        }
                        tx.send(MarketEvent::CoverageChanged(CoverageChangedEvent {
                            channel: channel.into(),
                            coverage: CoverageLevel::FullSip,
                            subscribed_count: ack.news.len(),
                            reason: "news subscription verified".into(),
                            timestamp: Utc::now(),
                        }))
                        .await
                        .map_err(|_| FeedError::ChannelClosed)?;
                    }
                    DecodedNewsFrame::Error { code, msg } => {
                        warn!(code = code.code(), msg = %msg, "Alpaca news stream error");
                        if code.triggers_feed_gap() {
                            let _ = tx
                                .send(MarketEvent::FeedGap(FeedGapEvent {
                                    channel: channel.into(),
                                    reason: msg.clone(),
                                    error_code: Some(code),
                                    recovered: false,
                                    detected_at: Utc::now(),
                                }))
                                .await;
                        }
                        return Err(FeedError::AlpacaProtocol { code, message: msg });
                    }
                    DecodedNewsFrame::Success { msg } => {
                        debug!(msg = %msg, "Alpaca news control message");
                    }
                    DecodedNewsFrame::Event(event) => {
                        tx.send(*event).await.map_err(|_| FeedError::ChannelClosed)?;
                    }
                }
            }
        }

        let _ = tx
            .send(MarketEvent::FeedGap(FeedGapEvent {
                channel: channel.into(),
                reason: "news stream ended".into(),
                error_code: None,
                recovered: false,
                detected_at: Utc::now(),
            }))
            .await;
        Err(FeedError::WebSocket("news stream ended".into()))
    }
}
