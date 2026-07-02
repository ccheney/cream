use serde::{Deserialize, Serialize};

use crate::scanner::types::{ScannerAlertData, ScannerRuntimeStatus};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Scanner,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Subscribe { channels: Vec<Channel> },
    Unsubscribe { channels: Vec<Channel> },
    RequestState { channel: Channel },
    Ping,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Subscribed { channels: Vec<Channel> },
    Unsubscribed { channels: Vec<Channel> },
    Pong { timestamp: String },
    ScannerAlert { data: ScannerAlertData },
    ScannerStatus { data: ScannerRuntimeStatus },
    Error { message: String },
}

#[derive(Debug)]
pub enum OutboundMessage {
    Json(ServerMessage),
    Close,
}
