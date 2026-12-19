use crate::openrouter::{
    BallotDispatchContext, BallotTiming, BallotTransport, Clock, DailySpendTracker, DecisionError,
    SpendSnapshot, SystemClock, UNAVAILABLE_FACTOR_CODE, compute_effective_deadline,
    estimate_ballot_cost_usd, format_et_hms_ms, validate_decision_response,
};
use chrono::{DateTime, Utc};
use cream_core::ballot::{
    ConsensusOutcome, ConsensusTally, DecisionRequest, ProviderRouting, ShadowEvaluation,
    VoteChoice, VoterBallot,
};
use cream_core::policy::{EngineMode, PolicyConfig, VoterSlot};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Semaphore, oneshot};
use tracing::{debug, info, warn};

/// Default Perplexity substitute voter from the Cream evaluation roster (`perplexity/pplx-decider-v1.2`).
pub fn perplexity_substitute_voter() -> VoterSlot {
    VoterSlot {
        family: "Perplexity".into(),
        display_name: "Perplexity Decider".into(),
        model_id: "perplexity/pplx-decider-v1.2".into(),
        provider_only: "perplexity".into(),
        input_cost_per_million_usd: 0.020,
        role: "Substitute into fixed panels during evaluation".into(),
        is_shadow: true,
        live_eligible: false,
    }
}

/// Execution lane separating new-entry discovery traffic from reserved open-position supervision capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationLane {
    NewEntry,
    PositionSupervision,
}

/// Reason a voter ballot was skipped locally prior to or at dispatch, tracked separately from negative votes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    DeadlineSkip,
    BudgetSkip,
    LiveEligibilityBlocked,
    StaleRevisionSuperseded,
}

/// Audit record for one locally skipped voter ballot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallotSkipRecord {
    pub case_id: String,
    pub revision: u32,
    pub family: String,
    pub display_name: String,
    pub model_id: String,
    pub route: String,
    pub reason: SkipReason,
    pub detail: String,
    pub recorded_utc: String,
}

/// Point-in-time latency distribution snapshot for one provider route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencySnapshot {
    pub sample_count: usize,
    pub min_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
}

/// Rolling ring buffer tracking measured response-time tails (p50/p95/p99) per provider route.
#[derive(Debug)]
pub struct LatencyTailTracker {
    capacity: usize,
    min_samples_for_prediction: usize,
    safety_margin_ms: u64,
    samples: Mutex<BTreeMap<String, VecDeque<u64>>>,
}

impl LatencyTailTracker {
    pub fn new(capacity: usize, min_samples_for_prediction: usize, safety_margin_ms: u64) -> Self {
        Self {
            capacity: capacity.max(1),
            min_samples_for_prediction: min_samples_for_prediction.max(1),
            safety_margin_ms,
            samples: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn record(&self, provider_route: &str, latency_ms: u64) {
        if let Ok(mut map) = self.samples.lock() {
            let ring = map
                .entry(provider_route.to_string())
                .or_insert_with(|| VecDeque::with_capacity(self.capacity));
            if ring.len() >= self.capacity {
                ring.pop_front();
            }
            ring.push_back(latency_ms);
        }
    }

    pub fn snapshot(&self, provider_route: &str) -> Option<LatencySnapshot> {
        let map = self.samples.lock().ok()?;
        let ring = map.get(provider_route)?;
        if ring.is_empty() {
            return None;
        }
        let mut sorted: Vec<u64> = ring.iter().copied().collect();
        sorted.sort_unstable();
        Some(compute_latency_snapshot(&sorted))
    }

    pub fn all_snapshots(&self) -> BTreeMap<String, LatencySnapshot> {
        let Ok(map) = self.samples.lock() else {
            return BTreeMap::new();
        };
        map.iter()
            .filter(|(_, ring)| !ring.is_empty())
            .map(|(k, ring)| {
                let mut sorted: Vec<u64> = ring.iter().copied().collect();
                sorted.sort_unstable();
                (k.clone(), compute_latency_snapshot(&sorted))
            })
            .collect()
    }

    /// Predicts whether a queued ballot on `provider_route` is expected to miss `remaining_ms`
    /// based on measured p95 response tail + configured safety margin.
    pub fn predicted_miss_ms(&self, provider_route: &str, remaining_ms: u64) -> Option<u64> {
        let snap = self.snapshot(provider_route)?;
        if snap.sample_count < self.min_samples_for_prediction {
            return None;
        }
        let predicted = snap.p95_ms.saturating_add(self.safety_margin_ms);
        if predicted > remaining_ms {
            Some(predicted)
        } else {
            None
        }
    }
}

fn compute_latency_snapshot(sorted: &[u64]) -> LatencySnapshot {
    let n = sorted.len();
    let percentile = |pct: usize| -> u64 {
        let rank = (n * pct).div_ceil(100).saturating_sub(1).min(n - 1);
        sorted[rank]
    };
    LatencySnapshot {
        sample_count: n,
        min_ms: sorted[0],
        p50_ms: percentile(50),
        p95_ms: percentile(95),
        p99_ms: percentile(99),
        max_ms: sorted[n - 1],
    }
}

/// Concurrency, latency-tail, and shadow-evaluation configuration for [`DecisionPanel`].
#[derive(Debug, Clone)]
pub struct PanelConfig {
    pub per_provider_entry_concurrency: usize,
    pub per_provider_supervision_reserve: usize,
    pub latency_ring_capacity: usize,
    pub latency_min_samples_for_skip: usize,
    pub latency_skip_safety_margin_ms: u64,
    pub default_ballot_timeout: Duration,
    pub enable_shadow_five: bool,
    pub shadow_substitute_voter: Option<VoterSlot>,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            per_provider_entry_concurrency: 8,
            per_provider_supervision_reserve: 4,
            latency_ring_capacity: 256,
            latency_min_samples_for_skip: 5,
            latency_skip_safety_margin_ms: 25,
            default_ballot_timeout: Duration::from_secs(15),
            enable_shadow_five: false,
            shadow_substitute_voter: None,
        }
    }
}

/// Thread-safe registry tracking the highest known revision per `case_id` so stale revisions are discarded.
#[derive(Debug, Default)]
pub struct RevisionRegistry {
    latest: Mutex<BTreeMap<String, u32>>,
}

impl RevisionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances the latest revision for `case_id` monotonically. Returns the active latest revision.
    pub fn register_revision(&self, case_id: &str, revision: u32) -> u32 {
        if let Ok(mut map) = self.latest.lock() {
            let entry = map.entry(case_id.to_string()).or_insert(revision);
            if revision > *entry {
                *entry = revision;
            }
            *entry
        } else {
            revision
        }
    }

    pub fn latest_revision(&self, case_id: &str) -> Option<u32> {
        self.latest
            .lock()
            .ok()
            .and_then(|map| map.get(case_id).copied())
    }

    pub fn is_stale(&self, case_id: &str, revision: u32) -> bool {
        self.latest_revision(case_id)
            .is_some_and(|latest| revision < latest)
    }
}

/// Separate per-provider semaphores ensuring new-entry bursts cannot starve open-position supervision.
#[derive(Debug)]
struct ProviderConcurrencyPool {
    entry_limit: usize,
    supervision_reserve: usize,
    entry_semaphores: Mutex<BTreeMap<String, Arc<Semaphore>>>,
    supervision_semaphores: Mutex<BTreeMap<String, Arc<Semaphore>>>,
}

impl ProviderConcurrencyPool {
    fn new(entry_limit: usize, supervision_reserve: usize) -> Self {
        Self {
            entry_limit: entry_limit.max(1),
            supervision_reserve: supervision_reserve.max(1),
            entry_semaphores: Mutex::new(BTreeMap::new()),
            supervision_semaphores: Mutex::new(BTreeMap::new()),
        }
    }

    fn semaphore_for(&self, provider_route: &str, lane: EvaluationLane) -> Arc<Semaphore> {
        let (table, limit) = match lane {
            EvaluationLane::NewEntry => (&self.entry_semaphores, self.entry_limit),
            EvaluationLane::PositionSupervision => {
                (&self.supervision_semaphores, self.supervision_reserve)
            }
        };
        if let Ok(mut map) = table.lock() {
            Arc::clone(
                map.entry(provider_route.to_string())
                    .or_insert_with(|| Arc::new(Semaphore::new(limit))),
            )
        } else {
            Arc::new(Semaphore::new(limit))
        }
    }

    fn available_permits(&self, provider_route: &str, lane: EvaluationLane) -> usize {
        self.semaphore_for(provider_route, lane).available_permits()
    }
}

/// Live-mode eligibility verification result.
pub fn check_live_eligibility(policy: &PolicyConfig) -> Result<(), DecisionError> {
    if policy.mode != EngineMode::Live {
        return Ok(());
    }
    if policy.core_voters.is_empty() {
        return Err(DecisionError::LiveRosterIneligible {
            ineligible_models: vec!["<empty core roster>".to_string()],
        });
    }
    let ineligible: Vec<String> = policy
        .core_voters
        .iter()
        .filter(|v| !v.live_eligible)
        .map(|v| format!("{} ({})", v.model_id, v.provider_only))
        .collect();
    if !ineligible.is_empty() {
        return Err(DecisionError::LiveRosterIneligible {
            ineligible_models: ineligible,
        });
    }
    Ok(())
}

/// Complete audit payload available once any remaining post-lock ballots finish or expire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditCompletion {
    pub ballots: Vec<VoterBallot>,
    pub tally: ConsensusTally,
    pub skips: Vec<BallotSkipRecord>,
}

/// Side-by-side non-binding shadow 5-vote comparison plus optional fixed-panel substitute scores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowComparison {
    pub five_vote: ShadowEvaluation,
    pub substitute_ballot: Option<VoterBallot>,
    /// Predefined 3-vote panel tallies substituting the evaluation candidate in place of each core slot.
    pub substitute_three_panels: Vec<(String, ConsensusTally)>,
    pub skips: Vec<BallotSkipRecord>,
}

/// Telemetry snapshot of panel skip counters, spend, and per-provider latency tails.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelMetricsSnapshot {
    pub deadline_skips: u64,
    pub budget_skips: u64,
    pub live_eligibility_blocks: u64,
    pub stale_revision_discards: u64,
    pub spend: SpendSnapshot,
    pub latency_by_provider: BTreeMap<String, LatencySnapshot>,
}

/// Immediate decision returned by [`DecisionPanel::evaluate`] as soon as majority locks or becomes impossible.
/// Late core ballots and optional shadow 5-vote evaluations complete asynchronously in the background.
pub struct PanelDecision {
    pub case_id: String,
    pub revision: u32,
    pub packet_digest: String,
    pub tally_at_lock: ConsensusTally,
    pub ballots_at_lock: Vec<VoterBallot>,
    pub skips_at_lock: Vec<BallotSkipRecord>,
    audit_handle: Option<tokio::task::JoinHandle<AuditCompletion>>,
    shadow_handle: Option<tokio::task::JoinHandle<Option<ShadowComparison>>>,
}

/// Detached foreground lock state plus background audit and shadow evaluation handles.
pub struct PanelDecisionHandles {
    pub tally_at_lock: ConsensusTally,
    pub ballots_at_lock: Vec<VoterBallot>,
    pub skips_at_lock: Vec<BallotSkipRecord>,
    pub audit_handle: Option<tokio::task::JoinHandle<AuditCompletion>>,
    pub shadow_handle: Option<tokio::task::JoinHandle<Option<ShadowComparison>>>,
}

impl PanelDecision {
    /// Returns true if the core panel locked `ConsensusOutcome::Approved`.
    pub fn is_approved(&self) -> bool {
        self.tally_at_lock.outcome.is_approved()
    }

    /// Returns true if late ballots are still being captured in the background for audit.
    pub fn has_pending_late_ballots(&self) -> bool {
        self.audit_handle.is_some()
    }

    /// Awaits full audit completion (all late core ballots captured or expired) without altering the locked outcome.
    pub async fn wait_for_audit_completion(mut self) -> (AuditCompletion, Option<ShadowComparison>) {
        let audit = match self.audit_handle.take() {
            Some(handle) => match handle.await {
                Ok(done) => done,
                Err(_) => AuditCompletion {
                    ballots: self.ballots_at_lock.clone(),
                    tally: self.tally_at_lock.clone(),
                    skips: self.skips_at_lock.clone(),
                },
            },
            None => AuditCompletion {
                ballots: self.ballots_at_lock.clone(),
                tally: self.tally_at_lock.clone(),
                skips: self.skips_at_lock.clone(),
            },
        };
        let shadow = match self.shadow_handle.take() {
            Some(handle) => handle.await.ok().flatten(),
            None => None,
        };
        (audit, shadow)
    }

    /// Detaches the background audit and shadow handles so the caller can act on approval immediately
    /// while a separate audit task awaits completion.
    pub fn into_handles(mut self) -> PanelDecisionHandles {
        PanelDecisionHandles {
            tally_at_lock: self.tally_at_lock,
            ballots_at_lock: self.ballots_at_lock,
            skips_at_lock: self.skips_at_lock,
            audit_handle: self.audit_handle.take(),
            shadow_handle: self.shadow_handle.take(),
        }
    }
}

/// Core multi-voter decision panel orchestrator.
pub struct DecisionPanel {
    policy: Arc<Mutex<PolicyConfig>>,
    config: PanelConfig,
    transport: Arc<dyn BallotTransport>,
    spend_tracker: Arc<DailySpendTracker>,
    latency_tracker: Arc<LatencyTailTracker>,
    revisions: Arc<RevisionRegistry>,
    pool: Arc<ProviderConcurrencyPool>,
    clock: Arc<dyn Clock>,
    deadline_skips: Arc<AtomicU64>,
    budget_skips: Arc<AtomicU64>,
    live_eligibility_blocks: Arc<AtomicU64>,
    stale_revision_discards: Arc<AtomicU64>,
}

impl DecisionPanel {
    pub fn new(
        policy: PolicyConfig,
        config: PanelConfig,
        transport: Arc<dyn BallotTransport>,
    ) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let spend_tracker =
            DailySpendTracker::with_clock(policy.daily_inference_budget_usd, Arc::clone(&clock));
        Self::with_dependencies(policy, config, transport, spend_tracker, clock)
    }

    pub fn with_dependencies(
        policy: PolicyConfig,
        config: PanelConfig,
        transport: Arc<dyn BallotTransport>,
        spend_tracker: Arc<DailySpendTracker>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let latency_tracker = Arc::new(LatencyTailTracker::new(
            config.latency_ring_capacity,
            config.latency_min_samples_for_skip,
            config.latency_skip_safety_margin_ms,
        ));
        let pool = Arc::new(ProviderConcurrencyPool::new(
            config.per_provider_entry_concurrency,
            config.per_provider_supervision_reserve,
        ));
        Self {
            policy: Arc::new(Mutex::new(policy)),
            config,
            transport,
            spend_tracker,
            latency_tracker,
            revisions: Arc::new(RevisionRegistry::new()),
            pool,
            clock,
            deadline_skips: Arc::new(AtomicU64::new(0)),
            budget_skips: Arc::new(AtomicU64::new(0)),
            live_eligibility_blocks: Arc::new(AtomicU64::new(0)),
            stale_revision_discards: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Atomically updates the active policy (mode, roster, budget cap, risk limits).
    pub fn update_policy(&self, new_policy: PolicyConfig) {
        self.spend_tracker
            .set_budget_usd(new_policy.daily_inference_budget_usd);
        if let Ok(mut guard) = self.policy.lock() {
            *guard = new_policy;
        }
    }

    pub fn policy(&self) -> PolicyConfig {
        self.policy
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn latency_tracker(&self) -> Arc<LatencyTailTracker> {
        Arc::clone(&self.latency_tracker)
    }

    pub fn spend_tracker(&self) -> Arc<DailySpendTracker> {
        Arc::clone(&self.spend_tracker)
    }

    pub fn revisions(&self) -> Arc<RevisionRegistry> {
        Arc::clone(&self.revisions)
    }

    pub fn available_permits(&self, provider_route: &str, lane: EvaluationLane) -> usize {
        self.pool.available_permits(provider_route, lane)
    }

    /// Returns a point-in-time snapshot of skip counters, spend, and per-provider latency percentiles.
    pub fn metrics(&self) -> PanelMetricsSnapshot {
        PanelMetricsSnapshot {
            deadline_skips: self.deadline_skips.load(Ordering::Relaxed),
            budget_skips: self.budget_skips.load(Ordering::Relaxed),
            live_eligibility_blocks: self.live_eligibility_blocks.load(Ordering::Relaxed),
            stale_revision_discards: self.stale_revision_discards.load(Ordering::Relaxed),
            spend: self.spend_tracker.snapshot(),
            latency_by_provider: self.latency_tracker.all_snapshots(),
        }
    }

    /// Acquires a provider permit manually (useful for verifying lane isolation between entry and supervision).
    pub async fn acquire_lane_permit(
        &self,
        provider_route: &str,
        lane: EvaluationLane,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, DecisionError> {
        let sem = self.pool.semaphore_for(provider_route, lane);
        sem.acquire_owned()
            .await
            .map_err(|_| DecisionError::InvalidConfiguration("concurrency semaphore closed".into()))
    }

    /// Dispatches identical frozen decision packets (differing only in `model` and `provider`) to the fixed core panel
    /// in parallel, locking as soon as strict majority (`floor(N/2) + 1`) is reached or becomes mathematically impossible.
    ///
    /// - Enforces live eligibility when `policy.mode == EngineMode::Live`
    /// - Captures late core ballots asynchronously in the background for audit
    /// - Optionally runs non-binding parallel Shadow 5-Vote Evaluation strictly outside the active execution path
    pub async fn evaluate(
        &self,
        base_request: &DecisionRequest,
        lane: EvaluationLane,
    ) -> Result<PanelDecision, DecisionError> {
        let policy = self.policy();

        // 1. Live eligibility guard: never send live inputs or authorize live trades on an ineligible roster.
        if let Err(err) = check_live_eligibility(&policy) {
            self.live_eligibility_blocks.fetch_add(1, Ordering::Relaxed);
            warn!(
                case_id = %base_request.state.case,
                revision = base_request.state.revision,
                error = %err,
                "blocking live panel evaluation due to ineligible voter roster"
            );
            return Err(err);
        }

        // Deduplicate core roster by family (one vote per family, fixed denominator N).
        let mut core_voters: Vec<VoterSlot> = Vec::with_capacity(policy.core_voters.len());
        let mut seen_roster_families: HashSet<String> = HashSet::new();
        for slot in &policy.core_voters {
            if seen_roster_families.insert(slot.family.clone()) {
                core_voters.push(slot.clone());
            } else {
                warn!(
                    family = %slot.family,
                    model = %slot.model_id,
                    "ignoring duplicate family in configured core roster"
                );
            }
        }
        if core_voters.is_empty() {
            return Err(DecisionError::InvalidConfiguration(
                "core_voters roster must not be empty".into(),
            ));
        }

        let panel_size = core_voters.len();
        let required_yes = (panel_size / 2) + 1;
        let case_id = base_request.state.case.clone();
        let revision = base_request.state.revision;
        let model_ids: Vec<&str> = core_voters.iter().map(|v| v.model_id.as_str()).collect();
        let packet_digest = base_request.canonical_digest(&model_ids);

        // Register/check revision staleness immediately.
        let latest = self.revisions.register_revision(&case_id, revision);
        if revision < latest {
            let now_utc = self.clock.now_utc();
            let now_et = format_et_hms_ms(now_utc);
            self.stale_revision_discards
                .fetch_add(panel_size as u64, Ordering::Relaxed);
            let mut stale_ballots = Vec::with_capacity(panel_size);
            let mut skips = Vec::with_capacity(panel_size);
            for slot in &core_voters {
                stale_ballots.push(make_non_vote_ballot(
                    slot,
                    &case_id,
                    revision,
                    VoteChoice::StaleRevision,
                    &now_et,
                    format!("Discarded stale revision v{revision} (latest v{latest})."),
                ));
                skips.push(BallotSkipRecord {
                    case_id: case_id.clone(),
                    revision,
                    family: slot.family.clone(),
                    display_name: slot.display_name.clone(),
                    model_id: slot.model_id.clone(),
                    route: slot.provider_only.clone(),
                    reason: SkipReason::StaleRevisionSuperseded,
                    detail: format!("Revision v{revision} superseded by v{latest} before dispatch."),
                    recorded_utc: now_utc.to_rfc3339(),
                });
            }
            let tally = ConsensusTally {
                panel_size,
                required_yes,
                yes_count: 0,
                no_count: 0,
                invalid_or_abstain: panel_size,
                outcome: ConsensusOutcome::Rejected,
                locked_at_et: Some(now_et.clone()),
                final_at_et: Some(now_et),
                locked_by_voters: Vec::new(),
                late_dissenters: Vec::new(),
                deterministic_summary: format!(
                    "0 of {panel_size} voted yes. Revision v{revision} superseded by v{latest}; discarded."
                ),
            };
            return Ok(PanelDecision {
                case_id,
                revision,
                packet_digest,
                tally_at_lock: tally,
                ballots_at_lock: stale_ballots,
                skips_at_lock: skips,
                audit_handle: None,
                shadow_handle: None,
            });
        }

        // Launch non-binding Shadow 5-Vote Evaluator in parallel strictly outside the active path if enabled.
        let (core_complete_tx, core_complete_rx) =
            oneshot::channel::<(Vec<VoterBallot>, ConsensusTally)>();
        let shadow_handle = if self.config.enable_shadow_five && !policy.shadow_voters.is_empty() {
            Some(self.spawn_shadow_evaluator(
                base_request.clone(),
                core_voters.clone(),
                policy.shadow_voters.clone(),
                self.config.shadow_substitute_voter.clone(),
                core_complete_rx,
            ))
        } else {
            drop(core_complete_rx);
            None
        };

        // Construct parallel FuturesUnordered for all fixed core voters.
        let mut pending = FuturesUnordered::new();
        for slot in core_voters.iter().cloned() {
            let voter_req = clone_for_voter(base_request, &slot);
            let transport = Arc::clone(&self.transport);
            let spend = Arc::clone(&self.spend_tracker);
            let latency = Arc::clone(&self.latency_tracker);
            let revisions = Arc::clone(&self.revisions);
            let pool = Arc::clone(&self.pool);
            let clock = Arc::clone(&self.clock);
            let deadline_skips = Arc::clone(&self.deadline_skips);
            let budget_skips = Arc::clone(&self.budget_skips);
            let stale_discards = Arc::clone(&self.stale_revision_discards);
            let default_timeout = self.config.default_ballot_timeout;

            pending.push(async move {
                dispatch_single_voter(SingleVoterDeps {
                    slot,
                    request: voter_req,
                    lane,
                    default_timeout,
                    transport,
                    spend,
                    latency,
                    revisions,
                    pool,
                    clock,
                    deadline_skips,
                    budget_skips,
                    stale_discards,
                })
                .await
            });
        }

        // Stream ballot completions in arrival order and lock as early as mathematically possible.
        let mut seen_families: HashSet<String> = HashSet::with_capacity(panel_size);
        let mut ballots: Vec<VoterBallot> = Vec::with_capacity(panel_size);
        let mut skips: Vec<BallotSkipRecord> = Vec::new();
        let mut yes_count = 0usize;
        let mut no_count = 0usize;
        let mut invalid_or_abstain = 0usize;
        let mut locked = false;
        let mut locked_outcome = ConsensusOutcome::Pending;
        let mut locked_at_et: Option<String> = None;
        let mut final_at_et: Option<String> = None;
        let mut locked_by_voters: Vec<String> = Vec::new();

        while let Some(outcome) = pending.next().await {
            let mut ballot = outcome.ballot;
            if let Some(skip) = outcome.skip {
                skips.push(skip);
            }

            // Enforce one ballot per family.
            if !seen_families.insert(ballot.family.clone()) {
                ballot.vote = VoteChoice::Malformed;
                ballot.counted_at_lock = false;
                ballot.arrived_after_lock = false;
                ballots.push(ballot);
                continue;
            }

            // Re-check revision staleness at receipt instant (handles mid-flight superseding revision).
            if self.revisions.is_stale(&case_id, revision)
                && ballot.vote != VoteChoice::StaleRevision
            {
                self.stale_revision_discards.fetch_add(1, Ordering::Relaxed);
                ballot.vote = VoteChoice::StaleRevision;
                ballot.summary = format!(
                    "Discarded: revision v{revision} superseded while ballot was in flight."
                );
                skips.push(BallotSkipRecord {
                    case_id: case_id.clone(),
                    revision,
                    family: ballot.family.clone(),
                    display_name: ballot.display_name.clone(),
                    model_id: ballot.model_id.clone(),
                    route: ballot.route.clone(),
                    reason: SkipReason::StaleRevisionSuperseded,
                    detail: ballot.summary.clone(),
                    recorded_utc: self.clock.now_utc().to_rfc3339(),
                });
            }

            final_at_et = Some(ballot.received_et.clone());
            match ballot.vote {
                VoteChoice::Yes => yes_count += 1,
                VoteChoice::No => no_count += 1,
                _ => invalid_or_abstain += 1,
            }

            ballot.counted_at_lock = true;
            ballot.arrived_after_lock = false;
            locked_by_voters.push(ballot.display_name.clone());
            ballots.push(ballot);

            let remaining_slots = panel_size.saturating_sub(seen_families.len());

            if yes_count >= required_yes {
                // Final staleness gate before locking Approved.
                if self.revisions.is_stale(&case_id, revision) {
                    locked = true;
                    locked_outcome = ConsensusOutcome::Rejected;
                    locked_at_et = final_at_et.clone();
                } else {
                    locked = true;
                    locked_outcome = ConsensusOutcome::Approved;
                    locked_at_et = final_at_et.clone();
                }
                break;
            } else if yes_count + remaining_slots < required_yes {
                locked = true;
                let has_skip_or_expired = ballots
                    .iter()
                    .any(|b| matches!(b.vote, VoteChoice::Expired | VoteChoice::Abstain));
                let all_expired =
                    !ballots.is_empty() && ballots.iter().all(|b| b.vote == VoteChoice::Expired);
                locked_outcome = if no_count >= required_yes {
                    ConsensusOutcome::Rejected
                } else if all_expired && remaining_slots == 0 {
                    ConsensusOutcome::Expired
                } else if has_skip_or_expired {
                    ConsensusOutcome::NoMajority
                } else {
                    ConsensusOutcome::Rejected
                };
                locked_at_et = final_at_et.clone();
                break;
            }
        }

        // If all ballots resolved without locking (e.g., all timed out/expired before reaching majority).
        let outcome_at_lock = if locked {
            locked_outcome
        } else if ballots.iter().all(|b| b.vote == VoteChoice::Expired) {
            ConsensusOutcome::Expired
        } else {
            ConsensusOutcome::NoMajority
        };

        let tally_at_lock = ConsensusTally {
            panel_size,
            required_yes,
            yes_count,
            no_count,
            invalid_or_abstain,
            outcome: outcome_at_lock,
            locked_at_et: locked_at_et.clone(),
            final_at_et: final_at_et.clone(),
            locked_by_voters: locked_by_voters.clone(),
            late_dissenters: Vec::new(),
            deterministic_summary: build_tally_summary(
                outcome_at_lock,
                yes_count,
                panel_size,
                &[],
            ),
        };

        info!(
            case_id = %case_id,
            revision,
            outcome = ?tally_at_lock.outcome,
            yes_count,
            no_count,
            invalid_or_abstain,
            pending_late = pending.len(),
            "decision panel locked"
        );

        let ballots_at_lock = ballots.clone();
        let skips_at_lock = skips.clone();

        // Spawn background capture for any remaining in-flight ballots so late dissenters stay in the audit trail.
        let audit_handle = if !pending.is_empty() {
            let bg_case_id = case_id.clone();
            let bg_revisions = Arc::clone(&self.revisions);
            let bg_stale = Arc::clone(&self.stale_revision_discards);
            let bg_clock = Arc::clone(&self.clock);
            let mut bg_tally = tally_at_lock.clone();
            let mut bg_ballots = ballots;
            let mut bg_skips = skips;

            Some(tokio::spawn(async move {
                let mut late_dissenters = Vec::new();
                while let Some(late) = pending.next().await {
                    let mut ballot = late.ballot;
                    if let Some(skip) = late.skip {
                        bg_skips.push(skip);
                    }
                    if !seen_families.insert(ballot.family.clone()) {
                        continue;
                    }
                    if bg_revisions.is_stale(&bg_case_id, revision)
                        && ballot.vote != VoteChoice::StaleRevision
                    {
                        bg_stale.fetch_add(1, Ordering::Relaxed);
                        ballot.vote = VoteChoice::StaleRevision;
                        ballot.summary = format!(
                            "Late ballot discarded: revision v{revision} superseded."
                        );
                        bg_skips.push(BallotSkipRecord {
                            case_id: bg_case_id.clone(),
                            revision,
                            family: ballot.family.clone(),
                            display_name: ballot.display_name.clone(),
                            model_id: ballot.model_id.clone(),
                            route: ballot.route.clone(),
                            reason: SkipReason::StaleRevisionSuperseded,
                            detail: ballot.summary.clone(),
                            recorded_utc: bg_clock.now_utc().to_rfc3339(),
                        });
                    }

                    ballot.counted_at_lock = false;
                    ballot.arrived_after_lock = true;
                    bg_tally.final_at_et = Some(ballot.received_et.clone());

                    match ballot.vote {
                        VoteChoice::Yes => bg_tally.yes_count += 1,
                        VoteChoice::No => {
                            bg_tally.no_count += 1;
                            if bg_tally.outcome == ConsensusOutcome::Approved {
                                late_dissenters.push(ballot.display_name.clone());
                            }
                        }
                        _ => bg_tally.invalid_or_abstain += 1,
                    }

                    debug!(
                        case_id = %bg_case_id,
                        voter = %ballot.display_name,
                        vote = ?ballot.vote,
                        "captured late ballot after lock for audit"
                    );
                    bg_ballots.push(ballot);
                }

                bg_tally.late_dissenters = late_dissenters;
                bg_tally.deterministic_summary = build_tally_summary(
                    bg_tally.outcome,
                    bg_tally.yes_count,
                    bg_tally.panel_size,
                    &bg_tally.late_dissenters,
                );

                let _ = core_complete_tx.send((bg_ballots.clone(), bg_tally.clone()));
                AuditCompletion {
                    ballots: bg_ballots,
                    tally: bg_tally,
                    skips: bg_skips,
                }
            }))
        } else {
            let _ = core_complete_tx.send((ballots.clone(), tally_at_lock.clone()));
            None
        };

        Ok(PanelDecision {
            case_id,
            revision,
            packet_digest,
            tally_at_lock,
            ballots_at_lock,
            skips_at_lock,
            audit_handle,
            shadow_handle,
        })
    }

    fn spawn_shadow_evaluator(
        &self,
        base_request: DecisionRequest,
        core_voters: Vec<VoterSlot>,
        shadow_voters: Vec<VoterSlot>,
        substitute_voter: Option<VoterSlot>,
        core_complete_rx: oneshot::Receiver<(Vec<VoterBallot>, ConsensusTally)>,
    ) -> tokio::task::JoinHandle<Option<ShadowComparison>> {
        let transport = Arc::clone(&self.transport);
        let spend = Arc::clone(&self.spend_tracker);
        let latency = Arc::clone(&self.latency_tracker);
        let revisions = Arc::clone(&self.revisions);
        let pool = Arc::clone(&self.pool);
        let clock = Arc::clone(&self.clock);
        let deadline_skips = Arc::clone(&self.deadline_skips);
        let budget_skips = Arc::clone(&self.budget_skips);
        let stale_discards = Arc::clone(&self.stale_revision_discards);
        let default_timeout = self.config.default_ballot_timeout;

        tokio::spawn(async move {
            let mut shadow_futs = FuturesUnordered::new();
            let mut all_extra_slots = shadow_voters.clone();
            if let Some(ref sub) = substitute_voter
                && !all_extra_slots.iter().any(|s| s.family == sub.family)
            {
                all_extra_slots.push(sub.clone());
            }

            for slot in all_extra_slots {
                let req = clone_for_voter(&base_request, &slot);
                let deps = SingleVoterDeps {
                    slot,
                    request: req,
                    lane: EvaluationLane::NewEntry,
                    default_timeout,
                    transport: Arc::clone(&transport),
                    spend: Arc::clone(&spend),
                    latency: Arc::clone(&latency),
                    revisions: Arc::clone(&revisions),
                    pool: Arc::clone(&pool),
                    clock: Arc::clone(&clock),
                    deadline_skips: Arc::clone(&deadline_skips),
                    budget_skips: Arc::clone(&budget_skips),
                    stale_discards: Arc::clone(&stale_discards),
                };
                shadow_futs.push(async move { dispatch_single_voter(deps).await });
            }

            let mut shadow_ballots = Vec::new();
            let mut substitute_ballot = None;
            let mut shadow_skips = Vec::new();
            let sub_family = substitute_voter.as_ref().map(|s| s.family.clone());

            while let Some(res) = shadow_futs.next().await {
                let mut ballot = res.ballot;
                ballot.counted_at_lock = false;
                ballot.arrived_after_lock = true;
                if let Some(skip) = res.skip {
                    shadow_skips.push(skip);
                }
                if sub_family.as_deref() == Some(ballot.family.as_str()) {
                    substitute_ballot = Some(ballot);
                } else {
                    shadow_ballots.push(ballot);
                }
            }

            let Ok((core_ballots, core_tally)) = core_complete_rx.await else {
                return None;
            };

            let five_vote = score_shadow_five(
                &core_ballots,
                &shadow_ballots,
                core_tally.outcome.is_approved(),
            );

            // Score predefined substitute 3-voter panels without ever combining 6 votes.
            let mut substitute_three_panels = Vec::new();
            if let Some(ref sub_b) = substitute_ballot {
                for replace_idx in 0..core_voters.len() {
                    let mut panel_ballots = Vec::with_capacity(core_voters.len());
                    for (idx, slot) in core_voters.iter().enumerate() {
                        if idx == replace_idx {
                            panel_ballots.push(sub_b.clone());
                        } else if let Some(found) =
                            core_ballots.iter().find(|b| b.family == slot.family)
                        {
                            panel_ballots.push(found.clone());
                        }
                    }
                    let label = format!(
                        "replace_{}_with_{}",
                        core_voters[replace_idx].family, sub_b.family
                    );
                    let tally = score_fixed_panel(&panel_ballots, core_voters.len());
                    substitute_three_panels.push((label, tally));
                }
            }

            Some(ShadowComparison {
                five_vote,
                substitute_ballot,
                substitute_three_panels,
                skips: shadow_skips,
            })
        })
    }
}

/// Scores a non-binding 5-voter shadow comparison (3-of-5 required) alongside the active 2-of-3 panel.
pub fn score_shadow_five(
    core_ballots: &[VoterBallot],
    extra_ballots: &[VoterBallot],
    core_approved: bool,
) -> ShadowEvaluation {
    let panel_size = core_ballots.len() + extra_ballots.len();
    let required_yes = (panel_size / 2) + 1;
    let mut seen_families = HashSet::new();
    let mut yes_count = 0usize;
    let mut no_count = 0usize;

    for b in core_ballots.iter().chain(extra_ballots.iter()) {
        if !seen_families.insert(b.family.clone()) {
            continue;
        }
        match b.vote {
            VoteChoice::Yes => yes_count += 1,
            VoteChoice::No => no_count += 1,
            _ => {}
        }
    }

    let would_approve = yes_count >= required_yes;
    let estimated_cost_delta_usd: f64 = extra_ballots
        .iter()
        .filter_map(|b| b.usage.as_ref().map(|u| u.estimated_cost_usd))
        .sum();

    ShadowEvaluation {
        panel_size,
        required_yes,
        yes_count,
        no_count,
        would_approve,
        agreed_with_core: would_approve == core_approved,
        extra_ballots: extra_ballots.to_vec(),
        estimated_cost_delta_usd,
    }
}

/// Scores a fixed-size predefined panel of `panel_size` unique-family ballots without combining extra voters.
pub fn score_fixed_panel(ballots: &[VoterBallot], panel_size: usize) -> ConsensusTally {
    let required_yes = (panel_size / 2) + 1;
    let mut seen = HashSet::new();
    let mut yes_count = 0usize;
    let mut no_count = 0usize;
    let mut invalid_or_abstain = 0usize;
    let mut locked_by = Vec::new();

    for b in ballots {
        if !seen.insert(b.family.clone()) {
            continue;
        }
        locked_by.push(b.display_name.clone());
        match b.vote {
            VoteChoice::Yes => yes_count += 1,
            VoteChoice::No => no_count += 1,
            _ => invalid_or_abstain += 1,
        }
    }

    let outcome = if yes_count >= required_yes {
        ConsensusOutcome::Approved
    } else if seen.len() < panel_size {
        ConsensusOutcome::NoMajority
    } else {
        ConsensusOutcome::Rejected
    };

    ConsensusTally {
        panel_size,
        required_yes,
        yes_count,
        no_count,
        invalid_or_abstain,
        outcome,
        locked_at_et: ballots.last().map(|b| b.received_et.clone()),
        final_at_et: ballots.last().map(|b| b.received_et.clone()),
        locked_by_voters: locked_by,
        late_dissenters: Vec::new(),
        deterministic_summary: build_tally_summary(outcome, yes_count, panel_size, &[]),
    }
}

/// Clones the immutable base packet replacing ONLY `model` and `provider` routing for a specific voter.
pub fn clone_for_voter(base: &DecisionRequest, slot: &VoterSlot) -> DecisionRequest {
    let mut req = base.clone();
    req.model = slot.model_id.clone();
    req.provider = ProviderRouting {
        only: vec![slot.provider_only.clone()],
        allow_fallbacks: false,
    };
    req
}

struct SingleVoterDeps {
    slot: VoterSlot,
    request: DecisionRequest,
    lane: EvaluationLane,
    default_timeout: Duration,
    transport: Arc<dyn BallotTransport>,
    spend: Arc<DailySpendTracker>,
    latency: Arc<LatencyTailTracker>,
    revisions: Arc<RevisionRegistry>,
    pool: Arc<ProviderConcurrencyPool>,
    clock: Arc<dyn Clock>,
    deadline_skips: Arc<AtomicU64>,
    budget_skips: Arc<AtomicU64>,
    stale_discards: Arc<AtomicU64>,
}

struct SingleVoterOutcome {
    ballot: VoterBallot,
    skip: Option<BallotSkipRecord>,
}

async fn dispatch_single_voter(deps: SingleVoterDeps) -> SingleVoterOutcome {
    let case_id = deps.request.state.case.clone();
    let revision = deps.request.state.revision;
    let route = deps.slot.provider_only.clone();

    let check_remaining = |now: DateTime<Utc>| {
        compute_effective_deadline(&deps.request, deps.default_timeout, deps.default_timeout, now)
    };

    // 1. Pre-queue expiry and latency-tail deadline skip check.
    let now_utc = deps.clock.now_utc();
    let now_et = format_et_hms_ms(now_utc);
    let remaining = match check_remaining(now_utc) {
        Ok(dur) => dur,
        Err(err) => {
            deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
            return make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Expired,
                SkipReason::DeadlineSkip,
                err.to_string(),
                now_utc,
                &now_et,
            );
        }
    };

    if deps.lane == EvaluationLane::NewEntry
        && let Some(predicted_ms) = deps
            .latency
            .predicted_miss_ms(&route, remaining.as_millis() as u64)
    {
        deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
        let detail = format!(
            "Predicted p95 tail ({predicted_ms} ms) exceeds remaining expiry window ({} ms).",
            remaining.as_millis()
        );
        return make_skip_outcome(
            &deps.slot,
            &case_id,
            revision,
            VoteChoice::Expired,
            SkipReason::DeadlineSkip,
            detail,
            now_utc,
            &now_et,
        );
    }

    // 2. Acquire lane-isolated per-provider concurrency permit bounded by remaining expiry time.
    let sem = deps.pool.semaphore_for(&route, deps.lane);
    let _permit = match tokio::time::timeout(remaining, sem.acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        _ => {
            let t = deps.clock.now_utc();
            let t_et = format_et_hms_ms(t);
            deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
            return make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Expired,
                SkipReason::DeadlineSkip,
                "Proposal expired while waiting for provider concurrency permit.".to_string(),
                t,
                &t_et,
            );
        }
    };

    // 3. Re-check revision staleness and remaining deadline after queuing.
    let post_queue_utc = deps.clock.now_utc();
    let post_queue_et = format_et_hms_ms(post_queue_utc);
    if deps.revisions.is_stale(&case_id, revision) {
        deps.stale_discards.fetch_add(1, Ordering::Relaxed);
        return make_skip_outcome(
            &deps.slot,
            &case_id,
            revision,
            VoteChoice::StaleRevision,
            SkipReason::StaleRevisionSuperseded,
            format!("Revision v{revision} superseded while queued."),
            post_queue_utc,
            &post_queue_et,
        );
    }

    let effective_deadline = match check_remaining(post_queue_utc) {
        Ok(dur) => dur,
        Err(err) => {
            deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
            return make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Expired,
                SkipReason::DeadlineSkip,
                err.to_string(),
                post_queue_utc,
                &post_queue_et,
            );
        }
    };

    if deps.lane == EvaluationLane::NewEntry
        && let Some(predicted_ms) = deps
            .latency
            .predicted_miss_ms(&route, effective_deadline.as_millis() as u64)
    {
        deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
        let detail = format!(
            "Predicted p95 tail ({predicted_ms} ms) exceeds post-queue remaining window ({} ms).",
            effective_deadline.as_millis()
        );
        return make_skip_outcome(
            &deps.slot,
            &case_id,
            revision,
            VoteChoice::Expired,
            SkipReason::DeadlineSkip,
            detail,
            post_queue_utc,
            &post_queue_et,
        );
    }

    // 4. Local daily spend cap reservation (recorded as BudgetSkip separately from negative votes).
    let est_cost = estimate_ballot_cost_usd(&deps.request, &deps.slot);
    let reservation = match deps.spend.try_reserve(est_cost) {
        Ok(res) => res,
        Err(err) => {
            deps.budget_skips.fetch_add(1, Ordering::Relaxed);
            return make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Abstain,
                SkipReason::BudgetSkip,
                err.to_string(),
                post_queue_utc,
                &post_queue_et,
            );
        }
    };

    // 5. Execute transport call bounded by `effective_deadline`.
    let ctx = BallotDispatchContext {
        slot: deps.slot.clone(),
        deadline: effective_deadline,
        is_supervision: deps.lane == EvaluationLane::PositionSupervision,
        spend_pre_reserved: true,
    };

    let transport_res = tokio::time::timeout(
        effective_deadline,
        deps.transport.submit_ballot(&deps.request, &ctx),
    )
    .await;

    match transport_res {
        Ok(Ok(receipt)) => {
            reservation.settle(receipt.response.usage.as_ref().map(|u| u.estimated_cost_usd));
            deps.latency.record(&route, receipt.latency_ms);

            let timing = BallotTiming {
                dispatched_et: format_et_hms_ms(receipt.dispatched_utc),
                received_et: format_et_hms_ms(receipt.received_utc),
                latency_ms: receipt.latency_ms,
            };
            let validated =
                validate_decision_response(&deps.slot, &deps.request, &receipt.response, timing);
            if !validated.rejected_evidence_ids.is_empty() {
                warn!(
                    case_id = %case_id,
                    model = %deps.slot.model_id,
                    rejected_ids = ?validated.rejected_evidence_ids,
                    "stripped invented evidence IDs from decision response"
                );
            }
            SingleVoterOutcome {
                ballot: validated.ballot,
                skip: None,
            }
        }
        Ok(Err(DecisionError::BudgetExceeded {
            spent_usd,
            budget_usd,
            estimated_cost_usd,
        })) => {
            reservation.release();
            let t = deps.clock.now_utc();
            let t_et = format_et_hms_ms(t);
            deps.budget_skips.fetch_add(1, Ordering::Relaxed);
            make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Abstain,
                SkipReason::BudgetSkip,
                format!(
                    "Budget exceeded (spent ${spent_usd:.6} + ${estimated_cost_usd:.6} > ${budget_usd:.6})."
                ),
                t,
                &t_et,
            )
        }
        Ok(Err(DecisionError::DeadlineExceeded { .. }))
        | Ok(Err(DecisionError::ProposalExpired { .. }))
        | Err(_) => {
            reservation.release();
            let timeout_ms = effective_deadline.as_millis() as u64;
            deps.latency.record(&route, timeout_ms);
            let t = deps.clock.now_utc();
            let t_et = format_et_hms_ms(t);
            deps.deadline_skips.fetch_add(1, Ordering::Relaxed);
            make_skip_outcome(
                &deps.slot,
                &case_id,
                revision,
                VoteChoice::Expired,
                SkipReason::DeadlineSkip,
                format!("Ballot timed out after {timeout_ms} ms."),
                t,
                &t_et,
            )
        }
        Ok(Err(DecisionError::RoutePolicyViolation(msg))) => {
            reservation.release();
            let t = deps.clock.now_utc();
            let t_et = format_et_hms_ms(t);
            SingleVoterOutcome {
                ballot: make_non_vote_ballot(
                    &deps.slot,
                    &case_id,
                    revision,
                    VoteChoice::RejectedRoute,
                    &t_et,
                    msg,
                ),
                skip: None,
            }
        }
        Ok(Err(err)) => {
            reservation.release();
            let t = deps.clock.now_utc();
            let t_et = format_et_hms_ms(t);
            SingleVoterOutcome {
                ballot: make_non_vote_ballot(
                    &deps.slot,
                    &case_id,
                    revision,
                    VoteChoice::Malformed,
                    &t_et,
                    format!("Transport error: {err}"),
                ),
                skip: None,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn make_skip_outcome(
    slot: &VoterSlot,
    case_id: &str,
    revision: u32,
    vote: VoteChoice,
    reason: SkipReason,
    detail: String,
    now_utc: DateTime<Utc>,
    now_et: &str,
) -> SingleVoterOutcome {
    let ballot = make_non_vote_ballot(slot, case_id, revision, vote, now_et, detail.clone());
    let skip = BallotSkipRecord {
        case_id: case_id.to_string(),
        revision,
        family: slot.family.clone(),
        display_name: slot.display_name.clone(),
        model_id: slot.model_id.clone(),
        route: slot.provider_only.clone(),
        reason,
        detail,
        recorded_utc: now_utc.to_rfc3339(),
    };
    SingleVoterOutcome {
        ballot,
        skip: Some(skip),
    }
}

fn make_non_vote_ballot(
    slot: &VoterSlot,
    case_id: &str,
    revision: u32,
    vote: VoteChoice,
    time_et: &str,
    summary: String,
) -> VoterBallot {
    VoterBallot {
        family: slot.family.clone(),
        display_name: slot.display_name.clone(),
        model_id: slot.model_id.clone(),
        route: slot.provider_only.clone(),
        case_id: case_id.to_string(),
        revision,
        vote,
        factor_code: UNAVAILABLE_FACTOR_CODE.to_string(),
        support_ref: None,
        objection_ref: None,
        secondary_ref: None,
        evidence_refs: Vec::new(),
        summary,
        dispatched_et: time_et.to_string(),
        received_et: time_et.to_string(),
        latency_ms: 0,
        counted_at_lock: false,
        arrived_after_lock: false,
        confidence: None,
        refusal_reason: None,
        usage: None,
    }
}

fn build_tally_summary(
    outcome: ConsensusOutcome,
    yes_count: usize,
    panel_size: usize,
    late_dissenters: &[String],
) -> String {
    match outcome {
        ConsensusOutcome::Approved => {
            if late_dissenters.is_empty() {
                format!("{yes_count} of {panel_size} supported the proposal. Majority locked.")
            } else {
                format!(
                    "{yes_count} of {panel_size} supported the proposal. {} dissented after lock.",
                    late_dissenters.join(", ")
                )
            }
        }
        ConsensusOutcome::Rejected => {
            format!("{yes_count} of {panel_size} voted yes. Majority declined; no order sent.")
        }
        ConsensusOutcome::NoMajority | ConsensusOutcome::Expired => {
            format!(
                "{yes_count} of {panel_size} voted yes before deadline. Expired without an order."
            )
        }
        ConsensusOutcome::Pending => "Awaiting panel responses.".to_string(),
    }
}
