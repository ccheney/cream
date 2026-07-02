use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use chrono::{SecondsFormat, Utc};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{RwLock, mpsc};

use crate::AppState;

use super::types::{Channel, ClientMessage, OutboundMessage, ServerMessage};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const STALE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Default)]
pub struct WebSocketHub {
    connections: Arc<RwLock<HashMap<String, Connection>>>,
}

#[derive(Clone)]
struct Connection {
    sender: mpsc::UnboundedSender<OutboundMessage>,
    metadata: Arc<RwLock<ConnectionMetadata>>,
}

#[derive(Debug)]
struct ConnectionMetadata {
    id: String,
    connected_at: chrono::DateTime<Utc>,
    last_ping: Instant,
    channels: HashSet<Channel>,
}

impl WebSocketHub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn connection_count(&self) -> usize {
        self.connections.read().await.len()
    }

    async fn add_connection(
        &self,
        metadata: Arc<RwLock<ConnectionMetadata>>,
        sender: mpsc::UnboundedSender<OutboundMessage>,
    ) {
        let id = metadata.read().await.id.clone();
        self.connections
            .write()
            .await
            .insert(id, Connection { sender, metadata });
    }

    pub async fn remove_connection(&self, id: &str) {
        self.connections.write().await.remove(id);
    }

    pub async fn broadcast_scanner(&self, message: ServerMessage) -> usize {
        let connections = self.connections.read().await.clone();
        let mut sent = 0_usize;
        let mut dead_connections = Vec::new();

        for (connection_id, connection) in connections {
            if !connection
                .metadata
                .read()
                .await
                .channels
                .contains(&Channel::Scanner)
            {
                continue;
            }

            if connection
                .sender
                .send(OutboundMessage::Json(message.clone()))
                .is_ok()
            {
                sent = sent.saturating_add(1);
            } else {
                dead_connections.push(connection_id);
            }
        }

        for connection_id in dead_connections {
            self.remove_connection(&connection_id).await;
        }

        sent
    }

    pub async fn close_all(&self) {
        let connections = self.connections.read().await.clone();

        for connection in connections.values() {
            let _ = connection.sender.send(OutboundMessage::Close);
        }

        self.connections.write().await.clear();
    }
}

pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let connection_id = create_connection_id();
    let metadata = Arc::new(RwLock::new(ConnectionMetadata {
        id: connection_id.clone(),
        connected_at: Utc::now(),
        last_ping: Instant::now(),
        channels: HashSet::new(),
    }));
    let (tx, rx) = mpsc::unbounded_channel();

    state
        .hub
        .add_connection(Arc::clone(&metadata), tx.clone())
        .await;

    let (writer, reader) = socket.split();
    let mut writer_task = tokio::spawn(write_socket(writer, rx, Arc::clone(&metadata)));
    let mut reader_task = tokio::spawn(read_socket(
        reader,
        state.clone(),
        Arc::clone(&metadata),
        tx,
    ));

    tokio::select! {
        _ = &mut writer_task => {}
        _ = &mut reader_task => {}
    }

    writer_task.abort();
    reader_task.abort();
    state.hub.remove_connection(&connection_id).await;
    let connected_at = metadata.read().await.connected_at;
    tracing::debug!(
        connection_id,
        connected_at = %connected_at,
        "WebSocket connection closed"
    );
}

async fn write_socket(
    mut writer: futures_util::stream::SplitSink<WebSocket, Message>,
    mut rx: mpsc::UnboundedReceiver<OutboundMessage>,
    metadata: Arc<RwLock<ConnectionMetadata>>,
) {
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);

    loop {
        tokio::select! {
            message = rx.recv() => {
                match message {
                    Some(OutboundMessage::Json(message)) => {
                        let Ok(json) = serde_json::to_string(&message) else {
                            continue;
                        };

                        if writer.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(OutboundMessage::Close) => {
                        let _ = writer.send(Message::Close(None)).await;
                        break;
                    }
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                if metadata.read().await.last_ping.elapsed() > STALE_CONNECTION_TIMEOUT {
                    let _ = writer.send(Message::Close(None)).await;
                    break;
                }

                if writer.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

async fn read_socket(
    mut reader: futures_util::stream::SplitStream<WebSocket>,
    state: AppState,
    metadata: Arc<RwLock<ConnectionMetadata>>,
    tx: mpsc::UnboundedSender<OutboundMessage>,
) {
    while let Some(message) = reader.next().await {
        let Ok(message) = message else {
            break;
        };

        metadata.write().await.last_ping = Instant::now();

        match message {
            Message::Text(text) => {
                handle_client_text(&text, &state, &metadata, &tx).await;
            }
            Message::Pong(_) | Message::Ping(_) => {}
            Message::Close(_) => break,
            Message::Binary(_) => {
                send_json(
                    &tx,
                    ServerMessage::Error {
                        message: "binary messages are not supported".to_string(),
                    },
                );
            }
        }
    }
}

async fn handle_client_text(
    text: &str,
    state: &AppState,
    metadata: &Arc<RwLock<ConnectionMetadata>>,
    tx: &mpsc::UnboundedSender<OutboundMessage>,
) {
    let message = match serde_json::from_str::<ClientMessage>(text) {
        Ok(message) => message,
        Err(error) => {
            send_json(
                tx,
                ServerMessage::Error {
                    message: format!("invalid websocket message: {error}"),
                },
            );
            return;
        }
    };

    match message {
        ClientMessage::Subscribe { channels } => {
            let subscribed = subscribe_channels(metadata, &channels).await;
            send_json(
                tx,
                ServerMessage::Subscribed {
                    channels: subscribed,
                },
            );

            if channels.contains(&Channel::Scanner) {
                send_scanner_status(state, tx).await;
            }
        }
        ClientMessage::Unsubscribe { channels } => {
            unsubscribe_channels(metadata, &channels).await;
            send_json(tx, ServerMessage::Unsubscribed { channels });
        }
        ClientMessage::RequestState { channel } => {
            if channel == Channel::Scanner {
                send_scanner_status(state, tx).await;
            }
        }
        ClientMessage::Ping => {
            send_json(
                tx,
                ServerMessage::Pong {
                    timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                },
            );
        }
    }
}

async fn subscribe_channels(
    metadata: &Arc<RwLock<ConnectionMetadata>>,
    channels: &[Channel],
) -> Vec<Channel> {
    let mut metadata = metadata.write().await;

    for channel in channels {
        metadata.channels.insert(channel.clone());
    }

    metadata.channels.iter().cloned().collect()
}

async fn unsubscribe_channels(metadata: &Arc<RwLock<ConnectionMetadata>>, channels: &[Channel]) {
    let mut metadata = metadata.write().await;

    for channel in channels {
        metadata.channels.remove(channel);
    }
}

async fn send_scanner_status(state: &AppState, tx: &mpsc::UnboundedSender<OutboundMessage>) {
    let status = state.store.current_status().await;
    send_json(tx, ServerMessage::ScannerStatus { data: status });
}

fn send_json(tx: &mpsc::UnboundedSender<OutboundMessage>, message: ServerMessage) {
    let _ = tx.send(OutboundMessage::Json(message));
}

fn create_connection_id() -> String {
    format!(
        "conn-{}-{}",
        Utc::now().timestamp_millis(),
        rand::random::<u32>()
    )
}

#[cfg(test)]
mod tests {
    use super::{
        Channel, Connection, ConnectionMetadata, OutboundMessage, ServerMessage, WebSocketHub,
    };
    use crate::scanner::types::ScannerRuntimeStatus;
    use std::{collections::HashSet, sync::Arc, time::Instant};
    use tokio::sync::{RwLock, mpsc};

    #[tokio::test]
    async fn broadcast_scanner_only_sends_to_subscribers() {
        let hub = WebSocketHub::new();
        let (subscribed_tx, mut subscribed_rx) = mpsc::unbounded_channel();
        let (unsubscribed_tx, mut unsubscribed_rx) = mpsc::unbounded_channel();
        let subscribed_metadata = Arc::new(RwLock::new(ConnectionMetadata {
            id: "subscribed".to_string(),
            connected_at: chrono::Utc::now(),
            last_ping: Instant::now(),
            channels: HashSet::from([Channel::Scanner]),
        }));
        let unsubscribed_metadata = Arc::new(RwLock::new(ConnectionMetadata {
            id: "unsubscribed".to_string(),
            connected_at: chrono::Utc::now(),
            last_ping: Instant::now(),
            channels: HashSet::new(),
        }));

        hub.connections.write().await.insert(
            "subscribed".to_string(),
            Connection {
                sender: subscribed_tx,
                metadata: subscribed_metadata,
            },
        );
        hub.connections.write().await.insert(
            "unsubscribed".to_string(),
            Connection {
                sender: unsubscribed_tx,
                metadata: unsubscribed_metadata,
            },
        );

        let sent = hub
            .broadcast_scanner(ServerMessage::ScannerStatus {
                data: ScannerRuntimeStatus {
                    active: true,
                    symbols_tracked: 2,
                    total_alerts: 3,
                    alerts_last_hour: 1,
                    stream_connected: true,
                    last_status_at: Some("2026-06-07T00:00:00.000Z".to_string()),
                    timestamp: "2026-06-07T00:00:00.000Z".to_string(),
                    message: None,
                },
            })
            .await;

        assert_eq!(sent, 1);
        assert!(matches!(
            subscribed_rx.try_recv(),
            Ok(OutboundMessage::Json(ServerMessage::ScannerStatus { .. })),
        ));
        assert!(unsubscribed_rx.try_recv().is_err());
    }
}
