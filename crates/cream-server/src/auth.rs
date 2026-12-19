use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::CookieJar;
use axum_extra::extract::cookie::{Cookie, SameSite};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use cream_core::policy::EngineMode;
use cream_core::protocol::SessionUser;
use cream_store::OidcPending;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use url::Url;

pub const SESSION_COOKIE_NAME: &str = "cream_session";
const OIDC_STATE_COOKIE_NAME: &str = "cream_oidc_state";

#[derive(Debug, Serialize)]
pub struct SessionProbeResponse {
    pub authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<SessionUser>,
    pub google_oidc_enabled: bool,
    pub local_replay_auth: bool,
    pub mode: EngineMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logokit_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn build_session_cookie(token: String, ttl_secs: i64, secure: bool) -> Cookie<'static> {
    let mut c = Cookie::new(SESSION_COOKIE_NAME, token);
    c.set_http_only(true);
    c.set_path("/");
    c.set_same_site(SameSite::Lax);
    c.set_secure(secure);
    c.set_max_age(time::Duration::seconds(ttl_secs));
    c
}

fn clear_cookie(name: &'static str, secure: bool) -> Cookie<'static> {
    let mut c = Cookie::new(name, "");
    c.set_http_only(true);
    c.set_path("/");
    c.set_same_site(SameSite::Lax);
    c.set_secure(secure);
    c.set_max_age(time::Duration::seconds(0));
    c
}

/// Validates that the request `Origin` header (when present on browser POST/WS requests) matches the configured origin or `Host`.
pub fn validate_origin(headers: &HeaderMap, public_origin: &str) -> bool {
    let Some(origin_val) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin_str) = origin_val.to_str() else {
        return false;
    };
    let normalized = origin_str.trim_end_matches('/');
    if normalized.eq_ignore_ascii_case(public_origin.trim_end_matches('/')) {
        return true;
    }
    if let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok())
        && (normalized.eq_ignore_ascii_case(&format!("http://{host}"))
            || normalized.eq_ignore_ascii_case(&format!("https://{host}")))
    {
        return true;
    }
    false
}

/// Extracts and validates the authenticated owner session from `ReadStore` (`cream_reader` role).
pub async fn authenticate_request(
    state: &AppState,
    jar: &CookieJar,
) -> Option<(String, SessionUser)> {
    let cookie = jar.get(SESSION_COOKIE_NAME)?;
    let session_id = cookie.value().trim();
    if session_id.is_empty() {
        return None;
    }
    let user = state.read_store.get_session(session_id).await.ok().flatten()?;
    Some((session_id.to_string(), user))
}

pub fn apply_private_headers(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private, max-age=0"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Cookie, Origin"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    resp
}

pub async fn get_session(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
) -> Response {
    let google_oidc_enabled = state.config.google_oidc_enabled();
    let local_replay_auth = state.config.allow_local_replay_auth;
    let mode = state.policy_cache.read().await.mode;

    if let Some((_, user)) = authenticate_request(&state, &jar).await {
        let body = SessionProbeResponse {
            authenticated: true,
            user: Some(user),
            google_oidc_enabled,
            local_replay_auth,
            mode,
            logokit_token: state.config.logokit_publishable_key.clone(),
            message: None,
        };
        apply_private_headers((StatusCode::OK, Json(body)).into_response())
    } else {
        let body = SessionProbeResponse {
            authenticated: false,
            user: None,
            google_oidc_enabled,
            local_replay_auth,
            mode,
            logokit_token: None,
            message: None,
        };
        apply_private_headers((StatusCode::UNAUTHORIZED, Json(body)).into_response())
    }
}

pub async fn post_local_owner(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Response {
    if !state.config.allow_local_replay_auth {
        return apply_private_headers(
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Local replay authentication is disabled." })),
            )
                .into_response(),
        );
    }
    if !validate_origin(&headers, &state.config.public_origin) {
        return apply_private_headers(
            (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Origin mismatch." })),
            )
                .into_response(),
        );
    }

    let session_id = random_token(32);
    let expires_at = Utc::now() + Duration::seconds(state.config.session_ttl_seconds);
    let user = SessionUser {
        subject: format!("local-owner:{}", state.config.operator_email),
        issuer: "cream://local-replay".into(),
        email: state.config.operator_email.clone(),
        display_name: "Owner".into(),
        auth_method: "local_replay".into(),
        expires_utc: expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };

    if let Err(err) = state
        .write_store
        .create_session(&session_id, &user, expires_at)
        .await
    {
        tracing::error!("Failed to persist local owner session: {err}");
        return apply_private_headers(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Unable to establish session." })),
            )
                .into_response(),
        );
    }

    let cookie = build_session_cookie(
        session_id,
        state.config.session_ttl_seconds,
        state.config.is_https(),
    );
    let jar = jar.add(cookie);
    let body = SessionProbeResponse {
        authenticated: true,
        user: Some(user),
        google_oidc_enabled: state.config.google_oidc_enabled(),
        local_replay_auth: state.config.allow_local_replay_auth,
        mode: state.policy_cache.read().await.mode,
        logokit_token: state.config.logokit_publishable_key.clone(),
        message: None,
    };
    apply_private_headers((jar, (StatusCode::OK, Json(body))).into_response())
}

pub async fn post_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Response {
    if !validate_origin(&headers, &state.config.public_origin) {
        return apply_private_headers(StatusCode::FORBIDDEN.into_response());
    }

    if let Some(cookie) = jar.get(SESSION_COOKIE_NAME) {
        let session_id = cookie.value().to_string();
        let _ = state.write_store.revoke_session(&session_id).await;
        let closed = state
            .ws_hub
            .revoke_session(&session_id, "Owner signed out.")
            .await;
        tracing::info!(revoked_sockets = closed, "Owner session revoked on logout");
    }

    let jar = jar.add(clear_cookie(SESSION_COOKIE_NAME, state.config.is_https()));
    apply_private_headers(
        (
            jar,
            (StatusCode::OK, Json(serde_json::json!({ "authenticated": false }))),
        )
            .into_response(),
    )
}

/// Starts the OpenID Connect Authorization Code + PKCE flow against Google.
pub async fn get_google_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Response {
    let Some(ref client_id) = state.config.google_client_id else {
        return apply_private_headers(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Google OIDC is not configured on this installation.",
            )
                .into_response(),
        );
    };

    // Ensure OIDC state cookie is set on the exact canonical host matching `google_redirect_uri`
    // (e.g. redirect `127.0.0.1:3001` -> `localhost:3001` before starting OAuth).
    if let (Some(req_host), Ok(cb_url)) = (
        headers.get(header::HOST).and_then(|h| h.to_str().ok()),
        Url::parse(&state.config.google_redirect_uri),
    ) {
        let cb_host = match cb_url.port() {
            Some(p) => format!("{}:{p}", cb_url.host_str().unwrap_or("")),
            None => cb_url.host_str().unwrap_or("").to_string(),
        };
        if !cb_host.is_empty() && !req_host.eq_ignore_ascii_case(&cb_host) {
            let target = format!(
                "{}/auth/google/start",
                state.config.public_origin.trim_end_matches('/')
            );
            return apply_private_headers(Redirect::temporary(&target).into_response());
        }
    }

    let state_param = random_token(24);
    let nonce = random_token(24);
    let pkce_verifier = random_token(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce_verifier.as_bytes()));

    let pending = OidcPending {
        state: state_param.clone(),
        pkce_verifier,
        nonce: nonce.clone(),
        created_at: Utc::now(),
    };
    if let Err(err) = state.write_store.save_oidc_pending(&pending).await {
        tracing::error!("Failed to save OIDC pending state: {err}");
        return apply_private_headers(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let redirect_uri = state.config.google_redirect_uri.clone();
    let mut url = Url::parse("https://accounts.google.com/o/oauth2/v2/auth").expect("valid url");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("state", &state_param)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account");

    let mut bind_cookie = Cookie::new(OIDC_STATE_COOKIE_NAME, state_param);
    bind_cookie.set_http_only(true);
    bind_cookie.set_path("/");
    bind_cookie.set_same_site(SameSite::Lax);
    bind_cookie.set_secure(state.config.is_https());
    bind_cookie.set_max_age(time::Duration::seconds(300));

    let jar = jar.add(bind_cookie);
    apply_private_headers((jar, Redirect::temporary(url.as_str())).into_response())
}

#[derive(Debug, Deserialize)]
pub struct GoogleCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleTokenResponse {
    id_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GoogleTokenInfo {
    iss: String,
    aud: String,
    sub: String,
    email: Option<String>,
    email_verified: Option<String>,
    name: Option<String>,
    nonce: Option<String>,
    exp: Option<String>,
}

/// Validates a Google OIDC identity against the single configured owner binding.
#[allow(clippy::too_many_arguments)]
pub fn verify_owner_identity(
    expected_issuer: &str,
    expected_client_id: &str,
    expected_nonce: &str,
    expected_subject: Option<&str>,
    expected_email: &str,
    iss: &str,
    aud: &str,
    sub: &str,
    email: Option<&str>,
    email_verified: bool,
    nonce: Option<&str>,
    exp_unix: i64,
    now_unix: i64,
) -> Result<(), &'static str> {
    let issuer_ok = iss == expected_issuer
        || (expected_issuer == "https://accounts.google.com" && iss == "accounts.google.com");
    if !issuer_ok {
        return Err("OIDC issuer mismatch");
    }
    if aud != expected_client_id {
        return Err("OIDC audience mismatch");
    }
    if nonce != Some(expected_nonce) {
        return Err("OIDC nonce mismatch");
    }
    if exp_unix <= now_unix {
        return Err("OIDC token expired");
    }
    if let Some(req_sub) = expected_subject {
        if sub != req_sub {
            return Err("Identity subject does not match configured owner");
        }
    } else {
        if !email_verified {
            return Err("Owner email not verified by identity provider");
        }
        let Some(actual_email) = email else {
            return Err("Missing verified owner email claim");
        };
        if !actual_email.eq_ignore_ascii_case(expected_email) {
            return Err("Identity is not the configured installation owner");
        }
    }
    Ok(())
}

pub async fn get_google_callback(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Query(q): Query<GoogleCallbackQuery>,
) -> Response {
    let clear_state_cookie = clear_cookie(OIDC_STATE_COOKIE_NAME, state.config.is_https());
    if let Some(err) = q.error {
        return apply_private_headers(
            (
                jar.add(clear_state_cookie),
                (StatusCode::UNAUTHORIZED, format!("OIDC sign-in cancelled: {err}")),
            )
                .into_response(),
        );
    }

    let (Some(code), Some(cb_state)) = (q.code, q.state) else {
        return apply_private_headers(
            (jar.add(clear_state_cookie), (StatusCode::BAD_REQUEST, "Missing OIDC code or state"))
                .into_response(),
        );
    };

    // Bind callback strictly to originating browser session cookie
    let cookie_state = jar
        .get(OIDC_STATE_COOKIE_NAME)
        .map(|c| c.value().to_string());
    if cookie_state.as_deref() != Some(cb_state.as_str()) {
        return apply_private_headers(
            (
                jar.add(clear_state_cookie),
                (StatusCode::FORBIDDEN, "OIDC callback session binding mismatch."),
            )
                .into_response(),
        );
    }

    let pending = match state.write_store.consume_oidc_pending(&cb_state, 300).await {
        Ok(Some(p)) => p,
        _ => {
            return apply_private_headers(
                (
                    jar.add(clear_state_cookie),
                    (StatusCode::FORBIDDEN, "OIDC state invalid or expired."),
                )
                    .into_response(),
            );
        }
    };

    let (Some(client_id), Some(client_secret)) = (
        state.config.google_client_id.as_deref(),
        state.config.google_client_secret.as_deref(),
    ) else {
        return apply_private_headers(
            (jar.add(clear_state_cookie), StatusCode::SERVICE_UNAVAILABLE).into_response(),
        );
    };

    let redirect_uri = state.config.google_redirect_uri.clone();
    let token_res = state
        .http_client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("code", code.as_str()),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", pending.pkce_verifier.as_str()),
        ])
        .send()
        .await;

    let id_token = match token_res {
        Ok(r) if r.status().is_success() => match r.json::<GoogleTokenResponse>().await {
            Ok(t) => t.id_token,
            Err(_) => None,
        },
        _ => None,
    };

    let Some(id_token) = id_token else {
        return apply_private_headers(
            (
                jar.add(clear_state_cookie),
                (StatusCode::UNAUTHORIZED, "Failed to exchange OIDC authorization code."),
            )
                .into_response(),
        );
    };

    // Verify signed ID token via Google's tokeninfo endpoint (validates signature, iss, aud, exp)
    let info_res = state
        .http_client
        .get("https://oauth2.googleapis.com/tokeninfo")
        .query(&[("id_token", id_token.as_str())])
        .send()
        .await;

    let info = match info_res {
        Ok(r) if r.status().is_success() => r.json::<GoogleTokenInfo>().await.ok(),
        _ => None,
    };

    let Some(info) = info else {
        return apply_private_headers(
            (
                jar.add(clear_state_cookie),
                (StatusCode::UNAUTHORIZED, "ID token signature verification failed."),
            )
                .into_response(),
        );
    };

    let exp_unix = info
        .exp
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let email_verified = info.email_verified.as_deref() == Some("true");

    if let Err(reason) = verify_owner_identity(
        &state.config.oidc_issuer,
        client_id,
        &pending.nonce,
        state.config.owner_oidc_subject.as_deref(),
        &state.config.operator_email,
        &info.iss,
        &info.aud,
        &info.sub,
        info.email.as_deref(),
        email_verified,
        info.nonce.as_deref(),
        exp_unix,
        Utc::now().timestamp(),
    ) {
        tracing::warn!(reason = reason, "Rejected unauthorized OIDC identity");
        return apply_private_headers(
            (
                jar.add(clear_state_cookie),
                (StatusCode::FORBIDDEN, format!("Access denied: {reason}")),
            )
                .into_response(),
        );
    }

    let session_id = random_token(32);
    let expires_at = Utc::now() + Duration::seconds(state.config.session_ttl_seconds);
    let user = SessionUser {
        subject: info.sub,
        issuer: info.iss,
        email: info.email.unwrap_or_else(|| state.config.operator_email.clone()),
        display_name: info.name.unwrap_or_else(|| "Owner".to_string()),
        auth_method: "oidc_google_pkce".into(),
        expires_utc: expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };

    if let Err(err) = state
        .write_store
        .create_session(&session_id, &user, expires_at)
        .await
    {
        tracing::error!("Failed to store OIDC session: {err}");
        return apply_private_headers(
            (jar.add(clear_state_cookie), StatusCode::INTERNAL_SERVER_ERROR).into_response(),
        );
    }

    let session_cookie = build_session_cookie(
        session_id,
        state.config.session_ttl_seconds,
        state.config.is_https(),
    );
    let jar = jar.add(clear_state_cookie).add(session_cookie);
    apply_private_headers((jar, Redirect::temporary("/")).into_response())
}
