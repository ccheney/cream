use crate::charts::{draw_opportunity_chart, draw_portfolio_chart, sparkline_svg};
use crate::format::{
    bps_polarity, brand_logo_html, escape_html, format_age_ms, format_compact_shares,
    format_compact_usd, format_horizon_minutes, format_micro_usd_delta, format_signed_1dp_pct,
    format_signed_pct, format_signed_qty, format_u64_commas, highlight_json, money_polarity,
    sanitize_https_url, symbol_avatar_html, truncate_text, voter_brand_domain,
};
use crate::state::{
    ActiveTab, AppState, AuthPhase, BackOrigin, INTEL_SLOT_KEYS, MobilePane, TickDirection,
    WsConnStatus, intel_slot_is_resolved, is_finra_source_pending, is_fred_source_pending,
    is_papers_source_pending, is_pm_source_completed, is_pm_source_pending, is_x_source_pending,
    money_to_ticks, researcher_phase, risk_phase,
};
use cream_core::domain::{
    ExternalIntelDossier, Instrument, Opportunity, OpportunityStatus, SwingPlan, TimelineActor,
};
use cream_core::money::Money;
use cream_core::policy::CoverageLevel;
use std::collections::{HashMap, HashSet};
use wasm_bindgen::JsCast;
use web_sys::{Document, Element, HtmlDialogElement, HtmlElement};

const REFRESH_SVG: &str = r#"<svg aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 11a9 9 0 1 1 2.5 7M3 4v7h7"/></svg>"#;
const SUN_SVG: &str = r#"<svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4.5"/><path d="M12 1v2M12 21v2M1 12h2M21 12h2M4.2 4.2l1.4 1.4m12.8 12.8 1.4 1.4M4.2 19.8l1.4-1.4m12.8-12.8 1.4-1.4"/></svg>"#;
const MOON_SVG: &str = r#"<svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20.5 14A9 9 0 0 1 10 3.5 9 9 0 1 0 20.5 14Z"/></svg>"#;
const BRAND_SVG: &str = r#"<svg viewBox="0 0 36 36" width="32" height="32" aria-hidden="true" fill="none" stroke="currentColor" stroke-linecap="round" stroke-width="3.25"><path d="M29 8A14 14 0 1 0 29 28M25 12A8.4 8.4 0 1 0 25 24"/><path d="M16 18h15"/></svg>"#;
const GOOGLE_SVG: &str = r#"<svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24"><path fill="currentColor" d="M21.35 11.1H12v2.98h5.35c-.23 1.48-1.72 4.34-5.35 4.34-3.22 0-5.85-2.67-5.85-5.92s2.63-5.92 5.85-5.92c1.83 0 3.06.78 3.76 1.45l2.56-2.48C16.68 4.02 14.55 3.1 12 3.1 7.03 3.1 3 7.13 3 12.1s4.03 9 9 9c5.2 0 8.64-3.65 8.64-8.8 0-.59-.06-1.04-.29-1.2Z"/></svg>"#;

fn by_id(doc: &Document, id: &str) -> Option<Element> {
    doc.get_element_by_id(id)
}

fn html_by_id(doc: &Document, id: &str) -> Option<HtmlElement> {
    doc.get_element_by_id(id)?.dyn_into::<HtmlElement>().ok()
}

fn set_hidden(doc: &Document, id: &str, hidden: bool) {
    if let Some(el) = html_by_id(doc, id) {
        el.set_hidden(hidden);
    }
}

/// Deterministic 64-bit FNV-1a fingerprint stored in `data-sig` to skip redundant DOM writes.
pub(crate) fn fnv1a_hex(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in parts {
        for b in part.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Collects direct child `Element`s via `first_element_child`/`next_element_sibling` (no `HtmlCollection` feature needed).
fn direct_element_children(parent: &Element) -> Vec<Element> {
    let mut out = Vec::new();
    let mut cur = parent.first_element_child();
    while let Some(el) = cur {
        cur = el.next_element_sibling();
        out.push(el);
    }
    out
}

/// Finds a direct child element matching `attr == value` without CSS selector escaping hazards.
fn find_child_by_attr(parent: &Element, attr: &str, value: &str) -> Option<Element> {
    let mut cur = parent.first_element_child();
    while let Some(el) = cur {
        if el.get_attribute(attr).as_deref() == Some(value) {
            return Some(el);
        }
        cur = el.next_element_sibling();
    }
    None
}

/// Patches `el.innerHTML` only when `sig_source` fingerprint differs from `data-sig`.
fn patch_slot_html(el: &Element, html: &str, sig_source: &str) -> bool {
    let sig = fnv1a_hex(&[sig_source]);
    if el.get_attribute("data-sig").as_deref() == Some(sig.as_str()) {
        return false;
    }
    el.set_inner_html(html);
    let _ = el.set_attribute("data-sig", &sig);
    true
}

/// Parses a single top-level HTML element via a detached `<div>` container.
fn parse_single_element(doc: &Document, html: &str) -> Option<Element> {
    let tmp = doc.create_element("div").ok()?;
    tmp.set_inner_html(html);
    tmp.first_element_child()
}

/// Updates `good` / `bad` polarity classes without disturbing directional tick or motion classes.
fn set_polarity_classes(el: &Element, polarity: &str) {
    let list = el.class_list();
    let _ = list.toggle_with_force("good", polarity == "good");
    let _ = list.toggle_with_force("bad", polarity == "bad");
}

/// Briefly flashes directional emerald (`tick-up`) or coral (`tick-down`) halo on live numeric ticks.
fn flash_tick_class(el: &Element, dir: TickDirection) {
    if dir == TickDirection::Flat {
        return;
    }
    let list = el.class_list();
    let _ = list.remove_2("tick-up", "tick-down");
    let _ = el.client_width();
    match dir {
        TickDirection::Up => {
            let _ = list.add_1("tick-up");
        }
        TickDirection::Down => {
            let _ = list.add_1("tick-down");
        }
        TickDirection::Flat => {}
    }
}

/// Applies light/dark theme attribute to `<html>` and updates theme button icons/labels.
pub fn sync_theme(doc: &Document, dark_mode: bool) {
    if let Some(root) = doc.document_element() {
        let _ = root.set_attribute("data-theme", if dark_mode { "dark" } else { "light" });
    }
    if let Some(btn) = by_id(doc, "btn-theme") {
        let _ = btn.set_attribute("aria-pressed", if dark_mode { "true" } else { "false" });
        let _ = btn.set_attribute(
            "title",
            if dark_mode {
                "Switch to Parchment light theme (d)"
            } else {
                "Switch to Espresso dark theme (d)"
            },
        );
        btn.set_inner_html(if dark_mode { SUN_SVG } else { MOON_SVG });
    }
}

/// Master visibility router: guarantees zero authenticated data stays in the DOM when signed out.
pub fn sync_auth_shells(doc: &Document, state: &AppState) {
    match state.auth_phase {
        AuthPhase::Booting => {
            set_hidden(doc, "boot-screen", false);
            set_hidden(doc, "auth-gate", true);
            set_hidden(doc, "app-shell", true);
        }
        AuthPhase::SignedOut => {
            set_hidden(doc, "boot-screen", true);
            set_hidden(doc, "app-shell", true);
            // Scrub all potentially sensitive rendered nodes immediately on sign-out / revocation!
            for id in [
                "signals",
                "stories",
                "intro",
                "stats",
                "verdict",
                "events",
                "book",
                "rollup",
                "ledger",
                "health-popover",
                "owner-label",
                "live-tape-bar",
            ] {
                if let Some(el) = by_id(doc, id) {
                    el.set_inner_html("");
                    for attr in [
                        "data-desk-opp",
                        "data-opp-id",
                        "data-sig",
                        "data-mode",
                        "data-tape-mounted",
                    ] {
                        let _ = el.remove_attribute(attr);
                    }
                }
            }
            set_hidden(doc, "live-tape-bar", true);
            if let Some(dlg) = doc
                .get_element_by_id("ballot-dialog")
                .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
                && dlg.open()
            {
                dlg.close();
            }
            render_auth_gate(doc, state);
            set_hidden(doc, "auth-gate", false);
        }
        AuthPhase::Authenticated => {
            set_hidden(doc, "boot-screen", true);
            set_hidden(doc, "auth-gate", true);
            set_hidden(doc, "app-shell", false);
        }
    }
}

/// Renders the clean architectural Owner Sign-In screen (zero leaked account data).
pub fn render_auth_gate(doc: &Document, state: &AppState) {
    let Some(gate) = by_id(doc, "auth-gate") else {
        return;
    };
    let probe = &state.session_probe;
    let notice_html = state
        .auth_notice
        .as_deref()
        .or(probe.message.as_deref())
        .filter(|m| !m.trim().is_empty())
        .map(|msg| {
            format!(
                r#"<div class="auth-notice" role="alert"><strong>Session required</strong>{}</div>"#,
                escape_html(msg)
            )
        })
        .unwrap_or_default();

    let busy_attr = if state.auth_busy { "disabled" } else { "" };
    let google_btn = if probe.google_oidc_enabled {
        format!(
            r#"<button type="button" class="auth-btn primary" data-action="google-signin" {busy_attr}>{GOOGLE_SVG}<span>Sign in with Google</span></button>"#
        )
    } else {
        format!(
            r#"<button type="button" class="auth-btn" disabled title="Configure GOOGLE_OIDC_CLIENT_ID and OWNER_OIDC_SUBJECT on the server to enable Google OIDC">{GOOGLE_SVG}<span>Sign in with Google (not configured)</span></button>"#
        )
    };

    let local_btn = if probe.local_replay_auth {
        let primary_cls = if probe.google_oidc_enabled { "" } else { " primary" };
        let label = if state.auth_busy {
            "Starting owner session…"
        } else {
            "Enter Owner Simulation"
        };
        format!(
            r#"<button type="button" class="auth-btn{primary_cls}" data-action="local-owner-signin" {busy_attr}><span>{label}</span></button>"#
        )
    } else {
        String::new()
    };

    let theme_label = if state.dark_mode {
        "Espresso Obsidian"
    } else {
        "Parchment Light"
    };
    let mode_sub = probe
        .mode
        .map(|m| m.subtitle())
        .unwrap_or("Private · Read-only");

    gate.set_inner_html(&format!(
        r#"<div class="auth-sheet">
  <div class="auth-top">
    <div class="brand">{BRAND_SVG}<span>Cream</span></div>
    <h1>Private Owner Dashboard</h1>
    <p>Read-only audit workspace for autonomous trade discovery, three-model OpenRouter voting, and reconciled ledger state.</p>
  </div>
  {notice_html}
  <div class="auth-actions">
    {google_btn}
    {local_btn}
  </div>
  <ul class="auth-invariants">
    <li><span>Single-owner OpenID Connect PKCE binding validates issuer, subject, audience, and nonce before issuing a Secure HttpOnly cookie.</span></li>
    <li><span>Strict read-only surface: zero order entry, cancel, or policy mutation routes exist in the browser or WebAssembly client.</span></li>
    <li><span>Policy edits, pauses, and emergency flattening live exclusively in local <code>cream admin</code> over the owner-only Unix socket.</span></li>
  </ul>
  <div class="auth-theme-row">
    <span>{mode_sub}</span>
    <button type="button" class="link" data-action="toggle-theme">{theme_label}</button>
  </div>
</div>"#
    ));
}

/// Renders header mode pill, WebSocket & feed status indicator, owner badge, status banner, and Health Popover.
pub fn render_chrome(doc: &Document, state: &AppState) {
    let Some(snap) = state.snapshot.as_ref() else {
        if let Some(ws_lbl) = by_id(doc, "header-ws-state") {
            ws_lbl.set_text_content(Some(match &state.ws_status {
                WsConnStatus::Connecting => "Connecting…",
                WsConnStatus::Reconnecting { .. } => "Reconnecting…",
                WsConnStatus::Connected => "Syncing…",
                _ => "Offline",
            }));
        }
        return;
    };

    if let Some(el) = by_id(doc, "header-mode") {
        el.set_text_content(Some(snap.mode.badge()));
    }

    if let Some(el) = by_id(doc, "owner-label") {
        let who = if !snap.owner.display_name.is_empty() {
            &snap.owner.display_name
        } else {
            &snap.owner.email
        };
        el.set_text_content(Some(who));
        let _ = el.set_attribute(
            "title",
            &format!("{} ({}) · {}", snap.owner.email, snap.owner.auth_method, snap.owner.issuer),
        );
    }

    let feed_degraded = matches!(
        snap.health.overall_coverage,
        CoverageLevel::DegradedGap | CoverageLevel::Disconnected | CoverageLevel::LimitedQuotes
    );
    let ws_ok = matches!(state.ws_status, WsConnStatus::Connected);

    if let Some(pill) = by_id(doc, "health-pill") {
        let cls = if !ws_ok || feed_degraded || snap.health.entries_paused || !snap.health.storage_healthy {
            "health-pill is-degraded"
        } else {
            "health-pill"
        };
        let _ = pill.set_attribute("class", cls);
    }

    if let Some(dot) = by_id(doc, "health-dot") {
        let dot_cls = if matches!(
            snap.health.overall_coverage,
            CoverageLevel::DegradedGap | CoverageLevel::Disconnected
        ) || !snap.health.storage_healthy
            || !snap.health.exclusive_lease_held
        {
            "pulse-dot bad"
        } else if !ws_ok || snap.health.entries_paused || snap.health.overall_coverage == CoverageLevel::LimitedQuotes {
            "pulse-dot warn"
        } else {
            "pulse-dot"
        };
        let _ = dot.set_attribute("class", dot_cls);
    }

    if let Some(ws_lbl) = by_id(doc, "header-ws-state") {
        let label = match &state.ws_status {
            WsConnStatus::Connected => format!("Live · #{}", state.last_cursor),
            WsConnStatus::Connecting => "Connecting…".to_string(),
            WsConnStatus::Reconnecting { attempt, .. } => format!("Retry #{attempt}"),
            WsConnStatus::Disconnected => "Socket offline".to_string(),
            WsConnStatus::Revoked { .. } => "Revoked".to_string(),
        };
        ws_lbl.set_text_content(Some(&label));
    }

    render_status_banner(doc, state);
    render_health_popover(doc, state);
}

fn render_status_banner(doc: &Document, state: &AppState) {
    let Some(banner) = html_by_id(doc, "status-banner") else {
        return;
    };
    let Some(snap) = state.snapshot.as_ref() else {
        banner.set_hidden(true);
        return;
    };

    let (show, amber, title, detail) = match &state.ws_status {
        WsConnStatus::Reconnecting { attempt, retry_in_ms } => (
            true,
            true,
            format!("Browser stream reconnecting (attempt {attempt})"),
            format!(
                "Resuming from durable cursor #{} in {:.1}s. A disconnected browser never suspends engine position supervision.",
                state.last_cursor,
                (*retry_in_ms as f64) / 1000.0
            ),
        ),
        WsConnStatus::Disconnected => (
            true,
            true,
            "Browser stream offline".to_string(),
            "Live updates are paused in this tab. Engine supervision continues independently.".to_string(),
        ),
        _ if snap.health.overall_coverage == CoverageLevel::DegradedGap => (
            true,
            false,
            "Market feed gap detected · New entries inhibited".to_string(),
            "Browser socket is live, but market ingestion recorded a gap. Protective exits remain active.".to_string(),
        ),
        _ if snap.health.overall_coverage == CoverageLevel::Disconnected => (
            true,
            false,
            "Market feed disconnected".to_string(),
            "Upstream market data is offline. New entries are blocked until feed acknowledgments recover.".to_string(),
        ),
        _ if !snap.health.exclusive_lease_held => (
            true,
            false,
            "Exclusive writer lease lost".to_string(),
            "Order entry is shut down until exclusive database writer ownership is restored.".to_string(),
        ),
        _ if snap.health.entries_paused => (
            true,
            true,
            "New entries paused via local cream admin".to_string(),
            "Existing positions, broker events, and protective exits continue to be supervised.".to_string(),
        ),
        _ => (false, false, String::new(), String::new()),
    };

    if !show {
        banner.set_hidden(true);
        return;
    }

    let _ = banner.set_attribute(
        "class",
        if amber {
            "status-banner amber-banner"
        } else {
            "status-banner"
        },
    );
    banner.set_inner_html(&format!(
        r#"<div><span><strong>{}</strong> — {}</span><span class="num small">Policy v{} · Cursor #{}</span></div>"#,
        escape_html(&title),
        escape_html(&detail),
        snap.health.policy_version,
        state.last_cursor
    ));
    banner.set_hidden(false);
}

/// Renders the Native Popover API (`popover="auto"`) Feed & WebSocket Health Inspector.
pub fn render_health_popover(doc: &Document, state: &AppState) {
    let Some(pop) = by_id(doc, "health-popover") else {
        return;
    };
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };
    let h = &snap.health;

    let (ws_dot, ws_title, ws_sub) = match &state.ws_status {
        WsConnStatus::Connected => (
            "pulse-dot",
            "Connected".to_string(),
            format!(
                "Cursor #{} · {} active tab{}",
                state.last_cursor,
                h.active_ws_clients.max(1),
                if h.active_ws_clients == 1 { "" } else { "s" }
            ),
        ),
        WsConnStatus::Connecting => (
            "pulse-dot warn",
            "Connecting…".to_string(),
            "Upgrading same-origin WebSocket".to_string(),
        ),
        WsConnStatus::Reconnecting { attempt, retry_in_ms } => (
            "pulse-dot warn",
            format!("Reconnecting (#{attempt})"),
            format!("Next retry in {:.1}s from cursor #{}", (*retry_in_ms as f64) / 1000.0, state.last_cursor),
        ),
        WsConnStatus::Disconnected => (
            "pulse-dot bad",
            "Disconnected".to_string(),
            "Browser disconnected; engine unaffected".to_string(),
        ),
        WsConnStatus::Revoked { reason } => (
            "pulse-dot bad",
            "Revoked".to_string(),
            reason.clone(),
        ),
    };

    let (feed_dot, feed_cls) = match h.overall_coverage {
        CoverageLevel::FullSip | CoverageLevel::ReplaySynthetic | CoverageLevel::TestFakepaca => ("pulse-dot", "good"),
        CoverageLevel::LimitedQuotes => ("pulse-dot warn", "amber"),
        CoverageLevel::DegradedGap | CoverageLevel::Disconnected => ("pulse-dot bad", "bad"),
    };

    let opra_pct = if h.opra_slots_limit > 0 {
        ((h.opra_slots_used as f64) / (h.opra_slots_limit as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    let hb_note = state
        .last_heartbeat_utc
        .as_deref()
        .map(|t| format!("Heartbeat {}", t.get(11..19).unwrap_or(t)))
        .unwrap_or_else(|| "Snapshot synced".to_string());

    let channels_html = if h.channels.is_empty() {
        r#"<p class="small">No active feed channels reported.</p>"#.to_string()
    } else {
        h.channels
            .iter()
            .map(|ch| {
                let cdot = if !ch.connected || ch.gaps_detected > 0 {
                    "pulse-dot bad"
                } else if ch.queue_lag_ms > 250 {
                    "pulse-dot warn"
                } else {
                    "pulse-dot"
                };
                let gap_html = if ch.gaps_detected > 0 {
                    format!(r#"<span class="bad num">{} gap{}</span>"#, ch.gaps_detected, if ch.gaps_detected == 1 { "" } else { "s" })
                } else {
                    r#"<span class="small num">0 gaps</span>"#.to_string()
                };
                format!(
                    r#"<div class="chan-row">
  <span class="{cdot}" aria-hidden="true"></span>
  <div><span class="chan-name">{}</span><span class="chan-ep">{}</span></div>
  <div class="chan-stat"><span class="num">{} ms lag</span><small class="num">{} ev</small></div>
  <div class="chan-stat">{gap_html}<small class="num">{} sub</small></div>
</div>"#,
                    escape_html(&ch.name),
                    escape_html(&ch.endpoint),
                    ch.queue_lag_ms,
                    format_u64_commas(ch.events_processed),
                    ch.subscribed_count,
                )
            })
            .collect::<Vec<_>>()
            .join("")
    };

    pop.set_inner_html(&format!(
        r#"<div class="pop-head">
  <div>
    <h3>System &amp; Feed Health</h3>
    <small>{}</small>
  </div>
  <span class="num small">{hb_note}</span>
</div>
<div class="pop-split">
  <div class="pop-cell">
    <div class="pop-k"><span class="{ws_dot}"></span>Browser WebSocket</div>
    <div class="pop-v">{}</div>
    <div class="pop-sub num">{}</div>
  </div>
  <div class="pop-cell">
    <div class="pop-k"><span class="{feed_dot}"></span>Market Feed Coverage</div>
    <div class="pop-v {feed_cls}">{}</div>
    <div class="pop-sub">{}</div>
  </div>
</div>
<div class="pop-meta-grid">
  <div>
    <small>Policy &amp; Storage</small>
    <strong class="num">v{} · <span class="{}">{}</span></strong>
  </div>
  <div>
    <small>Exclusive Writer Lease</small>
    <strong class="{}">{}</strong>
  </div>
  <div>
    <small>OPRA Option Slots</small>
    <strong class="num">{} / {}</strong>
    <div class="opra-bar"><span style="width:{opra_pct:.1}%"></span></div>
  </div>
</div>
<div class="pop-channels">
  <h4>Upstream Channels</h4>
  {channels_html}
</div>"#,
        escape_html(snap.mode.subtitle()),
        escape_html(&ws_title),
        escape_html(&ws_sub),
        escape_html(h.overall_coverage.label()),
        if h.entries_paused {
            "Entries paused (exits active)"
        } else {
            "Entries eligible within policy"
        },
        h.policy_version,
        if h.storage_healthy { "good" } else { "bad" },
        if h.storage_healthy { "PG OK" } else { "PG fault" },
        if h.exclusive_lease_held { "good" } else { "bad" },
        if h.exclusive_lease_held { "Held" } else { "Lost" },
        h.opra_slots_used,
        h.opra_slots_limit,
    ));
}

/// Updates top-level tab navigation and visible view sections.
pub fn sync_tabs(doc: &Document, state: &AppState) {
    let tabs = [
        ("nav-opps", ActiveTab::Opportunities),
        ("nav-port", ActiveTab::Portfolio),
        ("nav-history", ActiveTab::History),
    ];
    for (id, tab) in tabs {
        if let Some(btn) = by_id(doc, id) {
            if state.active_tab == tab {
                let _ = btn.set_attribute("aria-current", "page");
            } else {
                let _ = btn.remove_attribute("aria-current");
            }
        }
    }

    set_hidden(doc, "workspace", state.active_tab != ActiveTab::Opportunities);
    set_hidden(doc, "book", state.active_tab != ActiveTab::Portfolio);
    set_hidden(doc, "archive", state.active_tab != ActiveTab::History);

    if let Some(body) = doc.body() {
        let pane_str = match state.mobile_pane {
            MobilePane::List => "list",
            MobilePane::Detail => "detail",
        };
        let _ = body.set_attribute("data-pane", pane_str);
    }
}

/// Renders the entire active tab + header chrome.
pub fn render_active_view(doc: &Document, state: &mut AppState) {
    render_chrome(doc, state);
    sync_tabs(doc, state);
    match state.active_tab {
        ActiveTab::Opportunities => {
            render_rail(doc, state);
            render_desk(doc, state);
        }
        ActiveTab::Portfolio => {
            render_portfolio(doc, state);
        }
        ActiveTab::History => {
            render_history(doc, state);
        }
    }
}

fn rail_status_html(opp: &Opportunity) -> String {
    match opp.status {
        OpportunityStatus::Researching => {
            r#"<small class="status-researching"><span class="live-dot"></span>Researching…</small>"#
                .to_string()
        }
        OpportunityStatus::Voting => {
            r#"<small class="status-voting"><span class="live-dot"></span>Voting…</small>"#
                .to_string()
        }
        _ => format!("<small>{}</small>", opp.status.label()),
    }
}

/// Renders the Opportunities left rail list, pager/highlights affordance, and News panel
/// using keyed DOM reconciliation so LogoKit `<img>` nodes never flash and only newly
/// discovered live opportunities animate in with `gen-card-enter`.
pub fn render_rail(doc: &Document, state: &mut AppState) {
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };

    if let Some(cnt) = by_id(doc, "rail-count") {
        let total = snap.opportunities.len();
        let lbl = format!("{total} case{}", if total == 1 { "" } else { "s" });
        if cnt.text_content().as_deref() != Some(lbl.as_str()) {
            cnt.set_text_content(Some(&lbl));
        }
    }

    let (list, is_focus_highlights) = state.rail_filtered();
    let page_size = 8usize;
    let total_pages = list.len().div_ceil(page_size).max(1);
    let page = state.rail_page.min(total_pages - 1);
    let start = page * page_size;
    let end = (start + page_size).min(list.len());
    let visible_ids: Vec<String> = list[start..end].iter().map(|o| o.id.clone()).collect();
    let total_list_len = list.len();
    let visible_len = visible_ids.len();
    let newer_cnt = snap.opportunities.iter().filter(|o| o.is_newer_burst).count();
    let total_opps_empty = snap.opportunities.is_empty();
    let events_seen: u64 = snap
        .health
        .channels
        .first()
        .map(|c| c.events_processed)
        .unwrap_or(0);
    let sel_id = state
        .selected_opportunity()
        .map(|o| o.id.clone())
        .unwrap_or_default();

    if let Some(pager) = by_id(doc, "rail-pager") {
        let html = if is_focus_highlights {
            let toggle_btn = if newer_cnt > 0 {
                let lbl = if state.rail_newer {
                    "Original shortlist".to_string()
                } else {
                    format!("↑ Show {newer_cnt} newer")
                };
                format!(
                    r#"<button type="button" class="advance" data-action="toggle-newer">{lbl}</button>"#
                )
            } else {
                String::new()
            };
            format!(r#"<span>{visible_len} highlights</span>{toggle_btn}"#)
        } else {
            let range_lbl = if total_list_len == 0 {
                "No matches".to_string()
            } else {
                format!("{}–{} of {total_list_len}", start + 1, end)
            };
            let prev_dis = if page == 0 { "disabled" } else { "" };
            let next_dis = if page + 1 >= total_pages {
                "disabled"
            } else {
                ""
            };
            format!(
                r#"<span>{range_lbl}</span>
<button type="button" data-page="rail" data-step="-1" {prev_dis}>Previous</button>
<button type="button" data-page="rail" data-step="1" {next_dis}>Next</button>"#
            )
        };
        patch_slot_html(&pager, &html, &html);
    }

    if let Some(sig_el) = by_id(doc, "signals") {
        if total_opps_empty {
            let html = format!(
                r#"<div class="empty">Streaming live Alpaca SIP tape ({events_seen} events)… waiting for catalyst &amp; tape alignment.</div>"#
            );
            let _ = sig_el.remove_attribute("data-mode");
            patch_slot_html(&sig_el, &html, &html);
        } else if visible_ids.is_empty() {
            let html = r#"<div class="empty">No matching cases. <button type="button" class="link" data-action="rail-clear">Reset filters</button></div>"#;
            let _ = sig_el.remove_attribute("data-mode");
            patch_slot_html(&sig_el, html, html);
        } else {
            if sig_el.get_attribute("data-mode").as_deref() != Some("list") {
                sig_el.set_inner_html("");
                let _ = sig_el.remove_attribute("data-sig");
                let _ = sig_el.set_attribute("data-mode", "list");
            }

            let visible_set: HashSet<&str> = visible_ids.iter().map(String::as_str).collect();
            let mut existing_map: HashMap<String, Element> = HashMap::new();
            for child in direct_element_children(&sig_el) {
                if let Some(id) = child.get_attribute("data-opp-id")
                    && visible_set.contains(id.as_str())
                {
                    existing_map.insert(id, child);
                } else {
                    child.remove();
                }
            }

            let AppState {
                snapshot,
                session_probe,
                failed_logos,
                motion,
                ..
            } = state;
            let Some(snap) = snapshot.as_ref() else {
                return;
            };

            for (idx, opp_id) in visible_ids.iter().enumerate() {
                let Some(opp) = snap.opportunities.iter().find(|o| &o.id == opp_id) else {
                    continue;
                };
                let is_newly_discovered = motion.mark_opp_seen(&opp.id);
                let pressed = if opp.id == sel_id { "true" } else { "false" };
                let move_str = opp.session_move_bps.format_pct();
                let move_cls = bps_polarity(opp.session_move_bps.0);
                let status_html = rail_status_html(opp);
                let spark_html = sparkline_svg(opp);
                let spark_sig = fnv1a_hex(&[&spark_html]);
                let status_sig = fnv1a_hex(&[&status_html]);

                if let Some(btn) = existing_map.remove(&opp.id) {
                    if btn.get_attribute("aria-pressed").as_deref() != Some(pressed) {
                        let _ = btn.set_attribute("aria-pressed", pressed);
                    }
                    if let Ok(Some(cat_el)) = btn.query_selector("[data-rail-catalyst]")
                        && cat_el.text_content().as_deref() != Some(opp.catalyst.as_str())
                    {
                        cat_el.set_text_content(Some(&opp.catalyst));
                    }
                    if let Ok(Some(mv_el)) = btn.query_selector("[data-live-move]") {
                        if mv_el.text_content().as_deref() != Some(move_str.as_str()) {
                            mv_el.set_text_content(Some(&move_str));
                        }
                        set_polarity_classes(&mv_el, move_cls);
                    }
                    if let Ok(Some(st_wrap)) = btn.query_selector("[data-rail-status]")
                        && st_wrap.get_attribute("data-sig").as_deref() != Some(status_sig.as_str())
                    {
                        st_wrap.set_inner_html(&status_html);
                        let _ = st_wrap.set_attribute("data-sig", &status_sig);
                    }
                    if let Ok(Some(sp_wrap)) = btn.query_selector("[data-rail-spark]")
                        && sp_wrap.get_attribute("data-sig").as_deref() != Some(spark_sig.as_str())
                    {
                        sp_wrap.set_inner_html(&spark_html);
                        let _ = sp_wrap.set_attribute("data-sig", &spark_sig);
                    }

                    // Keep DOM order aligned with `visible_ids` without detaching already-ordered nodes.
                    let current_at_idx = direct_element_children(&sig_el).into_iter().nth(idx);
                    let already_in_place = current_at_idx
                        .as_ref()
                        .and_then(|e| e.get_attribute("data-opp-id"))
                        .as_deref()
                        == Some(opp.id.as_str());
                    if !already_in_place {
                        let _ = sig_el.insert_before(
                            btn.as_ref(),
                            current_at_idx.as_ref().map(|e| e.as_ref()),
                        );
                    }
                } else {
                    let shock_pip = if opp.shock_group.is_some() {
                        r#"<span class="shock-pip" title="Shared market shock group"></span>"#
                    } else {
                        ""
                    };
                    let enter_cls = if is_newly_discovered {
                        " gen-card-enter"
                    } else {
                        ""
                    };
                    let btn_html = format!(
                        r#"<button type="button" class="signal{enter_cls}" role="listitem" data-opp-id="{}" aria-pressed="{pressed}">
  {}
  <span class="sig-meta">
    <span class="sig-sym-row"><strong>{}</strong>{shock_pip}</span>
    <small data-rail-catalyst="1">{}</small>
  </span>
  <span class="sig-spark" data-rail-spark="1" data-sig="{spark_sig}">{spark_html}</span>
  <span class="sig-result">
    <span class="num {move_cls}" data-live-move="{}">{move_str}</span>
    <span data-rail-status="1" data-sig="{status_sig}">{status_html}</span>
  </span>
</button>"#,
                        escape_html(&opp.id),
                        symbol_avatar_html(
                            &opp.symbol,
                            "",
                            session_probe.logokit_token.as_deref(),
                            failed_logos,
                        ),
                        escape_html(&opp.symbol),
                        escape_html(&opp.catalyst),
                        escape_html(&opp.id),
                    );
                    if let Some(new_btn) = parse_single_element(doc, &btn_html) {
                        let ref_child = direct_element_children(&sig_el).into_iter().nth(idx);
                        let _ = sig_el.insert_before(
                            new_btn.as_ref(),
                            ref_child.as_ref().map(|e| e.as_ref()),
                        );
                    }
                }
            }
        }
    }

    // Update "· Pinned" indicator if selected opportunity is outside the currently visible rail page
    if let Some(pin) = html_by_id(doc, "pin-indicator") {
        let on_page = visible_ids.iter().any(|id| id == &sel_id);
        pin.set_hidden(on_page);
    }

    render_news(doc, state);
}

/// Renders the News panel in the bottom of the Opportunities rail.
pub fn render_news(doc: &Document, state: &AppState) {
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };
    let sel = state.selected_opportunity();

    if let Some(filters) = by_id(doc, "news-filters") {
        let all_pressed = if !state.news_linked_only || sel.is_none() {
            "true"
        } else {
            "false"
        };
        let sym_btn = if let Some(s) = sel {
            let sym_pressed = if state.news_linked_only {
                "true"
            } else {
                "false"
            };
            format!(
                r#"<button type="button" data-news-filter="linked" aria-pressed="{sym_pressed}">{}</button>"#,
                escape_html(&s.symbol)
            )
        } else {
            String::new()
        };
        let html = format!(
            r#"<button type="button" data-news-filter="all" aria-pressed="{all_pressed}">All</button>{sym_btn}"#
        );
        patch_slot_html(&filters, &html, &html);
    }

    if let Some(stories) = by_id(doc, "stories") {
        let mut items = Vec::new();
        if let Some(s) = sel {
            if let Some(sel_news) = snap
                .news
                .iter()
                .find(|n| n.opportunity_id == s.id || n.symbol == s.symbol)
            {
                items.push(sel_news);
            }
            if !state.news_linked_only {
                for n in &snap.news {
                    if !items.iter().any(|existing| existing.id == n.id) && items.len() < 6 {
                        items.push(n);
                    }
                }
            }
        } else {
            for n in snap.news.iter().take(6) {
                items.push(n);
            }
        }
        let html = if items.is_empty() {
            r#"<div class="empty">Awaiting live wire headlines…</div>"#.to_string()
        } else {
            items
                .into_iter()
                .map(|n| {
                    let wide_badge = if n.is_market_wide {
                        r#"<span class="wide-tag">Sector shock</span>"#
                    } else {
                        ""
                    };
                    format!(
                        r#"<button type="button" class="story" data-opp-id="{}">
  <small><b>{}</b><span>{}</span><time>{} ET</time>{wide_badge}</small>
  {}
</button>"#,
                        escape_html(&n.opportunity_id),
                        escape_html(&n.symbol),
                        escape_html(&n.day_label),
                        escape_html(&n.published_et),
                        escape_html(&n.headline),
                    )
                })
                .collect::<Vec<_>>()
                .join("")
        };
        patch_slot_html(&stories, &html, &html);
    }
}

/// Formats the daily swing trade budget pill for `.tape-head` (`Trades today: 1 / 5`).
pub(crate) fn trade_cap_pill_html(trades_today: usize, max_trades_per_day: usize) -> String {
    if max_trades_per_day == 0 {
        return String::new();
    }
    let cap_cls = if trades_today >= max_trades_per_day {
        "trade-cap-pill capped"
    } else if trades_today * 2 >= max_trades_per_day {
        "trade-cap-pill near"
    } else {
        "trade-cap-pill ok"
    };
    format!(
        r#"<span class="{cap_cls} num" title="Daily trade cap (0–{max_trades_per_day} swing trades/day)">Trades today: <strong>{trades_today} / {max_trades_per_day}</strong></span>"#
    )
}

/// Maps a live tape ticker `state_label` to its CSS class and inner HTML (pulsing amber for Researching / Voting).
pub(crate) fn tape_chip_state_badge(state_label: &str) -> (&'static str, String) {
    match state_label {
        "Researching" => (
            "chip-state researching",
            r#"<span class="live-dot"></span>Researching…"#.to_string(),
        ),
        "Voting" => (
            "chip-state voting",
            r#"<span class="live-dot"></span>Voting…"#.to_string(),
        ),
        "Open" => ("chip-state open", "Open".to_string()),
        "Catalyst" => ("chip-state catalyst", "Catalyst".to_string()),
        "Closed" => ("chip-state closed", "Closed".to_string()),
        other => ("chip-state", escape_html(other)),
    }
}

/// Computes the CSS class and inner HTML for `#desk-live-status`.
pub(crate) fn desk_status_badge(opp: &Opportunity) -> (&'static str, String) {
    match opp.status {
        OpportunityStatus::Researching => (
            "amber status-researching",
            r#"<span class="live-dot"></span>Researching…"#.to_string(),
        ),
        OpportunityStatus::Voting => (
            "amber status-voting",
            r#"<span class="live-dot"></span>Voting…"#.to_string(),
        ),
        s if s.is_filled() => (
            money_polarity(opp.pnl),
            escape_html(&format!("{} · {}", s.label(), opp.pnl.format_signed_usd())),
        ),
        OpportunityStatus::Blocked => ("bad", escape_html(opp.status.label())),
        s => ("", escape_html(s.label())),
    }
}

fn display_intel_source_label(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "grok" | "grok_x" | "x" | "x.com" | "x_sentiment" | "x sentiment" | "x.com (grok)" => {
            "Grok X.com"
        }
        "kalshi" => "Kalshi",
        "polymarket" => "Polymarket",
        "prediction_markets" | "predictions" => "Prediction Markets",
        "finra" | "finra_flow" => "FINRA",
        "fred" | "fred_macro" | "fred macro" | "macro" | "macro_context" => "FRED",
        "papers"
        | "academic"
        | "academic_papers"
        | "openalex"
        | "semantic_scholar"
        | "papers (openalex/s2)" => "Papers",
        _ => raw,
    }
}

/// Renders one keyed slot (`x_grok`, `prediction_markets`, `finra`, `fred`, `papers`) inside
/// the External Intelligence Dossier as either a structured Generative UI shimmer skeleton (pending)
/// or a resolved intel card (with optional `gen-morph` + staggered rows `--stagger: 0, 1, 2...`).
///
/// Returns `(card_html, content_sig_source, is_resolved)`.
pub(crate) fn build_intel_slot_card_html(
    slot: &str,
    dossier: &ExternalIntelDossier,
    morph: bool,
    full_span: bool,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> Option<(String, String, bool)> {
    let span_cls = if full_span { " full-span" } else { "" };
    let morph_cls = if morph { " gen-morph" } else { "" };

    match slot {
        "x_grok" => {
            if let Some(x) = dossier.x_sentiment.as_ref() {
                let x_logo = brand_logo_html("x.ai", "Grok X.com", logokit_token, failed_logos);
                let (sent_cls, sent_label) = match x.sentiment_score {
                    Some(score) if score >= 0.15 => ("good", format!("+{score:.2} Bullish")),
                    Some(score) if score <= -0.15 => {
                        ("bad", format!("−{:.2} Bearish", score.abs()))
                    }
                    Some(score) if score.abs() < 0.005 => ("neutral", "Neutral".to_string()),
                    Some(score) if score > 0.0 => ("neutral", format!("+{score:.2} Neutral")),
                    Some(score) => ("neutral", format!("−{:.2} Neutral", score.abs())),
                    None => (
                        "neutral",
                        if x.status.trim().is_empty() {
                            "Neutral".to_string()
                        } else {
                            escape_html(&x.status)
                        },
                    ),
                };
                let latency_html = if x.latency_ms > 0 {
                    format!(r#"<span class="num small">{} ms</span>"#, x.latency_ms)
                } else {
                    String::new()
                };
                let summary_html = if !x.summary.trim().is_empty() {
                    format!(r#"<p class="intel-summary">{}</p>"#, escape_html(&x.summary))
                } else {
                    String::new()
                };
                let posts_html = if x.posts.is_empty() {
                    String::new()
                } else {
                    let items: String = x
                        .posts
                        .iter()
                        .take(2)
                        .enumerate()
                        .map(|(i, p)| {
                            let raw_author = p.author.trim();
                            let author_display = if raw_author.is_empty() {
                                "@x".to_string()
                            } else if raw_author.starts_with('@') {
                                raw_author.to_string()
                            } else {
                                format!("@{raw_author}")
                            };
                            let time_html = p
                                .published_utc
                                .as_deref()
                                .filter(|t| !t.trim().is_empty())
                                .map(|t| format!(r#"<time class="num">{}</time>"#, escape_html(t)))
                                .unwrap_or_default();
                            let link_html = p
                                .url
                                .as_deref()
                                .and_then(sanitize_https_url)
                                .map(|safe| {
                                    format!(
                                        r#"<a class="intel-link" href="{}" target="_blank" rel="noopener noreferrer">Post ↗</a>"#,
                                        escape_html(safe)
                                    )
                                })
                                .unwrap_or_default();
                            format!(
                                r#"<div class="x-post" style="--stagger:{i}">
  <div class="x-post-meta">
    <span class="x-post-author"><strong>{}</strong>{time_html}</span>
    {link_html}
  </div>
  <p>{}</p>
</div>"#,
                                escape_html(&author_display),
                                escape_html(&truncate_text(&p.text, 180)),
                            )
                        })
                        .collect();
                    format!(r#"<div class="x-posts">{items}</div>"#)
                };
                let body = format!(
                    r#"  <div class="intel-card-head">
    <span class="intel-card-title">{x_logo}<span>X.com Sentiment (Grok)</span></span>
    <span class="intel-card-right"><span class="sentiment-badge {sent_cls} num">{sent_label}</span>{latency_html}</span>
  </div>
  {summary_html}
  {posts_html}"#
                );
                let sig = format!("x:resolved:{span_cls}:{body}");
                let html = format!(r#"<div class="intel-card{span_cls}{morph_cls}">{body}</div>"#);
                Some((html, sig, true))
            } else if is_x_source_pending(&dossier.sources_pending) {
                let x_logo = brand_logo_html("x.ai", "Grok X.com", logokit_token, failed_logos);
                let html = format!(
                    r#"<div class="intel-card{span_cls} is-pending gen-skeleton" aria-busy="true">
  <div class="skel-card-beam" aria-hidden="true"></div>
  <div class="intel-card-head">
    <span class="intel-card-title">{x_logo}<span>X.com Sentiment (Grok)</span></span>
    <span class="micro-badge pending"><span class="live-dot"></span>Fetching…</span>
  </div>
  <div class="skel-pill-row" aria-hidden="true">
    <span class="skel-pill skel-shimmer" style="width:94px"></span>
    <span class="skel-line skel-shimmer" style="width:62%"></span>
  </div>
  <div class="skel-stack" aria-hidden="true">
    <div class="skel-post">
      <span class="skel-line skel-shimmer" style="width:36%;height:9px"></span>
      <span class="skel-line skel-shimmer" style="width:94%"></span>
      <span class="skel-line skel-shimmer" style="width:72%"></span>
    </div>
    <div class="skel-post">
      <span class="skel-line skel-shimmer" style="width:28%;height:9px"></span>
      <span class="skel-line skel-shimmer" style="width:88%"></span>
    </div>
  </div>
  <p class="intel-pending-note">Scanning live X.com catalyst mentions &amp; sentiment polarity…</p>
</div>"#
                );
                let sig = format!("x:pending:{span_cls}");
                Some((html, sig, false))
            } else {
                None
            }
        }
        "prediction_markets" => {
            if !dossier.prediction_markets.is_empty() {
                let rows: String = dossier
                    .prediction_markets
                    .iter()
                    .enumerate()
                    .map(|(i, pm)| {
                        let venue_low = pm.venue.to_ascii_lowercase();
                        let venue_cls = if venue_low.contains("kalshi") {
                            "venue-pill kalshi"
                        } else if venue_low.contains("poly") {
                            "venue-pill polymarket"
                        } else {
                            "venue-pill"
                        };
                        let prob = pm.implied_prob_pct.clamp(0.0, 100.0);
                        let low_liq_tag = if pm.low_liquidity {
                            r#"<span class="micro-badge low-liq">Low liquidity</span>"#
                        } else {
                            ""
                        };
                        let spread_html = pm
                            .spread_cents
                            .map(|sp| format!(r#"<span>Spread {sp:.1}¢</span>"#))
                            .unwrap_or_default();
                        let res_html = pm
                            .resolution_date
                            .as_deref()
                            .filter(|r| !r.trim().is_empty())
                            .map(|r| format!(r#"<span>Res {}</span>"#, escape_html(r)))
                            .unwrap_or_default();
                        format!(
                            r#"<div class="pm-item" style="--stagger:{i}">
  <div class="pm-top">
    <span class="row pm-tags"><span class="{venue_cls}">{}</span>{low_liq_tag}</span>
    <strong class="pm-prob num">{prob:.0}%</strong>
  </div>
  <div class="pm-bar" aria-hidden="true"><span style="width:{prob:.1}%"></span></div>
  <p class="pm-question">{}</p>
  <div class="pm-meta num">
    <span>{} liq</span>
    <span>{} 24h vol</span>
    {spread_html}
    {res_html}
  </div>
</div>"#,
                            escape_html(&pm.venue),
                            escape_html(&pm.question),
                            format_compact_usd(pm.liquidity_usd),
                            format_compact_usd(pm.volume_24h_usd),
                        )
                    })
                    .collect();
                let cnt = dossier.prediction_markets.len();
                let body = format!(
                    r#"  <div class="intel-card-head">
    <span class="intel-card-title"><span>Prediction Markets</span></span>
    <span class="num small">{cnt} matched</span>
  </div>
  <div class="pm-list">{rows}</div>"#
                );
                let sig = format!("pm:resolved:{span_cls}:{body}");
                let html = format!(r#"<div class="intel-card{span_cls}{morph_cls}">{body}</div>"#);
                Some((html, sig, true))
            } else if is_pm_source_pending(&dossier.sources_pending) {
                let html = format!(
                    r#"<div class="intel-card{span_cls} is-pending gen-skeleton" aria-busy="true">
  <div class="skel-card-beam" aria-hidden="true"></div>
  <div class="intel-card-head">
    <span class="intel-card-title"><span>Prediction Markets (Kalshi &amp; Polymarket)</span></span>
    <span class="micro-badge pending"><span class="live-dot"></span>Fetching…</span>
  </div>
  <div class="skel-post" aria-hidden="true">
    <div class="spread">
      <span class="skel-pill skel-shimmer" style="width:68px"></span>
      <span class="skel-pill skel-shimmer" style="width:42px"></span>
    </div>
    <span class="skel-bar skel-shimmer"></span>
    <span class="skel-line skel-shimmer" style="width:86%"></span>
    <div class="row" style="gap:8px;margin-top:2px">
      <span class="skel-line skel-shimmer" style="width:54px;height:8px"></span>
      <span class="skel-line skel-shimmer" style="width:66px;height:8px"></span>
    </div>
  </div>
  <p class="intel-pending-note">Matching event contracts &amp; orderbook liquidity…</p>
</div>"#
                );
                let sig = format!("pm:pending:{span_cls}");
                Some((html, sig, false))
            } else if is_pm_source_completed(&dossier.sources_completed) {
                let body = r#"  <div class="intel-card-head">
    <span class="intel-card-title"><span>Prediction Markets</span></span>
    <span class="num small">0 matched</span>
  </div>
  <p class="intel-empty-note">No relevant market contracts found across Kalshi &amp; Polymarket for this catalyst.</p>"#;
                let sig = format!("pm:empty:{span_cls}");
                let html = format!(
                    r#"<div class="intel-card{span_cls} is-empty-resolved{morph_cls}">{body}</div>"#
                );
                Some((html, sig, true))
            } else {
                None
            }
        }
        "finra" => {
            if let Some(finra) = dossier.finra_flow.as_ref() {
                let chg_str = format_signed_1dp_pct(finra.short_change_pct);
                let chg_cls = if finra.short_change_pct >= 5.0 {
                    "amber"
                } else if finra.short_change_pct <= -5.0 {
                    "good"
                } else {
                    ""
                };
                let ats_html = match finra.ats_weekly_shares {
                    Some(shares) => {
                        let wk = finra
                            .ats_week_date
                            .as_deref()
                            .filter(|d| !d.trim().is_empty())
                            .map(|d| format!(" · {}", escape_html(d)))
                            .unwrap_or_default();
                        format!(
                            r#"<strong class="num" title="{} ATS dark-pool shares">{} sh</strong><span class="kv-sub num">Weekly ATS{wk}</span>"#,
                            format_u64_commas(shares),
                            format_compact_shares(shares),
                        )
                    }
                    None => {
                        r#"<strong class="num">—</strong><span class="kv-sub">No ATS report</span>"#
                            .to_string()
                    }
                };
                let settled = if finra.settlement_date.trim().is_empty() {
                    String::new()
                } else {
                    format!(
                        r#"<span class="num small">Settled {}</span>"#,
                        escape_html(&finra.settlement_date)
                    )
                };
                let body = format!(
                    r#"  <div class="intel-card-head">
    <span class="intel-card-title"><span>FINRA Flow</span></span>
    {settled}
  </div>
  <div class="intel-kv-grid">
    <div class="intel-kv" style="--stagger:0">
      <small>Short interest</small>
      <strong class="num" title="{} shares">{} sh</strong>
      <span class="kv-sub num">Prior {} sh</span>
    </div>
    <div class="intel-kv" style="--stagger:1">
      <small>vs. prior settlement</small>
      <strong class="num {chg_cls}">{chg_str}</strong>
      <span class="kv-sub">Bi-weekly delta</span>
    </div>
    <div class="intel-kv" style="--stagger:2">
      <small>Days to cover</small>
      <strong class="num">{:.1}d</strong>
      <span class="kv-sub">Short ratio</span>
    </div>
    <div class="intel-kv" style="--stagger:3">
      <small>ATS dark pool</small>
      {ats_html}
    </div>
  </div>"#,
                    format_u64_commas(finra.short_interest_shares),
                    format_compact_shares(finra.short_interest_shares),
                    format_compact_shares(finra.prev_short_interest_shares),
                    finra.days_to_cover,
                );
                let sig = format!("finra:resolved:{span_cls}:{body}");
                let html = format!(r#"<div class="intel-card{span_cls}{morph_cls}">{body}</div>"#);
                Some((html, sig, true))
            } else if is_finra_source_pending(&dossier.sources_pending) {
                let html = format!(
                    r#"<div class="intel-card{span_cls} is-pending gen-skeleton" aria-busy="true">
  <div class="skel-card-beam" aria-hidden="true"></div>
  <div class="intel-card-head">
    <span class="intel-card-title"><span>FINRA Flow</span></span>
    <span class="micro-badge pending"><span class="live-dot"></span>Fetching…</span>
  </div>
  <div class="intel-kv-grid skel-grid" aria-hidden="true">
    <div class="intel-kv skel-kv"><small>Short interest</small><span class="skel-line skel-shimmer" style="width:68%;height:14px"></span><span class="skel-line skel-shimmer" style="width:52%;height:8px"></span></div>
    <div class="intel-kv skel-kv"><small>vs. prior settlement</small><span class="skel-line skel-shimmer" style="width:54%;height:14px"></span><span class="skel-line skel-shimmer" style="width:62%;height:8px"></span></div>
    <div class="intel-kv skel-kv"><small>Days to cover</small><span class="skel-line skel-shimmer" style="width:44%;height:14px"></span><span class="skel-line skel-shimmer" style="width:50%;height:8px"></span></div>
    <div class="intel-kv skel-kv"><small>ATS dark pool</small><span class="skel-line skel-shimmer" style="width:60%;height:14px"></span><span class="skel-line skel-shimmer" style="width:66%;height:8px"></span></div>
  </div>
  <p class="intel-pending-note">Loading bi-weekly short interest &amp; ATS dark-pool volume…</p>
</div>"#
                );
                let sig = format!("finra:pending:{span_cls}");
                Some((html, sig, false))
            } else {
                None
            }
        }
        "fred" => {
            if let Some(m) = dossier.macro_context.as_ref() {
                let y10 = m
                    .treasury_10y_pct
                    .map(|v| format!("{v:.2}%"))
                    .unwrap_or_else(|| "—".to_string());
                let y2 = m
                    .treasury_2y_pct
                    .map(|v| format!("{v:.2}%"))
                    .unwrap_or_else(|| "—".to_string());
                let (curve_cls, curve_val) = match m.yield_curve_2s10s_bps {
                    Some(bps) if bps > 0 => ("good", format!("+{bps} bps")),
                    Some(bps) if bps < 0 => ("bad", format!("−{} bps", bps.unsigned_abs())),
                    Some(_) => ("", "0 bps".to_string()),
                    None => ("", "—".to_string()),
                };
                let hy = m
                    .hy_spread_pct
                    .map(|v| format!("{v:.2}%"))
                    .unwrap_or_else(|| "—".to_string());
                let (vix_cls, vix_val) = match m.vix_level {
                    Some(v) if v >= 25.0 => ("bad", format!("{v:.1}")),
                    Some(v) if v >= 18.0 => ("amber", format!("{v:.1}")),
                    Some(v) => ("good", format!("{v:.1}")),
                    None => ("", "—".to_string()),
                };
                let dff = m
                    .fed_funds_pct
                    .map(|v| format!("{v:.2}%"))
                    .unwrap_or_else(|| "—".to_string());
                let regime_html = m
                    .regime_summary
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(r#"<p class="intel-summary">{}</p>"#, escape_html(s)))
                    .unwrap_or_default();
                let next_ev = if !m.upcoming_macro_events.is_empty() {
                    let joined = m
                        .upcoming_macro_events
                        .iter()
                        .take(3)
                        .map(|e| format!("<strong>{}</strong>", escape_html(e)))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    format!(r#"<div class="macro-next">Upcoming: {joined}</div>"#)
                } else {
                    m.next_macro_event
                        .as_deref()
                        .filter(|e| !e.trim().is_empty())
                        .map(|e| {
                            format!(
                                r#"<div class="macro-next">Next macro release: <strong>{}</strong></div>"#,
                                escape_html(e)
                            )
                        })
                        .unwrap_or_default()
                };
                let as_of = if m.as_of_date.trim().is_empty() {
                    String::new()
                } else {
                    format!(r#"<span class="num small">{}</span>"#, escape_html(&m.as_of_date))
                };
                let body = format!(
                    r#"  <div class="intel-card-head">
    <span class="intel-card-title"><span>FRED Macro</span></span>
    {as_of}
  </div>
  {regime_html}
  <div class="intel-kv-grid">
    <div class="intel-kv" style="--stagger:0"><small>10Y Treasury</small><strong class="num">{y10}</strong></div>
    <div class="intel-kv" style="--stagger:1"><small>2Y Treasury</small><strong class="num">{y2}</strong></div>
    <div class="intel-kv" style="--stagger:2"><small>2s10s Curve</small><strong class="num {curve_cls}">{curve_val}</strong></div>
    <div class="intel-kv" style="--stagger:3"><small>HY Credit Spread</small><strong class="num">{hy}</strong></div>
    <div class="intel-kv" style="--stagger:4"><small>CBOE VIX</small><strong class="num {vix_cls}">{vix_val}</strong></div>
    <div class="intel-kv" style="--stagger:5"><small>Fed Funds</small><strong class="num">{dff}</strong></div>
  </div>
  {next_ev}"#
                );
                let sig = format!("fred:resolved:{span_cls}:{body}");
                let html = format!(r#"<div class="intel-card{span_cls}{morph_cls}">{body}</div>"#);
                Some((html, sig, true))
            } else if is_fred_source_pending(&dossier.sources_pending) {
                let html = format!(
                    r#"<div class="intel-card{span_cls} is-pending gen-skeleton" aria-busy="true">
  <div class="skel-card-beam" aria-hidden="true"></div>
  <div class="intel-card-head">
    <span class="intel-card-title"><span>FRED Macro</span></span>
    <span class="micro-badge pending"><span class="live-dot"></span>Fetching…</span>
  </div>
  <div class="intel-kv-grid skel-grid" aria-hidden="true">
    <div class="intel-kv skel-kv"><small>10Y Treasury</small><span class="skel-line skel-shimmer" style="width:54%;height:14px"></span></div>
    <div class="intel-kv skel-kv"><small>2Y Treasury</small><span class="skel-line skel-shimmer" style="width:54%;height:14px"></span></div>
    <div class="intel-kv skel-kv"><small>2s10s Curve</small><span class="skel-line skel-shimmer" style="width:62%;height:14px"></span></div>
    <div class="intel-kv skel-kv"><small>HY Credit Spread</small><span class="skel-line skel-shimmer" style="width:52%;height:14px"></span></div>
  </div>
  <p class="intel-pending-note">Fetching Treasury yields, 2s10s curve &amp; HY spreads…</p>
</div>"#
                );
                let sig = format!("fred:pending:{span_cls}");
                Some((html, sig, false))
            } else {
                None
            }
        }
        "papers" => {
            if !dossier.papers.is_empty() {
                let rows: String = dossier
                    .papers
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let title_html = match p.url.as_deref().and_then(sanitize_https_url) {
                            Some(safe_url) => format!(
                                r#"<a class="intel-paper-link" href="{}" target="_blank" rel="noopener noreferrer">{} ↗</a>"#,
                                escape_html(safe_url),
                                escape_html(&p.title),
                            ),
                            None => format!(
                                r#"<span class="intel-paper-title">{}</span>"#,
                                escape_html(&p.title)
                            ),
                        };
                        let year_part = p.year.map(|y| format!("{y} · ")).unwrap_or_default();
                        let cite_label = if p.citations == 1 {
                            "1 citation".to_string()
                        } else {
                            format!("{} citations", format_u64_commas(u64::from(p.citations)))
                        };
                        let src_part = if p.source.trim().is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", escape_html(&p.source))
                        };
                        format!(
                            r#"<div class="paper-row" style="--stagger:{i}">
  {title_html}
  <span class="paper-meta num">{year_part}{cite_label}{src_part}</span>
</div>"#
                        )
                    })
                    .collect();
                let cnt = dossier.papers.len();
                let body = format!(
                    r#"  <div class="intel-card-head">
    <span class="intel-card-title"><span>Academic Research</span></span>
    <span class="num small">{cnt} paper{}</span>
  </div>
  <div class="paper-list">{rows}</div>"#,
                    if cnt == 1 { "" } else { "s" }
                );
                let sig = format!("papers:resolved:{body}");
                let html = format!(r#"<div class="intel-card full-span{morph_cls}">{body}</div>"#);
                Some((html, sig, true))
            } else if is_papers_source_pending(&dossier.sources_pending) {
                let html = r#"<div class="intel-card full-span is-pending gen-skeleton" aria-busy="true">
  <div class="skel-card-beam" aria-hidden="true"></div>
  <div class="intel-card-head">
    <span class="intel-card-title"><span>Academic Research</span></span>
    <span class="micro-badge pending"><span class="live-dot"></span>Fetching…</span>
  </div>
  <div class="skel-stack" aria-hidden="true">
    <div class="skel-paper-row">
      <span class="skel-line skel-shimmer" style="width:66%"></span>
      <span class="skel-pill skel-shimmer" style="width:92px"></span>
    </div>
    <div class="skel-paper-row">
      <span class="skel-line skel-shimmer" style="width:54%"></span>
      <span class="skel-pill skel-shimmer" style="width:80px"></span>
    </div>
  </div>
  <p class="intel-pending-note">Querying peer-reviewed catalyst &amp; factor literature…</p>
</div>"#
                    .to_string();
                let sig = "papers:pending".to_string();
                Some((html, sig, false))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Renders the live multi-source External Intelligence Dossier card (Grok X.com, Kalshi, Polymarket, FINRA, FRED, Papers).
#[cfg(test)]
pub(crate) fn build_intel_dossier_html(
    dossier: &ExternalIntelDossier,
    is_researching: bool,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> String {
    let mut non_full_visible = 0usize;
    for slot in ["x_grok", "prediction_markets", "finra", "fred"] {
        if build_intel_slot_card_html(slot, dossier, false, false, logokit_token, failed_logos)
            .is_some()
        {
            non_full_visible += 1;
        }
    }

    let mut slots_html = String::new();
    let mut visible_count = 0usize;
    for slot in INTEL_SLOT_KEYS {
        let full_span = slot == "papers" || non_full_visible == 1;
        if let Some((card_html, _, _)) =
            build_intel_slot_card_html(slot, dossier, false, full_span, logokit_token, failed_logos)
        {
            visible_count += 1;
            let wrap_cls = if full_span {
                "intel-slot full-span"
            } else {
                "intel-slot"
            };
            slots_html.push_str(&format!(
                r#"<div class="{wrap_cls}" data-intel-slot="{slot}">{card_html}</div>"#
            ));
        }
    }

    if visible_count == 0
        && dossier.sources_completed.is_empty()
        && dossier.sources_pending.is_empty()
        && !is_researching
    {
        return String::new();
    }

    let grid_body = if visible_count == 0 {
        r#"<div class="intel-empty"><span class="live-dot"></span>Initializing external intelligence fetch across Grok X.com, Kalshi, Polymarket, FINRA &amp; FRED…</div>"#
            .to_string()
    } else {
        slots_html
    };

    let mut chips_html = String::new();
    for src in &dossier.sources_completed {
        chips_html.push_str(&format!(
            r#"<span class="intel-chip done"><span class="intel-check" aria-hidden="true">✓</span>{}</span>"#,
            escape_html(display_intel_source_label(src)),
        ));
    }
    for src in &dossier.sources_pending {
        chips_html.push_str(&format!(
            r#"<span class="intel-chip pending"><span class="live-dot"></span>{} · Fetching…</span>"#,
            escape_html(display_intel_source_label(src)),
        ));
    }

    format!(
        r#"<details class="intel-dossier" open>
  <summary class="intel-head">
    <span class="intel-title">External Intelligence Dossier</span>
    <span class="intel-chips">{chips_html}</span>
  </summary>
  <div class="intel-grid">{grid_body}</div>
</details>"#
    )
}

/// Computes the live Tier 1 Researcher thinking stage label and pill while `Researching`.
pub(crate) fn researcher_thinking_stage(opp: &Opportunity) -> (&'static str, String) {
    if let Some(dossier) = opp.intel.as_ref()
        && !dossier.sources_pending.is_empty()
    {
        let done = dossier.sources_completed.len();
        let total = done + dossier.sources_pending.len();
        (
            "Waiting for external dossier…",
            format!("{done}/{total} sources ready"),
        )
    } else {
        (
            "Synthesizing dossier & authoring swing envelope…",
            "Active reasoning".to_string(),
        )
    }
}

/// Renders the Tier 1 Researcher Live Reasoning Surface while `Researching` and `swing_plan` is pending.
pub(crate) fn build_researcher_thinking_html(
    opp: &Opportunity,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> String {
    let model_logo = brand_logo_html("anthropic.com", "Anthropic", logokit_token, failed_logos);
    let (stage_text, stage_pill) = researcher_thinking_stage(opp);
    format!(
        r#"<section class="researcher-thinking gen-card-enter" data-phase="pending" aria-label="Tier 1 Researcher Live Reasoning" aria-busy="true">
  <div class="researcher-scan-bar" aria-hidden="true"></div>
  <div class="swing-head">
    <div class="swing-identity">
      {model_logo}
      <strong>Tier 1 Researcher</strong>
      <code class="mono swing-model">anthropic/claude-sonnet-5.5</code>
    </div>
    <div class="swing-badges">
      <span class="micro-badge pending" data-researcher-pill="1"><span class="live-dot"></span>{}</span>
    </div>
  </div>
  <div class="researcher-thinking-body">
    <p class="researcher-stage-line" data-researcher-stage="1"><span class="live-dot"></span>{}</p>
    <div class="skel-stack" aria-hidden="true">
      <span class="skel-line skel-shimmer" style="width:94%;height:12px"></span>
      <span class="skel-line skel-shimmer" style="width:82%;height:12px"></span>
      <span class="skel-line skel-shimmer" style="width:58%;height:11px"></span>
    </div>
  </div>
  <div class="swing-params" aria-hidden="true">
    <div class="swing-param skel-param">
      <small>Entry Limit</small>
      <span class="skel-line skel-shimmer" style="width:64%;height:15px"></span>
      <span class="skel-line skel-shimmer" style="width:76%;height:9px"></span>
    </div>
    <div class="swing-param skel-param">
      <small>Structural Stop</small>
      <span class="skel-line skel-shimmer" style="width:62%;height:15px"></span>
      <span class="skel-line skel-shimmer" style="width:72%;height:9px"></span>
    </div>
    <div class="swing-param skel-param">
      <small>Target 1 Trim</small>
      <span class="skel-line skel-shimmer" style="width:60%;height:15px"></span>
      <span class="skel-line skel-shimmer" style="width:70%;height:9px"></span>
    </div>
    <div class="swing-param skel-param">
      <small>Trailing Stop</small>
      <span class="skel-line skel-shimmer" style="width:58%;height:15px"></span>
      <span class="skel-line skel-shimmer" style="width:68%;height:9px"></span>
    </div>
  </div>
</section>"#,
        escape_html(&stage_pill),
        escape_html(stage_text),
    )
}

/// Renders the refined Researcher Passed — Daily Slot Preserved insight card when Tier 1 Researcher
/// filters out a setup before OpenRouter committee voting.
pub(crate) fn build_researcher_passed_html(
    opp: &Opportunity,
    reveal: bool,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> String {
    let model_logo = brand_logo_html("anthropic.com", "Anthropic", logokit_token, failed_logos);
    let researcher_ev = opp
        .timeline
        .iter()
        .rev()
        .find(|ev| ev.actor == TimelineActor::Researcher);

    let pass_reason = researcher_ev
        .map(|ev| ev.detail.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let s = opp.tally.deterministic_summary.trim();
            if s.is_empty() { None } else { Some(s) }
        })
        .unwrap_or("Setup did not clear Tier 1 Researcher selectivity criteria; daily swing slot preserved.");

    let meta_badge = researcher_ev
        .map(|ev| ev.label.trim())
        .filter(|s| !s.is_empty())
        .map(|lbl| format!(r#"<span class="small num">{}</span>"#, escape_html(lbl)))
        .unwrap_or_default();

    let reveal_cls = if reveal { " gen-reveal" } else { "" };
    format!(
        r#"<section class="researcher-passed{reveal_cls}" data-phase="passed" aria-label="Tier 1 Researcher Passed">
  <div class="swing-head">
    <div class="swing-identity">
      {model_logo}
      <strong>Researcher Passed — Daily Slot Preserved</strong>
    </div>
    <div class="swing-badges">
      {meta_badge}
      <span class="micro-badge passed-badge">Daily Slot Preserved</span>
    </div>
  </div>
  <div class="swing-body">
    <p class="swing-thesis">{}</p>
    <p class="swing-rationale">Filtered prior to the OpenRouter committee vote to preserve today&apos;s 0–5 high-conviction swing trade budget.</p>
  </div>
</section>"#,
        escape_html(pass_reason),
    )
}

/// Renders the Tier 1 Researcher LLM Thesis & Swing Envelope card right above the OpenRouter Decision Panel ballots.
pub(crate) fn build_swing_envelope_html(
    opp: &Opportunity,
    plan: &SwingPlan,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> String {
    build_swing_envelope_html_with_reveal(opp, plan, false, logokit_token, failed_logos)
}

pub(crate) fn build_swing_envelope_html_with_reveal(
    opp: &Opportunity,
    plan: &SwingPlan,
    reveal: bool,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> String {
    let model_logo = voter_brand_domain("", &plan.researcher_model)
        .map(|domain| brand_logo_html(domain, &plan.researcher_model, logokit_token, failed_logos))
        .unwrap_or_default();

    let conviction_pct = if plan.conviction_score <= 1.0 {
        (plan.conviction_score * 100.0).clamp(0.0, 100.0)
    } else {
        plan.conviction_score.clamp(0.0, 100.0)
    };
    let (conv_cls, conv_bar_cls) = if conviction_pct >= 70.0 {
        ("swing-conv-pill num high", "high")
    } else {
        ("swing-conv-pill num mid", "mid")
    };

    let horizon_label = match plan.horizon_days {
        0 => plan.horizon_tier.label().to_string(),
        1 => format!("{} · 1 trading day", plan.horizon_tier.label()),
        days => format!("{} · {days} trading days", plan.horizon_tier.label()),
    };

    let segment_badge = if plan.segment.trim().is_empty() {
        String::new()
    } else {
        format!(
            r#"<span class="swing-seg-badge">{}</span>"#,
            escape_html(&plan.segment)
        )
    };

    let entry_f = opp.proposal.limit_price.as_f64();
    let stop_f = opp.proposal.stop_price.as_f64();
    let stop_sub = if entry_f > 0.0 {
        let diff_pct = ((stop_f - entry_f) / entry_f) * 100.0;
        if diff_pct < -0.05 {
            format!("−{:.1}% below entry", diff_pct.abs())
        } else if diff_pct > 0.05 {
            format!("+{diff_pct:.1}% above entry")
        } else {
            "At entry".to_string()
        }
    } else {
        "Structural invalidation".to_string()
    };

    let tp_val = plan
        .take_profit_price
        .map(|m| m.format_usd())
        .unwrap_or_else(|| "—".to_string());
    let tp_sub = match (plan.take_profit_price, plan.trim_fraction_pct) {
        (Some(tp), Some(trim)) if entry_f > 0.0 => {
            let gain_pct = if opp.side.is_short() {
                ((entry_f - tp.as_f64()) / entry_f) * 100.0
            } else {
                ((tp.as_f64() - entry_f) / entry_f) * 100.0
            };
            format!("+{:.1}% · Trim {trim}%", gain_pct.max(0.0))
        }
        (Some(_), Some(trim)) => format!("Trim {trim}%"),
        (Some(_), None) => "Target 1".to_string(),
        (None, Some(trim)) => format!("Trim {trim}%"),
        (None, None) => "Unbounded target".to_string(),
    };

    let (trail_val, trail_sub) = match (
        plan.trailing_stop_trigger_pct,
        plan.trailing_stop_distance_pct,
    ) {
        (Some(trig), Some(dist)) => (format!("+{trig:.1}% arm"), format!("Trails {dist:.1}%")),
        (Some(trig), None) => (format!("+{trig:.1}% arm"), "Trailing armed".to_string()),
        (None, Some(dist)) => (format!("{dist:.1}% trail"), "Active trailing stop".to_string()),
        (None, None) => ("—".to_string(), "Fixed structural stop".to_string()),
    };

    let rationale_html = if plan.entry_rationale.trim().is_empty() {
        String::new()
    } else {
        format!(
            r#"<p class="swing-rationale"><strong>Entry rationale:</strong> {}</p>"#,
            escape_html(&plan.entry_rationale)
        )
    };

    let reveal_cls = if reveal { " gen-reveal" } else { "" };

    format!(
        r#"<section class="swing-envelope{reveal_cls}" data-phase="envelope" aria-label="Tier 1 Researcher LLM Thesis and Swing Envelope">
  <div class="swing-head">
    <div class="swing-identity">
      {model_logo}
      <strong>Tier 1 Researcher</strong>
      <code class="mono swing-model">{}</code>
    </div>
    <div class="swing-badges">
      {segment_badge}
      <span class="{conv_cls}">Conviction <b>{conviction_pct:.0}%</b></span>
      <span class="swing-horizon-pill">{}</span>
    </div>
  </div>
  <div class="conv-meter-row">
    <span class="conv-meter-label">Conviction gauge</span>
    <div class="conv-meter" role="meter" aria-label="Researcher conviction score" aria-valuemin="0" aria-valuemax="100" aria-valuenow="{conviction_pct:.0}">
      <span class="conv-meter-fill {conv_bar_cls}" style="width:{conviction_pct:.1}%"></span>
    </div>
    <strong class="conv-meter-val num">{conviction_pct:.0}%</strong>
  </div>
  <div class="swing-body">
    <p class="swing-thesis">{}</p>
    {rationale_html}
  </div>
  <div class="swing-params">
    <div class="swing-param" style="--stagger:0">
      <small>Entry Limit</small>
      <strong class="num">{}</strong>
      <span class="swing-sub">{} · {} sh</span>
    </div>
    <div class="swing-param" style="--stagger:1">
      <small>Structural Stop</small>
      <strong class="num bad">{}</strong>
      <span class="swing-sub num">{stop_sub}</span>
    </div>
    <div class="swing-param" style="--stagger:2">
      <small>Target 1 Trim</small>
      <strong class="num good">{tp_val}</strong>
      <span class="swing-sub num">{tp_sub}</span>
    </div>
    <div class="swing-param" style="--stagger:3">
      <small>Trailing Stop</small>
      <strong class="num">{trail_val}</strong>
      <span class="swing-sub num">{trail_sub}</span>
    </div>
  </div>
</section>"#,
        escape_html(&plan.researcher_model),
        escape_html(&horizon_label),
        escape_html(&plan.researcher_thesis),
        opp.proposal.limit_price.format_usd(),
        escape_html(opp.side.label()),
        opp.proposal.requested_qty,
        opp.proposal.stop_price.format_usd(),
    )
}

/// Builds the live segmented Consensus Progress Bar rendered inside `#slot-committee-head`.
pub(crate) fn build_consensus_meter_html(opp: &Opportunity) -> String {
    let panel_size = opp.tally.panel_size.max(opp.ballots.len());
    if panel_size == 0 {
        return String::new();
    }
    let required_yes = opp.tally.required_yes.max((panel_size / 2) + 1);
    let mut segs = String::new();
    if opp.ballots.is_empty() {
        for i in 0..panel_size {
            let cls = if opp.status == OpportunityStatus::Researching {
                "cons-seg waiting"
            } else {
                "cons-seg abstain"
            };
            segs.push_str(&format!(
                r#"<span class="{cls}" style="--stagger:{i}" title="Core voter {}"></span>"#,
                i + 1
            ));
        }
    } else {
        for (i, b) in opp.ballots.iter().enumerate() {
            let cls = if b.vote.is_pending() {
                "cons-seg pending"
            } else if b.vote.is_yes() {
                "cons-seg yes"
            } else if b.vote.is_no() {
                "cons-seg no"
            } else {
                "cons-seg abstain"
            };
            segs.push_str(&format!(
                r#"<span class="{cls}" style="--stagger:{i}" title="{}: {}"></span>"#,
                escape_html(&b.display_name),
                escape_html(b.vote.label()),
            ));
        }
    }

    let badge = if opp.status == OpportunityStatus::Researching {
        r#"<span class="cons-lock-badge waiting num">Awaiting dossier</span>"#.to_string()
    } else if opp.status == OpportunityStatus::Passed
        && opp.ballots.is_empty()
        && opp.proposal.swing_plan.is_none()
    {
        r#"<span class="cons-lock-badge waiting num">Skipped · Researcher passed</span>"#.to_string()
    } else {
        match opp.tally.outcome {
            cream_core::ballot::ConsensusOutcome::Approved => format!(
                r#"<span class="cons-lock-badge approved num">{required_yes}-of-{panel_size} LOCKED</span>"#
            ),
            cream_core::ballot::ConsensusOutcome::Rejected => format!(
                r#"<span class="cons-lock-badge rejected num">DECLINED · {}/{panel_size}</span>"#,
                opp.tally.yes_count
            ),
            cream_core::ballot::ConsensusOutcome::Pending => {
                let received = opp.ballots.iter().filter(|b| !b.vote.is_pending()).count();
                format!(
                    r#"<span class="cons-lock-badge voting num">{received}/{panel_size} responded</span>"#
                )
            }
            cream_core::ballot::ConsensusOutcome::NoMajority
            | cream_core::ballot::ConsensusOutcome::Expired => format!(
                r#"<span class="cons-lock-badge waiting num">NO MAJORITY · {}/{panel_size}</span>"#,
                opp.tally.yes_count
            ),
        }
    };

    format!(
        r#"<div class="consensus-meter-bar" role="status" aria-label="Committee consensus progress">
  <div class="consensus-meter" aria-hidden="true">{segs}</div>
  {badge}
</div>"#
    )
}

/// Renders the persistent live Alpaca SIP ticker strip & full scanner board (when no case is open yet).
/// Uses surgical in-place DOM patching at 2Hz so CSS progress transitions run smoothly, pulsing badges
/// never restart, LogoKit logos never flash, and price changes pulse with `tick-up` / `tick-down`.
pub fn render_tape_ticker(doc: &Document, state: &mut AppState) {
    let Some(bar) = html_by_id(doc, "live-tape-bar") else {
        return;
    };
    if state.tape_ticker.is_none() {
        bar.set_hidden(true);
        return;
    }
    bar.set_hidden(false);

    if bar.get_attribute("data-tape-mounted").as_deref() != Some("1") {
        bar.set_inner_html(
            r#"<div class="tape-head">
  <div class="row wrap">
    <span id="tape-badge-slot"></span>
    <strong id="tape-clock" class="num"></strong>
    <span id="tape-cap-slot"></span>
    <span id="tape-meta" class="num small" style="color:var(--quiet);"></span>
  </div>
  <div class="tape-progress" aria-label="Replay progress"><span id="tape-progress-fill" style="width:0%"></span></div>
</div>
<div id="tape-strip" class="tape-strip"></div>"#,
        );
        let _ = bar.set_attribute("data-tape-mounted", "1");
    }

    let has_selected_opp = state.selected_opportunity().is_some();
    let AppState {
        tape_ticker,
        session_probe,
        failed_logos,
        motion,
        ..
    } = state;
    let Some(tape) = tape_ticker.as_ref() else {
        return;
    };

    let pct = if tape.duration_secs > 0 {
        ((tape.elapsed_secs as f64 / tape.duration_secs as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let mins = tape.elapsed_secs / 60;
    let secs = tape.elapsed_secs % 60;
    let tot_m = tape.duration_secs / 60;
    let tot_s = tape.duration_secs % 60;

    if let Some(badge_slot) = by_id(doc, "tape-badge-slot") {
        let badge_html = if tape.finished {
            r#"<span class="tape-badge done">TAPE COMPLETE</span>"#
        } else {
            r#"<span class="tape-badge live"><span class="live-dot"></span>LIVE SIP TAPE 1:1</span>"#
        };
        patch_slot_html(&badge_slot, badge_html, if tape.finished { "done" } else { "live" });
    }

    if let Some(clock_el) = by_id(doc, "tape-clock") {
        let txt = format!("{} · {} ET", tape.tape_date, tape.tape_time_et);
        if clock_el.text_content().as_deref() != Some(txt.as_str()) {
            clock_el.set_text_content(Some(&txt));
        }
    }

    if let Some(cap_slot) = by_id(doc, "tape-cap-slot") {
        let cap_html = trade_cap_pill_html(tape.trades_today, tape.max_trades_per_day);
        let sig_src = format!("{}:{}", tape.trades_today, tape.max_trades_per_day);
        patch_slot_html(&cap_slot, &cap_html, &sig_src);
    }

    if let Some(meta_el) = by_id(doc, "tape-meta") {
        let txt = format!(
            "Elapsed {mins:02}:{secs:02} / {tot_m:02}:{tot_s:02} · {} SIP events · {} headlines",
            tape.events_processed, tape.news_processed
        );
        if meta_el.text_content().as_deref() != Some(txt.as_str()) {
            meta_el.set_text_content(Some(&txt));
        }
    }

    if let Some(fill_el) = html_by_id(doc, "tape-progress-fill") {
        let _ = fill_el.style().set_property("width", &format!("{pct:.1}%"));
    }

    let mut tick_dirs: HashMap<String, TickDirection> = HashMap::with_capacity(tape.tickers.len());
    for t in &tape.tickers {
        let dir = motion.record_tape_price(&t.symbol, money_to_ticks(t.last_price));
        tick_dirs.insert(t.symbol.clone(), dir);
    }

    if let Some(strip) = by_id(doc, "tape-strip") {
        let desired_syms: HashSet<&str> = tape.tickers.iter().map(|t| t.symbol.as_str()).collect();
        for child in direct_element_children(&strip) {
            if !child
                .get_attribute("data-sym")
                .as_deref()
                .is_some_and(|s| desired_syms.contains(s))
            {
                child.remove();
            }
        }

        for t in &tape.tickers {
            let px_str = t.last_price.format_usd();
            let mv_str = cream_core::money::Bps(t.session_move_bps).format_pct();
            let mv_cls = bps_polarity(t.session_move_bps);
            let turn_str = format!("{:.1}×", t.turnover_multiple);
            let (st_cls, st_inner) = tape_chip_state_badge(&t.state_label);
            let dir = tick_dirs.get(&t.symbol).copied().unwrap_or(TickDirection::Flat);

            if let Some(chip) = find_child_by_attr(&strip, "data-sym", &t.symbol) {
                if let Ok(Some(px_el)) = chip.query_selector(".tape-px") {
                    if px_el.text_content().as_deref() != Some(px_str.as_str()) {
                        px_el.set_text_content(Some(&px_str));
                    }
                    flash_tick_class(&px_el, dir);
                }
                if let Ok(Some(mv_el)) = chip.query_selector(".tape-mv") {
                    if mv_el.text_content().as_deref() != Some(mv_str.as_str()) {
                        mv_el.set_text_content(Some(&mv_str));
                    }
                    set_polarity_classes(&mv_el, mv_cls);
                    flash_tick_class(&mv_el, dir);
                }
                if let Ok(Some(turn_el)) = chip.query_selector(".tape-turn")
                    && turn_el.text_content().as_deref() != Some(turn_str.as_str())
                {
                    turn_el.set_text_content(Some(&turn_str));
                }
                if let Ok(Some(st_el)) = chip.query_selector("[data-tape-state]")
                    && st_el.get_attribute("data-state-sig").as_deref()
                        != Some(t.state_label.as_str())
                {
                    let _ = st_el.set_attribute("class", st_cls);
                    st_el.set_inner_html(&st_inner);
                    let _ = st_el.set_attribute("data-state-sig", &t.state_label);
                }
            } else {
                let chip_html = format!(
                    r#"<div class="tape-chip" data-sym="{}">
  <strong>{}</strong>
  <span class="num tape-px">{px_str}</span>
  <span class="num tape-mv {mv_cls}">{mv_str}</span>
  <span class="num small tape-turn" title="60s turnover multiple">{turn_str}</span>
  <span class="{st_cls}" data-tape-state="1" data-state-sig="{}">{st_inner}</span>
</div>"#,
                    escape_html(&t.symbol),
                    escape_html(&t.symbol),
                    escape_html(&t.state_label),
                );
                let _ = strip.insert_adjacent_html("beforeend", &chip_html);
            }
        }
    }

    // If no opportunity has triggered yet, surgically patch the full-screen live SIP scanner board in `#intro`!
    if !has_selected_opp && let Some(board) = by_id(doc, "live-scanner-board") {
        patch_scanner_board_rows(
            &board,
            tape,
            &tick_dirs,
            session_probe.logokit_token.as_deref(),
            failed_logos,
        );
    }
}

fn patch_scanner_board_rows(
    board: &Element,
    tape: &crate::state::TapeTickerState,
    tick_dirs: &HashMap<String, TickDirection>,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let desired_syms: HashSet<&str> = tape.tickers.iter().map(|t| t.symbol.as_str()).collect();
    for child in direct_element_children(board) {
        if !child
            .get_attribute("data-sym")
            .as_deref()
            .is_some_and(|s| desired_syms.contains(s))
        {
            child.remove();
        }
    }

    for t in &tape.tickers {
        let px_str = t.last_price.format_usd();
        let mv_str = cream_core::money::Bps(t.session_move_bps).format_pct();
        let mv_cls = bps_polarity(t.session_move_bps);
        let spread_str = format!("{} bps", t.spread_bps);
        let turn_str = format!("{:.1}×", t.turnover_multiple);
        let heat_pct = ((t.turnover_multiple / 5.0) * 100.0).clamp(4.0, 100.0);
        let (st_cls, st_inner) = tape_chip_state_badge(&t.state_label);
        let dir = tick_dirs.get(&t.symbol).copied().unwrap_or(TickDirection::Flat);

        if let Some(row) = find_child_by_attr(board, "data-sym", &t.symbol) {
            if let Ok(Some(px_el)) = row.query_selector("[data-scan-px]") {
                if px_el.text_content().as_deref() != Some(px_str.as_str()) {
                    px_el.set_text_content(Some(&px_str));
                }
                flash_tick_class(&px_el, dir);
            }
            if let Ok(Some(mv_el)) = row.query_selector("[data-scan-mv]") {
                if mv_el.text_content().as_deref() != Some(mv_str.as_str()) {
                    mv_el.set_text_content(Some(&mv_str));
                }
                set_polarity_classes(&mv_el, mv_cls);
                flash_tick_class(&mv_el, dir);
            }
            if let Ok(Some(sp_el)) = row.query_selector("[data-scan-spread]")
                && sp_el.text_content().as_deref() != Some(spread_str.as_str())
            {
                sp_el.set_text_content(Some(&spread_str));
            }
            if let Ok(Some(tr_el)) = row.query_selector("[data-scan-turn]")
                && tr_el.text_content().as_deref() != Some(turn_str.as_str())
            {
                tr_el.set_text_content(Some(&turn_str));
            }
            if let Ok(Some(bar_el)) = row.query_selector("[data-scan-heat]")
                && let Some(he) = bar_el.dyn_ref::<HtmlElement>()
            {
                let _ = he.style().set_property("width", &format!("{heat_pct:.0}%"));
            }
            if let Ok(Some(st_el)) = row.query_selector("[data-scan-state]")
                && st_el.get_attribute("data-state-sig").as_deref() != Some(t.state_label.as_str())
            {
                let _ = st_el.set_attribute("class", st_cls);
                st_el.set_inner_html(&st_inner);
                let _ = st_el.set_attribute("data-state-sig", &t.state_label);
            }
        } else {
            let row_html = format!(
                r#"<div class="scan-row" data-sym="{}">
  <div class="scan-sym">{}<div><strong>{}</strong><small>{}</small></div></div>
  <div class="num" data-scan-px="1">{px_str}</div>
  <div class="num {mv_cls}" data-scan-mv="1">{mv_str}</div>
  <div class="num small" data-scan-spread="1">{spread_str}</div>
  <div class="scan-turn">
    <span class="num small" data-scan-turn="1">{turn_str}</span>
    <span class="heat-bar"><i data-scan-heat="1" style="width:{heat_pct:.0}%"></i></span>
  </div>
  <div style="text-align:right;"><span class="{st_cls}" data-scan-state="1" data-state-sig="{}">{st_inner}</span></div>
</div>"#,
                escape_html(&t.symbol),
                symbol_avatar_html(&t.symbol, "sm", logokit_token, failed_logos),
                escape_html(&t.symbol),
                escape_html(&t.sector),
                escape_html(&t.state_label),
            );
            let _ = board.insert_adjacent_html("beforeend", &row_html);
        }
    }
}

fn patch_slot_option_bar(doc: &Document, opp: &Opportunity) {
    let Some(slot) = by_id(doc, "slot-option-bar") else {
        return;
    };
    let html = match &opp.instrument {
        Instrument::Option(c) => format!(
            r#"<div class="option-contract-bar">
  <span>Contract <strong>{}</strong></span>
  <span>OCC <code class="mono">{}</code></span>
  <span>Expiry <strong class="num">{}</strong></span>
  <span>Strike <strong class="num">{}</strong></span>
  <span>Multiplier <strong class="num">{}×</strong></span>
</div>"#,
            escape_html(&c.underlying),
            escape_html(&c.occ_symbol),
            escape_html(&c.expiry),
            c.strike.format_usd(),
            c.multiplier,
        ),
        Instrument::Equity { .. } => String::new(),
    };
    patch_slot_html(&slot, &html, &html);
}

fn patch_slot_intel_dossier(
    doc: &Document,
    opp: &Opportunity,
    motion: &mut crate::state::StreamMotionState,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let Some(slot) = by_id(doc, "slot-intel-dossier") else {
        return;
    };
    let Some(dossier) = opp.intel.as_ref() else {
        if slot.first_element_child().is_some() {
            slot.set_inner_html("");
        }
        return;
    };

    let is_researching = opp.status == OpportunityStatus::Researching;
    let mut non_full_visible = 0usize;
    let mut any_slot_visible = false;
    for key in ["x_grok", "prediction_markets", "finra", "fred"] {
        if build_intel_slot_card_html(key, dossier, false, false, logokit_token, failed_logos)
            .is_some()
        {
            non_full_visible += 1;
            any_slot_visible = true;
        }
    }
    if build_intel_slot_card_html("papers", dossier, false, true, logokit_token, failed_logos)
        .is_some()
    {
        any_slot_visible = true;
    }

    if !any_slot_visible
        && dossier.sources_completed.is_empty()
        && dossier.sources_pending.is_empty()
        && !is_researching
    {
        if slot.first_element_child().is_some() {
            slot.set_inner_html("");
        }
        return;
    }

    // Mount `<details class="intel-dossier" open>` ONCE per case so user collapse state is preserved!
    if slot
        .query_selector(r#"details.intel-dossier[data-dossier-mounted="1"]"#)
        .ok()
        .flatten()
        .is_none()
    {
        slot.set_inner_html(
            r#"<details class="intel-dossier" open data-dossier-mounted="1">
  <summary class="intel-head">
    <span class="intel-title">External Intelligence Dossier</span>
    <span class="intel-chips" data-intel-chips="1"></span>
  </summary>
  <div class="intel-grid">
    <div class="intel-empty" data-intel-init="1" hidden><span class="live-dot"></span>Initializing external intelligence fetch across Grok X.com, Kalshi, Polymarket, FINRA &amp; FRED…</div>
    <div class="intel-slot" data-intel-slot="x_grok" hidden></div>
    <div class="intel-slot" data-intel-slot="prediction_markets" hidden></div>
    <div class="intel-slot" data-intel-slot="finra" hidden></div>
    <div class="intel-slot" data-intel-slot="fred" hidden></div>
    <div class="intel-slot full-span" data-intel-slot="papers" hidden></div>
  </div>
</details>"#,
        );
    }

    // Reconcile header source chips in-place (preserving position & popping only newly completed chips)
    if let Ok(Some(chips_el)) = slot.query_selector(r#"[data-intel-chips="1"]"#) {
        let mut desired: Vec<(&str, bool)> = Vec::new();
        for src in &dossier.sources_completed {
            let lbl = display_intel_source_label(src);
            if !desired.iter().any(|(k, _)| *k == lbl) {
                desired.push((lbl, true));
            }
        }
        for src in &dossier.sources_pending {
            let lbl = display_intel_source_label(src);
            if !desired.iter().any(|(k, _)| *k == lbl) {
                desired.push((lbl, false));
            }
        }
        let desired_keys: HashSet<&str> = desired.iter().map(|(k, _)| *k).collect();
        for child in direct_element_children(&chips_el) {
            if !child
                .get_attribute("data-chip-key")
                .as_deref()
                .is_some_and(|k| desired_keys.contains(k))
            {
                child.remove();
            }
        }
        for (lbl, is_done) in desired {
            let state_str = if is_done { "done" } else { "pending" };
            if let Some(chip) = find_child_by_attr(&chips_el, "data-chip-key", lbl) {
                let prev_state = chip.get_attribute("data-chip-state");
                if prev_state.as_deref() != Some(state_str) {
                    let _ = chip.set_attribute("data-chip-state", state_str);
                    if is_done {
                        let _ = chip.set_attribute("class", "intel-chip done gen-chip-pop");
                        chip.set_inner_html(&format!(
                            r#"<span class="intel-check" aria-hidden="true">✓</span>{}"#,
                            escape_html(lbl)
                        ));
                    } else {
                        let _ = chip.set_attribute("class", "intel-chip pending");
                        chip.set_inner_html(&format!(
                            r#"<span class="live-dot"></span>{} · Fetching…"#,
                            escape_html(lbl)
                        ));
                    }
                }
            } else {
                let html = if is_done {
                    format!(
                        r#"<span class="intel-chip done" data-chip-key="{}" data-chip-state="done"><span class="intel-check" aria-hidden="true">✓</span>{}</span>"#,
                        escape_html(lbl),
                        escape_html(lbl),
                    )
                } else {
                    format!(
                        r#"<span class="intel-chip pending" data-chip-key="{}" data-chip-state="pending"><span class="live-dot"></span>{} · Fetching…</span>"#,
                        escape_html(lbl),
                        escape_html(lbl),
                    )
                };
                let _ = chips_el.insert_adjacent_html("beforeend", &html);
            }
        }
    }

    // Show initializer note only when all 5 slots are currently absent
    if let Ok(Some(init_el)) = slot.query_selector(r#"[data-intel-init="1"]"#)
        && let Some(he) = init_el.dyn_ref::<HtmlElement>()
    {
        he.set_hidden(any_slot_visible);
    }

    // Surgically reconcile each of the 5 keyed intel slots
    if let Ok(Some(grid)) = slot.query_selector(".intel-grid") {
        for key in INTEL_SLOT_KEYS {
            let Some(slot_el) = find_child_by_attr(&grid, "data-intel-slot", key) else {
                continue;
            };
            let full_span = key == "papers" || non_full_visible == 1;
            let resolved_now = intel_slot_is_resolved(dossier, key);
            let just_resolved = resolved_now && motion.mark_intel_resolved(&opp.id, key);

            if let Some((card_html, sig_src, _)) = build_intel_slot_card_html(
                key,
                dossier,
                just_resolved,
                full_span,
                logokit_token,
                failed_logos,
            ) {
                if let Some(he) = slot_el.dyn_ref::<HtmlElement>() {
                    he.set_hidden(false);
                }
                let _ = slot_el
                    .class_list()
                    .toggle_with_force("full-span", full_span);
                patch_slot_html(&slot_el, &card_html, &sig_src);
            } else {
                if let Some(he) = slot_el.dyn_ref::<HtmlElement>() {
                    he.set_hidden(true);
                }
                if slot_el.first_element_child().is_some() {
                    slot_el.set_inner_html("");
                    let _ = slot_el.remove_attribute("data-sig");
                }
            }
        }
    }
}

fn patch_slot_researcher(
    doc: &Document,
    opp: &Opportunity,
    motion: &mut crate::state::StreamMotionState,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let Some(slot) = by_id(doc, "slot-researcher") else {
        return;
    };
    let phase = researcher_phase(opp);
    let just_revealed = motion.update_researcher_phase(&opp.id, phase);

    match phase {
        "pending" => {
            let (stage_text, stage_pill) = researcher_thinking_stage(opp);
            if slot
                .query_selector(r#"section.researcher-thinking[data-phase="pending"]"#)
                .ok()
                .flatten()
                .is_some()
            {
                // Update stage label & counter pill in place so scan bar & shimmer never stutter!
                if let Ok(Some(st_el)) = slot.query_selector(r#"[data-researcher-stage="1"]"#) {
                    let expected = format!(
                        r#"<span class="live-dot"></span>{}"#,
                        escape_html(stage_text)
                    );
                    if st_el.get_attribute("data-stage-txt").as_deref() != Some(stage_text) {
                        st_el.set_inner_html(&expected);
                        let _ = st_el.set_attribute("data-stage-txt", stage_text);
                    }
                }
                if let Ok(Some(pill_el)) = slot.query_selector(r#"[data-researcher-pill="1"]"#)
                    && pill_el.get_attribute("data-pill-txt").as_deref()
                        != Some(stage_pill.as_str())
                {
                    pill_el.set_inner_html(&format!(
                        r#"<span class="live-dot"></span>{}"#,
                        escape_html(&stage_pill)
                    ));
                    let _ = pill_el.set_attribute("data-pill-txt", &stage_pill);
                }
            } else {
                let html = build_researcher_thinking_html(opp, logokit_token, failed_logos);
                let _ = slot.set_attribute("data-sig", "pending");
                slot.set_inner_html(&html);
            }
        }
        "envelope" => {
            if let Some(plan) = opp.proposal.swing_plan.as_ref() {
                let sig_src = build_swing_envelope_html(opp, plan, logokit_token, failed_logos);
                let html = if just_revealed {
                    build_swing_envelope_html_with_reveal(
                        opp,
                        plan,
                        true,
                        logokit_token,
                        failed_logos,
                    )
                } else {
                    sig_src.clone()
                };
                patch_slot_html(&slot, &html, &sig_src);
            }
        }
        "passed" => {
            let sig_src = build_researcher_passed_html(opp, false, logokit_token, failed_logos);
            let html = if just_revealed {
                build_researcher_passed_html(opp, true, logokit_token, failed_logos)
            } else {
                sig_src.clone()
            };
            patch_slot_html(&slot, &html, &sig_src);
        }
        _ => {
            if slot.first_element_child().is_some() {
                slot.set_inner_html("");
                let _ = slot.remove_attribute("data-sig");
            }
        }
    }
}

fn patch_slot_committee_head(
    doc: &Document,
    opp: &Opportunity,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let Some(slot) = by_id(doc, "slot-committee-head") else {
        return;
    };
    let verdict_heading = if opp.status == OpportunityStatus::Researching {
        r#"<span class="live-dot"></span> Gathering external intel &amp; synthesizing thesis…"#
            .to_string()
    } else if opp.status == OpportunityStatus::Passed
        && opp.ballots.is_empty()
        && opp.proposal.swing_plan.is_none()
    {
        "Committee vote skipped".to_string()
    } else if opp.tally.outcome == cream_core::ballot::ConsensusOutcome::Pending {
        let received = opp.ballots.iter().filter(|b| !b.vote.is_pending()).count();
        format!(
            r#"<span class="live-dot"></span> Calling OpenRouter live ({received} of {} responded)"#,
            opp.tally.panel_size
        )
    } else {
        format!("{} of {} voted yes", opp.tally.yes_count, opp.tally.panel_size)
    };

    let conditions_text = if let Some(plan) = opp.proposal.swing_plan.as_ref() {
        let horizon_txt = if plan.horizon_days > 0 {
            format!("Horizon: {}d ({})", plan.horizon_days, plan.horizon_tier.label())
        } else {
            format!("Horizon: {}", plan.horizon_tier.label())
        };
        format!(
            "Swing proposal at {} ET · {horizon_txt}. Each model received the same {} evidence items. {}",
            opp.detected_et,
            opp.evidence.len(),
            opp.tally.deterministic_summary,
        )
    } else {
        format!(
            "One proposal at {}.020 ET. Each model received the same {} evidence items. {}",
            opp.detected_et,
            opp.evidence.len(),
            opp.tally.deterministic_summary,
        )
    };

    let ev_hint = if opp.evidence.is_empty() {
        "Expand any ballot for model receipt".to_string()
    } else {
        format!(
            "Expand any ballot for linked evidence (E1–E{})",
            opp.evidence.len()
        )
    };

    let or_logo = brand_logo_html(
        "openrouter.ai",
        "OpenRouter",
        logokit_token,
        failed_logos,
    );
    let meter_html = build_consensus_meter_html(opp);

    let html = format!(
        r#"<div class="spread wrap">
  <h2 class="verdict-live-heading">{verdict_heading}</h2>
  <div class="row">
    <small class="num">{} · v{}</small>
    <button type="button" class="button small-btn" data-action="open-ballot" title="Inspect raw OpenRouter JSON and SHA-256 digest (b)">Inspect ballot JSON</button>
  </div>
</div>
{meter_html}
<p class="question">{}</p>
<p class="conditions">{}</p>
<div class="packet-bar">
  <span class="packet-source">{or_logo}OpenRouter Decisions · Pinned routes · No fallbacks</span>
  <span>{ev_hint}</span>
</div>"#,
        escape_html(&opp.id),
        opp.revision,
        escape_html(&opp.proposal.question),
        escape_html(&conditions_text),
    );
    patch_slot_html(&slot, &html, &html);
}

fn build_ballot_inner_parts(
    opp: &Opportunity,
    b: &cream_core::ballot::VoterBallot,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) -> (String, String) {
    let is_pending = b.vote.is_pending();
    let vote_cls = if is_pending {
        "pending"
    } else if b.vote.is_yes() {
        "good"
    } else if b.vote.is_no() {
        "bad"
    } else {
        "amber"
    };
    let vote_inner = if is_pending {
        r#"<span class="live-dot"></span>Voting…"#.to_string()
    } else {
        b.vote.label().to_string()
    };
    let latency_html = if is_pending {
        r#"<span class="num small live-calling">calling API…</span>"#.to_string()
    } else {
        format!(r#"<span class="num small">{} ms</span>"#, b.latency_ms)
    };
    let lock_badge = if b.counted_at_lock {
        r#"<span class="micro-badge locked">Locked</span>"#
    } else if b.arrived_after_lock {
        r#"<span class="micro-badge after-lock">After lock</span>"#
    } else {
        ""
    };
    let conf_str = b
        .confidence
        .map(|c| format!(" · Conf {:.0}%", c * 100.0))
        .unwrap_or_default();
    let ev_rows = b
        .evidence_refs
        .iter()
        .filter_map(|ref_id| opp.evidence.iter().find(|e| &e.id == ref_id))
        .enumerate()
        .map(|(i, ev)| {
            format!(
                r#"<div class="ev-item" style="--stagger:{i}" data-ev-id="{}"><b>{}</b><time>{}</time><span>{}</span></div>"#,
                escape_html(&ev.id),
                escape_html(&ev.id),
                escape_html(&ev.observed_et),
                escape_html(&ev.summary),
            )
        })
        .collect::<Vec<_>>()
        .join("");

    let extra_refs = match (&b.support_ref, &b.objection_ref) {
        (Some(s), Some(o)) => format!(
            r#"<span class="small">Support <strong class="mono">{}</strong> · Objection <strong class="mono">{}</strong></span>"#,
            escape_html(s),
            escape_html(o)
        ),
        _ => String::new(),
    };

    let voter_logo = voter_brand_domain(&b.family, &b.model_id)
        .map(|d| brand_logo_html(d, &b.display_name, logokit_token, failed_logos))
        .unwrap_or_default();

    let summary_inner = format!(
        r#"<span class="voter-name">{voter_logo}<span>{}</span></span>
    <span class="vote-pill {vote_cls}">{vote_inner}</span>
    <span class="vote-why">{}</span>
    <span class="vote-badges">{lock_badge}{latency_html}</span>"#,
        escape_html(&b.display_name),
        escape_html(&b.summary),
    );

    let receipt_inner = format!(
        r#"<div class="receipt-meta">
      <time>{} ET</time>
      <span class="mono">{}</span>
      <span class="mono">route: {}</span>
      <span class="num">{} v{}{conf_str}</span>
    </div>
    <div class="factor-row">
      <code class="factor-chip">{}</code>
      {extra_refs}
    </div>
    {ev_rows}"#,
        escape_html(&b.received_et),
        escape_html(&b.model_id),
        escape_html(&b.route),
        escape_html(&opp.id),
        opp.revision,
        escape_html(&b.factor_code),
    );

    (summary_inner, receipt_inner)
}

fn patch_slot_ballots(
    doc: &Document,
    opp: &Opportunity,
    motion: &mut crate::state::StreamMotionState,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let Some(slot) = by_id(doc, "slot-ballots") else {
        return;
    };

    let desired_keys: HashSet<&str> = opp.ballots.iter().map(|b| b.model_id.as_str()).collect();
    for child in direct_element_children(&slot) {
        if !child
            .get_attribute("data-ballot-key")
            .as_deref()
            .is_some_and(|k| desired_keys.contains(k))
        {
            child.remove();
        }
    }

    for b in &opp.ballots {
        let is_pending = b.vote.is_pending();
        let just_settled = !is_pending && motion.mark_ballot_settled(&opp.id, &b.model_id);
        let (summary_inner, receipt_inner) =
            build_ballot_inner_parts(opp, b, logokit_token, failed_logos);
        let sig = fnv1a_hex(&[&summary_inner, &receipt_inner]);

        if let Some(details_el) = find_child_by_attr(&slot, "data-ballot-key", &b.model_id) {
            if details_el.get_attribute("data-sig").as_deref() != Some(sig.as_str()) {
                for child in direct_element_children(&details_el) {
                    if child.tag_name().eq_ignore_ascii_case("SUMMARY") {
                        child.set_inner_html(&summary_inner);
                    } else if child.class_list().contains("receipt") {
                        child.set_inner_html(&receipt_inner);
                    }
                }
                let _ = details_el.set_attribute("data-sig", &sig);
                let _ = details_el
                    .class_list()
                    .toggle_with_force("is-pending", is_pending);
                if just_settled {
                    let list = details_el.class_list();
                    let _ = list.remove_1("gen-settle");
                    let _ = details_el.client_width();
                    let _ = list.add_1("gen-settle");
                }
            }
        } else {
            let mut cls = String::from("ballot");
            if is_pending {
                cls.push_str(" is-pending gen-card-enter");
            } else if just_settled {
                cls.push_str(" gen-settle");
            }
            let html = format!(
                r#"<details class="{cls}" data-ballot-key="{}" data-sig="{sig}">
  <summary>{summary_inner}</summary>
  <div class="receipt">{receipt_inner}</div>
</details>"#,
                escape_html(&b.model_id),
            );
            let _ = slot.insert_adjacent_html("beforeend", &html);
        }
    }
}

fn patch_slot_shadow(
    doc: &Document,
    opp: &Opportunity,
    motion: &mut crate::state::StreamMotionState,
    logokit_token: Option<&str>,
    failed_logos: &HashSet<String>,
) {
    let Some(slot) = by_id(doc, "slot-shadow") else {
        return;
    };
    let Some(sh) = opp.shadow_five.as_ref() else {
        if slot.first_element_child().is_some() {
            slot.set_inner_html("");
        }
        return;
    };

    let any_shadow_pending = sh.extra_ballots.iter().any(|eb| eb.vote.is_pending());
    if slot
        .query_selector(r#"details.shadow-panel[data-shadow-mounted="1"]"#)
        .ok()
        .flatten()
        .is_none()
    {
        let open_attr = if any_shadow_pending || opp.status == OpportunityStatus::Voting {
            " open"
        } else {
            ""
        };
        slot.set_inner_html(&format!(
            r#"<details class="shadow-panel" data-shadow-mounted="1"{open_attr}>
  <summary data-shadow-summary="1"></summary>
  <div class="shadow-body" data-shadow-body="1"></div>
</details>"#
        ));
    }

    if let Ok(Some(sum_el)) = slot.query_selector(r#"[data-shadow-summary="1"]"#) {
        let agree_badge = if any_shadow_pending {
            r#"<span class="micro-badge pending"><span class="live-dot"></span>Calling shadow…</span>"#
        } else if sh.agreed_with_core {
            r#"<span class="micro-badge locked">Agreed with 3-vote</span>"#
        } else {
            r#"<span class="micro-badge diverged">Diverged from 3-vote</span>"#
        };
        let sum_html = format!(
            r#"<span class="shadow-title">Shadow 3-of-5 evaluation · Non-binding</span>
    <span class="shadow-right">
      <span class="num">{} of {} yes</span>
      {agree_badge}
      <span class="num small">{} / case</span>
    </span>"#,
            sh.yes_count,
            sh.panel_size,
            format_micro_usd_delta(sh.estimated_cost_delta_usd),
        );
        patch_slot_html(&sum_el, &sum_html, &sum_html);
    }

    if let Ok(Some(body_el)) = slot.query_selector(r#"[data-shadow-body="1"]"#) {
        let desired_keys: HashSet<&str> = sh
            .extra_ballots
            .iter()
            .map(|eb| eb.model_id.as_str())
            .collect();
        for child in direct_element_children(&body_el) {
            if !child
                .get_attribute("data-shadow-key")
                .as_deref()
                .is_some_and(|k| desired_keys.contains(k))
            {
                child.remove();
            }
        }

        for eb in &sh.extra_ballots {
            let is_pending = eb.vote.is_pending();
            let just_settled = !is_pending && motion.mark_shadow_settled(&opp.id, &eb.model_id);
            let vc = if is_pending {
                "amber"
            } else if eb.vote.is_yes() {
                "good"
            } else {
                "bad"
            };
            let right_meta = if is_pending {
                r#"<span class="num small live-calling">calling API…</span>"#.to_string()
            } else {
                format!(
                    r#"<span class="num small">{} ms · <code class="mono">{}</code></span>"#,
                    eb.latency_ms,
                    escape_html(&eb.factor_code)
                )
            };
            let eb_logo = voter_brand_domain(&eb.family, &eb.model_id)
                .map(|d| brand_logo_html(d, &eb.display_name, logokit_token, failed_logos))
                .unwrap_or_default();
            let row_inner = format!(
                r#"<div class="shadow-voter">{eb_logo}<div><strong>{}</strong><small class="mono">{}</small></div></div>
  <b class="{vc}">{}</b>
  <span class="small">{}</span>
  {right_meta}"#,
                escape_html(&eb.display_name),
                escape_html(&eb.model_id),
                eb.vote.label(),
                escape_html(&eb.summary),
            );
            let sig = fnv1a_hex(&[&row_inner]);

            if let Some(row_el) = find_child_by_attr(&body_el, "data-shadow-key", &eb.model_id) {
                if row_el.get_attribute("data-sig").as_deref() != Some(sig.as_str()) {
                    row_el.set_inner_html(&row_inner);
                    let _ = row_el.set_attribute("data-sig", &sig);
                    let _ = row_el
                        .class_list()
                        .toggle_with_force("is-pending", is_pending);
                    if just_settled {
                        let list = row_el.class_list();
                        let _ = list.remove_1("gen-settle");
                        let _ = row_el.client_width();
                        let _ = list.add_1("gen-settle");
                    }
                }
            } else {
                let extra_cls = if just_settled {
                    " gen-settle"
                } else if is_pending {
                    " is-pending"
                } else {
                    ""
                };
                let row_html = format!(
                    r#"<div class="shadow-row{extra_cls}" data-shadow-key="{}" data-sig="{sig}">{row_inner}</div>"#,
                    escape_html(&eb.model_id),
                );
                let _ = body_el.insert_adjacent_html("beforeend", &row_html);
            }
        }
    }
}

fn patch_slot_risk(
    doc: &Document,
    opp: &Opportunity,
    motion: &mut crate::state::StreamMotionState,
) {
    let Some(slot) = by_id(doc, "slot-risk") else {
        return;
    };
    let phase = risk_phase(opp);
    let just_morphed = motion.update_risk_state(&opp.id, phase);

    let (risk_cls, risk_label, risk_label_cls) = match phase {
        "researching" => ("risk-note", "Researching intel", "amber"),
        "voting" => ("risk-note", "Awaiting vote", "amber"),
        "veto" => ("risk-note warn", "Risk veto", "bad"),
        "passed" => ("risk-note ok", "Risk passed", "good"),
        _ => ("risk-note", "No trade", ""),
    };
    let borrow_chip = match opp.risk.borrow_confirmed {
        Some(true) => r#"<span class="good">Borrow OK</span>"#,
        Some(false) => r#"<span class="bad">Borrow unconfirmed</span>"#,
        None => "",
    };
    let morph_cls = if just_morphed { " gen-morph" } else { "" };
    let inner = format!(
        r#"<div class="risk-main">
    <b class="{risk_label_cls}">{risk_label}</b>
    <span>{}</span>
  </div>
  <div class="risk-chips num">
    <span>Quote age {}</span>
    <span>Spread {} bps</span>
    {borrow_chip}
  </div>"#,
        escape_html(&opp.risk.summary),
        format_age_ms(opp.risk.quote_age_ms),
        opp.risk.spread_bps.0,
    );
    let sig_src = format!("{risk_cls}:{inner}");
    let html = format!(r#"<div class="{risk_cls}{morph_cls}">{inner}</div>"#);
    patch_slot_html(&slot, &html, &sig_src);
}

/// Renders the right-hand Opportunity Detail Desk using persistent keyed slots and surgical DOM
/// reconciliation so open `<details>`, loaded logos, and active animations are never disrupted.
pub fn render_desk(doc: &Document, state: &mut AppState) {
    render_tape_ticker(doc, state);

    if state.selected_opportunity().is_none() {
        if let Some(intro) = by_id(doc, "intro") {
            let _ = intro.remove_attribute("data-opp-id");
            if intro.get_attribute("data-scanner-mounted").as_deref() != Some("1") {
                intro.set_inner_html(
                    r#"<div class="scanner-live-view">
  <div class="spread wrap" style="margin-bottom:10px;">
    <div>
      <h2 style="margin:0 0 4px;font-size:19px;">Live Alpaca SIP Market Scanner</h2>
      <p class="small" style="color:var(--sub);margin:0;">Real-time tick-by-tick trades, NBBO spreads, and 60s turnover heat across watched equities. When catalyst + tape align, Cream assembles an External Intelligence Dossier, synthesizes a multi-day swing envelope with the Tier 1 Researcher LLM, and polls OpenRouter's decision panel (0–5 trades/day discipline).</p>
    </div>
  </div>
  <div class="scan-head">
    <span>Symbol</span><span>Last</span><span>Session</span><span>Spread</span><span>60s Turnover</span><span style="text-align:right;">Status</span>
  </div>
  <div id="live-scanner-board" class="scan-board"><div class="empty">Connecting to live Alpaca SIP stream…</div></div>
</div>"#,
                );
                let _ = intro.set_attribute("data-scanner-mounted", "1");
            }
            if let Some(tape) = state.tape_ticker.as_ref()
                && let Some(board) = by_id(doc, "live-scanner-board")
            {
                patch_scanner_board_rows(
                    &board,
                    tape,
                    &HashMap::new(),
                    state.session_probe.logokit_token.as_deref(),
                    &state.failed_logos,
                );
            }
        }
        if let Some(verdict) = by_id(doc, "verdict") {
            let _ = verdict.remove_attribute("data-desk-opp");
        }
        if let Some(events) = by_id(doc, "events") {
            let _ = events.remove_attribute("data-opp-id");
        }
        state.motion.rendered_desk_opp_id = None;
        for id in ["stats", "verdict", "trace"] {
            if let Some(el) = html_by_id(doc, id) {
                el.set_hidden(true);
            }
        }
        if let Ok(Some(stage)) = doc.query_selector(".chart-stage")
            && let Some(el) = stage.dyn_ref::<web_sys::HtmlElement>()
        {
            el.set_hidden(true);
        }
        return;
    }

    for id in ["stats", "verdict", "trace"] {
        if let Some(el) = html_by_id(doc, id) {
            el.set_hidden(false);
        }
    }
    if let Ok(Some(stage)) = doc.query_selector(".chart-stage")
        && let Some(el) = stage.dyn_ref::<web_sys::HtmlElement>()
    {
        el.set_hidden(false);
    }

    // Back links (desktop Portfolio/History origin + mobile back)
    if let Some(back) = html_by_id(doc, "btn-back") {
        if let Some(orig) = state.origin {
            back.set_hidden(false);
            let txt = match orig {
                BackOrigin::Portfolio => "‹ Back to portfolio",
                BackOrigin::History => "‹ Back to history",
            };
            back.set_text_content(Some(txt));
        } else {
            back.set_hidden(true);
        }
    }
    if let Some(mob) = html_by_id(doc, "btn-mobile-back") {
        mob.set_hidden(state.origin.is_some());
    }

    // Check pinned status against visible rail rows before splitting borrows
    let is_pinned = {
        let Some(sel_opp) = state.selected_opportunity() else {
            return;
        };
        let sel_id = sel_opp.id.as_str();
        let (rail_list, _) = state.rail_filtered();
        let page_size = 8usize;
        let total_pages = rail_list.len().div_ceil(page_size).max(1);
        let page = state.rail_page.min(total_pages - 1);
        let start = page * page_size;
        let end = (start + page_size).min(rail_list.len());
        !rail_list[start..end].iter().any(|o| o.id == sel_id)
    };

    {
        let AppState {
            snapshot,
            selected_id,
            session_probe,
            failed_logos,
            motion,
            ..
        } = state;
        let Some(snap) = snapshot.as_ref() else {
            return;
        };
        let Some(opp) = AppState::selected_opportunity_in(snap, selected_id.as_deref()) else {
            return;
        };
        let token = session_probe.logokit_token.as_deref();

        // 1. Intro header (surgically patched in place when staying on the same `opp.id`)
        if let Some(intro) = by_id(doc, "intro") {
            let _ = intro.remove_attribute("data-scanner-mounted");
            let move_str = opp.session_move_bps.format_pct();
            let move_cls = bps_polarity(opp.session_move_bps.0);
            let (status_cls, status_html) = desk_status_badge(opp);
            let stale_html = if opp.mark_stale {
                format!(
                    r#"<span class="stale-badge">Stale mark · {}</span>"#,
                    format_age_ms(opp.mark_age_ms)
                )
            } else {
                String::new()
            };
            let px_str = opp.mark_price.format_usd();
            let same_intro = intro.get_attribute("data-opp-id").as_deref() == Some(opp.id.as_str());

            if same_intro {
                let tick_dir = motion.record_opp_mark(&opp.id, money_to_ticks(opp.mark_price));
                if let Some(px_el) = by_id(doc, "desk-live-price") {
                    if px_el.text_content().as_deref() != Some(px_str.as_str()) {
                        px_el.set_text_content(Some(&px_str));
                    }
                    flash_tick_class(&px_el, tick_dir);
                }
                if let Some(mv_el) = by_id(doc, "desk-live-move") {
                    if mv_el.text_content().as_deref() != Some(move_str.as_str()) {
                        mv_el.set_text_content(Some(&move_str));
                    }
                    set_polarity_classes(&mv_el, move_cls);
                    flash_tick_class(&mv_el, tick_dir);
                }
                if let Some(pin_el) = html_by_id(doc, "pin-indicator") {
                    pin_el.set_hidden(!is_pinned);
                }
                if let Some(stale_slot) = by_id(doc, "desk-stale-slot") {
                    patch_slot_html(&stale_slot, &stale_html, &stale_html);
                }
                if let Some(st_el) = by_id(doc, "desk-live-status") {
                    let st_sig = fnv1a_hex(&[status_cls, &status_html]);
                    if st_el.get_attribute("data-sig").as_deref() != Some(st_sig.as_str()) {
                        let _ = st_el.set_attribute("class", &format!("state {status_cls}"));
                        st_el.set_inner_html(&status_html);
                        let _ = st_el.set_attribute("data-sig", &st_sig);
                    }
                }
            } else {
                motion
                    .last_opp_marks
                    .entry(opp.id.clone())
                    .or_insert_with(|| money_to_ticks(opp.mark_price));
                let shock_html = opp
                    .shock_group
                    .as_ref()
                    .map(|g| format!(r#"<span class="shock-badge">{}</span>"#, escape_html(g)))
                    .unwrap_or_default();
                let pin_hidden = if is_pinned { "" } else { "hidden" };
                let st_sig = fnv1a_hex(&[status_cls, &status_html]);
                let stale_sig = fnv1a_hex(&[&stale_html]);

                intro.set_inner_html(&format!(
                    r#"<div class="intro-main">
  {}
  <div>
    <div class="line">
      <h1>{}</h1>
      <span id="desk-live-price" class="num price">{px_str}</span>
      <span id="desk-live-move" class="num move {move_cls}">{move_str}</span>
    </div>
    <p class="tagline">
      <span>{} · {}, 2026 · <time>{} ET</time></span>
      <span id="pin-indicator" class="pin-tag" {pin_hidden}>· Pinned</span>
      {shock_html}
      <span id="desk-stale-slot" data-sig="{stale_sig}">{stale_html}</span>
    </p>
  </div>
</div>
<div id="desk-live-status" class="state {status_cls}" data-sig="{st_sig}">{status_html}</div>"#,
                    symbol_avatar_html(&opp.symbol, "lg", token, failed_logos),
                    escape_html(&opp.symbol),
                    opp.side.label(),
                    escape_html(&opp.day_label),
                    escape_html(&opp.detected_et),
                ));
                let _ = intro.set_attribute("data-opp-id", &opp.id);
            }
        }

        // 2. Chart legend bar (sig-guarded)
        if let Some(leg) = by_id(doc, "opp-chart-legend") {
            let fill_leg = if opp.status.is_filled() {
                format!(
                    r#"<span class="leg"><i class="swatch fill"></i>Fill <span class="num">{}</span></span>"#,
                    opp.entry_price.format_usd()
                )
            } else {
                String::new()
            };
            let limit_lbl = if opp.instrument.is_option() {
                format!("Premium limit {}", opp.proposal.limit_price.format_usd())
            } else {
                format!("Limit {}", opp.proposal.limit_price.format_usd())
            };
            let html = format!(
                r#"<div class="legend-items">
  <span class="leg"><i class="swatch trigger"></i>Trigger <span class="num">{}</span></span>
  <span class="leg"><i class="swatch limit"></i><span class="num">{limit_lbl}</span></span>
  <span class="leg"><i class="swatch stop"></i>Stop <span class="num">{}</span></span>
  {fill_leg}
</div>
<span class="small">Hover chart to scrub · {} ET window</span>"#,
                escape_html(&opp.detected_et),
                opp.proposal.stop_price.format_usd(),
                escape_html(&opp.day_label),
            );
            patch_slot_html(&leg, &html, &html);
        }

        // 3. Metrics strip (3-col -> 4-col with swing Horizon; sig-guarded)
        if let Some(stats) = by_id(doc, "stats") {
            let sec_str = opp.sector_rel_bps.format_pct_1dp();
            let sec_cls = bps_polarity(opp.sector_rel_bps.0);
            if let Some(plan) = opp.proposal.swing_plan.as_ref() {
                let horizon_val = if plan.horizon_days > 0 {
                    format!("{}d", plan.horizon_days)
                } else {
                    plan.horizon_tier.label().to_string()
                };
                let html = format!(
                    r#"<div><small>Dollar volume</small><strong class="num">{:.1}× usual</strong></div>
<div><small>vs. sector</small><strong class="num {sec_cls}">{sec_str}</strong></div>
<div><small>Catalyst</small><strong>{}</strong></div>
<div class="gen-card-enter"><small>Horizon</small><strong class="num" title="{}">{horizon_val}</strong></div>"#,
                    opp.dollar_volume_multiple,
                    escape_html(&opp.catalyst),
                    escape_html(plan.horizon_tier.label()),
                );
                let _ = stats.set_attribute("class", "metrics metrics-4");
                patch_slot_html(&stats, &html, &format!("4:{html}"));
            } else {
                let html = format!(
                    r#"<div><small>Dollar volume</small><strong class="num">{:.1}× usual</strong></div>
<div><small>vs. sector</small><strong class="num {sec_cls}">{sec_str}</strong></div>
<div><small>Catalyst</small><strong>{}</strong></div>"#,
                    opp.dollar_volume_multiple,
                    escape_html(&opp.catalyst),
                );
                let _ = stats.set_attribute("class", "metrics");
                patch_slot_html(&stats, &html, &format!("3:{html}"));
            }
        }

        // 4. Persistent Keyed Desk Slots in `#verdict` (NO more wiping `#verdict` on every delta!)
        if let Some(verdict) = by_id(doc, "verdict") {
            let switched_case =
                verdict.get_attribute("data-desk-opp").as_deref() != Some(opp.id.as_str());
            if switched_case {
                let _ = verdict.set_attribute("data-desk-opp", &opp.id);
                verdict.set_inner_html(
                    r#"<div id="slot-option-bar"></div>
<div id="slot-intel-dossier"></div>
<div id="slot-researcher"></div>
<div id="slot-committee-head"></div>
<div id="slot-ballots"></div>
<div id="slot-shadow"></div>
<div id="slot-risk"></div>"#,
                );
            }
            motion.rendered_desk_opp_id = Some(opp.id.clone());

            patch_slot_option_bar(doc, opp);
            patch_slot_intel_dossier(doc, opp, motion, token, failed_logos);
            patch_slot_researcher(doc, opp, motion, token, failed_logos);
            patch_slot_committee_head(doc, opp, token, failed_logos);
            patch_slot_ballots(doc, opp, motion, token, failed_logos);
            patch_slot_shadow(doc, opp, motion, token, failed_logos);
            patch_slot_risk(doc, opp, motion);
        }

        // 5. Decision Timeline (`#events`): incremental append of new steps on the same `opp.id`!
        if let Some(events) = by_id(doc, "events") {
            let same_opp = events.get_attribute("data-opp-id").as_deref() == Some(opp.id.as_str());
            let existing_count = events.child_element_count() as usize;
            let first_step_sig = opp
                .timeline
                .first()
                .map(|ev| fnv1a_hex(&[&ev.time_et, &ev.label]))
                .unwrap_or_default();
            let prefix_matches = existing_count > 0
                && events.get_attribute("data-first-step").as_deref()
                    == Some(first_step_sig.as_str());

            if same_opp && prefix_matches && opp.timeline.len() >= existing_count {
                if opp.timeline.len() > existing_count {
                    let appended: String = opp.timeline[existing_count..]
                        .iter()
                        .enumerate()
                        .map(|(offset, ev)| {
                            let idx = existing_count + offset;
                            let stagger = offset.min(6);
                            format!(
                                r#"<li class="gen-step-enter" style="--stagger:{stagger}" data-step-idx="{idx}" tabindex="0"><time>{}</time><i aria-hidden="true"></i><strong>{}</strong><span>{}</span></li>"#,
                                escape_html(&ev.time_et),
                                escape_html(&ev.label),
                                escape_html(&ev.detail),
                            )
                        })
                        .collect();
                    let _ = events.insert_adjacent_html("beforeend", &appended);
                }
            } else {
                let is_fresh_live = !motion.seen_timeline_len.contains_key(&opp.id);
                let html: String = opp
                    .timeline
                    .iter()
                    .enumerate()
                    .map(|(idx, ev)| {
                        if is_fresh_live {
                            let stagger = idx.min(6);
                            format!(
                                r#"<li class="gen-step-enter" style="--stagger:{stagger}" data-step-idx="{idx}" tabindex="0"><time>{}</time><i aria-hidden="true"></i><strong>{}</strong><span>{}</span></li>"#,
                                escape_html(&ev.time_et),
                                escape_html(&ev.label),
                                escape_html(&ev.detail),
                            )
                        } else {
                            format!(
                                r#"<li data-step-idx="{idx}" tabindex="0"><time>{}</time><i aria-hidden="true"></i><strong>{}</strong><span>{}</span></li>"#,
                                escape_html(&ev.time_et),
                                escape_html(&ev.label),
                                escape_html(&ev.detail),
                            )
                        }
                    })
                    .collect();
                events.set_inner_html(&html);
                let _ = events.set_attribute("data-opp-id", &opp.id);
                let _ = events.set_attribute("data-first-step", &first_step_sig);
            }
            motion
                .seen_timeline_len
                .insert(opp.id.clone(), opp.timeline.len());
        }
    }

    sync_replay_controls(doc, state);
    redraw_selected_chart(doc, state);
}

/// Syncs Replay button, step pill, timeline row highlight classes, evidence spotlight classes, and chart halo
/// WITHOUT rebuilding open `<details>` ballots or stripping `gen-step-enter` classes!
pub fn sync_replay_controls(doc: &Document, state: &AppState) {
    let Some(opp) = state.selected_opportunity() else {
        return;
    };
    if let Some(btn) = by_id(doc, "btn-replay") {
        let mode_str = if state.replay_active { "1" } else { "0" };
        if btn.get_attribute("data-replay-mode").as_deref() != Some(mode_str) {
            if state.replay_active {
                let _ = btn.set_attribute("class", "button small-btn active-btn");
                btn.set_text_content(Some("Stop replay"));
            } else {
                let _ = btn.set_attribute("class", "button small-btn");
                btn.set_inner_html(&format!("{REFRESH_SVG}<span>Replay timeline</span>"));
            }
            let _ = btn.set_attribute("data-replay-mode", mode_str);
        }
    }

    if let Some(pill) = html_by_id(doc, "replay-step-pill") {
        if let Some(idx) = state.spotlight_step {
            let txt = format!("Step {} / {}", idx + 1, opp.timeline.len());
            if pill.text_content().as_deref() != Some(txt.as_str()) {
                pill.set_text_content(Some(&txt));
            }
            pill.set_hidden(false);
        } else {
            pill.set_hidden(true);
        }
    }

    // Update timeline row highlight classes surgically via `class_list()` (preserving `gen-step-enter`)
    if let Some(events) = by_id(doc, "events") {
        for (idx, li) in direct_element_children(&events).into_iter().enumerate() {
            let is_active = state.spotlight_step == Some(idx);
            let is_dim = state
                .spotlight_step
                .is_some_and(|active| state.replay_active && idx > active);
            let list = li.class_list();
            let _ = list.toggle_with_force("active", is_active);
            let _ = list.toggle_with_force("dim", is_dim);
        }
    }

    // Highlight referenced evidence items inside ballot receipts surgically
    let active_refs: Vec<&str> = state
        .spotlight_step
        .and_then(|idx| opp.timeline.get(idx))
        .map(|ev| ev.evidence_refs.iter().map(String::as_str).collect())
        .unwrap_or_default();
    if let Ok(nodes) = doc.query_selector_all(".ev-item[data-ev-id]") {
        for i in 0..nodes.length() {
            if let Some(el) = nodes.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                let ev_id = el.get_attribute("data-ev-id").unwrap_or_default();
                let is_spot = active_refs.contains(&ev_id.as_str());
                let _ = el.class_list().toggle_with_force("ev-spotlight", is_spot);
            }
        }
    }
}

/// Redraws the Opportunity Canvas using current spotlight & hover state.
pub fn redraw_selected_chart(doc: &Document, state: &AppState) {
    let Some(opp) = state.selected_opportunity() else {
        return;
    };
    let (spot_idx, spot_lbl) = state
        .spotlight_step
        .and_then(|step| opp.timeline.get(step))
        .map(|ev| (ev.chart_index, Some(ev.label.as_str())))
        .unwrap_or((None, None));
    draw_opportunity_chart(doc, opp, state.opp_hover_idx, spot_idx, spot_lbl);
}

/// Surgical DOM patch for `rAF`-coalesced live `MarkBatch` ticks — zero scroll/details disruption,
/// with directional `tick-up` / `tick-down` numeric halo pulse when prices change!
pub fn patch_marks_dom(doc: &Document, state: &mut AppState, touched_ids: &[String]) {
    if state.snapshot.is_none() {
        return;
    }

    match state.active_tab {
        ActiveTab::Opportunities => {
            let mut should_redraw_chart = false;
            {
                let AppState {
                    snapshot,
                    selected_id,
                    motion,
                    ..
                } = state;
                let Some(snap) = snapshot.as_ref() else {
                    return;
                };
                let sel_opp = AppState::selected_opportunity_in(snap, selected_id.as_deref());
                let sel_id_str = sel_opp.map(|o| o.id.as_str());
                let mut tick_dirs: HashMap<String, TickDirection> = HashMap::new();

                // Update matching rail rows' live % move text & directional tick pulse
                for opp_id in touched_ids {
                    if let Some(opp) = snap.opportunities.iter().find(|o| &o.id == opp_id) {
                        let dir =
                            motion.record_opp_mark(&opp.id, money_to_ticks(opp.mark_price));
                        tick_dirs.insert(opp.id.clone(), dir);

                        if let Some(sig_el) = by_id(doc, "signals")
                            && let Some(btn) = find_child_by_attr(&sig_el, "data-opp-id", &opp.id)
                            && let Ok(Some(mv_el)) = btn.query_selector("[data-live-move]")
                        {
                            let move_str = opp.session_move_bps.format_pct();
                            if mv_el.text_content().as_deref() != Some(move_str.as_str()) {
                                mv_el.set_text_content(Some(&move_str));
                            }
                            set_polarity_classes(&mv_el, bps_polarity(opp.session_move_bps.0));
                            flash_tick_class(&mv_el, dir);
                        }
                    }
                }

                // If selected opportunity was ticked, update desk price/move/status & pulse cleanly
                if let Some(sel) = sel_opp
                    && sel_id_str.is_some_and(|sid| touched_ids.iter().any(|id| id == sid))
                {
                    let dir = tick_dirs
                        .get(&sel.id)
                        .copied()
                        .unwrap_or(TickDirection::Flat);
                    if let Some(el) = by_id(doc, "desk-live-price") {
                        let px_str = sel.mark_price.format_usd();
                        if el.text_content().as_deref() != Some(px_str.as_str()) {
                            el.set_text_content(Some(&px_str));
                        }
                        flash_tick_class(&el, dir);
                    }
                    if let Some(el) = by_id(doc, "desk-live-move") {
                        let mv_str = sel.session_move_bps.format_pct();
                        if el.text_content().as_deref() != Some(mv_str.as_str()) {
                            el.set_text_content(Some(&mv_str));
                        }
                        set_polarity_classes(&el, bps_polarity(sel.session_move_bps.0));
                        flash_tick_class(&el, dir);
                    }
                    if let Some(el) = by_id(doc, "desk-live-status") {
                        let (status_cls, status_html) = desk_status_badge(sel);
                        let st_sig = fnv1a_hex(&[status_cls, &status_html]);
                        if el.get_attribute("data-sig").as_deref() != Some(st_sig.as_str()) {
                            el.set_inner_html(&status_html);
                            let _ = el.set_attribute("class", &format!("state {status_cls}"));
                            let _ = el.set_attribute("data-sig", &st_sig);
                        }
                    }
                    should_redraw_chart = true;
                }
            }

            if should_redraw_chart {
                redraw_selected_chart(doc, state);
            }
        }
        ActiveTab::Portfolio => {
            render_portfolio(doc, state);
        }
        ActiveTab::History => {
            render_history(doc, state);
        }
    }
}

/// Renders Tab 2: Portfolio (equity hero, dual-zone Canvas equity+drawdown chart, 4-col metrics, open positions).
pub fn render_portfolio(doc: &Document, state: &AppState) {
    let Some(book) = by_id(doc, "book") else {
        return;
    };
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };
    let p = &snap.portfolio;

    let net_cls = money_polarity(p.net_pnl);
    let real_cls = money_polarity(p.realized_pnl);
    let unreal_cls = money_polarity(p.unrealized_pnl);
    let reconcile_html = if p.reconciled {
        r#"<span class="reconcile-pill">Reconciled</span>"#
    } else {
        r#"<span class="reconcile-pill unreconciled">Reconciliation pending</span>"#
    };

    let first_date = p
        .equity_curve
        .first()
        .map(|pt| pt.date_iso.as_str())
        .unwrap_or("2026-12-01");
    let last_date = p
        .equity_curve
        .last()
        .map(|pt| pt.date_iso.as_str())
        .unwrap_or("2026-12-17");

    let open_rows = if p.open_positions.is_empty() {
        r#"<div class="empty">No open positions.</div>"#.to_string()
    } else {
        let head = r#"<div class="record head">
  <span>Symbol</span>
  <span>Opened ET</span>
  <span>Shares</span>
  <span>Avg. fill</span>
  <span>Mark</span>
  <span>Stop / Horizon</span>
  <span>Value</span>
  <span>Open P&amp;L</span>
</div>"#;
        let body = p
            .open_positions
            .iter()
            .map(|pos| {
                let pnl_cls = money_polarity(pos.unrealized_pnl);
                let mark_sub = if pos.mark_stale {
                    format!(r#"<small class="bad">STALE · {}</small>"#, format_age_ms(pos.mark_age_ms))
                } else {
                    format!(r#"<small class="num">{} ago</small>"#, format_age_ms(pos.mark_age_ms))
                };
                let inst_sub = match &pos.instrument {
                    Instrument::Option(c) => format!(
                        "{} · {} ${} ({}×)",
                        pos.side.label(),
                        escape_html(&c.expiry),
                        c.strike.format_plain_2dp(),
                        c.multiplier
                    ),
                    Instrument::Equity { .. } => pos.side.label().to_string(),
                };
                format!(
                    r#"<button type="button" class="record" data-opp-id="{}" data-origin="port">
  <span class="sym-cell">{}<span><strong>{}</strong><small>{inst_sub}</small></span></span>
  <span class="num" data-k="Opened ET">{}</span>
  <span class="num" data-k="Shares">{}</span>
  <span class="num" data-k="Avg. fill">{}</span>
  <span class="num" data-k="Mark">{}{mark_sub}</span>
  <span class="num" data-k="Stop / Horizon">{}<small>{}</small></span>
  <span class="num" data-k="Value">{}</span>
  <span class="num {pnl_cls}" data-k="Open P&amp;L">{}</span>
</button>"#,
                    escape_html(&pos.opportunity_id),
                    symbol_avatar_html(
                        &pos.symbol,
                        "sm",
                        state.session_probe.logokit_token.as_deref(),
                        &state.failed_logos,
                    ),
                    escape_html(&pos.symbol),
                    escape_html(&pos.opened_et),
                    format_signed_qty(pos.signed_qty),
                    pos.avg_basis.format_usd(),
                    pos.mark_price.format_usd(),
                    pos.stop_price.format_usd(),
                    format_horizon_minutes(pos.horizon_minutes),
                    pos.market_value.format_value_usd(),
                    pos.unrealized_pnl.format_signed_usd(),
                )
            })
            .collect::<Vec<_>>()
            .join("");
        format!("{head}{body}")
    };

    book.set_inner_html(&format!(
        r#"<div class="spread wrap">
  <div class="row">
    <h1>Portfolio</h1>
    {reconcile_html}
  </div>
  <small>{} · {}</small>
</div>
<p class="caption">Reconciled ledger with {} starting equity. Net exposure {}, working orders {}.</p>
<div class="equity-hero">
  <div>
    <small>Account equity</small>
    <strong class="num eq-value">{}</strong>
    <span class="num eq-delta {net_cls}">{} &nbsp; {}</span>
    <div class="eq-meta">
      <span>Max drawdown <strong class="num bad">−{:.2}%</strong></span>
      <span>Closed <strong class="num">{}W / {}L</strong></span>
      <span>Fees <strong class="num">{}</strong></span>
    </div>
  </div>
  <div class="portfolio-chart-wrap">
    <div class="spread">
      <small>Cumulative realized P&amp;L &amp; underwater drawdown · {} closed trades</small>
      <small>Hover to inspect</small>
    </div>
    <div class="chart-shell eq-shell" id="eq-chart-shell">
      <canvas id="eq-chart-canvas" aria-label="Cumulative realized P and L and drawdown chart"></canvas>
      <div id="eq-chart-readout" class="chart-readout" hidden></div>
    </div>
    <div class="spread"><small class="num">{first_date}</small><small class="num">{last_date}</small></div>
  </div>
</div>
<div class="metrics">
  <div><small>Cash</small><strong class="num">{}</strong></div>
  <div><small>Gross exposure</small><strong class="num">{}</strong></div>
  <div><small>Realized P&amp;L</small><strong class="num {real_cls}">{}</strong></div>
  <div><small>Unrealized P&amp;L</small><strong class="num {unreal_cls}">{}</strong></div>
</div>
<div class="spread">
  <h2>Open positions · {}</h2>
  <button type="button" class="link" data-action="go-history">Trade history →</button>
</div>
<div class="sheet">{open_rows}</div>
<p class="footnote">Short sale proceeds are included in cash. Gross exposure sums absolute long and short notionals; net exposure preserves direction. FIFO postings are reconciled before marking a period final. Stale marks are labeled explicitly and never substituted with zero prices.</p>"#,
        escape_html(&p.as_of_label),
        escape_html(&p.timezone),
        p.starting_equity.format_usd(),
        p.net_exposure.format_value_usd(),
        p.working_orders_count,
        p.equity.format_usd(),
        p.net_pnl.format_signed_usd(),
        format_signed_pct(p.return_pct),
        p.max_drawdown_pct,
        p.closed_wins,
        p.closed_losses,
        p.total_fees.format_usd(),
        p.closed_trades_count,
        p.cash.format_usd(),
        p.gross_exposure.format_usd(),
        p.realized_pnl.format_signed_usd(),
        p.unrealized_pnl.format_signed_usd(),
        p.open_positions.len(),
    ));

    draw_portfolio_chart(doc, p, state.eq_hover_idx);
}

/// Renders Tab 3: History (period rollup + paginated reverse-chronological ledger).
pub fn render_history(doc: &Document, state: &AppState) {
    let filtered = state.history_filtered();
    let done: Vec<&Opportunity> = filtered
        .iter()
        .copied()
        .filter(|o| o.status == OpportunityStatus::Closed)
        .collect();
    let live: Vec<&Opportunity> = filtered
        .iter()
        .copied()
        .filter(|o| o.status == OpportunityStatus::Open)
        .collect();

    let sum_pnl = |items: &[&Opportunity]| -> Money {
        items
            .iter()
            .fold(Money::ZERO, |acc, o| (acc + o.pnl).round_cents())
    };
    let net_pnl = sum_pnl(&filtered);
    let real_pnl = sum_pnl(&done);
    let unreal_pnl = sum_pnl(&live);
    let total_fees = filtered
        .iter()
        .fold(Money::ZERO, |acc, o| (acc + o.fee).round_cents());
    let wins = done.iter().filter(|o| o.pnl.is_positive()).count();
    let losses = done.len().saturating_sub(wins);

    if let Some(rollup) = by_id(doc, "rollup") {
        let count = filtered.len();
        rollup.set_inner_html(&format!(
            r#"<div class="metrics">
  <div><small>Net P&amp;L</small><strong class="num {}">{}</strong></div>
  <div><small>Realized</small><strong class="num {}">{}</strong></div>
  <div><small>Unrealized</small><strong class="num {}">{}</strong></div>
  <div><small>Closed wins / losses</small><strong class="num">{wins} / {losses}</strong></div>
</div>
<div class="spread wrap subhead">
  <h2>{count} {}</h2>
  <small>By decision time · Newest first · Fees <span class="num">{}</span></small>
</div>"#,
            money_polarity(net_pnl),
            net_pnl.format_signed_usd(),
            money_polarity(real_pnl),
            real_pnl.format_signed_usd(),
            money_polarity(unreal_pnl),
            unreal_pnl.format_signed_usd(),
            if count == 1 { "result" } else { "results" },
            total_fees.format_usd(),
        ));
    }

    let page_size = 12usize;
    let total_pages = filtered.len().div_ceil(page_size).max(1);
    let page = state.hist_page.min(total_pages - 1);
    let start = page * page_size;
    let end = (start + page_size).min(filtered.len());
    let rows = &filtered[start..end];

    if let Some(ledger) = by_id(doc, "ledger") {
        if rows.is_empty() {
            let msg = if !state.hist_from.is_empty()
                && !state.hist_to.is_empty()
                && state.hist_to < state.hist_from
            {
                "Choose an end date on or after the start date."
            } else {
                "No matching cases. Try a different date range or reset the filters."
            };
            ledger.set_inner_html(&format!(r#"<div class="empty">{msg}</div>"#));
        } else {
            let head = r#"<div class="record head">
  <span>Decision ET</span>
  <span>Symbol</span>
  <span>Shares</span>
  <span>Entry</span>
  <span>Exit / mark</span>
  <span>Yes</span>
  <span>Outcome</span>
  <span>Net P&amp;L</span>
</div>"#;
            let body = rows
                .iter()
                .map(|opp| {
                    let filled = opp.status.is_filled();
                    let shares = if filled {
                        format_signed_qty(opp.signed_qty)
                    } else {
                        "—".to_string()
                    };
                    let entry = if filled {
                        opp.entry_price.format_usd()
                    } else {
                        "—".to_string()
                    };
                    let exit_or_mark = if filled {
                        opp.exit_price.unwrap_or(opp.mark_price).format_usd()
                    } else {
                        "—".to_string()
                    };
                    let pnl_cell = if filled {
                        format!(
                            r#"<span class="num {}" data-k="Net P&amp;L">{}</span>"#,
                            money_polarity(opp.pnl),
                            opp.pnl.format_signed_usd()
                        )
                    } else {
                        r#"<span class="num" data-k="Net P&amp;L">—</span>"#.to_string()
                    };
                    let outcome_html = match opp.status {
                        OpportunityStatus::Researching => {
                            r#"<span class="status-researching"><span class="live-dot"></span>Researching…</span>"#
                                .to_string()
                        }
                        OpportunityStatus::Voting => {
                            r#"<span class="status-voting"><span class="live-dot"></span>Voting…</span>"#
                                .to_string()
                        }
                        s => escape_html(s.label()),
                    };
                    format!(
                        r#"<button type="button" class="record" data-opp-id="{}" data-origin="history">
  <span><strong>{}</strong><small class="num">{}</small></span>
  <span class="sym-cell">{}<span><strong>{}</strong><small>{}</small></span></span>
  <span class="num" data-k="Shares">{shares}</span>
  <span class="num" data-k="Entry">{entry}</span>
  <span class="num" data-k="Exit / mark">{exit_or_mark}</span>
  <span class="num" data-k="Yes">{} / {}</span>
  <span data-k="Outcome">{outcome_html}</span>
  {pnl_cell}
</button>"#,
                        escape_html(&opp.id),
                        escape_html(&opp.day_label),
                        escape_html(&opp.detected_et),
                        symbol_avatar_html(
                            &opp.symbol,
                            "sm",
                            state.session_probe.logokit_token.as_deref(),
                            &state.failed_logos,
                        ),
                        escape_html(&opp.symbol),
                        opp.side.label(),
                        opp.tally.yes_count,
                        opp.tally.panel_size,
                    )
                })
                .collect::<Vec<_>>()
                .join("");
            ledger.set_inner_html(&format!("{head}{body}"));
        }
    }

    if let Some(pager) = by_id(doc, "hist-pager") {
        let range_lbl = if filtered.is_empty() {
            "No matches".to_string()
        } else {
            format!("{}–{} of {}", start + 1, end, filtered.len())
        };
        let prev_dis = if page == 0 { "disabled" } else { "" };
        let next_dis = if page + 1 >= total_pages { "disabled" } else { "" };
        pager.set_inner_html(&format!(
            r#"<span>{range_lbl}</span>
<button type="button" data-page="hist" data-step="-1" {prev_dis}>Previous</button>
<button type="button" data-page="hist" data-step="1" {next_dis}>Next</button>"#
        ));
    }
}

/// Populates and opens the Native `<dialog>` showing syntax-highlighted raw OpenRouter Ballot JSON & SHA-256 digest.
/// Returns the raw JSON string so the Copy button can place it on the clipboard cleanly.
pub fn open_ballot_dialog(doc: &Document, opp: &Opportunity) -> String {
    let raw_json = serde_json::to_string_pretty(&opp.sample_ballot_request)
        .unwrap_or_else(|_| "{}".to_string());

    if let Some(sub) = by_id(doc, "ballot-dialog-sub") {
        sub.set_text_content(Some(&format!(
            "{} v{} · POST /api/v1/decisions · {} · allow_fallbacks: {}",
            opp.id,
            opp.revision,
            opp.sample_ballot_request.model,
            opp.sample_ballot_request.provider.allow_fallbacks
        )));
    }

    if let Some(bar) = by_id(doc, "ballot-digest-bar") {
        let only_routes = opp.sample_ballot_request.provider.only.join(", ");
        bar.set_inner_html(&format!(
            r#"<span><strong>SHA-256 Packet Digest</strong> <span class="digest-hash">{}</span></span>
<span class="mono small">only: [{}] · fallbacks disabled</span>"#,
            escape_html(&opp.packet_digest),
            escape_html(&only_routes),
        ));
    }

    if let Some(pre) = by_id(doc, "ballot-json-code") {
        pre.set_inner_html(&format!("<code>{}</code>", highlight_json(&raw_json)));
    }

    if let Some(btn) = by_id(doc, "btn-copy-ballot") {
        btn.set_text_content(Some("Copy JSON"));
    }

    if let Some(dlg) = doc
        .get_element_by_id("ballot-dialog")
        .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
        && !dlg.open()
    {
        let _ = dlg.show_modal();
    }

    raw_json
}
