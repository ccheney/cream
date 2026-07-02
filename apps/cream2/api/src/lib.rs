pub mod config;
pub mod proto;
pub mod scanner;
pub mod websocket;

use std::time::Instant;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{Any, CorsLayer};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::config::Config;
use crate::scanner::status::{poll_scanner_status, reload_scanner_config, start_status_poller};
use crate::scanner::store::ScannerStore;
use crate::scanner::stream::start_alert_stream;
use crate::websocket::server::{WebSocketHub, ws_handler};

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub store: ScannerStore,
    pub hub: WebSocketHub,
    started_at: Instant,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    uptime_seconds: u64,
    websocket_connections: usize,
    scanner_stream_connected: bool,
    timestamp: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorResponse {
    message: String,
}

pub async fn run() -> anyhow::Result<()> {
    init_tracing();

    let config = Config::from_env()?;
    let shutdown = CancellationToken::new();
    let state = AppState {
        store: ScannerStore::new(config.alert_buffer_size),
        hub: WebSocketHub::new(),
        started_at: Instant::now(),
        config: config.clone(),
    };

    poll_scanner_status(&config.stream_proxy_url, &state.store, &state.hub).await;

    let status_task = start_status_poller(
        config.stream_proxy_url.clone(),
        config.status_poll_interval,
        state.store.clone(),
        state.hub.clone(),
        shutdown.clone(),
    );
    let stream_task = start_alert_stream(
        config.stream_proxy_url.clone(),
        state.store.clone(),
        state.hub.clone(),
        shutdown.clone(),
    );

    let app = create_router(state.clone());
    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;

    tracing::info!(
        bind_addr = %config.bind_addr,
        stream_proxy_url = config.stream_proxy_url,
        "Cream scanner API listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown.clone(), state.hub.clone()))
        .await?;

    shutdown.cancel();
    let _ = tokio::join!(status_task, stream_task);

    Ok(())
}

pub fn create_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/scanner/status", get(scanner_status))
        .route("/api/scanner/alerts", get(scanner_alerts))
        .route("/api/scanner/reload-config", post(reload_config))
        .route("/ws", get(ws_handler))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        uptime_seconds: state.started_at.elapsed().as_secs(),
        websocket_connections: state.hub.connection_count().await,
        scanner_stream_connected: state.store.stream_connected().await,
        timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
    })
}

async fn scanner_status(
    State(state): State<AppState>,
) -> Json<scanner::types::ScannerRuntimeStatus> {
    Json(state.store.current_status().await)
}

async fn scanner_alerts(
    State(state): State<AppState>,
) -> Json<Vec<scanner::types::ScannerAlertData>> {
    Json(state.store.alerts().await)
}

async fn reload_config(
    State(state): State<AppState>,
) -> Result<Json<scanner::types::ScannerReloadResponseData>, (StatusCode, Json<ErrorResponse>)> {
    reload_scanner_config(&state.config.stream_proxy_url)
        .await
        .map(Json)
        .map_err(|error| {
            (
                StatusCode::BAD_GATEWAY,
                Json(ErrorResponse {
                    message: format!("scanner config reload failed: {error}"),
                }),
            )
        })
}

fn init_tracing() {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "cream2_api=info,tower_http=warn".into());
    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer())
        .try_init();
}

async fn shutdown_signal(shutdown: CancellationToken, hub: WebSocketHub) {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %error, "Failed to install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(error = %error, "Failed to install SIGTERM handler");
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }

    shutdown.cancel();
    hub.close_all().await;
}
