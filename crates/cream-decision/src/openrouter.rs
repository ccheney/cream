use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use cream_core::ballot::{
    BallotUsage, DecisionRequest, DecisionResponse, QuestionAnswer, VoteChoice, VoterBallot,
};
use cream_core::domain::Opportunity;
use cream_core::policy::VoterSlot;
use futures_util::future::BoxFuture;
use reqwest::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, warn};

/// Default OpenRouter API v1 base URL.
pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// OpenRouter Decisions endpoint path appended to `base_url`.
pub const DECISIONS_ENDPOINT_PATH: &str = "/decisions";

/// Marker recorded in `VoterBallot.factor_code` when a valid vote arrived without a valid optional factor annotation.
pub const UNAVAILABLE_FACTOR_CODE: &str = "UNAVAILABLE";

/// Errors produced by the OpenRouter transport, decision panel, or agent policy checks.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum DecisionError {
    #[error("route policy violation: {0}")]
    RoutePolicyViolation(String),

    #[error("proposal {case_id} already expired at {expires_utc}")]
    ProposalExpired {
        case_id: String,
        expires_utc: String,
    },

    #[error("ballot deadline exceeded for {model_id} after {timeout_ms} ms")]
    DeadlineExceeded { model_id: String, timeout_ms: u64 },

    #[error(
        "daily inference budget exceeded (spent ${spent_usd:.6}, estimated +${estimated_cost_usd:.6}, cap ${budget_usd:.6})"
    )]
    BudgetExceeded {
        spent_usd: f64,
        budget_usd: f64,
        estimated_cost_usd: f64,
    },

    #[error("live execution blocked: ineligible core voter models: {ineligible_models:?}")]
    LiveRosterIneligible { ineligible_models: Vec<String> },

    #[error("openrouter returned HTTP {status}: {body_snippet}")]
    HttpStatus { status: u16, body_snippet: String },

    #[error("network transport error: {0}")]
    Network(String),

    #[error("malformed decision response: {0}")]
    MalformedResponse(String),

    #[error("invalid timestamp: {0}")]
    InvalidTimestamp(String),

    #[error("invalid configuration: {0}")]
    InvalidConfiguration(String),
}

/// Time source abstraction enabling real wall-clock deadlines in production and deterministic clocks in replay/tests.
pub trait Clock: Send + Sync {
    fn now_utc(&self) -> DateTime<Utc>;
}

/// Real UTC system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Controllable deterministic clock for offline replay and tests.
#[derive(Debug, Clone)]
pub struct FixedClock {
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl FixedClock {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: Arc::new(Mutex::new(now)),
        }
    }

    pub fn from_rfc3339(ts: &str) -> Result<Self, DecisionError> {
        let dt = DateTime::parse_from_rfc3339(ts)
            .map_err(|e| DecisionError::InvalidTimestamp(format!("{ts}: {e}")))?
            .with_timezone(&Utc);
        Ok(Self::new(dt))
    }

    pub fn set(&self, now: DateTime<Utc>) {
        if let Ok(mut guard) = self.now.lock() {
            *guard = now;
        }
    }

    pub fn advance(&self, delta: chrono::Duration) {
        if let Ok(mut guard) = self.now.lock() {
            *guard += delta;
        }
    }
}

impl Clock for FixedClock {
    fn now_utc(&self) -> DateTime<Utc> {
        self.now.lock().map(|g| *g).unwrap_or_else(|_| Utc::now())
    }
}

/// Formats a UTC timestamp into US Eastern (`America/New_York`) `HH:MM:SS.mmm` for audit displays.
pub fn format_et_hms_ms(utc: DateTime<Utc>) -> String {
    let offset_hours = if is_us_eastern_dst(utc) { -4 } else { -5 };
    let et = utc + chrono::Duration::hours(offset_hours);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        et.hour(),
        et.minute(),
        et.second(),
        et.timestamp_subsec_millis()
    )
}

fn is_us_eastern_dst(utc: DateTime<Utc>) -> bool {
    let year = utc.year();
    let march_1 = NaiveDate::from_ymd_opt(year, 3, 1);
    let nov_1 = NaiveDate::from_ymd_opt(year, 11, 1);
    let (Some(m1), Some(n1)) = (march_1, nov_1) else {
        return false;
    };
    let days_to_sun_mar = (7 - m1.weekday().num_days_from_sunday()) % 7;
    let second_sun_mar = m1 + chrono::Duration::days(i64::from(days_to_sun_mar) + 7);
    let days_to_sun_nov = (7 - n1.weekday().num_days_from_sunday()) % 7;
    let first_sun_nov = n1 + chrono::Duration::days(i64::from(days_to_sun_nov));

    // DST begins 02:00 EST (07:00 UTC) on 2nd Sunday of March, ends 02:00 EDT (06:00 UTC) on 1st Sunday of November.
    let dst_start = second_sun_mar
        .and_hms_opt(7, 0, 0)
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    let dst_end = first_sun_nov
        .and_hms_opt(6, 0, 0)
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));

    match (dst_start, dst_end) {
        (Some(start), Some(end)) => utc >= start && utc < end,
        _ => false,
    }
}

/// Estimates request inference cost in USD from serialized byte length and per-million input price.
pub fn estimate_ballot_cost_usd(request: &DecisionRequest, slot: &VoterSlot) -> f64 {
    let bytes = serde_json::to_vec(request).map(|b| b.len()).unwrap_or(8000);
    // Conservative ~3.5 bytes/token estimate with a 500-token floor to cover question framing.
    let est_tokens = ((bytes as f64) / 3.5).ceil().max(500.0);
    (est_tokens / 1_000_000.0) * slot.input_cost_per_million_usd.max(0.0)
}

/// Snapshot of local daily inference spend for monitoring and admin telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendSnapshot {
    pub utc_date: String,
    pub budget_usd: f64,
    pub spent_usd: f64,
    pub reserved_usd: f64,
    pub remaining_usd: f64,
    pub requests_counted: u64,
    pub budget_skips: u64,
}

#[derive(Debug)]
struct SpendState {
    utc_date: NaiveDate,
    budget_usd: f64,
    spent_usd: f64,
    reserved_usd: f64,
    requests_counted: u64,
    budget_skips: u64,
}

/// Active spend reservation released or settled once a ballot finishes.
#[derive(Debug)]
pub struct SpendReservation {
    tracker: Arc<DailySpendTracker>,
    reserved_usd: f64,
    utc_date: NaiveDate,
    settled: bool,
}

impl SpendReservation {
    /// Settles this reservation with the actual billed cost (or falls back to the reserved estimate).
    pub fn settle(mut self, actual_cost_usd: Option<f64>) {
        self.settled = true;
        self.tracker
            .settle_inner(self.utc_date, self.reserved_usd, actual_cost_usd);
    }

    /// Cancels this reservation without charging spend (e.g. local validation failed before dispatch).
    pub fn release(mut self) {
        self.settled = true;
        self.tracker.release_inner(self.utc_date, self.reserved_usd);
    }
}

impl Drop for SpendReservation {
    fn drop(&mut self) {
        if !self.settled {
            self.tracker.release_inner(self.utc_date, self.reserved_usd);
        }
    }
}

/// Thread-safe local daily inference spend cap enforcer.
pub struct DailySpendTracker {
    state: Mutex<SpendState>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for DailySpendTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DailySpendTracker")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl DailySpendTracker {
    pub fn new(budget_usd: f64) -> Arc<Self> {
        Self::with_clock(budget_usd, Arc::new(SystemClock))
    }

    pub fn with_clock(budget_usd: f64, clock: Arc<dyn Clock>) -> Arc<Self> {
        let today = clock.now_utc().date_naive();
        Arc::new(Self {
            state: Mutex::new(SpendState {
                utc_date: today,
                budget_usd: budget_usd.max(0.0),
                spent_usd: 0.0,
                reserved_usd: 0.0,
                requests_counted: 0,
                budget_skips: 0,
            }),
            clock,
        })
    }

    fn rollover_if_needed(&self, state: &mut SpendState) {
        let today = self.clock.now_utc().date_naive();
        if state.utc_date != today {
            state.utc_date = today;
            state.spent_usd = 0.0;
            state.reserved_usd = 0.0;
            state.requests_counted = 0;
            state.budget_skips = 0;
        }
    }

    /// Updates the daily spend cap atomically (e.g., on operator policy update).
    pub fn set_budget_usd(&self, budget_usd: f64) {
        if let Ok(mut state) = self.state.lock() {
            self.rollover_if_needed(&mut state);
            state.budget_usd = budget_usd.max(0.0);
        }
    }

    /// Records externally incurred spend directly into today's ledger.
    pub fn record_spend_usd(&self, amount_usd: f64) {
        if let Ok(mut state) = self.state.lock() {
            self.rollover_if_needed(&mut state);
            state.spent_usd += amount_usd.max(0.0);
            state.requests_counted += 1;
        }
    }

    /// Attempts to reserve `estimated_cost_usd` against today's cap.
    pub fn try_reserve(
        self: &Arc<Self>,
        estimated_cost_usd: f64,
    ) -> Result<SpendReservation, DecisionError> {
        let est = estimated_cost_usd.max(0.0);
        let mut state = self
            .state
            .lock()
            .map_err(|_| DecisionError::InvalidConfiguration("spend tracker lock poisoned".into()))?;
        self.rollover_if_needed(&mut state);

        let committed = state.spent_usd + state.reserved_usd;
        // Guard against floating-point edge epsilon when budget is 0 or exact.
        if committed + est > state.budget_usd + 1e-12 || (state.budget_usd <= 0.0 && est > 0.0) {
            state.budget_skips += 1;
            return Err(DecisionError::BudgetExceeded {
                spent_usd: committed,
                budget_usd: state.budget_usd,
                estimated_cost_usd: est,
            });
        }

        state.reserved_usd += est;
        let utc_date = state.utc_date;
        Ok(SpendReservation {
            tracker: Arc::clone(self),
            reserved_usd: est,
            utc_date,
            settled: false,
        })
    }

    fn settle_inner(&self, utc_date: NaiveDate, reserved_usd: f64, actual_cost_usd: Option<f64>) {
        if let Ok(mut state) = self.state.lock() {
            self.rollover_if_needed(&mut state);
            if state.utc_date == utc_date {
                state.reserved_usd = (state.reserved_usd - reserved_usd).max(0.0);
                let final_cost = actual_cost_usd.unwrap_or(reserved_usd).max(0.0);
                state.spent_usd += final_cost;
                state.requests_counted += 1;
            }
        }
    }

    fn release_inner(&self, utc_date: NaiveDate, reserved_usd: f64) {
        if let Ok(mut state) = self.state.lock() {
            self.rollover_if_needed(&mut state);
            if state.utc_date == utc_date {
                state.reserved_usd = (state.reserved_usd - reserved_usd).max(0.0);
            }
        }
    }

    /// Returns a point-in-time snapshot of spend vs cap.
    pub fn snapshot(&self) -> SpendSnapshot {
        let Ok(mut state) = self.state.lock() else {
            return SpendSnapshot {
                utc_date: self.clock.now_utc().date_naive().to_string(),
                budget_usd: 0.0,
                spent_usd: 0.0,
                reserved_usd: 0.0,
                remaining_usd: 0.0,
                requests_counted: 0,
                budget_skips: 0,
            };
        };
        self.rollover_if_needed(&mut state);
        let remaining = (state.budget_usd - state.spent_usd - state.reserved_usd).max(0.0);
        SpendSnapshot {
            utc_date: state.utc_date.to_string(),
            budget_usd: state.budget_usd,
            spent_usd: state.spent_usd,
            reserved_usd: state.reserved_usd,
            remaining_usd: remaining,
            requests_counted: state.requests_counted,
            budget_skips: state.budget_skips,
        }
    }
}

/// Configuration for [`OpenRouterDecisionsClient`].
/// `Debug` redacts `api_key` so secrets are never written to logs.
#[derive(Clone)]
pub struct OpenRouterConfig {
    pub base_url: String,
    pub api_key: String,
    pub app_title: String,
    pub http_referer: Option<String>,
    pub enforce_zdr: bool,
    pub disable_prompt_logging: bool,
    pub max_request_timeout: Duration,
    pub daily_inference_budget_usd: f64,
}

impl fmt::Debug for OpenRouterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRouterConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("app_title", &self.app_title)
            .field("http_referer", &self.http_referer)
            .field("enforce_zdr", &self.enforce_zdr)
            .field("disable_prompt_logging", &self.disable_prompt_logging)
            .field("max_request_timeout", &self.max_request_timeout)
            .field("daily_inference_budget_usd", &self.daily_inference_budget_usd)
            .finish()
    }
}

impl OpenRouterConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
            api_key: api_key.into(),
            app_title: "Cream".to_string(),
            http_referer: None,
            enforce_zdr: true,
            disable_prompt_logging: true,
            max_request_timeout: Duration::from_secs(15),
            daily_inference_budget_usd: 5.0,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_daily_budget_usd(mut self, budget_usd: f64) -> Self {
        self.daily_inference_budget_usd = budget_usd;
        self
    }
}

/// Context passed to a [`BallotTransport`] for one voter invocation.
#[derive(Debug, Clone)]
pub struct BallotDispatchContext {
    pub slot: VoterSlot,
    pub deadline: Duration,
    pub is_supervision: bool,
    /// If true, the panel already reserved spend for this call so the transport will not double-charge.
    pub spend_pre_reserved: bool,
}

/// Raw transport receipt returned by a [`BallotTransport`] before panel tallying.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportReceipt {
    pub response: DecisionResponse,
    pub dispatched_utc: DateTime<Utc>,
    pub received_utc: DateTime<Utc>,
    pub latency_ms: u64,
}

/// Object-safe async transport abstraction shared by live OpenRouter HTTP and offline replay/fault-injection doubles.
pub trait BallotTransport: Send + Sync {
    fn submit_ballot<'a>(
        &'a self,
        request: &'a DecisionRequest,
        ctx: &'a BallotDispatchContext,
    ) -> BoxFuture<'a, Result<TransportReceipt, DecisionError>>;

    fn transport_name(&self) -> &'static str;
}

/// Timing metadata associated with a validated voter ballot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BallotTiming {
    pub dispatched_et: String,
    pub received_et: String,
    pub latency_ms: u64,
}

/// Audited result of strict response validation against the immutable decision packet and pinned voter slot.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedBallot {
    pub ballot: VoterBallot,
    pub raw_response_id: Option<String>,
    pub rejected_evidence_ids: Vec<String>,
    pub missing_annotations: Vec<String>,
    pub route_mismatch: Option<String>,
}

/// Wire-tolerant DTO that parses each question answer independently so one malformed optional annotation
/// never prevents parsing a valid `vote` answer or HTTP 200 `refusal`.
#[derive(Debug, Deserialize)]
struct WireDecisionResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    answers: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Debug, Deserialize)]
struct WireUsage {
    #[serde(default, alias = "input_tokens")]
    prompt_tokens: u64,
    #[serde(default, alias = "output_tokens")]
    completion_tokens: u64,
    #[serde(default, alias = "cost", alias = "total_cost")]
    estimated_cost_usd: f64,
}

/// Parses raw JSON bytes from OpenRouter `POST /api/v1/decisions` into a [`DecisionResponse`],
/// decoding every question answer independently so malformed optional annotations degrade gracefully.
pub fn parse_raw_decision_response(bytes: &[u8]) -> Result<DecisionResponse, DecisionError> {
    let wire: WireDecisionResponse = serde_json::from_slice(bytes)
        .map_err(|e| DecisionError::MalformedResponse(format!("invalid JSON envelope: {e}")))?;

    let mut answers = BTreeMap::new();
    for (question_key, raw_val) in wire.answers {
        match serde_json::from_value::<QuestionAnswer>(raw_val) {
            Ok(parsed) => {
                answers.insert(question_key, parsed);
            }
            Err(err) => {
                warn!(
                    question = %question_key,
                    error = %err,
                    "failed to decode individual decision answer; marking unavailable"
                );
            }
        }
    }

    let usage = wire.usage.map(|u| BallotUsage {
        prompt_tokens: u.prompt_tokens,
        completion_tokens: u.completion_tokens,
        estimated_cost_usd: u.estimated_cost_usd,
    });

    Ok(DecisionResponse {
        id: wire.id,
        model: wire.model,
        provider: wire.provider,
        answers,
        usage,
    })
}

fn served_model_matches(pinned: &str, served: &str) -> bool {
    if served == pinned {
        return true;
    }
    // OpenRouter returns dated snapshots for pinned models (e.g. "typesafe/jev-1.16-20261216").
    if let Some(rest) = served.strip_prefix(pinned)
        && let Some(date_part) = rest.strip_prefix('-')
    {
        return date_part.len() == 8 && date_part.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn served_provider_matches(pinned_tag: &str, family: &str, served: &str) -> bool {
    if served == pinned_tag {
        return true;
    }
    // OpenRouter returns the canonical provider display name (e.g. "TypeSafe", "OpenAI", "Google", "Azure")
    // rather than the endpoint routing tag ("typesafe/zdr", "google-vertex/global").
    if served.contains('/') {
        return false;
    }
    let canonical = match pinned_tag.split('/').next().unwrap_or(pinned_tag) {
        "typesafe" => "typesafe",
        "openai" => "openai",
        "google" | "google-vertex" => "google",
        "google-ai-studio" => "google ai studio",
        "azure" => "azure",
        "liquid" => "liquid",
        "perplexity" => "perplexity",
        other => other,
    };
    served.eq_ignore_ascii_case(canonical) || served.eq_ignore_ascii_case(family)
}

/// Validates an OpenRouter `DecisionResponse` against the pinned [`VoterSlot`] and immutable [`DecisionRequest`]:
/// - Rejects unverified served `model` or `provider` substitutions (`VoteChoice::RejectedRoute`)
/// - Parses `vote`, `support`, `objection`, `factor`, and `secondary` independently
/// - Maps HTTP 200 `refusal` on `vote` to `VoteChoice::Refused` (abstains, never counts as yes)
/// - Keeps a valid vote even when optional annotations are missing/refused (marking them `None` / `UNAVAILABLE`)
/// - Strips and records any invented evidence IDs not present in `request.state.facts`
pub fn validate_decision_response(
    slot: &VoterSlot,
    request: &DecisionRequest,
    response: &DecisionResponse,
    timing: BallotTiming,
) -> ValidatedBallot {
    let valid_facts: HashSet<&str> = request.state.facts.keys().map(String::as_str).collect();
    let mut rejected_evidence_ids = Vec::new();
    let mut missing_annotations = Vec::new();

    // 1. Validate served model and provider when returned — reject any unverified substitution!
    let mut mismatch_reasons = Vec::new();
    let recorded_model = match response.model.as_deref() {
        Some(served) if !served_model_matches(&slot.model_id, served) => {
            mismatch_reasons.push(format!(
                "served model `{served}` did not match pinned `{}`",
                slot.model_id
            ));
            served.to_string()
        }
        _ => slot.model_id.clone(),
    };
    let recorded_route = match response.provider.as_deref() {
        Some(served) if !served_provider_matches(&slot.provider_only, &slot.family, served) => {
            mismatch_reasons.push(format!(
                "served provider `{served}` did not match pinned `{}`",
                slot.provider_only
            ));
            served.to_string()
        }
        _ => slot.provider_only.clone(),
    };

    if !mismatch_reasons.is_empty() {
        let reason = mismatch_reasons.join("; ");
        let ballot = VoterBallot {
            family: slot.family.clone(),
            display_name: slot.display_name.clone(),
            model_id: recorded_model,
            route: recorded_route,
            case_id: request.state.case.clone(),
            revision: request.state.revision,
            vote: VoteChoice::RejectedRoute,
            factor_code: UNAVAILABLE_FACTOR_CODE.to_string(),
            support_ref: None,
            objection_ref: None,
            secondary_ref: None,
            evidence_refs: Vec::new(),
            summary: format!("Rejected unverified route substitution: {reason}."),
            dispatched_et: timing.dispatched_et,
            received_et: timing.received_et,
            latency_ms: timing.latency_ms,
            counted_at_lock: false,
            arrived_after_lock: false,
            confidence: None,
            refusal_reason: None,
            usage: response.usage.clone(),
        };
        return ValidatedBallot {
            ballot,
            raw_response_id: response.id.clone(),
            rejected_evidence_ids,
            missing_annotations,
            route_mismatch: Some(reason),
        };
    }

    // 2. Parse primary `vote` question independently (including HTTP 200 refusal).
    let (vote, confidence, refusal_reason) = match response.answers.get("vote") {
        None => (VoteChoice::Malformed, None, None),
        Some(ans) => {
            if let Some(reason) = ans
                .refusal
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                (VoteChoice::Refused, None, Some(reason.to_string()))
            } else {
                let valid_conf = ans
                    .confidence
                    .filter(|c| c.is_finite() && (0.0..=1.0).contains(c));
                match ans.choice.as_deref().map(str::trim) {
                    Some("yes") => (VoteChoice::Yes, valid_conf, None),
                    Some("no") => (VoteChoice::No, valid_conf, None),
                    _ => (VoteChoice::Malformed, None, None),
                }
            }
        }
    };

    // 3. Parse optional annotations independently — missing/refused annotations never invalidate a valid vote.
    let support_ref = parse_evidence_annotation(
        "support",
        request,
        response,
        &valid_facts,
        &mut rejected_evidence_ids,
        &mut missing_annotations,
    );
    let objection_ref = parse_evidence_annotation(
        "objection",
        request,
        response,
        &valid_facts,
        &mut rejected_evidence_ids,
        &mut missing_annotations,
    );
    let secondary_ref = parse_evidence_annotation(
        "secondary",
        request,
        response,
        &valid_facts,
        &mut rejected_evidence_ids,
        &mut missing_annotations,
    );
    let factor_code = parse_factor_annotation(request, response, &mut missing_annotations);

    // Collect deduplicated valid evidence IDs present in `request.state.facts` (never "none" or invented IDs).
    let mut evidence_refs = Vec::new();
    for candidate in [&support_ref, &objection_ref, &secondary_ref]
        .into_iter()
        .flatten()
    {
        if candidate != "none"
            && valid_facts.contains(candidate.as_str())
            && !evidence_refs.contains(candidate)
        {
            evidence_refs.push(candidate.clone());
        }
    }

    let summary = build_deterministic_ballot_summary(
        vote,
        &factor_code,
        support_ref.as_deref(),
        objection_ref.as_deref(),
        secondary_ref.as_deref(),
        refusal_reason.as_deref(),
    );

    let ballot = VoterBallot {
        family: slot.family.clone(),
        display_name: slot.display_name.clone(),
        model_id: recorded_model,
        route: recorded_route,
        case_id: request.state.case.clone(),
        revision: request.state.revision,
        vote,
        factor_code,
        support_ref,
        objection_ref,
        secondary_ref,
        evidence_refs,
        summary,
        dispatched_et: timing.dispatched_et,
        received_et: timing.received_et,
        latency_ms: timing.latency_ms,
        counted_at_lock: false,
        arrived_after_lock: false,
        confidence,
        refusal_reason,
        usage: response.usage.clone(),
    };

    ValidatedBallot {
        ballot,
        raw_response_id: response.id.clone(),
        rejected_evidence_ids,
        missing_annotations,
        route_mismatch: None,
    }
}

fn parse_evidence_annotation(
    question_key: &str,
    request: &DecisionRequest,
    response: &DecisionResponse,
    valid_facts: &HashSet<&str>,
    rejected_evidence_ids: &mut Vec<String>,
    missing_annotations: &mut Vec<String>,
) -> Option<String> {
    let Some(ans) = response.answers.get(question_key) else {
        missing_annotations.push(question_key.to_string());
        return None;
    };
    if ans
        .refusal
        .as_deref()
        .map(str::trim)
        .is_some_and(|r| !r.is_empty())
    {
        missing_annotations.push(question_key.to_string());
        return None;
    }
    let Some(choice) = ans.choice.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
        missing_annotations.push(question_key.to_string());
        return None;
    };

    // Check against question criteria if the question was defined in the packet.
    if let Some(q) = request.questions.get(question_key)
        && !q.criteria.contains_key(choice)
    {
        if choice != "none" && !valid_facts.contains(choice) {
            rejected_evidence_ids.push(choice.to_string());
        }
        missing_annotations.push(question_key.to_string());
        return None;
    }

    // Explicitly allow "none"; otherwise the ID MUST exist in `request.state.facts`.
    if choice == "none" {
        return Some("none".to_string());
    }
    if valid_facts.contains(choice) {
        Some(choice.to_string())
    } else {
        rejected_evidence_ids.push(choice.to_string());
        missing_annotations.push(question_key.to_string());
        None
    }
}

fn parse_factor_annotation(
    request: &DecisionRequest,
    response: &DecisionResponse,
    missing_annotations: &mut Vec<String>,
) -> String {
    let Some(ans) = response.answers.get("factor") else {
        missing_annotations.push("factor".to_string());
        return UNAVAILABLE_FACTOR_CODE.to_string();
    };
    if ans
        .refusal
        .as_deref()
        .map(str::trim)
        .is_some_and(|r| !r.is_empty())
    {
        missing_annotations.push("factor".to_string());
        return UNAVAILABLE_FACTOR_CODE.to_string();
    }
    let Some(choice) = ans.choice.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
        missing_annotations.push("factor".to_string());
        return UNAVAILABLE_FACTOR_CODE.to_string();
    };
    if let Some(q) = request.questions.get("factor")
        && !q.criteria.contains_key(choice)
    {
        missing_annotations.push("factor".to_string());
        return UNAVAILABLE_FACTOR_CODE.to_string();
    }
    choice.to_string()
}

fn build_deterministic_ballot_summary(
    vote: VoteChoice,
    factor_code: &str,
    support_ref: Option<&str>,
    objection_ref: Option<&str>,
    secondary_ref: Option<&str>,
    refusal_reason: Option<&str>,
) -> String {
    match vote {
        VoteChoice::Refused => match refusal_reason {
            Some(reason) => format!("Abstained (refusal): {reason}"),
            None => "Abstained (refusal).".to_string(),
        },
        VoteChoice::Malformed => "Malformed vote answer; excluded from yes count.".to_string(),
        VoteChoice::Yes | VoteChoice::No => {
            let sup = support_ref.unwrap_or("unavailable");
            let obj = objection_ref.unwrap_or("unavailable");
            let sec = secondary_ref.unwrap_or("unavailable");
            format!(
                "{} · factor {factor_code} (support: {sup}, objection: {obj}, secondary: {sec}).",
                vote.label()
            )
        }
        other => format!("{} ballot.", other.label()),
    }
}

/// Validates request routing invariants before sending a packet to OpenRouter.
pub fn enforce_request_route_pinning(
    request: &DecisionRequest,
    slot: &VoterSlot,
    enforce_zdr: bool,
) -> Result<(), DecisionError> {
    if request.model != slot.model_id {
        return Err(DecisionError::RoutePolicyViolation(format!(
            "request model `{}` does not match pinned slot model `{}`",
            request.model, slot.model_id
        )));
    }
    if request.provider.allow_fallbacks {
        return Err(DecisionError::RoutePolicyViolation(
            "provider.allow_fallbacks must be false".to_string(),
        ));
    }
    if request.provider.only.len() != 1 || request.provider.only[0] != slot.provider_only {
        return Err(DecisionError::RoutePolicyViolation(format!(
            "provider.only {:?} must contain exactly pinned route `{}`",
            request.provider.only, slot.provider_only
        )));
    }
    if enforce_zdr && slot.provider_only.trim().is_empty() {
        return Err(DecisionError::RoutePolicyViolation(
            "ZDR enforcement requires a non-empty pinned provider route".to_string(),
        ));
    }
    Ok(())
}

/// Computes the effective timeout clamped to `<= proposal expiry` and `max_request_timeout`.
pub fn compute_effective_deadline(
    request: &DecisionRequest,
    caller_deadline: Duration,
    max_request_timeout: Duration,
    now_utc: DateTime<Utc>,
) -> Result<Duration, DecisionError> {
    let expires_utc = DateTime::parse_from_rfc3339(&request.state.expires_utc)
        .map_err(|e| {
            DecisionError::InvalidTimestamp(format!(
                "invalid state.expires_utc `{}`: {e}",
                request.state.expires_utc
            ))
        })?
        .with_timezone(&Utc);

    let remaining = expires_utc.signed_duration_since(now_utc);
    let Ok(remaining_std) = remaining.to_std() else {
        return Err(DecisionError::ProposalExpired {
            case_id: request.state.case.clone(),
            expires_utc: request.state.expires_utc.clone(),
        });
    };
    if remaining_std.is_zero() {
        return Err(DecisionError::ProposalExpired {
            case_id: request.state.case.clone(),
            expires_utc: request.state.expires_utc.clone(),
        });
    }

    Ok(caller_deadline.min(remaining_std).min(max_request_timeout))
}

/// Real HTTP client for `POST https://openrouter.ai/api/v1/decisions` with strict ZDR/route pinning,
/// deadline clamping (`<= proposal expiry`), and local daily spend enforcement.
pub struct OpenRouterDecisionsClient {
    config: OpenRouterConfig,
    http: reqwest::Client,
    spend_tracker: Arc<DailySpendTracker>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for OpenRouterDecisionsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRouterDecisionsClient")
            .field("config", &self.config)
            .field("spend", &self.spend_tracker.snapshot())
            .finish()
    }
}

impl OpenRouterDecisionsClient {
    pub fn new(config: OpenRouterConfig) -> Result<Self, DecisionError> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let spend_tracker =
            DailySpendTracker::with_clock(config.daily_inference_budget_usd, Arc::clone(&clock));
        Self::with_dependencies(config, spend_tracker, clock)
    }

    pub fn with_dependencies(
        config: OpenRouterConfig,
        spend_tracker: Arc<DailySpendTracker>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, DecisionError> {
        if config.api_key.trim().is_empty() {
            return Err(DecisionError::InvalidConfiguration(
                "OpenRouter API key must not be empty".into(),
            ));
        }
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));

        let title_val = HeaderValue::from_str(&config.app_title).map_err(|e| {
            DecisionError::InvalidConfiguration(format!("invalid X-Title header: {e}"))
        })?;
        headers.insert(HeaderName::from_static("x-title"), title_val);

        if let Some(ref referer) = config.http_referer {
            let ref_val = HeaderValue::from_str(referer).map_err(|e| {
                DecisionError::InvalidConfiguration(format!("invalid HTTP-Referer header: {e}"))
            })?;
            headers.insert(HeaderName::from_static("http-referer"), ref_val);
        }

        if config.enforce_zdr {
            headers.insert(
                HeaderName::from_static("x-openrouter-zdr"),
                HeaderValue::from_static("true"),
            );
            headers.insert(
                HeaderName::from_static("x-openrouter-data-collection"),
                HeaderValue::from_static("deny"),
            );
        }

        if config.disable_prompt_logging {
            headers.insert(
                HeaderName::from_static("x-no-prompt-logging"),
                HeaderValue::from_static("true"),
            );
        }

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .map_err(|e| DecisionError::InvalidConfiguration(format!("HTTP client init: {e}")))?;

        Ok(Self {
            config,
            http,
            spend_tracker,
            clock,
        })
    }

    pub fn config(&self) -> &OpenRouterConfig {
        &self.config
    }

    pub fn spend_tracker(&self) -> Arc<DailySpendTracker> {
        Arc::clone(&self.spend_tracker)
    }

    pub fn decisions_url(&self) -> String {
        format!(
            "{}{}",
            self.config.base_url.trim_end_matches('/'),
            DECISIONS_ENDPOINT_PATH
        )
    }

    /// Sends one pinned `DecisionRequest` and returns both the raw [`TransportReceipt`] and strictly validated [`ValidatedBallot`].
    pub async fn send_and_validate(
        &self,
        request: &DecisionRequest,
        ctx: &BallotDispatchContext,
    ) -> Result<(TransportReceipt, ValidatedBallot), DecisionError> {
        let receipt = self.submit_ballot_inner(request, ctx).await?;
        let timing = BallotTiming {
            dispatched_et: format_et_hms_ms(receipt.dispatched_utc),
            received_et: format_et_hms_ms(receipt.received_utc),
            latency_ms: receipt.latency_ms,
        };
        let validated = validate_decision_response(&ctx.slot, request, &receipt.response, timing);
        Ok((receipt, validated))
    }

    async fn submit_ballot_inner(
        &self,
        request: &DecisionRequest,
        ctx: &BallotDispatchContext,
    ) -> Result<TransportReceipt, DecisionError> {
        // 1. Enforce exact pinned model + provider routing + ZDR constraints.
        enforce_request_route_pinning(request, &ctx.slot, self.config.enforce_zdr)?;

        // 2. Enforce per-request deadline <= proposal expiry.
        let dispatched_utc = self.clock.now_utc();
        let effective_timeout = compute_effective_deadline(
            request,
            ctx.deadline,
            self.config.max_request_timeout,
            dispatched_utc,
        )?;

        // 3. Enforce local daily spend cap unless caller already reserved for this ballot.
        let est_cost = estimate_ballot_cost_usd(request, &ctx.slot);
        let reservation = if ctx.spend_pre_reserved {
            None
        } else {
            Some(self.spend_tracker.try_reserve(est_cost)?)
        };

        let url = self.decisions_url();
        let auth_header = format!("Bearer {}", self.config.api_key);
        let start = Instant::now();

        debug!(
            case_id = %request.state.case,
            revision = request.state.revision,
            model = %request.model,
            route = %ctx.slot.provider_only,
            timeout_ms = effective_timeout.as_millis() as u64,
            "dispatching OpenRouter decision ballot"
        );

        let send_fut = async {
            let resp = self
                .http
                .post(&url)
                .header(AUTHORIZATION, auth_header)
                .json(request)
                .send()
                .await
                .map_err(|e| DecisionError::Network(e.to_string()))?;

            let status = resp.status();
            let body = resp
                .bytes()
                .await
                .map_err(|e| DecisionError::Network(e.to_string()))?;

            if !status.is_success() {
                let snippet = String::from_utf8_lossy(&body)
                    .chars()
                    .take(240)
                    .collect::<String>();
                return Err(DecisionError::HttpStatus {
                    status: status.as_u16(),
                    body_snippet: snippet,
                });
            }

            parse_raw_decision_response(&body)
        };

        let result = match tokio::time::timeout(effective_timeout, send_fut).await {
            Ok(inner) => inner,
            Err(_) => Err(DecisionError::DeadlineExceeded {
                model_id: request.model.clone(),
                timeout_ms: effective_timeout.as_millis() as u64,
            }),
        };

        let latency_ms = start.elapsed().as_millis() as u64;
        let received_utc = self.clock.now_utc();

        match result {
            Ok(response) => {
                if let Some(res) = reservation {
                    res.settle(response.usage.as_ref().map(|u| u.estimated_cost_usd));
                }
                Ok(TransportReceipt {
                    response,
                    dispatched_utc,
                    received_utc,
                    latency_ms,
                })
            }
            Err(err) => {
                if let Some(res) = reservation {
                    res.release();
                }
                Err(err)
            }
        }
    }
}

impl BallotTransport for OpenRouterDecisionsClient {
    fn submit_ballot<'a>(
        &'a self,
        request: &'a DecisionRequest,
        ctx: &'a BallotDispatchContext,
    ) -> BoxFuture<'a, Result<TransportReceipt, DecisionError>> {
        Box::pin(self.submit_ballot_inner(request, ctx))
    }

    fn transport_name(&self) -> &'static str {
        "openrouter_http"
    }
}

/// Scripted outcome for [`ReplayBallotTransport`] deterministic replay and fault injection.
#[derive(Debug, Clone)]
pub enum ReplayOutcome {
    Response(DecisionResponse),
    Error(DecisionError),
    /// Simulates a stalled upstream that exceeds the ballot deadline.
    Hang,
}

/// One scripted response entry in [`ReplayBallotTransport`].
#[derive(Debug, Clone)]
pub struct ReplayEntry {
    pub outcome: ReplayOutcome,
    /// Optional real async delay (useful for testing streaming early-lock race ordering).
    pub async_delay: Duration,
    /// Latency reported in `TransportReceipt.latency_ms`.
    pub reported_latency_ms: u64,
}

impl ReplayEntry {
    pub fn ok(response: DecisionResponse, reported_latency_ms: u64) -> Self {
        Self {
            outcome: ReplayOutcome::Response(response),
            async_delay: Duration::ZERO,
            reported_latency_ms,
        }
    }

    pub fn delayed(
        response: DecisionResponse,
        async_delay: Duration,
        reported_latency_ms: u64,
    ) -> Self {
        Self {
            outcome: ReplayOutcome::Response(response),
            async_delay,
            reported_latency_ms,
        }
    }

    pub fn err(error: DecisionError, async_delay: Duration) -> Self {
        Self {
            outcome: ReplayOutcome::Error(error),
            async_delay,
            reported_latency_ms: async_delay.as_millis() as u64,
        }
    }

    pub fn hang() -> Self {
        Self {
            outcome: ReplayOutcome::Hang,
            async_delay: Duration::ZERO,
            reported_latency_ms: 0,
        }
    }
}

/// Deterministic zero-cost offline replay transport and fault-injection test double.
pub struct ReplayBallotTransport {
    /// Keyed by `(case_id, revision, model_id)`.
    exact_entries: Mutex<BTreeMap<(String, u32, String), ReplayEntry>>,
    /// Fallback keyed by `model_id` for concise unit tests.
    model_entries: Mutex<BTreeMap<String, ReplayEntry>>,
    /// Audit capture of every dispatched request (to verify identical payloads & zero peer leakage).
    dispatched: Mutex<Vec<DecisionRequest>>,
    clock: Arc<dyn Clock>,
    enforce_zdr: bool,
}

impl fmt::Debug for ReplayBallotTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.dispatched.lock().map(|v| v.len()).unwrap_or(0);
        f.debug_struct("ReplayBallotTransport")
            .field("dispatched_count", &count)
            .field("enforce_zdr", &self.enforce_zdr)
            .finish()
    }
}

impl Default for ReplayBallotTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayBallotTransport {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            exact_entries: Mutex::new(BTreeMap::new()),
            model_entries: Mutex::new(BTreeMap::new()),
            dispatched: Mutex::new(Vec::new()),
            clock,
            enforce_zdr: true,
        }
    }

    pub fn with_enforce_zdr(mut self, enforce_zdr: bool) -> Self {
        self.enforce_zdr = enforce_zdr;
        self
    }

    /// Populates zero-cost offline replay entries from recorded [`Opportunity`] fixtures (core + shadow ballots).
    pub fn from_opportunities(opportunities: &[Opportunity], clock: Arc<dyn Clock>) -> Self {
        let transport = Self::with_clock(clock);
        for opp in opportunities {
            for ballot in &opp.ballots {
                let resp = decision_response_from_recorded_ballot(ballot);
                transport.register_case_entry(
                    &opp.id,
                    opp.revision,
                    &ballot.model_id,
                    ReplayEntry::ok(resp, ballot.latency_ms),
                );
            }
            if let Some(ref shadow) = opp.shadow_five {
                for ballot in &shadow.extra_ballots {
                    let resp = decision_response_from_recorded_ballot(ballot);
                    transport.register_case_entry(
                        &opp.id,
                        opp.revision,
                        &ballot.model_id,
                        ReplayEntry::ok(resp, ballot.latency_ms),
                    );
                }
            }
        }
        transport
    }

    pub fn register_case_entry(
        &self,
        case_id: impl Into<String>,
        revision: u32,
        model_id: impl Into<String>,
        entry: ReplayEntry,
    ) {
        if let Ok(mut map) = self.exact_entries.lock() {
            map.insert((case_id.into(), revision, model_id.into()), entry);
        }
    }

    pub fn register_model_entry(&self, model_id: impl Into<String>, entry: ReplayEntry) {
        if let Ok(mut map) = self.model_entries.lock() {
            map.insert(model_id.into(), entry);
        }
    }

    pub fn dispatched_requests(&self) -> Vec<DecisionRequest> {
        self.dispatched
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default()
    }

    pub fn call_count(&self) -> usize {
        self.dispatched.lock().map(|v| v.len()).unwrap_or(0)
    }

    fn lookup(&self, case_id: &str, revision: u32, model_id: &str) -> Option<ReplayEntry> {
        if let Ok(map) = self.exact_entries.lock()
            && let Some(entry) = map.get(&(case_id.to_string(), revision, model_id.to_string()))
        {
            return Some(entry.clone());
        }
        if let Ok(map) = self.model_entries.lock()
            && let Some(entry) = map.get(model_id)
        {
            return Some(entry.clone());
        }
        None
    }
}

impl BallotTransport for ReplayBallotTransport {
    fn submit_ballot<'a>(
        &'a self,
        request: &'a DecisionRequest,
        ctx: &'a BallotDispatchContext,
    ) -> BoxFuture<'a, Result<TransportReceipt, DecisionError>> {
        Box::pin(async move {
            enforce_request_route_pinning(request, &ctx.slot, self.enforce_zdr)?;

            let dispatched_utc = self.clock.now_utc();
            let effective_timeout = compute_effective_deadline(
                request,
                ctx.deadline,
                Duration::from_secs(60),
                dispatched_utc,
            )?;

            if let Ok(mut log) = self.dispatched.lock() {
                log.push(request.clone());
            }

            let entry = self
                .lookup(&request.state.case, request.state.revision, &request.model)
                .ok_or_else(|| {
                    DecisionError::MalformedResponse(format!(
                        "no replay entry for case={} rev={} model={}",
                        request.state.case, request.state.revision, request.model
                    ))
                })?;

            match entry.outcome {
                ReplayOutcome::Hang => {
                    tokio::time::sleep(effective_timeout).await;
                    Err(DecisionError::DeadlineExceeded {
                        model_id: request.model.clone(),
                        timeout_ms: effective_timeout.as_millis() as u64,
                    })
                }
                ReplayOutcome::Error(err) => {
                    if !entry.async_delay.is_zero() {
                        if entry.async_delay >= effective_timeout {
                            tokio::time::sleep(effective_timeout).await;
                            return Err(DecisionError::DeadlineExceeded {
                                model_id: request.model.clone(),
                                timeout_ms: effective_timeout.as_millis() as u64,
                            });
                        }
                        tokio::time::sleep(entry.async_delay).await;
                    }
                    Err(err)
                }
                ReplayOutcome::Response(response) => {
                    if !entry.async_delay.is_zero() {
                        if entry.async_delay >= effective_timeout {
                            tokio::time::sleep(effective_timeout).await;
                            return Err(DecisionError::DeadlineExceeded {
                                model_id: request.model.clone(),
                                timeout_ms: effective_timeout.as_millis() as u64,
                            });
                        }
                        tokio::time::sleep(entry.async_delay).await;
                    }
                    let latency_ms = if entry.reported_latency_ms > 0 {
                        entry.reported_latency_ms
                    } else {
                        entry.async_delay.as_millis() as u64
                    };
                    let received_utc =
                        dispatched_utc + chrono::Duration::milliseconds(latency_ms as i64);
                    Ok(TransportReceipt {
                        response,
                        dispatched_utc,
                        received_utc,
                        latency_ms,
                    })
                }
            }
        })
    }

    fn transport_name(&self) -> &'static str {
        "replay_offline"
    }
}

/// Helper converting a recorded [`VoterBallot`] back into a canonical [`DecisionResponse`] for offline replay.
pub fn decision_response_from_recorded_ballot(ballot: &VoterBallot) -> DecisionResponse {
    let mut answers = BTreeMap::new();
    let vote_answer = match ballot.vote {
        VoteChoice::Yes => QuestionAnswer {
            choice: Some("yes".into()),
            confidence: ballot.confidence,
            probabilities: None,
            refusal: None,
        },
        VoteChoice::No => QuestionAnswer {
            choice: Some("no".into()),
            confidence: ballot.confidence,
            probabilities: None,
            refusal: None,
        },
        VoteChoice::Refused => QuestionAnswer {
            choice: None,
            confidence: None,
            probabilities: None,
            refusal: Some(
                ballot
                    .refusal_reason
                    .clone()
                    .unwrap_or_else(|| "refused".to_string()),
            ),
        },
        _ => QuestionAnswer {
            choice: Some("invalid".into()),
            confidence: None,
            probabilities: None,
            refusal: None,
        },
    };
    answers.insert("vote".into(), vote_answer);

    if let Some(ref s) = ballot.support_ref {
        answers.insert(
            "support".into(),
            QuestionAnswer {
                choice: Some(s.clone()),
                confidence: None,
                probabilities: None,
                refusal: None,
            },
        );
    }
    if let Some(ref o) = ballot.objection_ref {
        answers.insert(
            "objection".into(),
            QuestionAnswer {
                choice: Some(o.clone()),
                confidence: None,
                probabilities: None,
                refusal: None,
            },
        );
    }
    if !ballot.factor_code.is_empty() && ballot.factor_code != UNAVAILABLE_FACTOR_CODE {
        answers.insert(
            "factor".into(),
            QuestionAnswer {
                choice: Some(ballot.factor_code.clone()),
                confidence: None,
                probabilities: None,
                refusal: None,
            },
        );
    }
    if let Some(ref sec) = ballot.secondary_ref {
        answers.insert(
            "secondary".into(),
            QuestionAnswer {
                choice: Some(sec.clone()),
                confidence: None,
                probabilities: None,
                refusal: None,
            },
        );
    }

    DecisionResponse {
        id: Some(format!("replay-{}-v{}-{}", ballot.case_id, ballot.revision, ballot.family)),
        model: Some(ballot.model_id.clone()),
        provider: Some(ballot.route.clone()),
        answers,
        usage: ballot.usage.clone(),
    }
}
