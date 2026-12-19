mod charts;
mod format;
mod net;
mod render;
mod state;

use crate::charts::{draw_portfolio_chart, equity_index_from_x, opp_index_from_x};
use crate::net::{
    build_ws_url, fetch_session, post_local_owner_login, post_logout, start_google_oidc,
    with_view_transition,
};
use crate::render::{
    open_ballot_dialog, patch_marks_dom, redraw_selected_chart, render_active_view,
    render_auth_gate, render_chrome, render_desk, render_history, render_news, render_rail,
    render_tape_ticker, sync_auth_shells, sync_replay_controls, sync_tabs, sync_theme,
};
use crate::state::{
    ActiveTab, AppState, AuthPhase, BackOrigin, HistoryStatusFilter, MobilePane, RailStatusFilter,
    TapeTickerState, WsConnStatus,
};
use cream_core::protocol::{WsClientMessage, WsServerMessage};
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    CloseEvent, Document, Element, Event, HtmlCanvasElement, HtmlDialogElement, HtmlElement,
    HtmlImageElement, HtmlInputElement, HtmlSelectElement, KeyboardEvent, MessageEvent, MouseEvent,
    PointerEvent, ResizeObserver, WebSocket, Window,
};

#[derive(Default)]
struct RuntimeHandles {
    ws: Option<WebSocket>,
    reconnect_timer: Option<i32>,
    ping_timer: Option<i32>,
    replay_timer: Option<i32>,
    reconnect_attempt: u32,
    intentional_close: bool,
    last_ballot_json: String,
    _resize_observer: Option<ResizeObserver>,
}

#[derive(Clone)]
struct Controller {
    win: Window,
    doc: Document,
    state: Rc<RefCell<AppState>>,
    handles: Rc<RefCell<RuntimeHandles>>,
}

impl Controller {
    fn init_theme(&self) {
        let stored = self
            .win
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item("cream_theme").ok().flatten());
        let dark = match stored.as_deref() {
            Some("dark") => true,
            Some("light") => false,
            _ => self
                .win
                .match_media("(prefers-color-scheme: dark)")
                .ok()
                .flatten()
                .is_some_and(|m| m.matches()),
        };
        self.state.borrow_mut().dark_mode = dark;
        sync_theme(&self.doc, dark);

        // Restore permanently cached missing/404 logo keys so they are never re-requested across reloads.
        if let Some(raw) = self
            .win
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item("cream_logo_miss_v3").ok().flatten())
            && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
        {
            self.state.borrow_mut().failed_logos.extend(list);
        }
    }

    fn toggle_theme(&self) {
        let ctrl = self.clone();
        with_view_transition(&self.doc, move || {
            let dark = {
                let mut st = ctrl.state.borrow_mut();
                st.dark_mode = !st.dark_mode;
                st.dark_mode
            };
            if let Ok(Some(storage)) = ctrl.win.local_storage() {
                let _ = storage.set_item("cream_theme", if dark { "dark" } else { "light" });
            }
            sync_theme(&ctrl.doc, dark);

            let st = ctrl.state.borrow();
            match st.auth_phase {
                AuthPhase::SignedOut => render_auth_gate(&ctrl.doc, &st),
                AuthPhase::Authenticated => match st.active_tab {
                    ActiveTab::Opportunities => redraw_selected_chart(&ctrl.doc, &st),
                    ActiveTab::Portfolio => {
                        if let Some(snap) = st.snapshot.as_ref() {
                            draw_portfolio_chart(&ctrl.doc, &snap.portfolio, st.eq_hover_idx);
                        }
                    }
                    ActiveTab::History => {}
                },
                AuthPhase::Booting => {}
            }
        });
    }

    fn clear_timers(&self) {
        let mut h = self.handles.borrow_mut();
        if let Some(id) = h.reconnect_timer.take() {
            self.win.clear_timeout_with_handle(id);
        }
        if let Some(id) = h.ping_timer.take() {
            self.win.clear_interval_with_handle(id);
        }
        if let Some(id) = h.replay_timer.take() {
            self.win.clear_timeout_with_handle(id);
        }
    }

    fn close_ws(&self, intentional: bool) {
        self.clear_timers();
        let mut h = self.handles.borrow_mut();
        h.intentional_close = intentional;
        if let Some(ws) = h.ws.take() {
            ws.set_onopen(None);
            ws.set_onmessage(None);
            ws.set_onerror(None);
            ws.set_onclose(None);
            let _ = ws.close();
        }
    }

    fn stop_replay(&self, clear_spotlight: bool) {
        if let Some(id) = self.handles.borrow_mut().replay_timer.take() {
            self.win.clear_timeout_with_handle(id);
        }
        {
            let mut st = self.state.borrow_mut();
            st.replay_active = false;
            if clear_spotlight {
                st.spotlight_step = None;
            }
        }
        let st = self.state.borrow();
        sync_replay_controls(&self.doc, &st);
        redraw_selected_chart(&self.doc, &st);
    }

    fn toggle_replay(&self) {
        let is_running = self.state.borrow().replay_active;
        if is_running {
            self.stop_replay(true);
            return;
        }
        let step_count = self
            .state
            .borrow()
            .selected_opportunity()
            .map(|o| o.timeline.len())
            .unwrap_or(0);
        if step_count == 0 {
            return;
        }
        self.state.borrow_mut().replay_active = true;
        self.advance_replay_step(0);
    }

    fn advance_replay_step(&self, idx: usize) {
        let step_count = self
            .state
            .borrow()
            .selected_opportunity()
            .map(|o| o.timeline.len())
            .unwrap_or(0);

        if !self.state.borrow().replay_active || idx >= step_count {
            self.stop_replay(true);
            return;
        }

        self.state.borrow_mut().spotlight_step = Some(idx);
        {
            let st = self.state.borrow();
            sync_replay_controls(&self.doc, &st);
            redraw_selected_chart(&self.doc, &st);
        }

        let ctrl = self.clone();
        let cb = Closure::once(move || {
            ctrl.advance_replay_step(idx + 1);
        });
        if let Ok(handle) = self.win.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            780,
        ) {
            self.handles.borrow_mut().replay_timer = Some(handle);
        }
        cb.forget();
    }

    fn spotlight_timeline_step(&self, idx: usize) {
        // Stop auto-replay if running, then toggle/set manual spotlight on `idx`
        if let Some(id) = self.handles.borrow_mut().replay_timer.take() {
            self.win.clear_timeout_with_handle(id);
        }
        {
            let mut st = self.state.borrow_mut();
            st.replay_active = false;
            if st.spotlight_step == Some(idx) {
                st.spotlight_step = None;
            } else {
                st.spotlight_step = Some(idx);
            }
        }
        let st = self.state.borrow();
        sync_replay_controls(&self.doc, &st);
        redraw_selected_chart(&self.doc, &st);
    }

    fn switch_tab(&self, tab: ActiveTab, pane: MobilePane, restore_scroll: bool) {
        self.stop_replay(true);
        let ctrl = self.clone();
        with_view_transition(&self.doc, move || {
            let scroll_y = {
                let mut st = ctrl.state.borrow_mut();
                if tab != ActiveTab::Opportunities || pane == MobilePane::List {
                    st.origin = None;
                }
                st.active_tab = tab;
                st.mobile_pane = pane;
                st.opp_hover_idx = None;
                st.eq_hover_idx = None;
                if restore_scroll { st.scroll_restore_y } else { 0.0 }
            };
            let mut st = ctrl.state.borrow_mut();
            render_active_view(&ctrl.doc, &mut st);
            ctrl.win.scroll_to_with_x_and_y(0.0, scroll_y);
        });
    }

    fn select_opportunity(&self, opp_id: String, origin: Option<BackOrigin>) {
        self.stop_replay(true);
        let current_scroll = self.win.scroll_y().unwrap_or(0.0);
        let ctrl = self.clone();
        let (tab_changed, opp_changed) = {
            let st = self.state.borrow();
            let tc = st.active_tab != ActiveTab::Opportunities
                || st.mobile_pane != MobilePane::Detail;
            let oc = st.selected_id.as_deref() != Some(opp_id.as_str());
            (tc, oc)
        };

        let apply = move || {
            {
                let mut st = ctrl.state.borrow_mut();
                st.selected_id = Some(opp_id);
                st.opp_hover_idx = None;
                st.spotlight_step = None;
                if let Some(orig) = origin {
                    st.origin = Some(orig);
                    st.scroll_restore_y = current_scroll;
                } else {
                    st.origin = None;
                }
                st.active_tab = ActiveTab::Opportunities;
                st.mobile_pane = MobilePane::Detail;
            }
            let mut st = ctrl.state.borrow_mut();
            sync_tabs(&ctrl.doc, &st);
            render_rail(&ctrl.doc, &mut st);
            render_desk(&ctrl.doc, &mut st);
            if origin.is_some() || ctrl.win.scroll_y().unwrap_or(0.0) > 24.0 {
                ctrl.win.scroll_to_with_x_and_y(0.0, 0.0);
            }
        };

        if tab_changed || opp_changed {
            with_view_transition(&self.doc, apply);
        } else {
            apply();
        }
    }

    fn step_opportunity(&self, delta: isize) {
        let next_choice = {
            let st = self.state.borrow();
            let (list, _) = st.rail_filtered();
            if list.is_empty() {
                return;
            }
            let sel = st.selected_opportunity().map(|o| o.id.as_str()).unwrap_or("");
            let cur = list.iter().position(|o| o.id == sel).unwrap_or(0) as isize;
            let next = (cur + delta).clamp(0, (list.len() - 1) as isize) as usize;
            (list[next].id.clone(), next / 8)
        };
        self.state.borrow_mut().rail_page = next_choice.1;
        self.select_opportunity(next_choice.0, None);
    }

    fn open_ballot_modal(&self) {
        let raw = {
            let st = self.state.borrow();
            let Some(opp) = st.selected_opportunity() else {
                return;
            };
            open_ballot_dialog(&self.doc, opp)
        };
        self.handles.borrow_mut().last_ballot_json = raw;
    }

    fn open_shortcuts_modal(&self) {
        if let Some(dlg) = self
            .doc
            .get_element_by_id("shortcuts-dialog")
            .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
            && !dlg.open()
        {
            let _ = dlg.show_modal();
        }
    }

    fn copy_ballot_json(&self) {
        let json = self.handles.borrow().last_ballot_json.clone();
        if json.is_empty() {
            return;
        }
        let clipboard = self.win.navigator().clipboard();
        let promise = clipboard.write_text(&json);
        let doc = self.doc.clone();
        let win = self.win.clone();
        spawn_local(async move {
            let ok = wasm_bindgen_futures::JsFuture::from(promise).await.is_ok();
            if let Some(btn) = doc.get_element_by_id("btn-copy-ballot") {
                btn.set_text_content(Some(if ok { "Copied ✓" } else { "Copy failed" }));
                let doc2 = doc.clone();
                let reset = Closure::once(move || {
                    if let Some(b) = doc2.get_element_by_id("btn-copy-ballot") {
                        b.set_text_content(Some("Copy JSON"));
                    }
                });
                let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(
                    reset.as_ref().unchecked_ref(),
                    1600,
                );
                reset.forget();
            }
        });
    }

    fn schedule_mark_raf(&self) {
        {
            let mut st = self.state.borrow_mut();
            if st.raf_scheduled {
                return;
            }
            st.raf_scheduled = true;
        }
        let ctrl = self.clone();
        let cb = Closure::once(move || {
            let touched = {
                let mut st = ctrl.state.borrow_mut();
                st.raf_scheduled = false;
                st.flush_pending_marks()
            };
            if !touched.is_empty() {
                let mut st = ctrl.state.borrow_mut();
                patch_marks_dom(&ctrl.doc, &mut st, &touched);
            }
        });
        let _ = self.win.request_animation_frame(cb.as_ref().unchecked_ref());
        cb.forget();
    }

    fn handle_session_revoked(&self, reason: String) {
        self.close_ws(true);
        {
            let mut st = self.state.borrow_mut();
            st.clear_authenticated_data();
            st.ws_status = WsConnStatus::Revoked {
                reason: reason.clone(),
            };
            st.auth_phase = AuthPhase::SignedOut;
            st.auth_notice = Some(reason);
        }
        let st = self.state.borrow();
        sync_auth_shells(&self.doc, &st);
    }

    fn sign_out(&self) {
        self.close_ws(true);
        {
            let mut st = self.state.borrow_mut();
            st.clear_authenticated_data();
            st.ws_status = WsConnStatus::Disconnected;
            st.auth_phase = AuthPhase::SignedOut;
            st.auth_notice = None;
        }
        sync_auth_shells(&self.doc, &self.state.borrow());

        let ctrl = self.clone();
        spawn_local(async move {
            let _ = post_logout().await;
            if let Ok(probe) = fetch_session().await {
                ctrl.state.borrow_mut().session_probe = probe;
                let st = ctrl.state.borrow();
                if st.auth_phase == AuthPhase::SignedOut {
                    render_auth_gate(&ctrl.doc, &st);
                }
            }
        });
    }

    fn bootstrap_session(&self) {
        let ctrl = self.clone();
        spawn_local(async move {
            match fetch_session().await {
                Ok(probe) if probe.authenticated => {
                    {
                        let mut st = ctrl.state.borrow_mut();
                        st.session_probe = probe;
                        st.auth_notice = None;
                        st.auth_busy = false;
                        st.auth_phase = AuthPhase::Authenticated;
                    }
                    sync_auth_shells(&ctrl.doc, &ctrl.state.borrow());
                    ctrl.connect_ws();
                }
                Ok(probe) => {
                    {
                        let mut st = ctrl.state.borrow_mut();
                        st.session_probe = probe;
                        st.auth_busy = false;
                        st.auth_phase = AuthPhase::SignedOut;
                    }
                    sync_auth_shells(&ctrl.doc, &ctrl.state.borrow());
                }
                Err(err) => {
                    {
                        let mut st = ctrl.state.borrow_mut();
                        st.auth_busy = false;
                        st.auth_phase = AuthPhase::SignedOut;
                        st.auth_notice = Some(err);
                    }
                    sync_auth_shells(&ctrl.doc, &ctrl.state.borrow());
                }
            }
        });
    }

    fn connect_ws(&self) {
        self.close_ws(false);
        let after_cursor = self.state.borrow().last_cursor;
        let Ok(url) = build_ws_url(after_cursor) else {
            return;
        };

        {
            let mut st = self.state.borrow_mut();
            st.ws_status = WsConnStatus::Connecting;
            render_chrome(&self.doc, &st);
        }

        let Ok(ws) = WebSocket::new(&url) else {
            self.schedule_reconnect();
            return;
        };

        // onopen
        {
            let ctrl = self.clone();
            let ws_open = ws.clone();
            let onopen = Closure::<dyn FnMut()>::new(move || {
                ctrl.handles.borrow_mut().reconnect_attempt = 0;
                let resume_cursor = {
                    let mut st = ctrl.state.borrow_mut();
                    st.ws_status = WsConnStatus::Connected;
                    st.last_cursor
                };
                if resume_cursor > 0
                    && let Ok(msg) = serde_json::to_string(&WsClientMessage::Resume {
                        after_cursor: resume_cursor,
                    })
                {
                    let _ = ws_open.send_with_str(&msg);
                }
                render_chrome(&ctrl.doc, &ctrl.state.borrow());

                // Periodic lightweight liveness ping every 25s
                let ws_ping = ws_open.clone();
                let ping_cb = Closure::<dyn FnMut()>::new(move || {
                    if ws_ping.ready_state() == WebSocket::OPEN
                        && let Ok(msg) = serde_json::to_string(&WsClientMessage::Ping)
                    {
                        let _ = ws_ping.send_with_str(&msg);
                    }
                });
                if let Ok(handle) = ctrl
                    .win
                    .set_interval_with_callback_and_timeout_and_arguments_0(
                        ping_cb.as_ref().unchecked_ref(),
                        25_000,
                    )
                {
                    ctrl.handles.borrow_mut().ping_timer = Some(handle);
                }
                ping_cb.forget();
            });
            ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
            onopen.forget();
        }

        // onmessage
        {
            let ctrl = self.clone();
            let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
                let Some(text) = ev.data().as_string() else {
                    return;
                };
                let Ok(msg) = serde_json::from_str::<WsServerMessage>(&text) else {
                    return;
                };
                match msg {
                    WsServerMessage::Snapshot { snapshot } => {
                        let mut st = ctrl.state.borrow_mut();
                        st.apply_snapshot(*snapshot);
                        render_active_view(&ctrl.doc, &mut st);
                    }
                    WsServerMessage::JournalDelta { cursor, event, .. } => {
                        let mut st = ctrl.state.borrow_mut();
                        if st.apply_journal_delta(cursor, event) {
                            render_active_view(&ctrl.doc, &mut st);
                        }
                    }
                    WsServerMessage::MarkBatch { marks, .. } => {
                        ctrl.state.borrow_mut().queue_marks(marks);
                        ctrl.schedule_mark_raf();
                    }
                    WsServerMessage::TapeTicker {
                        tape_date,
                        tape_time_et,
                        elapsed_secs,
                        duration_secs,
                        events_processed,
                        news_processed,
                        finished,
                        trades_today,
                        max_trades_per_day,
                        tickers,
                    } => {
                        let mut st = ctrl.state.borrow_mut();
                        st.tape_ticker = Some(TapeTickerState {
                            tape_date,
                            tape_time_et,
                            elapsed_secs,
                            duration_secs,
                            events_processed,
                            news_processed,
                            finished,
                            trades_today,
                            max_trades_per_day,
                            tickers,
                        });
                        render_tape_ticker(&ctrl.doc, &mut st);
                    }
                    WsServerMessage::Heartbeat { cursor, server_utc } => {
                        {
                            let mut st = ctrl.state.borrow_mut();
                            if cursor > st.last_cursor {
                                st.last_cursor = cursor;
                                if let Some(snap) = st.snapshot.as_mut() {
                                    snap.cursor = cursor;
                                    snap.health.durable_cursor = cursor;
                                }
                            }
                            st.last_heartbeat_utc = Some(server_utc);
                        }
                        render_chrome(&ctrl.doc, &ctrl.state.borrow());
                    }
                    WsServerMessage::SessionRevoked { reason } => {
                        ctrl.handle_session_revoked(reason);
                    }
                }
            });
            ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
            onmessage.forget();
        }

        // onclose
        {
            let ctrl = self.clone();
            let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
                let intentional = ctrl.handles.borrow().intentional_close;
                if let Some(id) = ctrl.handles.borrow_mut().ping_timer.take() {
                    ctrl.win.clear_interval_with_handle(id);
                }
                if intentional || ctrl.state.borrow().auth_phase != AuthPhase::Authenticated {
                    return;
                }
                let code = ev.code();
                if code == 4401 || code == 1008 {
                    // Server rejected session auth; re-probe session and drop to sign-in gate
                    ctrl.handle_session_revoked(
                        "Owner session expired or was revoked. Sign in again to resume.".into(),
                    );
                    return;
                }
                ctrl.schedule_reconnect();
            });
            ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));
            onclose.forget();
        }

        self.handles.borrow_mut().ws = Some(ws);
    }

    fn schedule_reconnect(&self) {
        let (attempt, delay_ms) = {
            let mut h = self.handles.borrow_mut();
            h.reconnect_attempt = h.reconnect_attempt.saturating_add(1);
            let exp = h.reconnect_attempt.saturating_sub(1).min(5);
            let delay = (500u32 << exp).min(15_000);
            (h.reconnect_attempt, delay)
        };

        {
            let mut st = self.state.borrow_mut();
            st.ws_status = WsConnStatus::Reconnecting {
                attempt,
                retry_in_ms: delay_ms,
            };
            render_chrome(&self.doc, &st);
        }

        let ctrl = self.clone();
        let cb = Closure::once(move || {
            if ctrl.state.borrow().auth_phase == AuthPhase::Authenticated {
                ctrl.connect_ws();
            }
        });
        if let Ok(handle) = self.win.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            delay_ms as i32,
        ) {
            self.handles.borrow_mut().reconnect_timer = Some(handle);
        }
        cb.forget();
    }

    fn wire_events(&self) {
        // 1. Capturing error handler for missing LogoKit images -> cache miss permanently & reveal fallback (zero inline JS!)
        {
            let ctrl = self.clone();
            let on_img_err = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                if let Some(target) = ev.target()
                    && let Ok(img) = target.dyn_into::<HtmlImageElement>()
                {
                    if let Some(key) = img.get_attribute("data-logo-key") {
                        let mut st = ctrl.state.borrow_mut();
                        if st.failed_logos.insert(key) {
                            let items: Vec<&String> = st.failed_logos.iter().collect();
                            if let Ok(json) = serde_json::to_string(&items)
                                && let Ok(Some(storage)) = ctrl.win.local_storage()
                            {
                                let _ = storage.set_item("cream_logo_miss_v3", &json);
                            }
                        }
                    }
                    if let Ok(Some(brand_wrap)) = img.closest(".brand-logo") {
                        brand_wrap.remove();
                    } else if img.closest(".sym-avatar").ok().flatten().is_some() {
                        img.remove();
                    }
                }
            });
            let _ = self.doc.add_event_listener_with_callback_and_bool(
                "error",
                on_img_err.as_ref().unchecked_ref(),
                true,
            );
            on_img_err.forget();
        }

        // 2. Delegated Click Handler across entire document
        {
            let ctrl = self.clone();
            let on_click = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| {
                let Some(target_el) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };

                // Safari fallback for `<dialog closedby="any">`: clicking backdrop closes modal
                if target_el.tag_name().eq_ignore_ascii_case("DIALOG")
                    && let Ok(dlg) = target_el.clone().dyn_into::<HtmlDialogElement>()
                {
                    let rect = dlg.get_bounding_client_rect();
                    let x = f64::from(ev.client_x());
                    let y = f64::from(ev.client_y());
                    if x < rect.left() || x > rect.right() || y < rect.top() || y > rect.bottom() {
                        dlg.close();
                        return;
                    }
                }

                // Brand click returns cleanly to Opportunities tab
                if target_el.closest("#brand-home").ok().flatten().is_some() {
                    ctrl.switch_tab(ActiveTab::Opportunities, MobilePane::List, false);
                    return;
                }

                // Timeline step click -> spotlight on chart & evidence
                if let Ok(Some(li)) = target_el.closest("#events li[data-step-idx]")
                    && let Some(idx) = li
                        .get_attribute("data-step-idx")
                        .and_then(|s| s.parse::<usize>().ok())
                {
                    ctrl.spotlight_timeline_step(idx);
                    return;
                }

                let Ok(Some(btn)) = target_el.closest("button") else {
                    return;
                };

                // Specific button IDs
                let btn_id = btn.id();
                match btn_id.as_str() {
                    "nav-opps" => {
                        ctrl.switch_tab(ActiveTab::Opportunities, MobilePane::List, false);
                        return;
                    }
                    "nav-port" => {
                        ctrl.switch_tab(ActiveTab::Portfolio, MobilePane::List, false);
                        return;
                    }
                    "nav-history" => {
                        ctrl.switch_tab(ActiveTab::History, MobilePane::List, false);
                        return;
                    }
                    "btn-theme" => {
                        ctrl.toggle_theme();
                        return;
                    }
                    "btn-signout" => {
                        ctrl.sign_out();
                        return;
                    }
                    "btn-shortcuts" | "footer-shortcuts" => {
                        ctrl.open_shortcuts_modal();
                        return;
                    }
                    "btn-replay" => {
                        ctrl.toggle_replay();
                        return;
                    }
                    "btn-back" => {
                        let orig = ctrl.state.borrow().origin;
                        if let Some(o) = orig {
                            let tab = match o {
                                BackOrigin::Portfolio => ActiveTab::Portfolio,
                                BackOrigin::History => ActiveTab::History,
                            };
                            ctrl.switch_tab(tab, MobilePane::List, true);
                        }
                        return;
                    }
                    "btn-mobile-back" => {
                        ctrl.switch_tab(ActiveTab::Opportunities, MobilePane::List, false);
                        return;
                    }
                    "btn-copy-ballot" => {
                        ctrl.copy_ballot_json();
                        return;
                    }
                    "btn-close-ballot" => {
                        if let Some(dlg) = ctrl
                            .doc
                            .get_element_by_id("ballot-dialog")
                            .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
                        {
                            dlg.close();
                        }
                        return;
                    }
                    "btn-close-shortcuts" => {
                        if let Some(dlg) = ctrl
                            .doc
                            .get_element_by_id("shortcuts-dialog")
                            .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
                        {
                            dlg.close();
                        }
                        return;
                    }
                    "hist-reset" => {
                        ctrl.reset_history_filters();
                        return;
                    }
                    _ => {}
                }

                // Data-action handlers
                if let Some(action) = btn.get_attribute("data-action") {
                    match action.as_str() {
                        "google-signin" => {
                            start_google_oidc();
                            return;
                        }
                        "local-owner-signin" => {
                            let c2 = ctrl.clone();
                            {
                                let mut st = c2.state.borrow_mut();
                                st.auth_busy = true;
                                st.auth_notice = None;
                                render_auth_gate(&c2.doc, &st);
                            }
                            spawn_local(async move {
                                match post_local_owner_login().await {
                                    Ok(()) => c2.bootstrap_session(),
                                    Err(err) => {
                                        let mut st = c2.state.borrow_mut();
                                        st.auth_busy = false;
                                        st.auth_notice = Some(err);
                                        render_auth_gate(&c2.doc, &st);
                                    }
                                }
                            });
                            return;
                        }
                        "toggle-theme" => {
                            ctrl.toggle_theme();
                            return;
                        }
                        "toggle-newer" => {
                            let mut st = ctrl.state.borrow_mut();
                            st.rail_newer = !st.rail_newer;
                            st.rail_page = 0;
                            render_rail(&ctrl.doc, &mut st);
                            return;
                        }
                        "rail-clear" => {
                            ctrl.reset_rail_filters();
                            return;
                        }
                        "open-ballot" => {
                            ctrl.open_ballot_modal();
                            return;
                        }
                        "go-history" => {
                            ctrl.switch_tab(ActiveTab::History, MobilePane::List, false);
                            return;
                        }
                        _ => {}
                    }
                }

                // Opportunity selection from Rail, News, Portfolio, or History
                if let Some(opp_id) = btn.get_attribute("data-opp-id") {
                    let origin = match btn.get_attribute("data-origin").as_deref() {
                        Some("port") => Some(BackOrigin::Portfolio),
                        Some("history") => Some(BackOrigin::History),
                        _ => None,
                    };
                    ctrl.select_opportunity(opp_id, origin);
                    return;
                }

                // News filter toggle
                if let Some(nf) = btn.get_attribute("data-news-filter") {
                    ctrl.state.borrow_mut().news_linked_only = nf == "linked";
                    render_news(&ctrl.doc, &ctrl.state.borrow());
                    return;
                }

                // Pagers (Rail / History)
                if let (Some(scope), Some(step_s)) =
                    (btn.get_attribute("data-page"), btn.get_attribute("data-step"))
                {
                    let step = step_s.parse::<isize>().unwrap_or(0);
                    if scope == "rail" {
                        let mut st = ctrl.state.borrow_mut();
                        st.rail_page = (st.rail_page as isize + step).max(0) as usize;
                        render_rail(&ctrl.doc, &mut st);
                    } else if scope == "hist" {
                        {
                            let mut st = ctrl.state.borrow_mut();
                            st.hist_page = (st.hist_page as isize + step).max(0) as usize;
                        }
                        render_history(&ctrl.doc, &ctrl.state.borrow());
                        ctrl.win.scroll_to_with_x_and_y(0.0, 0.0);
                    }
                }
            });
            let _ = self.doc.add_event_listener_with_callback(
                "click",
                on_click.as_ref().unchecked_ref(),
            );
            on_click.forget();
        }

        // 3. Search & Filter Inputs
        self.wire_input_filters();

        // 4. High-DPI Canvas Pointer Scrubbing (Opportunity Chart + Portfolio Equity/DD Chart)
        self.wire_canvas_scrubbing();

        // 5. Global Keyboard Shortcuts
        self.wire_keyboard_shortcuts();

        // 6. ResizeObserver for flicker-free High-DPI canvas redraws
        self.wire_resize_observer();
    }

    fn reset_rail_filters(&self) {
        if let Some(el) = self
            .doc
            .get_element_by_id("rail-search")
            .and_then(|e| e.dyn_into::<HtmlInputElement>().ok())
        {
            el.set_value("");
        }
        if let Some(el) = self
            .doc
            .get_element_by_id("rail-status")
            .and_then(|e| e.dyn_into::<HtmlSelectElement>().ok())
        {
            el.set_value("highlights");
        }
        let mut st = self.state.borrow_mut();
        st.rail_search.clear();
        st.rail_status = RailStatusFilter::Highlights;
        st.rail_page = 0;
        render_rail(&self.doc, &mut st);
    }

    fn reset_history_filters(&self) {
        for id in ["hist-search", "hist-from", "hist-to"] {
            if let Some(el) = self
                .doc
                .get_element_by_id(id)
                .and_then(|e| e.dyn_into::<HtmlInputElement>().ok())
            {
                el.set_value("");
            }
        }
        if let Some(el) = self
            .doc
            .get_element_by_id("hist-status")
            .and_then(|e| e.dyn_into::<HtmlSelectElement>().ok())
        {
            el.set_value(HistoryStatusFilter::Trades.as_value());
        }
        {
            let mut st = self.state.borrow_mut();
            st.hist_search.clear();
            st.hist_from.clear();
            st.hist_to.clear();
            st.hist_status = HistoryStatusFilter::Trades;
            st.hist_page = 0;
        }
        render_history(&self.doc, &self.state.borrow());
    }

    fn wire_input_filters(&self) {
        // Rail search
        if let Some(el) = self.doc.get_element_by_id("rail-search") {
            let ctrl = self.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(inp) = ev.target().and_then(|t| t.dyn_into::<HtmlInputElement>().ok()) else {
                    return;
                };
                let val = inp.value();
                let mut st = ctrl.state.borrow_mut();
                if st.rail_status == RailStatusFilter::Highlights && !val.is_empty() {
                    st.rail_status = RailStatusFilter::All;
                    if let Some(sel) = ctrl
                        .doc
                        .get_element_by_id("rail-status")
                        .and_then(|e| e.dyn_into::<HtmlSelectElement>().ok())
                    {
                        sel.set_value(st.rail_status.as_value());
                    }
                }
                st.rail_search = val;
                st.rail_page = 0;
                render_rail(&ctrl.doc, &mut st);
            });
            let _ = el.add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // Rail status select
        if let Some(el) = self.doc.get_element_by_id("rail-status") {
            let ctrl = self.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(sel) = ev.target().and_then(|t| t.dyn_into::<HtmlSelectElement>().ok()) else {
                    return;
                };
                let filter = RailStatusFilter::from_value(&sel.value());
                let mut st = ctrl.state.borrow_mut();
                st.rail_status = filter;
                if filter == RailStatusFilter::Highlights {
                    st.rail_search.clear();
                    if let Some(inp) = ctrl
                        .doc
                        .get_element_by_id("rail-search")
                        .and_then(|e| e.dyn_into::<HtmlInputElement>().ok())
                    {
                        inp.set_value("");
                    }
                }
                st.rail_page = 0;
                render_rail(&ctrl.doc, &mut st);
            });
            let _ = el.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
            cb.forget();
        }

        // History inputs
        for id in ["hist-search", "hist-from", "hist-to"] {
            if let Some(el) = self.doc.get_element_by_id(id) {
                let ctrl = self.clone();
                let key = id.to_string();
                let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                    let Some(inp) = ev.target().and_then(|t| t.dyn_into::<HtmlInputElement>().ok()) else {
                        return;
                    };
                    let val = inp.value();
                    {
                        let mut st = ctrl.state.borrow_mut();
                        match key.as_str() {
                            "hist-search" => st.hist_search = val,
                            "hist-from" => st.hist_from = val,
                            "hist-to" => st.hist_to = val,
                            _ => {}
                        }
                        st.hist_page = 0;
                    }
                    render_history(&ctrl.doc, &ctrl.state.borrow());
                });
                let _ = el.add_event_listener_with_callback("input", cb.as_ref().unchecked_ref());
                cb.forget();
            }
        }

        if let Some(el) = self.doc.get_element_by_id("hist-status") {
            let ctrl = self.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
                let Some(sel) = ev.target().and_then(|t| t.dyn_into::<HtmlSelectElement>().ok()) else {
                    return;
                };
                let filter = HistoryStatusFilter::from_value(&sel.value());
                {
                    let mut st = ctrl.state.borrow_mut();
                    st.hist_status = filter;
                    st.hist_page = 0;
                }
                render_history(&ctrl.doc, &ctrl.state.borrow());
            });
            let _ = el.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
            cb.forget();
        }
    }

    fn wire_canvas_scrubbing(&self) {
        // Opportunity Canvas pointer scrub
        if let Some(canvas_el) = self.doc.get_element_by_id("opp-chart-canvas") {
            let ctrl_move = self.clone();
            let on_move = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
                let Some(canvas) = ev
                    .current_target()
                    .and_then(|t| t.dyn_into::<HtmlCanvasElement>().ok())
                else {
                    return;
                };
                let next_idx = {
                    let st = ctrl_move.state.borrow();
                    st.selected_opportunity()
                        .and_then(|opp| opp_index_from_x(&canvas, opp, f64::from(ev.client_x())))
                };
                let changed = {
                    let mut st = ctrl_move.state.borrow_mut();
                    if st.opp_hover_idx != next_idx {
                        st.opp_hover_idx = next_idx;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    redraw_selected_chart(&ctrl_move.doc, &ctrl_move.state.borrow());
                }
            });
            let _ = canvas_el
                .add_event_listener_with_callback("pointermove", on_move.as_ref().unchecked_ref());
            on_move.forget();

            let ctrl_leave = self.clone();
            let on_leave = Closure::<dyn FnMut(PointerEvent)>::new(move |_ev: PointerEvent| {
                let was_some = ctrl_leave.state.borrow_mut().opp_hover_idx.take().is_some();
                if was_some {
                    redraw_selected_chart(&ctrl_leave.doc, &ctrl_leave.state.borrow());
                }
            });
            let _ = canvas_el.add_event_listener_with_callback(
                "pointerleave",
                on_leave.as_ref().unchecked_ref(),
            );
            on_leave.forget();
        }

        // Delegated Portfolio Equity + Drawdown Canvas pointer scrub (survives `#book` re-renders)
        if let Some(book_el) = self.doc.get_element_by_id("book") {
            let ctrl_move = self.clone();
            let on_move = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| {
                let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
                    return;
                };
                if target.id() != "eq-chart-canvas" {
                    let was_some = ctrl_move.state.borrow_mut().eq_hover_idx.take().is_some();
                    if was_some {
                        let st = ctrl_move.state.borrow();
                        if let Some(snap) = st.snapshot.as_ref() {
                            draw_portfolio_chart(&ctrl_move.doc, &snap.portfolio, None);
                        }
                    }
                    return;
                }
                let Ok(canvas) = target.dyn_into::<HtmlCanvasElement>() else {
                    return;
                };
                let next_idx = {
                    let st = ctrl_move.state.borrow();
                    st.snapshot.as_ref().and_then(|snap| {
                        equity_index_from_x(&canvas, &snap.portfolio, f64::from(ev.client_x()))
                    })
                };
                let changed = {
                    let mut st = ctrl_move.state.borrow_mut();
                    if st.eq_hover_idx != next_idx {
                        st.eq_hover_idx = next_idx;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    let st = ctrl_move.state.borrow();
                    if let Some(snap) = st.snapshot.as_ref() {
                        draw_portfolio_chart(&ctrl_move.doc, &snap.portfolio, st.eq_hover_idx);
                    }
                }
            });
            let _ = book_el
                .add_event_listener_with_callback("pointermove", on_move.as_ref().unchecked_ref());
            on_move.forget();

            let ctrl_leave = self.clone();
            let on_leave = Closure::<dyn FnMut(PointerEvent)>::new(move |_ev: PointerEvent| {
                let was_some = ctrl_leave.state.borrow_mut().eq_hover_idx.take().is_some();
                if was_some {
                    let st = ctrl_leave.state.borrow();
                    if let Some(snap) = st.snapshot.as_ref() {
                        draw_portfolio_chart(&ctrl_leave.doc, &snap.portfolio, None);
                    }
                }
            });
            let _ = book_el.add_event_listener_with_callback(
                "pointerleave",
                on_leave.as_ref().unchecked_ref(),
            );
            on_leave.forget();
        }
    }

    fn wire_keyboard_shortcuts(&self) {
        let ctrl = self.clone();
        let on_key = Closure::<dyn FnMut(KeyboardEvent)>::new(move |ev: KeyboardEvent| {
            if ev.meta_key() || ev.ctrl_key() || ev.alt_key() {
                return;
            }
            if ctrl.state.borrow().auth_phase != AuthPhase::Authenticated {
                if ev.key() == "d" {
                    ctrl.toggle_theme();
                }
                return;
            }

            let key = ev.key();
            let typing = ctrl
                .doc
                .active_element()
                .map(|el| {
                    let tag = el.tag_name();
                    tag.eq_ignore_ascii_case("INPUT")
                        || tag.eq_ignore_ascii_case("SELECT")
                        || tag.eq_ignore_ascii_case("TEXTAREA")
                })
                .unwrap_or(false);

            if typing {
                if key == "Escape"
                    && let Some(el) = ctrl
                        .doc
                        .active_element()
                        .and_then(|e| e.dyn_into::<HtmlElement>().ok())
                {
                    let _ = el.blur();
                }
                return;
            }

            match key.as_str() {
                "Enter" | " " => {
                    if let Some(active) = ctrl.doc.active_element()
                        && let Ok(Some(li)) = active.closest("#events li[data-step-idx]")
                        && let Some(idx) = li
                            .get_attribute("data-step-idx")
                            .and_then(|s| s.parse::<usize>().ok())
                    {
                        ev.prevent_default();
                        ctrl.spotlight_timeline_step(idx);
                    }
                }
                "1" => {
                    ev.prevent_default();
                    ctrl.switch_tab(ActiveTab::Opportunities, MobilePane::List, false);
                }
                "2" => {
                    ev.prevent_default();
                    ctrl.switch_tab(ActiveTab::Portfolio, MobilePane::List, false);
                }
                "3" => {
                    ev.prevent_default();
                    ctrl.switch_tab(ActiveTab::History, MobilePane::List, false);
                }
                "j" => {
                    if ctrl.state.borrow().active_tab == ActiveTab::Opportunities {
                        ev.prevent_default();
                        ctrl.step_opportunity(1);
                    }
                }
                "k" => {
                    if ctrl.state.borrow().active_tab == ActiveTab::Opportunities {
                        ev.prevent_default();
                        ctrl.step_opportunity(-1);
                    }
                }
                "/" => {
                    ev.prevent_default();
                    let target_id = if ctrl.state.borrow().active_tab == ActiveTab::History {
                        "hist-search"
                    } else {
                        "rail-search"
                    };
                    if let Some(inp) = ctrl
                        .doc
                        .get_element_by_id(target_id)
                        .and_then(|e| e.dyn_into::<HtmlElement>().ok())
                    {
                        let _ = inp.focus();
                    }
                }
                "r" => {
                    if ctrl.state.borrow().active_tab == ActiveTab::Opportunities {
                        ev.prevent_default();
                        ctrl.toggle_replay();
                    }
                }
                "b" => {
                    if ctrl.state.borrow().active_tab == ActiveTab::Opportunities {
                        ev.prevent_default();
                        ctrl.open_ballot_modal();
                    }
                }
                "d" => {
                    ev.prevent_default();
                    ctrl.toggle_theme();
                }
                "?" => {
                    ev.prevent_default();
                    ctrl.open_shortcuts_modal();
                }
                "Escape" => {
                    // Close open dialogs first, else clear replay/spotlight, else return to origin
                    let mut closed_dialog = false;
                    for id in ["ballot-dialog", "shortcuts-dialog"] {
                        if let Some(dlg) = ctrl
                            .doc
                            .get_element_by_id(id)
                            .and_then(|e| e.dyn_into::<HtmlDialogElement>().ok())
                            && dlg.open()
                        {
                            dlg.close();
                            closed_dialog = true;
                        }
                    }
                    if closed_dialog {
                        return;
                    }
                    let has_replay = {
                        let st = ctrl.state.borrow();
                        st.replay_active || st.spotlight_step.is_some()
                    };
                    if has_replay {
                        ctrl.stop_replay(true);
                        return;
                    }
                    let orig = ctrl.state.borrow().origin;
                    if let Some(o) = orig {
                        let tab = match o {
                            BackOrigin::Portfolio => ActiveTab::Portfolio,
                            BackOrigin::History => ActiveTab::History,
                        };
                        ctrl.switch_tab(tab, MobilePane::List, true);
                    }
                }
                _ => {}
            }
        });
        let _ = self
            .doc
            .add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
        on_key.forget();
    }

    fn wire_resize_observer(&self) {
        let ctrl = self.clone();
        let cb = Closure::<dyn FnMut(js_sys::Array)>::new(move |_entries: js_sys::Array| {
            let st = ctrl.state.borrow();
            if st.auth_phase != AuthPhase::Authenticated {
                return;
            }
            match st.active_tab {
                ActiveTab::Opportunities => redraw_selected_chart(&ctrl.doc, &st),
                ActiveTab::Portfolio => {
                    if let Some(snap) = st.snapshot.as_ref() {
                        draw_portfolio_chart(&ctrl.doc, &snap.portfolio, st.eq_hover_idx);
                    }
                }
                ActiveTab::History => {}
            }
        });

        if let Ok(ro) = ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            if let Some(shell) = self.doc.get_element_by_id("opp-chart-shell") {
                ro.observe(&shell);
            }
            if let Some(book) = self.doc.get_element_by_id("book") {
                ro.observe(&book);
            }
            self.handles.borrow_mut()._resize_observer = Some(ro);
        }
        cb.forget();
    }
}

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    let win = web_sys::window().ok_or_else(|| JsValue::from_str("No window"))?;
    let doc = win
        .document()
        .ok_or_else(|| JsValue::from_str("No document"))?;

    let ctrl = Controller {
        win,
        doc,
        state: Rc::new(RefCell::new(AppState::default())),
        handles: Rc::new(RefCell::new(RuntimeHandles::default())),
    };

    ctrl.init_theme();
    ctrl.wire_events();
    ctrl.bootstrap_session();
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::format::{escape_html, highlight_json};
    use crate::state::{AppState, HistoryStatusFilter, RailStatusFilter};
    use cream_core::fixture::generate_synthetic_session;
    use cream_core::money::Money;
    use cream_core::policy::{CoverageLevel, EngineMode, FeedHealth};
    use cream_core::protocol::{DashboardSnapshot, MarkTick, SessionUser};

    fn test_snapshot() -> DashboardSnapshot {
        let session = generate_synthetic_session();
        DashboardSnapshot {
            cursor: 100,
            mode: EngineMode::Replay,
            owner: SessionUser {
                subject: "owner-1".into(),
                issuer: "https://accounts.google.com".into(),
                email: "owner@cream.local".into(),
                display_name: "Owner".into(),
                auth_method: "local_replay".into(),
                expires_utc: "2026-12-19T00:00:00Z".into(),
            },
            health: FeedHealth {
                mode: EngineMode::Replay,
                entries_paused: false,
                policy_version: 1,
                overall_coverage: CoverageLevel::ReplaySynthetic,
                storage_healthy: true,
                exclusive_lease_held: true,
                durable_cursor: 100,
                active_ws_clients: 1,
                opra_slots_used: 1,
                opra_slots_limit: 1000,
                channels: vec![],
            },
            portfolio: session.portfolio,
            opportunities: session.opportunities,
            news: session.news,
        }
    }

    #[test]
    fn html_escaping_and_json_highlighting_are_safe() {
        assert_eq!(
            escape_html(r#"<script>alert("x&y")</script>"#),
            "&lt;script&gt;alert(&quot;x&amp;y&quot;)&lt;/script&gt;"
        );
        let snap = test_snapshot();
        let pretty = serde_json::to_string_pretty(&snap.opportunities[0].sample_ballot_request)
            .expect("serialize");
        let highlighted = highlight_json(&pretty);
        assert!(highlighted.contains(r#"<span class="jk">&quot;model&quot;</span>"#));
        assert!(highlighted.contains(r#"<span class="js">&quot;typesafe/jev-1.16&quot;</span>"#));
        assert!(highlighted.contains(r#"<span class="jb">false</span>"#));
    }

    #[test]
    fn state_filtering_marks_and_revocation_wipe() {
        let mut st = AppState::default();
        let initial_snap = test_snapshot();
        let base_unrealized = initial_snap.portfolio.unrealized_pnl;
        let base_equity = initial_snap.portfolio.equity;
        let base_nvda_pnl = initial_snap.opportunities[0].pnl;
        let base_nvda_mark = initial_snap.opportunities[0].mark_price;
        st.apply_snapshot(initial_snap);
        assert_eq!(st.selected_id.as_deref(), Some("NVDA-031"));

        // Highlights vs Show 3 newer
        let (hl, focus) = st.rail_filtered();
        assert!(focus);
        assert_eq!(hl.len(), 8);
        assert_eq!(hl[0].symbol, "NVDA");

        st.rail_newer = true;
        let (hl_new, _) = st.rail_filtered();
        assert_eq!(hl_new.len(), 8);
        assert_eq!(hl_new[0].symbol, "AVGO");

        // Status filter Open -> 4 open positions
        st.rail_status = RailStatusFilter::Open;
        let (open_list, focus2) = st.rail_filtered();
        assert!(!focus2);
        assert_eq!(open_list.len(), 4);

        // History Trades -> 60 filled (4 open + 56 closed)
        st.hist_status = HistoryStatusFilter::Trades;
        assert_eq!(st.history_filtered().len(), 60);

        // Coalesced mark ticks update NVDA (+$1.00 delta)
        let new_mark = (base_nvda_mark + Money::from_cents(20)).round_cents();
        let new_pnl = (base_nvda_pnl + Money::from_cents(100)).round_cents();
        st.queue_marks(vec![
            MarkTick {
                opportunity_id: "NVDA-031".into(),
                symbol: "NVDA".into(),
                mark_price: (base_nvda_mark + Money::from_cents(10)).round_cents(),
                pnl: (base_nvda_pnl + Money::from_cents(50)).round_cents(),
                mark_age_ms: 40,
                session_move_bps: 300,
            },
            MarkTick {
                opportunity_id: "NVDA-031".into(),
                symbol: "NVDA".into(),
                mark_price: new_mark,
                pnl: new_pnl,
                mark_age_ms: 25,
                session_move_bps: 310,
            },
        ]);
        let touched = st.flush_pending_marks();
        assert_eq!(touched, vec!["NVDA-031".to_string()]);
        let snap = st.snapshot.as_ref().unwrap();
        assert_eq!(snap.opportunities[0].mark_price, new_mark);
        assert_eq!(snap.portfolio.unrealized_pnl, (base_unrealized + Money::from_cents(100)).round_cents());
        assert_eq!(snap.portfolio.equity, (base_equity + Money::from_cents(100)).round_cents());

        // SessionRevoked wipe clears everything
        st.clear_authenticated_data();
        assert!(st.snapshot.is_none());
        assert_eq!(st.last_cursor, 0);
        assert!(st.selected_id.is_none());
    }

    #[test]
    fn journal_delta_auto_selects_researching_unless_watching_open() {
        use cream_core::domain::OpportunityStatus;
        use cream_core::protocol::JournalEventPayload;

        let mut st = AppState::default();
        let snap = test_snapshot();
        let closed_id = snap
            .opportunities
            .iter()
            .find(|o| o.status == OpportunityStatus::Closed)
            .expect("closed opp")
            .id
            .clone();
        let open_id = snap
            .opportunities
            .iter()
            .find(|o| o.status == OpportunityStatus::Open)
            .expect("open opp")
            .id
            .clone();
        let mut template = snap.opportunities[0].clone();
        st.apply_snapshot(snap);

        // When watching a Closed trade, a newly arriving Researching opportunity auto-selects.
        st.selected_id = Some(closed_id);
        template.id = "LIVE-RES-001".into();
        template.status = OpportunityStatus::Researching;
        assert!(st.apply_journal_delta(
            101,
            JournalEventPayload::OpportunityUpsert {
                opportunity: Box::new(template.clone()),
            },
        ));
        assert_eq!(st.selected_id.as_deref(), Some("LIVE-RES-001"));

        // When inspecting an Open trade, a newly arriving Researching/Voting card must NOT steal focus.
        st.selected_id = Some(open_id.clone());
        let mut template2 = template.clone();
        template2.id = "LIVE-RES-002".into();
        template2.status = OpportunityStatus::Researching;
        assert!(st.apply_journal_delta(
            102,
            JournalEventPayload::OpportunityUpsert {
                opportunity: Box::new(template2),
            },
        ));
        assert_eq!(st.selected_id.as_deref(), Some(open_id.as_str()));
    }

    #[test]
    fn brand_domains_url_sanitization_and_trade_cap_pill() {
        use crate::format::{
            format_compact_shares, format_compact_usd, format_horizon_minutes, sanitize_https_url,
            voter_brand_domain,
        };
        use crate::render::{tape_chip_state_badge, trade_cap_pill_html};

        assert_eq!(
            voter_brand_domain("", "anthropic/claude-sonnet-4.5"),
            Some("anthropic.com")
        );
        assert_eq!(voter_brand_domain("", "x-ai/grok-4"), Some("x.ai"));
        assert_eq!(
            voter_brand_domain("", "google/gemini-2.5-pro"),
            Some("google.com")
        );
        assert_eq!(voter_brand_domain("", "openai/gpt-5"), Some("openai.com"));

        assert_eq!(
            sanitize_https_url("https://x.com/trader/status/123"),
            Some("https://x.com/trader/status/123")
        );
        assert_eq!(sanitize_https_url("javascript:alert(1)"), None);
        assert_eq!(sanitize_https_url("http://insecure.example"), None);
        assert_eq!(sanitize_https_url("https://x.com/a b"), None);

        assert_eq!(format_compact_usd(420_000.0), "$420k");
        assert_eq!(format_compact_usd(1_450_000.0), "$1.4M");
        assert_eq!(format_compact_shares(14_200_000), "14.2M");
        assert_eq!(format_horizon_minutes(30_240), "21d");
        assert_eq!(format_horizon_minutes(45), "45 min");

        let ok_pill = trade_cap_pill_html(0, 5);
        assert!(ok_pill.contains("trade-cap-pill ok"));
        assert!(ok_pill.contains("0 / 5"));
        let near_pill = trade_cap_pill_html(4, 5);
        assert!(near_pill.contains("trade-cap-pill near"));
        let cap_pill = trade_cap_pill_html(5, 5);
        assert!(cap_pill.contains("trade-cap-pill capped"));

        let (cls, inner) = tape_chip_state_badge("Researching");
        assert_eq!(cls, "chip-state researching");
        assert!(inner.contains("live-dot"));
        assert!(inner.contains("Researching…"));
    }

    #[test]
    fn intel_dossier_and_swing_envelope_render_cleanly() {
        use crate::render::{build_intel_dossier_html, build_swing_envelope_html, desk_status_badge};
        use cream_core::domain::{
            AcademicPaperSignal, ExternalIntelDossier, FinraFlowSignal, HorizonTier,
            MacroContextSignal, OpportunityStatus, PredictionMarketSignal, SwingPlan,
            XPostSnippet, XSentimentSignal,
        };
        use std::collections::HashSet;

        let dossier = ExternalIntelDossier {
            x_sentiment: Some(XSentimentSignal {
                status: "ok".into(),
                sentiment_score: Some(0.64),
                summary: "Strong institutional desk commentary around AI datacenter bookings."
                    .into(),
                posts: vec![
                    XPostSnippet {
                        author: "semi_flow".into(),
                        text: "Channel checks confirm rack shipments accelerating.".into(),
                        url: Some("https://x.com/semi_flow/status/1".into()),
                        published_utc: Some("09:31 UTC".into()),
                    },
                    XPostSnippet {
                        author: "@tape_watcher".into(),
                        text: "Unsafe link should be dropped.".into(),
                        url: Some("javascript:alert(1)".into()),
                        published_utc: None,
                    },
                    XPostSnippet {
                        author: "third_ignored".into(),
                        text: "Third post should not appear (max 2).".into(),
                        url: Some("https://x.com/third/status/3".into()),
                        published_utc: None,
                    },
                ],
                latency_ms: 412,
                model: "x-ai/grok-4".into(),
            }),
            prediction_markets: vec![PredictionMarketSignal {
                venue: "Kalshi".into(),
                market_id: "KXNVDA-Q4".into(),
                question: "Will NVDA beat consensus EPS?".into(),
                implied_prob_pct: 68.0,
                liquidity_usd: 420_000.0,
                volume_24h_usd: 185_000.0,
                spread_cents: Some(1.5),
                resolution_date: Some("2026-12-31".into()),
                low_liquidity: true,
                as_of_utc: "2026-12-19T09:30:00Z".into(),
            }],
            finra_flow: Some(FinraFlowSignal {
                settlement_date: "2026-12-15".into(),
                short_interest_shares: 14_200_000,
                prev_short_interest_shares: 12_630_000,
                short_change_pct: 12.4,
                days_to_cover: 3.8,
                ats_weekly_shares: Some(9_400_000),
                ats_week_date: Some("2026-12-12".into()),
            }),
            macro_context: Some(MacroContextSignal {
                treasury_10y_pct: Some(4.28),
                treasury_2y_pct: Some(4.04),
                yield_curve_2s10s_bps: Some(24),
                hy_spread_pct: Some(3.12),
                vix_level: Some(19.6),
                fed_funds_pct: Some(3.88),
                next_macro_event: Some("PCE Inflation (Fri 08:30 ET)".into()),
                upcoming_macro_events: vec![
                    "PCE Inflation (Fri 08:30 ET)".into(),
                    "FOMC 2027-01-27 14:00 ET".into(),
                ],
                regime_summary: Some("Moderate vol (VIX 19.6) · Contained credit (HY 3.12%)".into()),
                as_of_date: "2026-12-18".into(),
            }),
            papers: vec![AcademicPaperSignal {
                source: "OpenAlex".into(),
                title: "Post-Earnings Drift Under Supply Constraints".into(),
                year: Some(2025),
                citations: 142,
                url: Some("https://arxiv.org/abs/2501.00001".into()),
            }],
            sources_completed: vec!["grok_x".into(), "kalshi".into(), "finra".into()],
            sources_pending: vec!["polymarket".into()],
        };

        let failed = HashSet::new();
        let html = build_intel_dossier_html(&dossier, true, Some("pk_test"), &failed);
        assert!(html.contains("External Intelligence Dossier"));
        assert!(html.contains("Grok X.com"));
        assert!(html.contains("Polymarket · Fetching…"));
        assert!(html.contains("+0.64 Bullish"));
        assert!(html.contains("412 ms"));
        assert!(html.contains("https://x.com/semi_flow/status/1"));
        assert!(!html.contains("javascript:alert"));
        assert!(!html.contains("third_ignored"));
        assert!(html.contains("Low liquidity"));
        assert!(html.contains("68%"));
        assert!(html.contains("$420k liq"));
        assert!(html.contains("+12.4%"));
        assert!(html.contains("3.8d"));
        assert!(html.contains("9.4M sh"));
        assert!(html.contains("4.28%"));
        assert!(html.contains("+24 bps"));
        assert!(html.contains("PCE Inflation"));
        assert!(html.contains("Post-Earnings Drift Under Supply Constraints"));

        let mut snap = test_snapshot();
        let opp = &mut snap.opportunities[0];
        opp.status = OpportunityStatus::Researching;
        opp.proposal.limit_price = Money::from_cents(10_000);
        opp.proposal.stop_price = Money::from_cents(9_450);
        let plan = SwingPlan {
            horizon_tier: HorizonTier::PositionWeeks,
            horizon_days: 21,
            take_profit_price: Some(Money::from_cents(11_400)),
            trim_fraction_pct: Some(50),
            trailing_stop_trigger_pct: Some(8.0),
            trailing_stop_distance_pct: Some(4.5),
            researcher_model: "anthropic/claude-sonnet-4.5".into(),
            researcher_thesis: "Multi-week datacenter backlog expansion supports re-rating.".into(),
            conviction_score: 0.84,
            entry_rationale: "Pullback to VWAP support with accelerating institutional ATS flow."
                .into(),
            segment: "AI Semis".into(),
        };
        let swing_html = build_swing_envelope_html(opp, &plan, Some("pk_test"), &failed);
        assert!(swing_html.contains("anthropic.com"));
        assert!(swing_html.contains("anthropic/claude-sonnet-4.5"));
        assert!(swing_html.contains("AI Semis"));
        assert!(swing_html.contains("84%"));
        assert!(swing_html.contains("Position (2–8 weeks) · 21 trading days"));
        assert!(swing_html.contains("−5.5% below entry"));
        assert!(swing_html.contains("$114.00"));
        assert!(swing_html.contains("Trim 50%"));
        assert!(swing_html.contains("+8.0% arm"));
        assert!(swing_html.contains("Trails 4.5%"));

        let (st_cls, st_html) = desk_status_badge(opp);
        assert!(st_cls.contains("status-researching"));
        assert!(st_html.contains("Researching…"));
    }

    #[test]
    fn stream_motion_state_seeds_and_tracks_live_transitions() {
        use crate::state::TickDirection;

        let mut st = AppState::default();
        let snap = test_snapshot();
        let existing_id = snap.opportunities[0].id.clone();
        let existing_voter = snap.opportunities[0].ballots[0].model_id.clone();
        st.apply_snapshot(snap);

        // Snapshot seeding prevents historical items from animating on initial load
        assert!(!st.motion.mark_opp_seen(&existing_id));
        assert!(!st.motion.mark_ballot_settled(&existing_id, &existing_voter));
        assert!(!st.motion.update_risk_state(&existing_id, "passed"));

        // Brand-new live case triggers arrival once
        assert!(st.motion.mark_opp_seen("LIVE-AMD-001"));
        assert!(!st.motion.mark_opp_seen("LIVE-AMD-001"));

        // Intel slot resolution morphs only once per slot
        assert!(st.motion.mark_intel_resolved("LIVE-AMD-001", "finra"));
        assert!(!st.motion.mark_intel_resolved("LIVE-AMD-001", "finra"));
        assert!(st.motion.mark_intel_resolved("LIVE-AMD-001", "x_grok"));

        // Researcher transitions: pending -> envelope triggers reveal once
        assert!(!st.motion.update_researcher_phase("LIVE-AMD-001", "pending"));
        assert!(st.motion.update_researcher_phase("LIVE-AMD-001", "envelope"));
        assert!(!st.motion.update_researcher_phase("LIVE-AMD-001", "envelope"));

        // Researcher pass transition triggers reveal once
        assert!(!st.motion.update_researcher_phase("LIVE-PASS-002", "pending"));
        assert!(st.motion.update_researcher_phase("LIVE-PASS-002", "passed"));
        assert!(!st.motion.update_researcher_phase("LIVE-PASS-002", "passed"));

        // Individual ballot settlement fires once per model
        assert!(st.motion.mark_ballot_settled("LIVE-AMD-001", "openai/gpt-5"));
        assert!(!st.motion.mark_ballot_settled("LIVE-AMD-001", "openai/gpt-5"));

        // Risk transitions: researching -> voting (no morph) -> passed (morph once)
        assert!(!st.motion.update_risk_state("LIVE-AMD-001", "researching"));
        assert!(!st.motion.update_risk_state("LIVE-AMD-001", "voting"));
        assert!(st.motion.update_risk_state("LIVE-AMD-001", "passed"));
        assert!(!st.motion.update_risk_state("LIVE-AMD-001", "passed"));

        // Directional price ticks: first observation is flat, then Up/Down/Flat
        assert_eq!(st.motion.record_tape_price("NVDA", 1_420_000), TickDirection::Flat);
        assert_eq!(st.motion.record_tape_price("NVDA", 1_422_500), TickDirection::Up);
        assert_eq!(st.motion.record_tape_price("NVDA", 1_421_000), TickDirection::Down);
        assert_eq!(st.motion.record_tape_price("NVDA", 1_421_000), TickDirection::Flat);

        assert_eq!(st.motion.record_opp_mark("LIVE-AMD-001", 1_500_000), TickDirection::Flat);
        assert_eq!(st.motion.record_opp_mark("LIVE-AMD-001", 1_510_000), TickDirection::Up);

        // Logout wipes motion state cleanly
        st.clear_authenticated_data();
        assert!(st.motion.seen_opp_ids.is_empty());
        assert!(st.motion.resolved_intel_slots.is_empty());
        assert!(st.motion.resolved_researcher.is_empty());
        assert!(st.motion.settled_ballots.is_empty());
        assert!(st.motion.last_tape_prices.is_empty());
    }

    #[test]
    fn generative_streaming_surfaces_render_skeletons_morphs_and_meters() {
        use crate::render::{
            build_consensus_meter_html, build_intel_slot_card_html,
            build_researcher_passed_html, build_researcher_thinking_html,
            build_swing_envelope_html_with_reveal,
        };
        use cream_core::ballot::{ConsensusOutcome, VoteChoice};
        use cream_core::domain::{
            ExternalIntelDossier, HorizonTier, OpportunityStatus, SwingPlan, TimelineActor,
            TimelineEvent,
        };
        use std::collections::HashSet;

        let failed = HashSet::new();

        // 1. Structured pending skeletons for all 5 intel slots
        let pending_dossier = ExternalIntelDossier {
            sources_pending: vec![
                "X.com (Grok)".into(),
                "Kalshi".into(),
                "Polymarket".into(),
                "FINRA".into(),
                "FRED Macro".into(),
                "Papers (OpenAlex/S2)".into(),
            ],
            ..ExternalIntelDossier::default()
        };
        for slot in ["x_grok", "prediction_markets", "finra", "fred", "papers"] {
            let (html, _, resolved) = build_intel_slot_card_html(
                slot,
                &pending_dossier,
                false,
                slot == "papers",
                Some("pk_test"),
                &failed,
            )
            .expect("pending slot card");
            assert!(!resolved);
            assert!(html.contains("gen-skeleton"));
            assert!(html.contains("skel-card-beam"));
            assert!(html.contains("skel-shimmer"));
        }

        // 2. Prediction markets resolved empty when both Kalshi & Polymarket complete with 0 matches
        let empty_pm_dossier = ExternalIntelDossier {
            sources_completed: vec!["Kalshi".into(), "Polymarket".into()],
            sources_pending: vec![],
            ..ExternalIntelDossier::default()
        };
        let (pm_html, _, pm_resolved) = build_intel_slot_card_html(
            "prediction_markets",
            &empty_pm_dossier,
            true,
            false,
            None,
            &failed,
        )
        .expect("empty resolved pm card");
        assert!(pm_resolved);
        assert!(pm_html.contains("gen-morph"));
        assert!(pm_html.contains("No relevant market contracts found"));

        // 3. Tier 1 Researcher live reasoning stage transitions
        let mut snap = test_snapshot();
        let opp = &mut snap.opportunities[0];
        opp.status = OpportunityStatus::Researching;
        opp.proposal.swing_plan = None;
        opp.intel = Some(pending_dossier);
        let think_waiting = build_researcher_thinking_html(opp, Some("pk_test"), &failed);
        assert!(think_waiting.contains("anthropic/claude-sonnet-5.5"));
        assert!(think_waiting.contains("Waiting for external dossier…"));
        assert!(think_waiting.contains("0/6 sources ready"));
        assert!(think_waiting.contains("researcher-scan-bar"));

        opp.intel = Some(empty_pm_dossier);
        let think_synth = build_researcher_thinking_html(opp, Some("pk_test"), &failed);
        assert!(think_synth.contains("Synthesizing dossier &amp; authoring swing envelope…"));
        assert!(think_synth.contains("Active reasoning"));

        // 4. Swing envelope with conviction gauge + staggered params + gen-reveal
        let plan = SwingPlan {
            horizon_tier: HorizonTier::SwingDays,
            horizon_days: 7,
            take_profit_price: Some(Money::from_cents(11_000)),
            trim_fraction_pct: Some(50),
            trailing_stop_trigger_pct: Some(6.0),
            trailing_stop_distance_pct: Some(3.0),
            researcher_model: "anthropic/claude-sonnet-5.5".into(),
            researcher_thesis: "Post-earnings breakout with clean institutional support.".into(),
            conviction_score: 0.86,
            entry_rationale: "Tight spread on opening range hold.".into(),
            segment: "Cloud Infra".into(),
        };
        let env_html =
            build_swing_envelope_html_with_reveal(opp, &plan, true, Some("pk_test"), &failed);
        assert!(env_html.contains("swing-envelope gen-reveal"));
        assert!(env_html.contains("conv-meter-fill high"));
        assert!(env_html.contains("width:86.0%"));
        assert!(env_html.contains("--stagger:0"));
        assert!(env_html.contains("--stagger:3"));

        // 5. Researcher Passed insight card
        opp.status = OpportunityStatus::Passed;
        opp.ballots.clear();
        opp.proposal.swing_plan = None;
        opp.timeline.push(TimelineEvent {
            time_et: "Dec 18 11:30".into(),
            actor: TimelineActor::Researcher,
            label: "Researcher passed (54% conviction · 1840 ms)".into(),
            detail: "Extended 14% above 20d EMA; risk/reward unfavorable.".into(),
            chart_index: None,
            evidence_refs: vec![],
        });
        let passed_html = build_researcher_passed_html(opp, true, Some("pk_test"), &failed);
        assert!(passed_html.contains("researcher-passed gen-reveal"));
        assert!(passed_html.contains("Researcher Passed — Daily Slot Preserved"));
        assert!(passed_html.contains("Extended 14% above 20d EMA"));

        // 6. Consensus segmented progress meter (pending -> approved locked)
        let mut snap2 = test_snapshot();
        let opp2 = &mut snap2.opportunities[0];
        opp2.status = OpportunityStatus::Voting;
        opp2.tally.outcome = ConsensusOutcome::Pending;
        opp2.ballots[0].vote = VoteChoice::Yes;
        opp2.ballots[1].vote = VoteChoice::Pending;
        opp2.ballots[2].vote = VoteChoice::No;
        let meter_voting = build_consensus_meter_html(opp2);
        assert!(meter_voting.contains("cons-seg yes"));
        assert!(meter_voting.contains("cons-seg pending"));
        assert!(meter_voting.contains("cons-seg no"));
        assert!(meter_voting.contains("2/3 responded"));

        opp2.tally.outcome = ConsensusOutcome::Approved;
        let meter_locked = build_consensus_meter_html(opp2);
        assert!(meter_locked.contains("2-of-3 LOCKED"));
        assert!(meter_locked.contains("cons-lock-badge approved"));
    }
}
