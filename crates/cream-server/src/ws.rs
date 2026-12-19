use crate::auth::{authenticate_request, validate_origin};
use crate::state::AppState;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum_extra::extract::CookieJar;
use cream_core::protocol::{SessionUser, WsClientMessage, WsServerMessage};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Deserialize)]
pub struct WsQuery {
    pub after_cursor: Option<i64>,
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    jar: CookieJar,
    Query(q): Query<WsQuery>,
) -> Response {
    if !validate_origin(&headers, &state.config.public_origin) {
        return (StatusCode::FORBIDDEN, "Origin mismatch").into_response();
    }

    let Some((session_id, user)) = authenticate_request(&state, &jar).await else {
        return (StatusCode::UNAUTHORIZED, "Authentication required").into_response();
    };

    let after_cursor = q.after_cursor.unwrap_or(0);
    ws.on_upgrade(move |socket| handle_socket(socket, state, session_id, user, after_cursor))
}

async fn send_ws_json(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &WsServerMessage,
) -> Result<(), axum::Error> {
    let payload = serde_json::to_string(msg).unwrap_or_default();
    sender.send(Message::Text(payload.into())).await
}

async fn send_snapshot_or_replay(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    state: &AppState,
    user: &SessionUser,
    after_cursor: i64,
) -> Result<i64, String> {
    let current_cursor = state.read_store.current_cursor().await.unwrap_or(0);

    // If client provided a strictly older cursor within 200 events, replay deltas; otherwise send full snapshot.
    if after_cursor > 0 && after_cursor < current_cursor && (current_cursor - after_cursor) <= 200 {
        let deltas = state
            .read_store
            .protocol_events_after_cursor(after_cursor, 250)
            .await
            .map_err(|e| e.to_string())?;
        let mut last = after_cursor;
        for (seq, committed_at, event) in deltas {
            let msg = WsServerMessage::JournalDelta {
                cursor: seq,
                committed_utc: committed_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                event,
            };
            send_ws_json(sender, &msg).await.map_err(|e| e.to_string())?;
            last = seq;
        }
        return Ok(last);
    }

    let health = state.build_feed_health().await;
    let snapshot = state
        .read_store
        .load_snapshot(user.clone(), Some(health))
        .await
        .map_err(|e| e.to_string())?;
    let cursor = snapshot.cursor;
    send_ws_json(
        sender,
        &WsServerMessage::Snapshot {
            snapshot: Box::new(snapshot),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(cursor)
}

async fn handle_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    session_id: String,
    user: SessionUser,
    after_cursor: i64,
) {
    let (mut sender, mut receiver) = socket.split();
    let (client_id, mut broadcast_rx, mut revoke_rx) = state.ws_hub.register(session_id.clone()).await;

    let mut applied_cursor = match send_snapshot_or_replay(&mut sender, &state, &user, after_cursor).await {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to deliver initial WS snapshot");
            state.ws_hub.unregister(client_id).await;
            return;
        }
    };

    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    heartbeat.tick().await; // skip immediate first tick

    loop {
        tokio::select! {
            Some(reason) = revoke_rx.recv() => {
                let _ = send_ws_json(&mut sender, &WsServerMessage::SessionRevoked { reason: reason.clone() }).await;
                let _ = sender.send(Message::Close(Some(CloseFrame {
                    code: 4401,
                    reason: reason.into(),
                }))).await;
                break;
            }
            broadcast_item = broadcast_rx.recv() => {
                match broadcast_item {
                    Ok(msg) => {
                        if let WsServerMessage::JournalDelta { cursor, .. } = &msg {
                            if *cursor <= applied_cursor {
                                continue;
                            }
                            applied_cursor = *cursor;
                        }
                        if send_ws_json(&mut sender, &msg).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(client_id, skipped, "Slow dashboard client lagged; resyncing snapshot");
                        match send_snapshot_or_replay(&mut sender, &state, &user, 0).await {
                            Ok(c) => applied_cursor = c,
                            Err(_) => break,
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = heartbeat.tick() => {
                // Verify session is still active in ReadStore
                if state.read_store.get_session(&session_id).await.ok().flatten().is_none() {
                    let _ = send_ws_json(&mut sender, &WsServerMessage::SessionRevoked {
                        reason: "Session expired or revoked.".into(),
                    }).await;
                    let _ = sender.send(Message::Close(Some(CloseFrame {
                        code: 4401,
                        reason: "Session expired".into(),
                    }))).await;
                    break;
                }
                let hb = WsServerMessage::Heartbeat {
                    cursor: applied_cursor,
                    server_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                };
                if send_ws_json(&mut sender, &hb).await.is_err() {
                    break;
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(client_msg) = serde_json::from_str::<WsClientMessage>(&text) {
                            match client_msg {
                                WsClientMessage::Ping => {
                                    let hb = WsServerMessage::Heartbeat {
                                        cursor: applied_cursor,
                                        server_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                    };
                                    if send_ws_json(&mut sender, &hb).await.is_err() {
                                        break;
                                    }
                                }
                                WsClientMessage::Resume { after_cursor: req_cursor } => {
                                    match send_snapshot_or_replay(&mut sender, &state, &user, req_cursor).await {
                                        Ok(c) => applied_cursor = c,
                                        Err(_) => break,
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        if sender.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    state.ws_hub.unregister(client_id).await;
}
