use chrono::{DateTime, Utc};
use cream_core::accounting::{OrderIntent, OrderStatus, PostingKind};
use cream_core::ballot::VoteChoice;
use cream_core::domain::{OpportunityStatus, Side};
use cream_core::money::Money;
use cream_core::policy::PolicyConfig;
use cream_core::protocol::{JournalEventPayload, WsServerMessage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Active exclusive writer lease row from `engine_leases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineLease {
    pub account_key: String,
    pub holder_id: String,
    pub acquired_at: DateTime<Utc>,
    pub heartbeat_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Durable journal event row from `journal_events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalRow {
    pub seq: i64,
    pub committed_at: DateTime<Utc>,
    pub kind: String,
    pub payload: serde_json::Value,
}

impl JournalRow {
    /// Attempts to decode this journal row into a wire-protocol `JournalEventPayload`.
    /// Internal audit rows (e.g. `order_intent_committed`, `financial_posting_recorded`)
    /// return `None` so WebSocket fans can cleanly stream only dashboard deltas.
    pub fn protocol_event(&self) -> Option<JournalEventPayload> {
        serde_json::from_value(self.payload.clone()).ok()
    }

    /// Converts this row into a `WsServerMessage::JournalDelta` when it is a protocol event.
    pub fn into_ws_delta(&self) -> Option<WsServerMessage> {
        let event = self.protocol_event()?;
        Some(WsServerMessage::JournalDelta {
            cursor: self.seq,
            committed_utc: self.committed_at.to_rfc3339(),
            event,
        })
    }
}

/// Persisted versioned policy record from `policy_versions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyVersionRecord {
    pub version: u64,
    pub updated_by: String,
    pub updated_at: DateTime<Utc>,
    pub config: PolicyConfig,
    pub diff_summary: String,
}

/// Result of atomically committing a new `PolicyConfig` version + journal event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyCommitResult {
    pub policy: PolicyConfig,
    pub journal_seq: i64,
}

/// Ephemeral PKCE + nonce OIDC login state persisted in `oidc_pending`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcPending {
    pub state: String,
    pub pkce_verifier: String,
    pub nonce: String,
    pub created_at: DateTime<Utc>,
}

/// Result of atomically committing an `OrderIntent` + exposure reservation + journal event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OrderIntentCommitResult {
    Committed {
        intent: OrderIntent,
        reserved_notional: Money,
        journal_seq: i64,
    },
    AlreadyExists {
        existing: OrderIntent,
    },
}

/// Result of idempotently recording a canonical `FinancialPosting`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostingRecordResult {
    pub inserted: bool,
    pub journal_seq: Option<i64>,
}

/// Result of atomically recording a fill posting and updating its `OrderIntent` + reservation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillCommitResult {
    pub posting_inserted: bool,
    pub intent: OrderIntent,
    pub journal_seq: i64,
}

/// Result of idempotent synthetic session seeding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedReport {
    pub opportunities_inserted: usize,
    pub news_inserted: usize,
    pub postings_inserted: usize,
    pub ballot_runs_inserted: usize,
    pub already_seeded: bool,
    pub cursor: i64,
}

/// Active exposure reservation row from `exposure_reservations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExposureReservation {
    pub client_order_id: String,
    pub opportunity_id: String,
    pub symbol: String,
    pub reserved_notional: Money,
    pub released_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub(crate) fn opportunity_status_str(status: OpportunityStatus) -> &'static str {
    match status {
        OpportunityStatus::Watching => "watching",
        OpportunityStatus::Researching => "researching",
        OpportunityStatus::Voting => "voting",
        OpportunityStatus::Open => "open",
        OpportunityStatus::Closed => "closed",
        OpportunityStatus::Blocked => "blocked",
        OpportunityStatus::Passed => "passed",
        OpportunityStatus::Expired => "expired",
        OpportunityStatus::Superseded => "superseded",
    }
}

pub(crate) fn side_str(side: Side) -> &'static str {
    match side {
        Side::LongEquity => "long_equity",
        Side::ShortEquity => "short_equity",
        Side::LongCall => "long_call",
        Side::LongPut => "long_put",
    }
}

pub(crate) fn order_status_str(status: OrderStatus) -> &'static str {
    match status {
        OrderStatus::PendingCommit => "pending_commit",
        OrderStatus::Submitted => "submitted",
        OrderStatus::Accepted => "accepted",
        OrderStatus::PartiallyFilled => "partially_filled",
        OrderStatus::Filled => "filled",
        OrderStatus::CancelRequested => "cancel_requested",
        OrderStatus::Canceled => "canceled",
        OrderStatus::Rejected => "rejected",
        OrderStatus::Expired => "expired",
        OrderStatus::UnknownNeedsReconcile => "unknown_needs_reconcile",
    }
}

pub(crate) fn posting_kind_str(kind: PostingKind) -> &'static str {
    match kind {
        PostingKind::OpeningFill => "opening_fill",
        PostingKind::ClosingFill => "closing_fill",
        PostingKind::Fee => "fee",
        PostingKind::Borrow => "borrow",
        PostingKind::Correction => "correction",
        PostingKind::Bust => "bust",
        PostingKind::ExternalCashFlow => "external_cash_flow",
    }
}

pub(crate) fn vote_choice_str(vote: VoteChoice) -> &'static str {
    match vote {
        VoteChoice::Pending => "pending",
        VoteChoice::Yes => "yes",
        VoteChoice::No => "no",
        VoteChoice::Abstain => "abstain",
        VoteChoice::Refused => "refused",
        VoteChoice::Malformed => "malformed",
        VoteChoice::Expired => "expired",
        VoteChoice::RejectedRoute => "rejected_route",
        VoteChoice::StaleRevision => "stale_revision",
    }
}

pub(crate) fn journal_payload_kind(payload: &JournalEventPayload) -> &'static str {
    match payload {
        JournalEventPayload::OpportunityUpsert { .. } => "opportunity_upsert",
        JournalEventPayload::NewsPublished { .. } => "news_published",
        JournalEventPayload::PortfolioUpdated { .. } => "portfolio_updated",
        JournalEventPayload::HealthUpdated { .. } => "health_updated",
        JournalEventPayload::PolicyUpdated { .. } => "policy_updated",
    }
}

/// Derives a deterministic UUID for idempotent ballot-run seeding from `packet_digest` + `opportunity_id` + `revision`.
pub(crate) fn deterministic_ballot_run_id(
    opportunity_id: &str,
    revision: u32,
    packet_digest: &str,
) -> Uuid {
    let mut bytes = [0u8; 16];
    let hex_bytes = packet_digest.as_bytes();
    if hex_bytes.len() >= 32 && decode_hex_16(&hex_bytes[..32], &mut bytes) {
        // Mix opportunity_id & revision lightly so distinct opportunities never collide
        for (i, b) in opportunity_id.bytes().enumerate() {
            bytes[i % 16] ^= b.rotate_left((i % 7) as u32);
        }
        let rev_bytes = revision.to_be_bytes();
        for i in 0..4 {
            bytes[12 + i] ^= rev_bytes[i];
        }
    } else {
        for (i, b) in opportunity_id
            .bytes()
            .chain(packet_digest.bytes())
            .chain(revision.to_be_bytes())
            .enumerate()
        {
            bytes[i % 16] = bytes[i % 16].wrapping_mul(31).wrapping_add(b);
        }
    }
    // Set RFC 4122 v4/variant bits so it is a well-formed UUID
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn decode_hex_16(hex: &[u8], out: &mut [u8; 16]) -> bool {
    if hex.len() != 32 {
        return false;
    }
    for i in 0..16 {
        let Some(hi) = hex_nibble(hex[i * 2]) else {
            return false;
        };
        let Some(lo) = hex_nibble(hex[i * 2 + 1]) else {
            return false;
        };
        out[i] = (hi << 4) | lo;
    }
    true
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
