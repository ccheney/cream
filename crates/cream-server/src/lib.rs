pub mod admin_ipc;
pub mod auth;
pub mod config;
pub mod http;
pub mod state;
pub mod ws;

use crate::admin_ipc::serve_admin_socket;
use crate::config::ServerConfig;
use crate::http::build_router;
use crate::state::{AppState, WsHub};
use cream_core::policy::EngineMode;
use cream_feeds::LogoProxy;
use cream_store::{ReadStore, WriteStore};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::RwLock;

/// Starts the full Cream server: PostgreSQL 19 writer + read-only pools, exclusive writer lease,
/// 100-case synthetic seed (in Replay mode), owner-only `0600` Unix admin socket, and Axum HTTP/WS/WASM server.
pub async fn run_server(config: ServerConfig) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let seed_synthetic = config.mode == EngineMode::Replay;
    run_server_with_startup(config, seed_synthetic, false, |_| {}).await
}

/// Starts the full Cream server with explicit control over synthetic seeding, session reset, and a
/// startup hook receiving `Arc<AppState>` once the listener and admin socket are ready.
pub async fn run_server_with_startup<F>(
    config: ServerConfig,
    seed_synthetic: bool,
    reset_session_for_tape: bool,
    on_ready: F,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
where
    F: FnOnce(Arc<AppState>),
{
    let write_store = WriteStore::connect(&config.writer_db_url).await?;
    write_store.migrate().await?;

    let holder_id = format!("cream-server-{}", uuid::Uuid::new_v4());
    let lease_ttl = Duration::from_secs(60);
    write_store
        .acquire_lease(&config.account_key, &holder_id, lease_ttl)
        .await?;

    let mut policy = write_store.ensure_default_policy().await?;
    if policy.mode != config.mode {
        policy.mode = config.mode;
        policy.version += 1;
        policy.updated_by = "startup".into();
        policy.updated_utc = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let _ = write_store
            .commit_policy(policy.clone(), "Aligned startup engine mode", 0)
            .await;
    }

    if reset_session_for_tape {
        write_store.reset_trading_session_for_tape().await?;
        tracing::info!("Cleared prior replay rows for fresh live-paced tape session (sessions preserved)");
    } else if seed_synthetic {
        let report = write_store.seed_synthetic_session().await?;
        tracing::info!(
            already_seeded = report.already_seeded,
            opportunities = report.opportunities_inserted,
            postings = report.postings_inserted,
            cursor = report.cursor,
            "Replay synthetic session ready in PostgreSQL 19"
        );
    }

    let read_store = ReadStore::connect(&config.reader_db_url).await?;
    read_store.health_check().await?;

    let state = Arc::new(AppState {
        config: config.clone(),
        write_store: write_store.clone(),
        read_store,
        ws_hub: Arc::new(WsHub::new()),
        logo_proxy: Arc::new(LogoProxy::from_env()),
        http_client: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?,
        holder_id: holder_id.clone(),
        simulated_gap: AtomicBool::new(false),
        policy_cache: RwLock::new(policy),
        live_telemetry: RwLock::new(None),
    });

    // Background lease renewal loop (renews every 20s; if lost, marks entries paused!)
    let lease_state = Arc::clone(&state);
    let lease_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(20));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(err) = lease_state
                .write_store
                .renew_lease(
                    &lease_state.config.account_key,
                    &lease_state.holder_id,
                    lease_ttl,
                )
                .await
            {
                tracing::error!(error = %err, "Lost exclusive writer lease! Shutting down order entry.");
                lease_state.policy_cache.write().await.entries_paused = true;
                break;
            }
        }
    });

    let admin_handle = serve_admin_socket(Arc::clone(&state), &config.admin_socket_path).await?;
    let router = build_router(Arc::clone(&state));
    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!(
        addr = %config.bind_addr,
        origin = %config.public_origin,
        web_dist = %config.web_dist_dir.display(),
        mode = ?config.mode,
        "Cream server listening"
    );

    on_ready(Arc::clone(&state));

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    lease_task.abort();
    admin_handle.abort();
    let _ = write_store
        .release_lease(&config.account_key, &holder_id)
        .await;
    let _ = std::fs::remove_file(&config.admin_socket_path);
    tracing::info!("Cream server shut down cleanly; lease released and admin socket removed");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use crate::auth::{validate_origin, verify_owner_identity};
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn oidc_single_owner_binding_rejects_second_identity() {
        let now = 1_800_000_000;
        // Exact owner email passes
        assert!(verify_owner_identity(
            "https://accounts.google.com",
            "client-123",
            "nonce-abc",
            None,
            "owner@example.com",
            "https://accounts.google.com",
            "client-123",
            "sub-owner-1",
            Some("OWNER@example.com"),
            true,
            Some("nonce-abc"),
            now + 3600,
            now
        )
        .is_ok());

        // Different email is strictly rejected
        assert!(verify_owner_identity(
            "https://accounts.google.com",
            "client-123",
            "nonce-abc",
            None,
            "owner@example.com",
            "https://accounts.google.com",
            "client-123",
            "sub-other-2",
            Some("intruder@example.com"),
            true,
            Some("nonce-abc"),
            now + 3600,
            now
        )
        .is_err());

        // Subject pin rejects even a similarly named email!
        assert!(verify_owner_identity(
            "https://accounts.google.com",
            "client-123",
            "nonce-abc",
            Some("sub-owner-1"),
            "owner@example.com",
            "https://accounts.google.com",
            "client-123",
            "sub-imposter-99",
            Some("owner@example.com"),
            true,
            Some("nonce-abc"),
            now + 3600,
            now
        )
        .is_err());

        // Nonce mismatch rejected
        assert!(verify_owner_identity(
            "https://accounts.google.com",
            "client-123",
            "nonce-abc",
            None,
            "owner@example.com",
            "https://accounts.google.com",
            "client-123",
            "sub-owner-1",
            Some("owner@example.com"),
            true,
            Some("wrong-nonce"),
            now + 3600,
            now
        )
        .is_err());
    }

    #[test]
    fn origin_validation_blocks_cross_origin_ws() {
        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(header::ORIGIN, HeaderValue::from_static("http://127.0.0.1:8080"));
        assert!(validate_origin(&ok_headers, "http://127.0.0.1:8080"));

        let mut evil_headers = HeaderMap::new();
        evil_headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!validate_origin(&evil_headers, "http://127.0.0.1:8080"));
    }
}
