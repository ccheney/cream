use crate::state::SessionProbe;
use cream_core::protocol::SessionUser;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, Request, RequestCredentials, RequestInit, RequestMode, Response};

fn window() -> Result<web_sys::Window, String> {
    web_sys::window().ok_or_else(|| "Browser window unavailable".to_string())
}

async fn send_request(method: &str, path: &str) -> Result<Response, String> {
    let win = window()?;
    let opts = RequestInit::new();
    opts.set_method(method);
    opts.set_mode(RequestMode::SameOrigin);
    opts.set_credentials(RequestCredentials::SameOrigin);

    let headers = Headers::new().map_err(|e| format!("{e:?}"))?;
    headers
        .set("Accept", "application/json")
        .map_err(|e| format!("{e:?}"))?;
    headers
        .set("Cache-Control", "no-store")
        .map_err(|e| format!("{e:?}"))?;
    opts.set_headers(&headers);

    let req = Request::new_with_str_and_init(path, &opts).map_err(|e| format!("{e:?}"))?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|e| format!("Network request failed: {e:?}"))?;
    resp_val
        .dyn_into::<Response>()
        .map_err(|_| "Invalid fetch response".to_string())
}

async fn response_text(resp: &Response) -> String {
    match resp.text() {
        Ok(promise) => JsFuture::from(promise)
            .await
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// Probes `GET /api/v1/session` to verify owner authentication without leaking account data.
pub async fn fetch_session() -> Result<SessionProbe, String> {
    let resp = send_request("GET", "/api/v1/session").await?;
    let status = resp.status();
    let text = response_text(&resp).await;

    if status == 200 {
        if let Ok(mut probe) = serde_json::from_str::<SessionProbe>(&text)
            && (probe.authenticated || probe.user.is_some())
        {
            probe.authenticated = true;
            return Ok(probe);
        }
        if let Ok(user) = serde_json::from_str::<SessionUser>(&text) {
            return Ok(SessionProbe {
                authenticated: true,
                user: Some(user),
                google_oidc_enabled: false,
                local_replay_auth: true,
                mode: None,
                logokit_token: None,
                message: None,
            });
        }
        return Ok(SessionProbe {
            authenticated: true,
            ..SessionProbe::default()
        });
    }

    if status == 401 || status == 403 {
        let mut probe = serde_json::from_str::<SessionProbe>(&text).unwrap_or_default();
        probe.authenticated = false;
        probe.user = None;
        return Ok(probe);
    }

    Err(format!("Unexpected session response (HTTP {status})"))
}

/// Initiates the local owner simulation session via `POST /auth/local-owner`.
pub async fn post_local_owner_login() -> Result<(), String> {
    let resp = send_request("POST", "/auth/local-owner").await?;
    if resp.ok() {
        Ok(())
    } else {
        let status = resp.status();
        let text = response_text(&resp).await;
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
            && let Some(msg) = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(|v| v.as_str())
        {
            return Err(msg.to_string());
        }
        Err(if text.trim().is_empty() {
            format!("Owner sign-in failed (HTTP {status})")
        } else {
            text
        })
    }
}

/// Signs out via `POST /auth/logout` so the server revokes the session cookie and active sockets.
pub async fn post_logout() -> Result<(), String> {
    let _ = send_request("POST", "/auth/logout").await?;
    Ok(())
}

/// Builds the same-origin WebSocket URL (`ws(s)://<host>/ws` with optional `?after_cursor=N`).
/// Never places tokens or credentials in query parameters.
pub fn build_ws_url(after_cursor: i64) -> Result<String, String> {
    let win = window()?;
    let loc = win.location();
    let proto = loc.protocol().map_err(|e| format!("{e:?}"))?;
    let host = loc.host().map_err(|e| format!("{e:?}"))?;
    let ws_proto = if proto == "https:" { "wss:" } else { "ws:" };
    if after_cursor > 0 {
        Ok(format!("{ws_proto}//{host}/ws?after_cursor={after_cursor}"))
    } else {
        Ok(format!("{ws_proto}//{host}/ws"))
    }
}

/// Navigates the browser to Google OIDC PKCE start endpoint.
pub fn start_google_oidc() {
    if let Ok(win) = window() {
        let _ = win.location().assign("/auth/google/start");
    }
}

/// Checks if the user prefers reduced motion via `window.matchMedia`.
pub fn prefers_reduced_motion() -> bool {
    window()
        .ok()
        .and_then(|w| w.match_media("(prefers-reduced-motion: reduce)").ok().flatten())
        .is_some_and(|mql| mql.matches())
}

/// Runs a DOM mutation inside `document.startViewTransition` when supported and motion is allowed.
pub fn with_view_transition<F>(doc: &web_sys::Document, update: F)
where
    F: FnOnce() + 'static,
{
    if prefers_reduced_motion() {
        update();
        return;
    }

    let Ok(fn_val) = js_sys::Reflect::get(doc.as_ref(), &JsValue::from_str("startViewTransition"))
    else {
        update();
        return;
    };

    if let Ok(start_vt) = fn_val.dyn_into::<js_sys::Function>() {
        let cb = wasm_bindgen::closure::Closure::once_into_js(update);
        if start_vt.call1(doc.as_ref(), &cb).is_err() {
            // Fallback already unreachable if closure moved; safe no-op.
        }
    } else {
        update();
    }
}
