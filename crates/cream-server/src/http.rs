use crate::auth::{
    apply_private_headers, authenticate_request, get_google_callback, get_google_start,
    get_session, post_local_owner, post_logout,
};
use crate::state::AppState;
use crate::ws::ws_handler;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum_extra::extract::CookieJar;
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

async fn require_auth(state: &AppState, jar: &CookieJar) -> Result<cream_core::protocol::SessionUser, Response> {
    match authenticate_request(state, jar).await {
        Some((_, user)) => Ok(user),
        None => Err(apply_private_headers(
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "Authentication required." })),
            )
                .into_response(),
        )),
    }
}

async fn api_opportunities(State(state): State<Arc<AppState>>, jar: CookieJar) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    match state.read_store.list_opportunities().await {
        Ok(items) => apply_private_headers((StatusCode::OK, Json(items)).into_response()),
        Err(err) => {
            tracing::error!("Failed to query opportunities: {err}");
            apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

async fn api_opportunity_detail(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    match state.read_store.get_opportunity(&id).await {
        Ok(Some(opp)) => apply_private_headers((StatusCode::OK, Json(opp)).into_response()),
        Ok(None) => apply_private_headers(
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Not found" }))).into_response(),
        ),
        Err(err) => {
            tracing::error!("Failed to query opportunity {id}: {err}");
            apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

async fn api_portfolio(State(state): State<Arc<AppState>>, jar: CookieJar) -> Response {
    let user = match require_auth(&state, &jar).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let health = state.build_feed_health().await;
    match state.read_store.load_snapshot(user, Some(health)).await {
        Ok(snap) => apply_private_headers((StatusCode::OK, Json(snap.portfolio)).into_response()),
        Err(err) => {
            tracing::error!("Failed to load portfolio snapshot: {err}");
            apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

async fn api_history(State(state): State<Arc<AppState>>, jar: CookieJar) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    match state.read_store.list_opportunities().await {
        Ok(mut items) => {
            items.sort_by(|a, b| {
                (&b.date_iso, &b.detected_et).cmp(&(&a.date_iso, &a.detected_et))
            });
            apply_private_headers((StatusCode::OK, Json(items)).into_response())
        }
        Err(err) => {
            tracing::error!("Failed to load history: {err}");
            apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

async fn api_news(State(state): State<Arc<AppState>>, jar: CookieJar) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    match state.read_store.list_news(Some(100)).await {
        Ok(items) => apply_private_headers((StatusCode::OK, Json(items)).into_response()),
        Err(err) => {
            tracing::error!("Failed to load news: {err}");
            apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    }
}

async fn api_health(State(state): State<Arc<AppState>>, jar: CookieJar) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    let health = state.build_feed_health().await;
    apply_private_headers((StatusCode::OK, Json(health)).into_response())
}

async fn api_logo(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Path(symbol): Path<String>,
) -> Response {
    if let Err(resp) = require_auth(&state, &jar).await {
        return resp;
    }
    let asset = state.logo_proxy.get_logo(&symbol).await;
    let mut resp = (StatusCode::OK, asset.bytes).into_response();
    if let Ok(ct) = HeaderValue::from_str(asset.content_type.mime()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    resp
}

async fn serve_sw(State(state): State<Arc<AppState>>) -> Response {
    let sw_path = state.config.web_dist_dir.join("sw.js");
    match tokio::fs::read(&sw_path).await {
        Ok(bytes) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/javascript; charset=utf-8"),
            );
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            );
            resp.headers_mut().insert(
                header::HeaderName::from_static("service-worker-allowed"),
                HeaderValue::from_static("/"),
            );
            resp
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Builds the strictly read-only HTTP + WebSocket + WASM static router.
/// Notice: ZERO order-submission, policy-mutation, or admin routes exist on HTTP.
pub fn build_router(state: Arc<AppState>) -> Router {
    let index_file = state.config.web_dist_dir.join("index.html");
    let static_service = ServeDir::new(&state.config.web_dist_dir)
        .append_index_html_on_directories(true)
        .not_found_service(ServeFile::new(index_file));

    Router::new()
        // Auth endpoints (supports both /api/auth/callback/google and /auth/google/callback)
        .route("/api/v1/session", get(get_session))
        .route("/auth/google/start", get(get_google_start))
        .route("/auth/google/callback", get(get_google_callback))
        .route("/api/auth/callback/google", get(get_google_callback))
        .route("/auth/local-owner", post(post_local_owner))
        .route("/auth/logout", post(post_logout))
        // Authenticated read-only data endpoints (backed strictly by ReadStore on cream_reader)
        .route("/api/v1/opportunities", get(api_opportunities))
        .route("/api/v1/opportunities/{id}", get(api_opportunity_detail))
        .route("/api/v1/portfolio", get(api_portfolio))
        .route("/api/v1/history", get(api_history))
        .route("/api/v1/news", get(api_news))
        .route("/api/v1/health", get(api_health))
        .route("/api/v1/logo/{symbol}", get(api_logo))
        // Authenticated WebSocket
        .route("/ws", get(ws_handler))
        // Persistent LogoKit Cache-Once Service Worker
        .route("/sw.js", get(serve_sw))
        // Static WASM client & assets
        .fallback_service(static_service)
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .with_state(state)
}
