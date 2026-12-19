use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// Provider routing constraint sent to OpenRouter (`POST /api/v1/decisions`).
/// Fallbacks are strictly disabled so no unverified model substitution can occur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRouting {
    pub only: Vec<String>,
    pub allow_fallbacks: bool,
}

/// Proposal payload inside `state.proposal` of an OpenRouter decision packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BallotProposal {
    pub id: String,
    pub action: String,
    pub symbol: String,
    pub max_entry_usd: String,
    pub max_shares: u64,
    pub horizon_seconds: u32,
    pub invalidate_if: Vec<String>,
    pub cancel_unfilled_after_s: u32,
    pub exit_by_horizon: bool,
    pub requested_shares: u64,
    pub horizon_anchor: String,
    pub question: String,
}

/// Immutable state snapshot inside an OpenRouter decision request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallotState {
    pub fixture: String,
    pub case: String,
    pub revision: u32,
    pub as_of_utc: String,
    pub expires_utc: String,
    pub playbook: String,
    pub proposal: BallotProposal,
    pub facts: BTreeMap<String, serde_json::Value>,
}

/// Single structured choice question sent to OpenRouter Decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionQuestion {
    #[serde(rename = "type")]
    pub kind: String,
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
}

/// Exact OpenRouter `POST /api/v1/decisions` request body matching `Cream-ballot.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub model: String,
    pub provider: ProviderRouting,
    pub state: BallotState,
    pub questions: BTreeMap<String, DecisionQuestion>,
}

impl DecisionRequest {
    /// Computes a deterministic SHA-256 hex digest over the canonical state + questions + roster tag.
    pub fn canonical_digest(&self, roster_ids: &[&str]) -> String {
        let mut hasher = Sha256::new();
        let state_bytes = serde_json::to_vec(&self.state).unwrap_or_default();
        let q_bytes = serde_json::to_vec(&self.questions).unwrap_or_default();
        hasher.update(&state_bytes);
        hasher.update(b"|");
        hasher.update(&q_bytes);
        hasher.update(b"|");
        for id in roster_ids {
            hasher.update(id.as_bytes());
            hasher.update(b",");
        }
        hex::encode(hasher.finalize())
    }
}

/// Per-question structured answer returned by OpenRouter Decisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub choice: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub probabilities: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    pub refusal: Option<String>,
}

/// Raw OpenRouter `/api/v1/decisions` response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionResponse {
    pub id: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    #[serde(default)]
    pub answers: BTreeMap<String, QuestionAnswer>,
    #[serde(default)]
    pub usage: Option<BallotUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallotUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteChoice {
    Pending,
    Yes,
    No,
    Abstain,
    Refused,
    Malformed,
    Expired,
    RejectedRoute,
    StaleRevision,
}

impl VoteChoice {
    pub fn is_pending(self) -> bool {
        matches!(self, VoteChoice::Pending)
    }

    pub fn is_yes(self) -> bool {
        matches!(self, VoteChoice::Yes)
    }

    pub fn is_no(self) -> bool {
        matches!(self, VoteChoice::No)
    }

    pub fn label(self) -> &'static str {
        match self {
            VoteChoice::Pending => "Voting…",
            VoteChoice::Yes => "Yes",
            VoteChoice::No => "No",
            VoteChoice::Abstain => "Abstain",
            VoteChoice::Refused => "Refused",
            VoteChoice::Malformed => "Malformed",
            VoteChoice::Expired => "Expired",
            VoteChoice::RejectedRoute => "Route rejected",
            VoteChoice::StaleRevision => "Stale",
        }
    }
}

/// One voter's audited ballot receipt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoterBallot {
    pub family: String,
    pub display_name: String,
    pub model_id: String,
    pub route: String,
    pub case_id: String,
    pub revision: u32,
    pub vote: VoteChoice,
    pub factor_code: String,
    pub support_ref: Option<String>,
    pub objection_ref: Option<String>,
    pub secondary_ref: Option<String>,
    pub evidence_refs: Vec<String>,
    pub summary: String,
    pub dispatched_et: String,
    pub received_et: String,
    pub latency_ms: u64,
    pub counted_at_lock: bool,
    pub arrived_after_lock: bool,
    pub confidence: Option<f64>,
    pub refusal_reason: Option<String>,
    pub usage: Option<BallotUsage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusOutcome {
    Approved,
    Rejected,
    NoMajority,
    Expired,
    Pending,
}

impl ConsensusOutcome {
    pub fn is_approved(self) -> bool {
        matches!(self, ConsensusOutcome::Approved)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsensusTally {
    pub panel_size: usize,
    pub required_yes: usize,
    pub yes_count: usize,
    pub no_count: usize,
    pub invalid_or_abstain: usize,
    pub outcome: ConsensusOutcome,
    pub locked_at_et: Option<String>,
    pub final_at_et: Option<String>,
    pub locked_by_voters: Vec<String>,
    pub late_dissenters: Vec<String>,
    pub deterministic_summary: String,
}

/// Shadow 5-voter comparison stored outside the active decision path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowEvaluation {
    pub panel_size: usize,
    pub required_yes: usize,
    pub yes_count: usize,
    pub no_count: usize,
    pub would_approve: bool,
    pub agreed_with_core: bool,
    pub extra_ballots: Vec<VoterBallot>,
    pub estimated_cost_delta_usd: f64,
}

/// Validates and tallies voter ballots under Cream's strict Rust rules:
/// - Fixed denominator `panel_size`; strict majority = `panel_size / 2 + 1`
/// - Rejects wrong case/revision, duplicate families, wrong model/route, invented evidence refs, and refusals
/// - Locks immediately when majority is reached OR becomes mathematically impossible
/// - Preserves late responses for audit without altering the locked outcome
pub fn evaluate_consensus(
    expected_case_id: &str,
    expected_revision: u32,
    expected_roster: &[(&str, &str, &str)], // (family, model_id, route)
    valid_evidence_ids: &HashSet<String>,
    ballots_in_arrival_order: &[VoterBallot],
) -> (Vec<VoterBallot>, ConsensusTally) {
    let panel_size = expected_roster.len();
    let required_yes = (panel_size / 2) + 1;
    let roster_map: BTreeMap<&str, (&str, &str)> = expected_roster
        .iter()
        .map(|(fam, model, route)| (*fam, (*model, *route)))
        .collect();

    let mut seen_families: HashSet<String> = HashSet::new();
    let mut audited: Vec<VoterBallot> = Vec::with_capacity(ballots_in_arrival_order.len());

    let mut yes_count = 0usize;
    let mut no_count = 0usize;
    let mut invalid_or_abstain = 0usize;
    let mut locked = false;
    let mut locked_outcome = ConsensusOutcome::Pending;
    let mut locked_at_et: Option<String> = None;
    let mut final_at_et: Option<String> = None;
    let mut locked_by_voters: Vec<String> = Vec::new();
    let mut late_dissenters: Vec<String> = Vec::new();

    for raw in ballots_in_arrival_order {
        let mut b = raw.clone();

        // Check duplicate family
        if !seen_families.insert(b.family.clone()) {
            b.vote = VoteChoice::Malformed;
            b.counted_at_lock = false;
            b.arrived_after_lock = locked;
            audited.push(b);
            continue;
        }

        // Check revision & case identity
        if b.case_id != expected_case_id || b.revision != expected_revision {
            b.vote = VoteChoice::StaleRevision;
            b.counted_at_lock = false;
            b.arrived_after_lock = locked;
            invalid_or_abstain += 1;
            audited.push(b);
            continue;
        }

        // Check pinned model & route
        match roster_map.get(b.family.as_str()) {
            Some(&(exp_model, exp_route)) if b.model_id == exp_model && b.route == exp_route => {}
            _ => {
                b.vote = VoteChoice::RejectedRoute;
                b.counted_at_lock = false;
                b.arrived_after_lock = locked;
                invalid_or_abstain += 1;
                audited.push(b);
                continue;
            }
        }

        // Strip any invented evidence references rather than letting them into audit display
        b.evidence_refs.retain(|r| valid_evidence_ids.contains(r));
        if let Some(ref s) = b.support_ref
            && s != "none"
            && !valid_evidence_ids.contains(s)
        {
            b.support_ref = None;
        }
        if let Some(ref o) = b.objection_ref
            && o != "none"
            && !valid_evidence_ids.contains(o)
        {
            b.objection_ref = None;
        }

        final_at_et = Some(b.received_et.clone());

        match b.vote {
            VoteChoice::Yes => yes_count += 1,
            VoteChoice::No => no_count += 1,
            _ => invalid_or_abstain += 1,
        }

        if locked {
            b.counted_at_lock = false;
            b.arrived_after_lock = true;
            if locked_outcome == ConsensusOutcome::Approved && b.vote == VoteChoice::No {
                late_dissenters.push(b.display_name.clone());
            }
        } else {
            b.counted_at_lock = true;
            b.arrived_after_lock = false;
            locked_by_voters.push(b.display_name.clone());

            let remaining_slots = panel_size.saturating_sub(seen_families.len());
            if yes_count >= required_yes {
                locked = true;
                locked_outcome = ConsensusOutcome::Approved;
                locked_at_et = Some(b.received_et.clone());
            } else if yes_count + remaining_slots < required_yes {
                locked = true;
                locked_outcome = ConsensusOutcome::Rejected;
                locked_at_et = Some(b.received_et.clone());
            }
        }

        audited.push(b);
    }

    let final_outcome = if locked {
        locked_outcome
    } else if seen_families.len() < panel_size {
        ConsensusOutcome::NoMajority
    } else {
        ConsensusOutcome::Rejected
    };

    let summary = match final_outcome {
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
            format!("{yes_count} of {panel_size} voted yes before deadline. Expired without an order.")
        }
        ConsensusOutcome::Pending => "Awaiting panel responses.".to_string(),
    };

    let tally = ConsensusTally {
        panel_size,
        required_yes,
        yes_count,
        no_count,
        invalid_or_abstain,
        outcome: final_outcome,
        locked_at_et,
        final_at_et,
        locked_by_voters,
        late_dissenters,
        deterministic_summary: summary,
    };

    (audited, tally)
}
