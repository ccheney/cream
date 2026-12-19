use cream_core::accounting::PortfolioSummary;
use cream_core::domain::{ExternalIntelDossier, Opportunity, OpportunityStatus};
use cream_core::money::{Bps, Money};
use cream_core::policy::EngineMode;
use cream_core::protocol::{
    DashboardSnapshot, JournalEventPayload, MarkTick, SessionUser, TapeTickerRow,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionProbe {
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub user: Option<SessionUser>,
    #[serde(default)]
    pub google_oidc_enabled: bool,
    #[serde(default = "default_true")]
    pub local_replay_auth: bool,
    #[serde(default)]
    pub mode: Option<EngineMode>,
    #[serde(default)]
    pub logokit_token: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPhase {
    Booting,
    SignedOut,
    Authenticated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Opportunities,
    Portfolio,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobilePane {
    List,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackOrigin {
    Portfolio,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailStatusFilter {
    Highlights,
    All,
    Open,
    Closed,
    Blocked,
    Passed,
}

impl RailStatusFilter {
    pub fn from_value(v: &str) -> Self {
        match v {
            "all" => Self::All,
            "open" => Self::Open,
            "closed" => Self::Closed,
            "blocked" => Self::Blocked,
            "passed" => Self::Passed,
            _ => Self::Highlights,
        }
    }

    pub fn as_value(self) -> &'static str {
        match self {
            Self::Highlights => "highlights",
            Self::All => "all",
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Blocked => "blocked",
            Self::Passed => "passed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryStatusFilter {
    Trades,
    Open,
    Closed,
    Gains,
    Losses,
    Blocked,
    Passed,
    All,
}

impl HistoryStatusFilter {
    pub fn from_value(v: &str) -> Self {
        match v {
            "open" => Self::Open,
            "closed" => Self::Closed,
            "gains" => Self::Gains,
            "losses" => Self::Losses,
            "blocked" => Self::Blocked,
            "passed" => Self::Passed,
            "all" => Self::All,
            _ => Self::Trades,
        }
    }

    pub fn as_value(self) -> &'static str {
        match self {
            Self::Trades => "trades",
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Gains => "gains",
            Self::Losses => "losses",
            Self::Blocked => "blocked",
            Self::Passed => "passed",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsConnStatus {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32, retry_in_ms: u32 },
    Revoked { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TapeTickerState {
    pub tape_date: String,
    pub tape_time_et: String,
    pub elapsed_secs: u64,
    pub duration_secs: u64,
    pub events_processed: u64,
    pub news_processed: u64,
    pub finished: bool,
    pub trades_today: usize,
    pub max_trades_per_day: usize,
    pub tickers: Vec<TapeTickerRow>,
}

/// Canonical ordered keys for the 5 External Intelligence Dossier slots.
pub(crate) const INTEL_SLOT_KEYS: [&str; 5] = [
    "x_grok",
    "prediction_markets",
    "finra",
    "fred",
    "papers",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickDirection {
    Up,
    Down,
    Flat,
}

/// Converts a `Money` value to integer 1/100th-cent ticks (0.0001 USD) for exact tick comparisons.
pub(crate) fn money_to_ticks(m: Money) -> i64 {
    (m.as_f64() * 10_000.0).round() as i64
}

pub(crate) fn is_x_source_name(name: &str) -> bool {
    let l = name.trim().to_ascii_lowercase();
    l == "x"
        || l.contains("grok")
        || l.contains("x.com")
        || l.contains("x_sentiment")
        || l.contains("x sentiment")
}

pub(crate) fn is_pm_source_name(name: &str) -> bool {
    let l = name.trim().to_ascii_lowercase();
    l.contains("kalshi") || l.contains("poly") || l.contains("predict")
}

pub(crate) fn is_finra_source_name(name: &str) -> bool {
    name.trim().to_ascii_lowercase().contains("finra")
}

pub(crate) fn is_fred_source_name(name: &str) -> bool {
    let l = name.trim().to_ascii_lowercase();
    l.contains("fred") || l.contains("macro")
}

pub(crate) fn is_papers_source_name(name: &str) -> bool {
    let l = name.trim().to_ascii_lowercase();
    l.contains("paper")
        || l.contains("academ")
        || l.contains("scholar")
        || l.contains("openalex")
        || l.contains("arxiv")
}

pub(crate) fn is_x_source_pending(pending: &[String]) -> bool {
    pending.iter().any(|s| is_x_source_name(s))
}

pub(crate) fn is_pm_source_pending(pending: &[String]) -> bool {
    pending.iter().any(|s| is_pm_source_name(s))
}

pub(crate) fn is_pm_source_completed(completed: &[String]) -> bool {
    completed.iter().any(|s| is_pm_source_name(s))
}

pub(crate) fn is_finra_source_pending(pending: &[String]) -> bool {
    pending.iter().any(|s| is_finra_source_name(s))
}

pub(crate) fn is_fred_source_pending(pending: &[String]) -> bool {
    pending.iter().any(|s| is_fred_source_name(s))
}

pub(crate) fn is_papers_source_pending(pending: &[String]) -> bool {
    pending.iter().any(|s| is_papers_source_name(s))
}

/// Returns whether a given intel slot key is in a settled/resolved state in `dossier`.
pub(crate) fn intel_slot_is_resolved(dossier: &ExternalIntelDossier, slot: &str) -> bool {
    match slot {
        "x_grok" => dossier.x_sentiment.is_some(),
        "prediction_markets" => {
            !dossier.prediction_markets.is_empty()
                || (!is_pm_source_pending(&dossier.sources_pending)
                    && is_pm_source_completed(&dossier.sources_completed))
        }
        "finra" => dossier.finra_flow.is_some(),
        "fred" => dossier.macro_context.is_some(),
        "papers" => !dossier.papers.is_empty(),
        _ => false,
    }
}

/// Canonical Tier 1 Researcher phase for diff-tracking (`"pending" | "envelope" | "passed" | "none"`).
pub(crate) fn researcher_phase(opp: &Opportunity) -> &'static str {
    if opp.proposal.swing_plan.is_some() {
        "envelope"
    } else if opp.status == OpportunityStatus::Passed && opp.ballots.is_empty() {
        "passed"
    } else if opp.status == OpportunityStatus::Researching {
        "pending"
    } else {
        "none"
    }
}

/// Canonical risk phase for diff-tracking (`"researching" | "voting" | "passed" | "veto" | "none"`).
pub(crate) fn risk_phase(opp: &Opportunity) -> &'static str {
    if opp.status == OpportunityStatus::Researching {
        "researching"
    } else if opp.status == OpportunityStatus::Voting {
        "voting"
    } else if opp.risk.veto_reason.is_some() {
        "veto"
    } else if opp.risk.passed && opp.status.is_filled() {
        "passed"
    } else {
        "none"
    }
}

/// Lightweight streaming diff-tracking state so initial page snapshots render calmly
/// while subsequent live `JournalDelta` / `MarkBatch` / `TapeTicker` updates animate
/// ONLY the specific cards, intel slots, ballots, timeline steps, and prices that arrived or changed.
#[derive(Debug, Clone, Default)]
pub struct StreamMotionState {
    pub seen_opp_ids: HashSet<String>,
    pub rendered_desk_opp_id: Option<String>,
    pub resolved_intel_slots: HashMap<String, HashSet<String>>,
    pub resolved_researcher: HashMap<String, String>,
    pub settled_ballots: HashMap<String, HashSet<String>>,
    pub settled_shadow_ballots: HashMap<String, HashSet<String>>,
    pub seen_timeline_len: HashMap<String, usize>,
    pub last_tape_prices: HashMap<String, i64>,
    pub last_opp_marks: HashMap<String, i64>,
    pub last_risk_state: HashMap<String, String>,
}

impl StreamMotionState {
    pub fn clear(&mut self) {
        self.seen_opp_ids.clear();
        self.rendered_desk_opp_id = None;
        self.resolved_intel_slots.clear();
        self.resolved_researcher.clear();
        self.settled_ballots.clear();
        self.settled_shadow_ballots.clear();
        self.seen_timeline_len.clear();
        self.last_tape_prices.clear();
        self.last_opp_marks.clear();
        self.last_risk_state.clear();
    }

    /// Seeds state from an initial or reconnected `DashboardSnapshot` so historical items
    /// do not trigger one-shot arrival animations on first paint.
    pub fn seed_from_snapshot(&mut self, snap: &DashboardSnapshot) {
        self.clear();
        for opp in &snap.opportunities {
            self.seen_opp_ids.insert(opp.id.clone());
            self.last_opp_marks
                .insert(opp.id.clone(), money_to_ticks(opp.mark_price));
            self.seen_timeline_len
                .insert(opp.id.clone(), opp.timeline.len());
            self.resolved_researcher
                .insert(opp.id.clone(), researcher_phase(opp).to_string());
            self.last_risk_state
                .insert(opp.id.clone(), risk_phase(opp).to_string());

            if let Some(dossier) = opp.intel.as_ref() {
                let mut resolved = HashSet::new();
                for slot in INTEL_SLOT_KEYS {
                    if intel_slot_is_resolved(dossier, slot) {
                        resolved.insert(slot.to_string());
                    }
                }
                if !resolved.is_empty() {
                    self.resolved_intel_slots.insert(opp.id.clone(), resolved);
                }
            }

            let settled: HashSet<String> = opp
                .ballots
                .iter()
                .filter(|b| !b.vote.is_pending())
                .map(|b| b.model_id.clone())
                .collect();
            if !settled.is_empty() {
                self.settled_ballots.insert(opp.id.clone(), settled);
            }

            if let Some(sh) = opp.shadow_five.as_ref() {
                let shadow_settled: HashSet<String> = sh
                    .extra_ballots
                    .iter()
                    .filter(|b| !b.vote.is_pending())
                    .map(|b| b.model_id.clone())
                    .collect();
                if !shadow_settled.is_empty() {
                    self.settled_shadow_ballots
                        .insert(opp.id.clone(), shadow_settled);
                }
            }
        }
    }

    /// Marks `opp_id` as rendered in the rail; returns `true` only if newly discovered live.
    pub fn mark_opp_seen(&mut self, opp_id: &str) -> bool {
        self.seen_opp_ids.insert(opp_id.to_string())
    }

    /// Marks an intel slot as resolved for `opp_id`; returns `true` only on first live resolution.
    pub fn mark_intel_resolved(&mut self, opp_id: &str, slot: &str) -> bool {
        self.resolved_intel_slots
            .entry(opp_id.to_string())
            .or_default()
            .insert(slot.to_string())
    }

    /// Updates Tier 1 Researcher phase for `opp_id`; returns `true` when transitioning live
    /// into `"envelope"` or `"passed"`.
    pub fn update_researcher_phase(&mut self, opp_id: &str, phase: &str) -> bool {
        let prev = self
            .resolved_researcher
            .insert(opp_id.to_string(), phase.to_string());
        matches!(phase, "envelope" | "passed") && prev.as_deref() != Some(phase)
    }

    /// Marks a core voter ballot as settled; returns `true` only on first live settlement.
    pub fn mark_ballot_settled(&mut self, opp_id: &str, model_id: &str) -> bool {
        self.settled_ballots
            .entry(opp_id.to_string())
            .or_default()
            .insert(model_id.to_string())
    }

    /// Marks a shadow voter ballot as settled; returns `true` only on first live settlement.
    pub fn mark_shadow_settled(&mut self, opp_id: &str, model_id: &str) -> bool {
        self.settled_shadow_ballots
            .entry(opp_id.to_string())
            .or_default()
            .insert(model_id.to_string())
    }

    /// Updates risk phase for `opp_id`; returns `true` when transitioning live into `"passed"` or `"veto"`.
    pub fn update_risk_state(&mut self, opp_id: &str, phase: &str) -> bool {
        let prev = self
            .last_risk_state
            .insert(opp_id.to_string(), phase.to_string());
        matches!(phase, "passed" | "veto") && prev.as_deref() != Some(phase)
    }

    /// Records the latest tape price for `symbol` and returns its directional delta.
    pub fn record_tape_price(&mut self, symbol: &str, ticks: i64) -> TickDirection {
        match self.last_tape_prices.insert(symbol.to_string(), ticks) {
            Some(prev) if ticks > prev => TickDirection::Up,
            Some(prev) if ticks < prev => TickDirection::Down,
            _ => TickDirection::Flat,
        }
    }

    /// Records the latest mark price for `opp_id` and returns its directional delta.
    pub fn record_opp_mark(&mut self, opp_id: &str, ticks: i64) -> TickDirection {
        match self.last_opp_marks.insert(opp_id.to_string(), ticks) {
            Some(prev) if ticks > prev => TickDirection::Up,
            Some(prev) if ticks < prev => TickDirection::Down,
            _ => TickDirection::Flat,
        }
    }
}

pub struct AppState {
    pub auth_phase: AuthPhase,
    pub session_probe: SessionProbe,
    pub auth_notice: Option<String>,
    pub auth_busy: bool,

    pub snapshot: Option<DashboardSnapshot>,
    pub tape_ticker: Option<TapeTickerState>,
    pub ws_status: WsConnStatus,
    pub last_heartbeat_utc: Option<String>,
    pub last_cursor: i64,

    pub active_tab: ActiveTab,
    pub mobile_pane: MobilePane,
    pub selected_id: Option<String>,
    pub origin: Option<BackOrigin>,
    pub scroll_restore_y: f64,

    // Opportunities rail state
    pub rail_search: String,
    pub rail_status: RailStatusFilter,
    pub rail_newer: bool,
    pub rail_page: usize,
    pub news_linked_only: bool,

    // History state
    pub hist_search: String,
    pub hist_status: HistoryStatusFilter,
    pub hist_from: String,
    pub hist_to: String,
    pub hist_page: usize,

    // Interactive chart & replay state
    pub replay_active: bool,
    pub spotlight_step: Option<usize>,
    pub opp_hover_idx: Option<usize>,
    pub eq_hover_idx: Option<usize>,

    // rAF coalesced live marks
    pub pending_marks: HashMap<String, MarkTick>,
    pub raf_scheduled: bool,

    // Theme & logo miss cache (so missing/synthetic logos are never re-requested)
    pub dark_mode: bool,
    pub failed_logos: HashSet<String>,

    // Streaming Generative UI motion & surgical DOM diff state
    pub motion: StreamMotionState,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            auth_phase: AuthPhase::Booting,
            session_probe: SessionProbe::default(),
            auth_notice: None,
            auth_busy: false,
            snapshot: None,
            tape_ticker: None,
            ws_status: WsConnStatus::Disconnected,
            last_heartbeat_utc: None,
            last_cursor: 0,
            active_tab: ActiveTab::Opportunities,
            mobile_pane: MobilePane::Detail,
            selected_id: None,
            origin: None,
            scroll_restore_y: 0.0,
            rail_search: String::new(),
            rail_status: RailStatusFilter::Highlights,
            rail_newer: false,
            rail_page: 0,
            news_linked_only: false,
            hist_search: String::new(),
            hist_status: HistoryStatusFilter::Trades,
            hist_from: String::new(),
            hist_to: String::new(),
            hist_page: 0,
            replay_active: false,
            spotlight_step: None,
            opp_hover_idx: None,
            eq_hover_idx: None,
            pending_marks: HashMap::new(),
            raf_scheduled: false,
            dark_mode: false,
            failed_logos: HashSet::new(),
            motion: StreamMotionState::default(),
        }
    }
}

impl AppState {
    /// Completely wipes all authenticated data in memory (used on logout or `SessionRevoked`).
    pub fn clear_authenticated_data(&mut self) {
        self.session_probe.logokit_token = None;
        self.snapshot = None;
        self.tape_ticker = None;
        self.last_cursor = 0;
        self.last_heartbeat_utc = None;
        self.selected_id = None;
        self.origin = None;
        self.replay_active = false;
        self.spotlight_step = None;
        self.opp_hover_idx = None;
        self.eq_hover_idx = None;
        self.pending_marks.clear();
        self.raf_scheduled = false;
        self.motion.clear();
    }

    pub fn apply_snapshot(&mut self, snap: DashboardSnapshot) {
        self.last_cursor = snap.cursor;
        // Preserve selected opportunity if still present; otherwise default to first case (ALYN-031).
        let keep_selected = self.selected_id.as_ref().is_some_and(|id| {
            snap.opportunities.iter().any(|o| &o.id == id)
        });
        if !keep_selected {
            self.selected_id = snap.opportunities.first().map(|o| o.id.clone());
        }
        self.motion.seed_from_snapshot(&snap);
        self.snapshot = Some(snap);
    }

    pub fn selected_opportunity(&self) -> Option<&Opportunity> {
        let snap = self.snapshot.as_ref()?;
        Self::selected_opportunity_in(snap, self.selected_id.as_deref())
    }

    pub fn selected_opportunity_in<'a>(
        snap: &'a DashboardSnapshot,
        selected_id: Option<&str>,
    ) -> Option<&'a Opportunity> {
        if let Some(id) = selected_id
            && let Some(opp) = snap.opportunities.iter().find(|o| o.id == id)
        {
            return Some(opp);
        }
        snap.opportunities.first()
    }

    /// Returns whether `opp` matches a free-text query across id, symbol, status, catalyst, side, headline, or shock group.
    pub fn matches_query(opp: &Opportunity, q: &str) -> bool {
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        opp.id.to_lowercase().contains(&needle)
            || opp.symbol.to_lowercase().contains(&needle)
            || opp.status.label().to_lowercase().contains(&needle)
            || opp.catalyst.to_lowercase().contains(&needle)
            || opp.side.label().to_lowercase().contains(&needle)
            || opp.headline.to_lowercase().contains(&needle)
            || opp
                .shock_group
                .as_ref()
                .is_some_and(|g| g.to_lowercase().contains(&needle))
    }

    /// Returns opportunities ordered newest-first by `(date_iso, detected_et, seq_index)`.
    pub fn recent_opportunities(&self) -> Vec<&Opportunity> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let mut refs: Vec<&Opportunity> = snap.opportunities.iter().collect();
        refs.sort_by(|a, b| {
            b.date_iso
                .cmp(&a.date_iso)
                .then_with(|| b.detected_et.cmp(&a.detected_et))
                .then_with(|| a.seq_index.cmp(&b.seq_index))
        });
        refs
    }

    /// Computes the filtered list of opportunities for the left rail.
    pub fn rail_filtered(&self) -> (Vec<&Opportunity>, bool) {
        let Some(snap) = self.snapshot.as_ref() else {
            return (Vec::new(), true);
        };
        let is_focus_highlights =
            self.rail_status == RailStatusFilter::Highlights && self.rail_search.trim().is_empty();

        if is_focus_highlights {
            let mut highlights: Vec<&Opportunity> = snap
                .opportunities
                .iter()
                .filter(|o| o.is_highlight)
                .collect();
            highlights.sort_by_key(|o| o.seq_index);

            if self.rail_newer {
                let mut newer: Vec<&Opportunity> = snap
                    .opportunities
                    .iter()
                    .filter(|o| o.is_newer_burst)
                    .collect();
                newer.sort_by_key(|o| o.seq_index);
                let take_old = 8usize.saturating_sub(newer.len());
                newer.extend(highlights.into_iter().take(take_old));
                return (newer, true);
            }
            if highlights.is_empty() {
                let fallback: Vec<&Opportunity> = snap.opportunities.iter().take(8).collect();
                return (fallback, true);
            }
            return (highlights, true);
        }

        let recent = self.recent_opportunities();
        let filtered = recent
            .into_iter()
            .filter(|o| {
                let status_ok = match self.rail_status {
                    RailStatusFilter::Highlights | RailStatusFilter::All => true,
                    RailStatusFilter::Open => o.status == OpportunityStatus::Open,
                    RailStatusFilter::Closed => o.status == OpportunityStatus::Closed,
                    RailStatusFilter::Blocked => o.status == OpportunityStatus::Blocked,
                    RailStatusFilter::Passed => o.status == OpportunityStatus::Passed,
                };
                status_ok && Self::matches_query(o, &self.rail_search)
            })
            .collect();
        (filtered, false)
    }

    /// Computes filtered opportunities for the History tab (reverse chronological).
    pub fn history_filtered(&self) -> Vec<&Opportunity> {
        let recent = self.recent_opportunities();
        let from = self.hist_from.as_str();
        let to = self.hist_to.as_str();
        recent
            .into_iter()
            .filter(|o| {
                if !Self::matches_query(o, &self.hist_search) {
                    return false;
                }
                if !from.is_empty() && o.date_iso.as_str() < from {
                    return false;
                }
                if !to.is_empty() && o.date_iso.as_str() > to {
                    return false;
                }
                match self.hist_status {
                    HistoryStatusFilter::All => true,
                    HistoryStatusFilter::Trades => o.status.is_filled(),
                    HistoryStatusFilter::Open => o.status == OpportunityStatus::Open,
                    HistoryStatusFilter::Closed => o.status == OpportunityStatus::Closed,
                    HistoryStatusFilter::Gains => o.status.is_filled() && o.pnl.is_positive(),
                    HistoryStatusFilter::Losses => o.status.is_filled() && o.pnl.is_negative(),
                    HistoryStatusFilter::Blocked => o.status == OpportunityStatus::Blocked,
                    HistoryStatusFilter::Passed => o.status == OpportunityStatus::Passed,
                }
            })
            .collect()
    }

    /// Applies a durable `JournalDelta` from the server WebSocket.
    /// Deduplicates any cursor `<= last_cursor`.
    pub fn apply_journal_delta(&mut self, cursor: i64, event: JournalEventPayload) -> bool {
        if cursor <= self.last_cursor {
            return false;
        }
        self.last_cursor = cursor;

        let Some(snap) = self.snapshot.as_mut() else {
            return false;
        };
        snap.cursor = cursor;
        snap.health.durable_cursor = cursor;

        match event {
            JournalEventPayload::OpportunityUpsert { opportunity } => {
                let opp = *opportunity;
                let opp_id = opp.id.clone();
                let is_active_discovery = matches!(
                    opp.status,
                    OpportunityStatus::Researching | OpportunityStatus::Voting
                );
                let is_new = !snap.opportunities.iter().any(|o| o.id == opp.id);
                if let Some(existing) = snap.opportunities.iter_mut().find(|o| o.id == opp.id) {
                    *existing = opp;
                } else {
                    snap.opportunities.push(opp);
                }
                let currently_watching_open = self.selected_id.as_ref().is_some_and(|sid| {
                    snap.opportunities
                        .iter()
                        .any(|o| &o.id == sid && o.status == OpportunityStatus::Open)
                });
                if self.selected_id.is_none()
                    || (is_new && is_active_discovery && !currently_watching_open)
                {
                    self.selected_id = Some(opp_id);
                }
            }
            JournalEventPayload::NewsPublished { item } => {
                if !snap.news.iter().any(|n| n.id == item.id) {
                    snap.news.insert(0, item);
                }
            }
            JournalEventPayload::PortfolioUpdated { portfolio } => {
                snap.portfolio = *portfolio;
            }
            JournalEventPayload::HealthUpdated { health } => {
                snap.mode = health.mode;
                snap.health = health;
            }
            JournalEventPayload::PolicyUpdated {
                version,
                entries_paused,
                ..
            } => {
                snap.health.policy_version = version;
                snap.health.entries_paused = entries_paused;
            }
        }
        true
    }

    /// Enqueues live mark ticks for next `requestAnimationFrame` batch application.
    pub fn queue_marks(&mut self, marks: Vec<MarkTick>) {
        for tick in marks {
            self.pending_marks.insert(tick.opportunity_id.clone(), tick);
        }
    }

    /// Drains queued mark ticks and updates opportunities + open portfolio valuations atomically.
    /// Returns the IDs of touched opportunities so the renderer can patch DOM & redraw charts efficiently.
    pub fn flush_pending_marks(&mut self) -> Vec<String> {
        if self.pending_marks.is_empty() {
            return Vec::new();
        }
        let marks: Vec<MarkTick> = self.pending_marks.drain().map(|(_, v)| v).collect();
        let Some(snap) = self.snapshot.as_mut() else {
            return Vec::new();
        };

        let mut touched = Vec::with_capacity(marks.len());
        let mut any_open_updated = false;

        for tick in marks {
            if let Some(opp) = snap
                .opportunities
                .iter_mut()
                .find(|o| o.id == tick.opportunity_id || o.symbol == tick.symbol)
            {
                opp.mark_price = tick.mark_price;
                opp.pnl = tick.pnl;
                opp.mark_age_ms = tick.mark_age_ms;
                opp.mark_stale = tick.mark_age_ms > 5000;
                opp.session_move_bps = Bps(tick.session_move_bps);
                if let Some(last_pt) = opp.series.last_mut() {
                    last_pt.price = tick.mark_price;
                }
                if opp.status == OpportunityStatus::Open {
                    any_open_updated = true;
                }
                touched.push(opp.id.clone());
            }

            if let Some(pos) = snap
                .portfolio
                .open_positions
                .iter_mut()
                .find(|p| p.opportunity_id == tick.opportunity_id || p.symbol == tick.symbol)
            {
                pos.mark_price = tick.mark_price;
                pos.mark_age_ms = tick.mark_age_ms;
                pos.mark_stale = tick.mark_age_ms > 5000;
                pos.market_value = (tick.mark_price * pos.signed_qty * pos.instrument.multiplier()).round_cents();
                pos.unrealized_pnl = tick.pnl;
                any_open_updated = true;
            }
        }

        if any_open_updated {
            recompute_portfolio_marks(&mut snap.portfolio);
        }

        touched
    }
}

fn recompute_portfolio_marks(portfolio: &mut PortfolioSummary) {
    let mut unreal = Money::ZERO;
    let mut gross = Money::ZERO;
    let mut net = Money::ZERO;
    for pos in &portfolio.open_positions {
        unreal = (unreal + pos.unrealized_pnl).round_cents();
        let mv = pos.market_value;
        gross = (gross + mv.abs()).round_cents();
        net = (net + mv).round_cents();
    }
    portfolio.unrealized_pnl = unreal;
    portfolio.gross_exposure = gross;
    portfolio.net_exposure = net;
    portfolio.net_pnl = (portfolio.realized_pnl + portfolio.unrealized_pnl).round_cents();
    portfolio.equity = (portfolio.starting_equity + portfolio.net_pnl).round_cents();
    let start_f = portfolio.starting_equity.as_f64();
    if start_f > 0.0 {
        portfolio.return_pct = (portfolio.net_pnl.as_f64() / start_f) * 100.0;
    }
}
