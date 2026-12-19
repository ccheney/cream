use crate::broker::{
    BrokerAdapter, BrokerError, BrokerExitRequest, BrokerFill, BrokerOrderRequest,
    BrokerOrderState, ExitTrigger, deterministic_exit_client_order_id, new_posting_event_id,
};
use crate::error::AccountError;
use crate::risk::{RiskContext, RiskDecision, RiskGate};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cream_core::accounting::{
    FinancialPosting, OrderIntent, OrderStatus, PostingKind, reconcile_fifo_realized,
};
use cream_core::domain::{Instrument, Opportunity, Proposal, Side, SwingPlan};
use cream_core::money::Money;
use cream_core::policy::{PolicyConfig, RiskLimits};
use cream_store::{OrderIntentCommitResult, WriteStore};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};

/// Deterministic client order ID format: `cream-{opp_id}-v{rev}`.
pub fn deterministic_client_order_id(opportunity_id: &str, revision: u32) -> String {
    format!("cream-{opportunity_id}-v{revision}")
}

/// Swing supervision parameters extracted from `Proposal.swing_plan` (if present).
#[derive(Debug, Clone, Default)]
struct SwingSupervisionParams {
    take_profit_price: Option<Money>,
    trim_fraction_pct: Option<u8>,
    trailing_stop_trigger_pct: Option<f64>,
    trailing_stop_distance_pct: Option<f64>,
}

impl SwingSupervisionParams {
    fn from_plan(plan: Option<&SwingPlan>) -> Self {
        match plan {
            Some(p) => Self {
                take_profit_price: p.take_profit_price,
                trim_fraction_pct: p.trim_fraction_pct,
                trailing_stop_trigger_pct: p.trailing_stop_trigger_pct,
                trailing_stop_distance_pct: p.trailing_stop_distance_pct,
            },
            None => Self::default(),
        }
    }
}

/// Active protective exit supervision armed immediately upon the FIRST partial or full fill.
/// Protective exits NEVER wait for model consensus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitSupervision {
    pub opportunity_id: String,
    pub client_order_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub signed_qty: i64,
    pub avg_basis: Money,
    pub stop_price: Money,
    pub armed_at_utc: DateTime<Utc>,
    pub horizon_deadline_utc: DateTime<Utc>,
    pub cancel_remainder_at_utc: Option<DateTime<Utc>>,
    pub remainder_qty: i64,
    pub active: bool,
    #[serde(default)]
    pub take_profit_price: Option<Money>,
    #[serde(default)]
    pub trim_fraction_pct: Option<u8>,
    #[serde(default)]
    pub trimmed: bool,
    #[serde(default)]
    pub trailing_stop_trigger_pct: Option<f64>,
    #[serde(default)]
    pub trailing_stop_distance_pct: Option<f64>,
    /// Best favorable mark price observed since entry (highest mark for longs, lowest mark for shorts).
    #[serde(default)]
    pub high_water_mark: Money,
    /// Dynamically ratcheted trailing stop price once `trailing_stop_trigger_pct` is reached.
    #[serde(default)]
    pub trailing_stop_price: Option<Money>,
}

impl ExitSupervision {
    /// Read-only evaluation of whether a protective exit must trigger immediately
    /// (hard stop -> armed trailing stop -> take-profit trim -> horizon expiry).
    pub fn check_trigger(&self, mark_price: Money, now_utc: DateTime<Utc>) -> Option<ExitTrigger> {
        if !self.active || self.signed_qty == 0 {
            return None;
        }
        let is_long = self.signed_qty > 0;
        let stop_hit = if is_long {
            mark_price <= self.stop_price
        } else {
            mark_price >= self.stop_price
        };
        if stop_hit {
            return Some(ExitTrigger::StopLoss);
        }
        if let Some(trail_px) = self.trailing_stop_price {
            let trail_hit = if is_long {
                mark_price <= trail_px
            } else {
                mark_price >= trail_px
            };
            if trail_hit {
                return Some(ExitTrigger::TrailingStop);
            }
        }
        if !self.trimmed
            && self.signed_qty.abs() >= 2
            && let Some(tp) = self.take_profit_price
        {
            let tp_hit = if is_long {
                mark_price >= tp
            } else {
                mark_price <= tp
            };
            if tp_hit {
                return Some(ExitTrigger::TakeProfitTrim);
            }
        }
        if now_utc >= self.horizon_deadline_utc {
            return Some(ExitTrigger::HorizonExpired);
        }
        None
    }

    /// Updates the favorable water mark, ratchets any armed trailing stop strictly in the
    /// profitable direction, and evaluates protective exits in priority order:
    /// 1. Hard `StopLoss`
    /// 2. Armed `TrailingStop`
    /// 3. `TakeProfitTrim` (only once `!trimmed` and `signed_qty.abs() >= 2`)
    /// 4. `HorizonExpired`
    pub fn update_water_mark_and_check(
        &mut self,
        mark_price: Money,
        now_utc: DateTime<Utc>,
    ) -> Option<ExitTrigger> {
        if !self.active || self.signed_qty == 0 {
            return None;
        }
        if self.high_water_mark.is_zero() {
            self.high_water_mark = self.avg_basis;
        }

        let is_long = self.signed_qty > 0;

        // 1. Hard StopLoss (highest priority)
        let stop_hit = if is_long {
            mark_price <= self.stop_price
        } else {
            mark_price >= self.stop_price
        };
        if stop_hit {
            return Some(ExitTrigger::StopLoss);
        }

        // Update favorable water mark & ratchet trailing stop before checking trailing stop trigger
        if is_long {
            if mark_price > self.high_water_mark {
                self.high_water_mark = mark_price;
            }
        } else if mark_price.is_positive() && mark_price < self.high_water_mark {
            self.high_water_mark = mark_price;
        }

        if let (Some(trigger_pct), Some(distance_pct)) = (
            self.trailing_stop_trigger_pct,
            self.trailing_stop_distance_pct,
        ) && self.avg_basis.is_positive()
            && trigger_pct > 0.0
            && distance_pct > 0.0
        {
            let basis_f = self.avg_basis.as_f64();
            let water_f = self.high_water_mark.as_f64();
            if is_long {
                let gain_pct = ((water_f - basis_f) / basis_f) * 100.0;
                if gain_pct >= trigger_pct {
                    let cand_cents = ((water_f * (1.0 - distance_pct / 100.0)) * 100.0).round() as i64;
                    let cand = Money::from_cents(cand_cents.max(1));
                    self.trailing_stop_price =
                        Some(self.trailing_stop_price.map_or(cand, |prev| prev.max(cand)));
                }
            } else {
                let gain_pct = ((basis_f - water_f) / basis_f) * 100.0;
                if gain_pct >= trigger_pct {
                    let cand_cents = ((water_f * (1.0 + distance_pct / 100.0)) * 100.0).round() as i64;
                    let cand = Money::from_cents(cand_cents.max(1));
                    self.trailing_stop_price =
                        Some(self.trailing_stop_price.map_or(cand, |prev| prev.min(cand)));
                }
            }
        }

        // 2. Armed TrailingStop
        if let Some(trail_px) = self.trailing_stop_price {
            let trail_hit = if is_long {
                mark_price <= trail_px
            } else {
                mark_price >= trail_px
            };
            if trail_hit {
                return Some(ExitTrigger::TrailingStop);
            }
        }

        // 3. Partial TakeProfitTrim (requires >= 2 shares so runner shares remain)
        if !self.trimmed
            && self.signed_qty.abs() >= 2
            && let Some(tp) = self.take_profit_price
        {
            let tp_hit = if is_long {
                mark_price >= tp
            } else {
                mark_price <= tp
            };
            if tp_hit {
                return Some(ExitTrigger::TakeProfitTrim);
            }
        }

        // 4. HorizonExpired
        if now_utc >= self.horizon_deadline_utc {
            return Some(ExitTrigger::HorizonExpired);
        }

        None
    }
}

/// Result of attempting to submit an approved proposal through `ExecutionEngine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SubmissionOutcome {
    Vetoed(RiskDecision),
    DuplicatePrevented {
        existing: OrderIntent,
    },
    BrokerRejected {
        intent: OrderIntent,
        reason: String,
    },
    UnknownNeedsReconcile {
        intent: OrderIntent,
        reason: String,
    },
    Submitted {
        intent: OrderIntent,
        broker_state: Box<BrokerOrderState>,
        supervision: Option<Box<ExitSupervision>>,
    },
}

/// Result of handling a partial or full fill event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillOutcome {
    pub intent: OrderIntent,
    pub posting: FinancialPosting,
    pub posting_inserted: bool,
    pub supervision: ExitSupervision,
    pub journal_seq: i64,
}

/// Result of canceling an unfilled working remainder (including any cancel-race fills).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelRemainderOutcome {
    pub intent: OrderIntent,
    pub race_fills_recorded: usize,
    pub supervision: Option<ExitSupervision>,
}

/// Result of executing a protective or emergency exit order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitOutcome {
    pub opportunity_id: String,
    pub trigger: ExitTrigger,
    pub broker_state: BrokerOrderState,
    pub closing_postings: Vec<FinancialPosting>,
    pub realized_pnl: Money,
}

/// Canonical open position reconciled purely from persisted `FinancialPosting`s via FIFO lots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconciledPosition {
    pub opportunity_id: String,
    pub trade_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub signed_qty: i64,
    pub avg_basis: Money,
    pub total_fees: Money,
}

impl ReconciledPosition {
    /// Computes exact unrealized P&L at `mark_price` net of entry fees.
    pub fn unrealized_pnl(&self, mark_price: Money) -> Money {
        let gross = (mark_price - self.avg_basis) * self.signed_qty * self.instrument.multiplier();
        (gross - self.total_fees).round_cents()
    }
}

/// Summary produced by `ExecutionEngine::reconcile_after_restart`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub intents_inspected: usize,
    pub intents_reconciled: usize,
    pub intents_closed_unsubmitted: usize,
    pub postings_recorded: usize,
    pub open_positions: Vec<ReconciledPosition>,
    pub realized_pnl: Money,
    pub total_fees: Money,
}

/// Single-writer execution engine owning pre-trade `RiskGate` checks, write-ahead `OrderIntent`
/// commits, broker submission, idempotent fill posting reconciliation, immediate protective exit
/// supervision, and crash-recovery reconciliation by `client_order_id`.
pub struct ExecutionEngine {
    account_key: String,
    holder_id: String,
    store: WriteStore,
    broker: Arc<dyn BrokerAdapter>,
    risk_gate: RiskGate,
    supervisions: RwLock<BTreeMap<String, ExitSupervision>>,
}

impl ExecutionEngine {
    pub fn new(
        account_key: impl Into<String>,
        holder_id: impl Into<String>,
        store: WriteStore,
        broker: Arc<dyn BrokerAdapter>,
    ) -> Self {
        Self {
            account_key: account_key.into(),
            holder_id: holder_id.into(),
            store,
            broker,
            risk_gate: RiskGate::new(),
            supervisions: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn account_key(&self) -> &str {
        &self.account_key
    }

    pub fn holder_id(&self) -> &str {
        &self.holder_id
    }

    pub fn store(&self) -> &WriteStore {
        &self.store
    }

    pub fn broker(&self) -> &Arc<dyn BrokerAdapter> {
        &self.broker
    }

    pub fn risk_gate(&self) -> &RiskGate {
        &self.risk_gate
    }

    /// Returns active exit supervision for `opportunity_id`, if armed.
    pub fn active_supervision(&self, opportunity_id: &str) -> Option<ExitSupervision> {
        let map = self.supervisions.read().expect("supervisions lock poisoned");
        map.get(opportunity_id).filter(|s| s.active).cloned()
    }

    /// Lists all active exit supervisions currently managed by the engine.
    pub fn list_active_supervisions(&self) -> Vec<ExitSupervision> {
        let map = self.supervisions.read().expect("supervisions lock poisoned");
        map.values().filter(|s| s.active).cloned().collect()
    }

    /// Runs fail-closed `RiskGate`, commits `OrderIntent` + exposure reservation + journal event
    /// BEFORE touching the broker, prevents duplicate submission if `client_order_id` already
    /// exists, and arms exit supervision immediately on any initial fill.
    pub async fn submit_approved_proposal(
        &self,
        policy: &PolicyConfig,
        opportunity_id: &str,
        revision: u32,
        proposal: &Proposal,
        risk_ctx: &RiskContext,
        opportunity_update: Option<&Opportunity>,
    ) -> Result<SubmissionOutcome, AccountError> {
        // Verify durable exclusive lease in Postgres (fail-closed)
        let db_lease_held = self
            .store
            .is_lease_held(&self.account_key, &self.holder_id)
            .await
            .unwrap_or(false);
        let mut effective_ctx = risk_ctx.clone();
        effective_ctx.exclusive_lease_held = risk_ctx.exclusive_lease_held && db_lease_held;

        // Fail-closed pre-trade validation
        let decision = self.risk_gate.evaluate(policy, proposal, &effective_ctx);
        if !decision.passed {
            return Ok(SubmissionOutcome::Vetoed(decision));
        }

        let client_order_id = deterministic_client_order_id(opportunity_id, revision);
        let now_iso = effective_ctx.now_utc.to_rfc3339();
        let mut intent = OrderIntent {
            client_order_id: client_order_id.clone(),
            broker_order_id: None,
            opportunity_id: opportunity_id.to_string(),
            revision,
            policy_version: policy.version,
            symbol: proposal.symbol.clone(),
            instrument: proposal.instrument.clone(),
            side: proposal.side,
            limit_price: proposal.limit_price,
            stop_price: proposal.stop_price,
            requested_qty: proposal.requested_qty,
            filled_qty: 0,
            avg_fill_price: None,
            status: OrderStatus::PendingCommit,
            created_utc: now_iso.clone(),
            updated_utc: now_iso,
        };

        // Write-ahead commit BEFORE calling broker
        match self
            .store
            .commit_order_intent(&intent, decision.reserved_notional, opportunity_update)
            .await?
        {
            OrderIntentCommitResult::AlreadyExists { existing } => {
                return Ok(SubmissionOutcome::DuplicatePrevented { existing });
            }
            OrderIntentCommitResult::Committed { .. } => {}
        }

        // Submit to broker
        let req = BrokerOrderRequest {
            client_order_id: client_order_id.clone(),
            symbol: proposal.symbol.clone(),
            instrument: proposal.instrument.clone(),
            side: proposal.side,
            qty: proposal.requested_qty,
            limit_price: proposal.limit_price,
            stop_price: proposal.stop_price,
            time_in_force: "day".to_string(),
        };

        match self.broker.submit_order(&req).await {
            Ok(broker_state) => {
                intent.broker_order_id = Some(broker_state.broker_order_id.clone());
                intent.status = broker_state.status;
                intent.updated_utc = broker_state.updated_utc.clone();

                let swing_params = SwingSupervisionParams::from_plan(proposal.swing_plan.as_ref());
                let mut supervision = None;
                if !broker_state.fills.is_empty() {
                    for fill in &broker_state.fills {
                        let outcome = self
                            .record_opening_fill_internal(
                                &mut intent,
                                fill,
                                proposal.horizon_seconds,
                                proposal.cancel_unfilled_after_s,
                                &swing_params,
                                effective_ctx.now_utc,
                                false,
                            )
                            .await?;
                        supervision = Some(outcome.supervision);
                    }
                    // Ensure final terminal status from broker is preserved
                    if intent.status != broker_state.status
                        && matches!(
                            broker_state.status,
                            OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Expired
                        )
                    {
                        intent.status = broker_state.status;
                        let release = is_terminal_order_status(intent.status);
                        let rem_reserved = if release {
                            Money::ZERO
                        } else {
                            remaining_notional(&intent)
                        };
                        self.store
                            .update_order_intent(&intent, release, Some(rem_reserved))
                            .await?;
                    }
                } else {
                    let release = is_terminal_order_status(intent.status);
                    let rem_reserved = if release {
                        Money::ZERO
                    } else {
                        remaining_notional(&intent)
                    };
                    self.store
                        .update_order_intent(&intent, release, Some(rem_reserved))
                        .await?;
                }

                Ok(SubmissionOutcome::Submitted {
                    intent,
                    broker_state: Box::new(broker_state),
                    supervision: supervision.map(Box::new),
                })
            }
            Err(BrokerError::Rejected(reason)) => {
                intent.status = OrderStatus::Rejected;
                intent.updated_utc = Utc::now().to_rfc3339();
                self.store
                    .update_order_intent(&intent, true, Some(Money::ZERO))
                    .await?;
                Ok(SubmissionOutcome::BrokerRejected { intent, reason })
            }
            Err(BrokerError::TransportInterrupted(reason))
            | Err(BrokerError::Http(reason))
            | Err(BrokerError::Disabled(reason))
            | Err(BrokerError::NotFound(reason))
            | Err(BrokerError::Config(reason)) => {
                // Uncertain broker outcome: persist UnknownNeedsReconcile and KEEP exposure reserved!
                intent.status = OrderStatus::UnknownNeedsReconcile;
                intent.updated_utc = Utc::now().to_rfc3339();
                self.store
                    .update_order_intent(&intent, false, None)
                    .await?;
                Ok(SubmissionOutcome::UnknownNeedsReconcile { intent, reason })
            }
        }
    }

    /// Handles a partial fill event: records the canonical `FinancialPosting` idempotently by
    /// `fill_id`, updates `OrderIntent` + exposure reservation, and IMMEDIATELY arms protective
    /// exit supervision (stop & horizon + remainder cancel deadline) without waiting for full fill.
    pub async fn handle_partial_fill(
        &self,
        client_order_id: &str,
        fill: BrokerFill,
        proposal: &Proposal,
        now_utc: DateTime<Utc>,
    ) -> Result<FillOutcome, AccountError> {
        let mut intent = self
            .store
            .get_order_intent(client_order_id)
            .await?
            .ok_or_else(|| AccountError::OrderNotFound(client_order_id.to_string()))?;

        let swing_params = SwingSupervisionParams::from_plan(proposal.swing_plan.as_ref());
        self.record_opening_fill_internal(
            &mut intent,
            &fill,
            proposal.horizon_seconds,
            proposal.cancel_unfilled_after_s,
            &swing_params,
            now_utc,
            false,
        )
        .await
    }

    /// Handles a final/full fill event: records the canonical `FinancialPosting` idempotently by
    /// `fill_id`, marks the `OrderIntent` `Filled`, releases remaining exposure reservation, and
    /// updates/arms protective exit supervision with `remainder_qty = 0`.
    pub async fn handle_full_fill(
        &self,
        client_order_id: &str,
        fill: BrokerFill,
        proposal: &Proposal,
        now_utc: DateTime<Utc>,
    ) -> Result<FillOutcome, AccountError> {
        let mut intent = self
            .store
            .get_order_intent(client_order_id)
            .await?
            .ok_or_else(|| AccountError::OrderNotFound(client_order_id.to_string()))?;

        let swing_params = SwingSupervisionParams::from_plan(proposal.swing_plan.as_ref());
        self.record_opening_fill_internal(
            &mut intent,
            &fill,
            proposal.horizon_seconds,
            proposal.cancel_unfilled_after_s,
            &swing_params,
            now_utc,
            true,
        )
        .await
    }

    /// Cancels any working unfilled remainder once `cancel_unfilled_after_s` has elapsed (or
    /// immediately when `force == true`). Safely reconciles any cancel-race fills returned by
    /// the broker before finalizing status and releasing unused exposure reservation.
    pub async fn cancel_expired_remainder(
        &self,
        client_order_id: &str,
        now_utc: DateTime<Utc>,
        force: bool,
    ) -> Result<CancelRemainderOutcome, AccountError> {
        let mut intent = self
            .store
            .get_order_intent(client_order_id)
            .await?
            .ok_or_else(|| AccountError::OrderNotFound(client_order_id.to_string()))?;

        let (horizon_s, cancel_after_s, swing_params) =
            self.resolve_swing_params(&intent.opportunity_id).await;

        if !force {
            let deadline_reached = {
                let map = self.supervisions.read().expect("supervisions lock poisoned");
                if let Some(sup) = map.get(&intent.opportunity_id) {
                    sup.cancel_remainder_at_utc.is_some_and(|d| now_utc >= d)
                } else {
                    DateTime::parse_from_rfc3339(&intent.created_utc)
                        .map(|t| {
                            now_utc
                                >= t.with_timezone(&Utc)
                                    + ChronoDuration::seconds(i64::from(cancel_after_s))
                        })
                        .unwrap_or(false)
                }
            };
            if !deadline_reached {
                let sup = self.active_supervision(&intent.opportunity_id);
                return Ok(CancelRemainderOutcome {
                    intent,
                    race_fills_recorded: 0,
                    supervision: sup,
                });
            }
        }

        let Some(broker_order_id) = intent.broker_order_id.clone() else {
            intent.status = OrderStatus::Canceled;
            intent.updated_utc = now_utc.to_rfc3339();
            self.store
                .update_order_intent(&intent, true, Some(Money::ZERO))
                .await?;
            let supervision = self.active_supervision(&intent.opportunity_id);
            return Ok(CancelRemainderOutcome {
                intent,
                race_fills_recorded: 0,
                supervision,
            });
        };

        let broker_state = self.broker.cancel_order(&broker_order_id).await?;
        let mut race_fills_recorded = 0usize;
        for fill in &broker_state.fills {
            let outcome = self
                .record_opening_fill_internal(
                    &mut intent,
                    fill,
                    horizon_s,
                    cancel_after_s,
                    &swing_params,
                    now_utc,
                    false,
                )
                .await?;
            if outcome.posting_inserted {
                race_fills_recorded += 1;
            }
        }

        intent.status = if intent.filled_qty >= intent.requested_qty {
            OrderStatus::Filled
        } else {
            OrderStatus::Canceled
        };
        intent.updated_utc = now_utc.to_rfc3339();
        self.store
            .update_order_intent(&intent, true, Some(Money::ZERO))
            .await?;

        // Clear remainder timer on any armed supervision while keeping stop/horizon protection active.
        let supervision = {
            let mut map = self.supervisions.write().expect("supervisions lock poisoned");
            if let Some(sup) = map.get_mut(&intent.opportunity_id) {
                sup.remainder_qty = 0;
                sup.cancel_remainder_at_utc = None;
                Some(sup.clone())
            } else {
                None
            }
        };

        Ok(CancelRemainderOutcome {
            intent,
            race_fills_recorded,
            supervision,
        })
    }

    /// Evaluates protective exit rules (hard stop, ratcheting trailing stop, partial take-profit
    /// trim, or horizon expiry) for an armed position.
    /// Executes immediately via the broker WITHOUT ever waiting for model consensus.
    pub async fn evaluate_protective_exit(
        &self,
        opportunity_id: &str,
        mark_price: Money,
        now_utc: DateTime<Utc>,
    ) -> Result<Option<ExitOutcome>, AccountError> {
        let trigger = {
            let mut map = self.supervisions.write().expect("supervisions lock poisoned");
            let Some(sup) = map.get_mut(opportunity_id) else {
                return Ok(None);
            };
            sup.update_water_mark_and_check(mark_price, now_utc)
        };

        let Some(trigger) = trigger else {
            return Ok(None);
        };

        let outcome = self
            .execute_exit(opportunity_id, trigger, Some(mark_price), now_utc)
            .await?;
        Ok(Some(outcome))
    }

    /// Immediately exits an open supervised position when adverse-news review invalidates the
    /// underlying swing thesis (`ExitTrigger::ThesisInvalidated`).
    pub async fn execute_thesis_invalidation_exit(
        &self,
        opportunity_id: &str,
        mark_price: Money,
        now_utc: DateTime<Utc>,
    ) -> Result<ExitOutcome, AccountError> {
        self.execute_exit(
            opportunity_id,
            ExitTrigger::ThesisInvalidated,
            Some(mark_price),
            now_utc,
        )
        .await
    }

    /// Immediately flattens a supervised open position (`ExitTrigger::EmergencyFlatten`)
    /// without consulting any model panel.
    pub async fn emergency_flatten_position(
        &self,
        opportunity_id: &str,
        now_utc: DateTime<Utc>,
    ) -> Result<ExitOutcome, AccountError> {
        self.execute_exit(opportunity_id, ExitTrigger::EmergencyFlatten, None, now_utc)
            .await
    }

    async fn execute_exit(
        &self,
        opportunity_id: &str,
        trigger: ExitTrigger,
        limit_price: Option<Money>,
        now_utc: DateTime<Utc>,
    ) -> Result<ExitOutcome, AccountError> {
        let sup = self
            .active_supervision(opportunity_id)
            .ok_or_else(|| AccountError::SupervisionNotFound(opportunity_id.to_string()))?;

        let abs_qty = sup.signed_qty.abs();
        let is_partial_trim = trigger == ExitTrigger::TakeProfitTrim;
        let exit_qty = if is_partial_trim {
            if abs_qty < 2 {
                return Err(AccountError::InvalidState(format!(
                    "cannot execute TakeProfitTrim on `{opportunity_id}` with abs_qty={abs_qty}"
                )));
            }
            let trim_pct = i64::from(sup.trim_fraction_pct.unwrap_or(50).clamp(1, 99));
            ((abs_qty * trim_pct) / 100).max(1).min(abs_qty - 1)
        } else {
            abs_qty
        };
        let exit_client_order_id = deterministic_exit_client_order_id(opportunity_id, trigger);
        let req = BrokerExitRequest {
            client_order_id: exit_client_order_id,
            symbol: sup.symbol.clone(),
            instrument: sup.instrument.clone(),
            position_side: sup.side,
            qty: exit_qty,
            limit_price,
            reason: trigger,
        };

        let broker_state = self.broker.submit_exit_order(&req).await?;
        let trade_id = format!("TRD-{opportunity_id}");
        let date_iso = now_utc.format("%Y-%m-%d").to_string();
        let occurred_et = now_utc.format("%H:%M:%S%.3f").to_string();
        let close_sign = if sup.signed_qty > 0 { -1 } else { 1 };
        let mult = sup.instrument.multiplier();

        let mut closing_postings = Vec::new();
        let mut closed_qty = 0i64;
        for fill in &broker_state.fills {
            closed_qty += fill.qty;
            let signed_qty = close_sign * fill.qty;
            let cash_delta = (-(fill.price * signed_qty * mult) - fill.fee).round_cents();
            let posting = FinancialPosting {
                event_id: new_posting_event_id("EXIT", opportunity_id),
                ref_id: fill.fill_id.clone(),
                trade_id: trade_id.clone(),
                opportunity_id: opportunity_id.to_string(),
                symbol: sup.symbol.clone(),
                instrument: sup.instrument.clone(),
                side: sup.side,
                kind: PostingKind::ClosingFill,
                signed_qty,
                price: fill.price,
                fee: fill.fee,
                cash_delta,
                occurred_et: occurred_et.clone(),
                date_iso: date_iso.clone(),
                linked_ref_id: Some(sup.client_order_id.clone()),
            };
            self.store.record_financial_posting(&posting).await?;
            closing_postings.push(posting);
        }

        // Update or deactivate supervision
        {
            let mut map = self.supervisions.write().expect("supervisions lock poisoned");
            if let Some(entry) = map.get_mut(opportunity_id) {
                if is_partial_trim {
                    if entry.signed_qty > 0 {
                        entry.signed_qty = (entry.signed_qty - closed_qty).max(0);
                        // Move hard stop up to breakeven (never worse than current stop)
                        entry.stop_price = entry.stop_price.max(entry.avg_basis);
                    } else {
                        entry.signed_qty = (entry.signed_qty + closed_qty).min(0);
                        // For shorts, move hard stop down to breakeven (never worse than current stop)
                        entry.stop_price = entry.stop_price.min(entry.avg_basis);
                    }
                    entry.trimmed = true;
                    entry.active = entry.signed_qty != 0;
                } else {
                    entry.signed_qty = 0;
                    entry.remainder_qty = 0;
                    entry.cancel_remainder_at_utc = None;
                    entry.active = false;
                }
            }
        }

        let opp_postings = self.store.list_postings(Some(opportunity_id)).await?;
        let (realized_pnl, _) = reconcile_fifo_realized(&opp_postings);

        Ok(ExitOutcome {
            opportunity_id: opportunity_id.to_string(),
            trigger,
            broker_state,
            closing_postings,
            realized_pnl,
        })
    }

    /// Crash-recovery routine executed after engine startup/failover:
    /// inspects every unresolved `OrderIntent` (`PendingCommit`, `Submitted`, `Accepted`,
    /// `PartiallyFilled`, `CancelRequested`, `UnknownNeedsReconcile`), queries the broker
    /// by deterministic `client_order_id` WITHOUT resending, idempotently reconciles fills into
    /// canonical `FinancialPosting`s, arms protective exit supervision for any open exposure,
    /// and returns the exact reconciled single positions and FIFO realized P&L.
    pub async fn reconcile_after_restart(
        &self,
        now_utc: DateTime<Utc>,
    ) -> Result<ReconcileReport, AccountError> {
        let unresolved = self.store.list_unresolved_order_intents().await?;
        let intents_inspected = unresolved.len();
        let mut intents_reconciled = 0usize;
        let mut intents_closed_unsubmitted = 0usize;
        let mut postings_recorded = 0usize;

        for mut intent in unresolved {
            let (horizon_s, cancel_after_s, swing_params) =
                self.resolve_swing_params(&intent.opportunity_id).await;

            match self
                .broker
                .get_order_by_client_id(&intent.client_order_id)
                .await?
            {
                Some(broker_state) => {
                    intent.broker_order_id = Some(broker_state.broker_order_id.clone());
                    intent.updated_utc = broker_state.updated_utc.clone();

                    for fill in &broker_state.fills {
                        let outcome = self
                            .record_opening_fill_internal(
                                &mut intent,
                                fill,
                                horizon_s,
                                cancel_after_s,
                                &swing_params,
                                now_utc,
                                false,
                            )
                            .await?;
                        if outcome.posting_inserted {
                            postings_recorded += 1;
                        }
                    }

                    intent.status = broker_state.status;
                    let release = is_terminal_order_status(intent.status);
                    let rem_reserved = if release {
                        Money::ZERO
                    } else {
                        remaining_notional(&intent)
                    };
                    self.store
                        .update_order_intent(&intent, release, Some(rem_reserved))
                        .await?;
                    intents_reconciled += 1;
                }
                None => {
                    // Broker has no record of this client_order_id (crashed before reaching broker).
                    // Close locally without resending and release exposure reservation.
                    intent.status = OrderStatus::Expired;
                    intent.updated_utc = now_utc.to_rfc3339();
                    self.store
                        .update_order_intent(&intent, true, Some(Money::ZERO))
                        .await?;
                    intents_closed_unsubmitted += 1;
                }
            }
        }

        let all_postings = self.store.list_postings(None).await?;
        let open_positions = reconcile_positions_from_postings(&all_postings);
        let (realized_pnl, total_fees) = reconcile_fifo_realized(&all_postings);

        Ok(ReconcileReport {
            intents_inspected,
            intents_reconciled,
            intents_closed_unsubmitted,
            postings_recorded,
            open_positions,
            realized_pnl,
            total_fees,
        })
    }

    /// Rebuilds all currently open positions purely from canonical persisted `FinancialPosting`s.
    pub async fn reconciled_open_positions(&self) -> Result<Vec<ReconciledPosition>, AccountError> {
        let all_postings = self.store.list_postings(None).await?;
        Ok(reconcile_positions_from_postings(&all_postings))
    }

    // -------------------------------------------------------------------------
    // Internal Fill & Supervision Pipeline
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    async fn record_opening_fill_internal(
        &self,
        intent: &mut OrderIntent,
        fill: &BrokerFill,
        horizon_seconds: u32,
        cancel_unfilled_after_s: u32,
        swing: &SwingSupervisionParams,
        now_utc: DateTime<Utc>,
        force_full: bool,
    ) -> Result<FillOutcome, AccountError> {
        let signed_qty = if intent.side.is_short() {
            -fill.qty
        } else {
            fill.qty
        };
        let mult = intent.instrument.multiplier();
        let cash_delta = (-(fill.price * signed_qty * mult) - fill.fee).round_cents();
        let trade_id = format!("TRD-{}", intent.opportunity_id);

        let posting = FinancialPosting {
            event_id: new_posting_event_id("FILL", &intent.opportunity_id),
            ref_id: fill.fill_id.clone(),
            trade_id: trade_id.clone(),
            opportunity_id: intent.opportunity_id.clone(),
            symbol: intent.symbol.clone(),
            instrument: intent.instrument.clone(),
            side: intent.side,
            kind: PostingKind::OpeningFill,
            signed_qty,
            price: fill.price,
            fee: fill.fee,
            cash_delta,
            occurred_et: now_utc.format("%H:%M:%S%.3f").to_string(),
            date_iso: now_utc.format("%Y-%m-%d").to_string(),
            linked_ref_id: Some(intent.client_order_id.clone()),
        };

        let now_iso = now_utc.to_rfc3339();
        let (commit_res, net_signed_qty) = self
            .store
            .apply_opening_fill(
                &intent.client_order_id,
                intent.broker_order_id.as_deref(),
                &posting,
                force_full,
                &now_iso,
            )
            .await?;

        *intent = commit_res.intent.clone();
        let remainder_qty = (intent.requested_qty - intent.filled_qty).max(0);
        let avg_basis = intent.avg_fill_price.unwrap_or(fill.price);

        // Immediately arm or update protective exit supervision on the FIRST partial fill!
        let supervision = self.arm_or_update_supervision(
            intent,
            net_signed_qty,
            avg_basis,
            remainder_qty,
            horizon_seconds,
            cancel_unfilled_after_s,
            swing,
            now_utc,
        );

        tracing::info!(
            opportunity_id = %intent.opportunity_id,
            client_order_id = %intent.client_order_id,
            filled_qty = intent.filled_qty,
            remainder_qty,
            stop_price = %supervision.stop_price,
            "fill applied and protective exit supervision armed"
        );

        Ok(FillOutcome {
            intent: commit_res.intent,
            posting,
            posting_inserted: commit_res.posting_inserted,
            supervision,
            journal_seq: commit_res.journal_seq,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn arm_or_update_supervision(
        &self,
        intent: &OrderIntent,
        signed_qty: i64,
        avg_basis: Money,
        remainder_qty: i64,
        horizon_seconds: u32,
        cancel_unfilled_after_s: u32,
        swing: &SwingSupervisionParams,
        now_utc: DateTime<Utc>,
    ) -> ExitSupervision {
        let mut map = self.supervisions.write().expect("supervisions lock poisoned");
        let entry = map
            .entry(intent.opportunity_id.clone())
            .or_insert_with(|| ExitSupervision {
                opportunity_id: intent.opportunity_id.clone(),
                client_order_id: intent.client_order_id.clone(),
                symbol: intent.symbol.clone(),
                instrument: intent.instrument.clone(),
                side: intent.side,
                signed_qty,
                avg_basis,
                stop_price: intent.stop_price,
                armed_at_utc: now_utc,
                horizon_deadline_utc: now_utc + ChronoDuration::seconds(i64::from(horizon_seconds)),
                cancel_remainder_at_utc: if remainder_qty > 0 {
                    Some(now_utc + ChronoDuration::seconds(i64::from(cancel_unfilled_after_s)))
                } else {
                    None
                },
                remainder_qty,
                active: signed_qty != 0,
                take_profit_price: swing.take_profit_price,
                trim_fraction_pct: swing.trim_fraction_pct,
                trimmed: false,
                trailing_stop_trigger_pct: swing.trailing_stop_trigger_pct,
                trailing_stop_distance_pct: swing.trailing_stop_distance_pct,
                high_water_mark: avg_basis,
                trailing_stop_price: None,
            });

        entry.signed_qty = signed_qty;
        entry.avg_basis = avg_basis;
        entry.remainder_qty = remainder_qty;
        if entry.high_water_mark.is_zero() {
            entry.high_water_mark = avg_basis;
        }
        if entry.take_profit_price.is_none() {
            entry.take_profit_price = swing.take_profit_price;
        }
        if entry.trim_fraction_pct.is_none() {
            entry.trim_fraction_pct = swing.trim_fraction_pct;
        }
        if entry.trailing_stop_trigger_pct.is_none() {
            entry.trailing_stop_trigger_pct = swing.trailing_stop_trigger_pct;
        }
        if entry.trailing_stop_distance_pct.is_none() {
            entry.trailing_stop_distance_pct = swing.trailing_stop_distance_pct;
        }
        if remainder_qty == 0 {
            entry.cancel_remainder_at_utc = None;
        }
        entry.active = signed_qty != 0;
        entry.clone()
    }

    async fn resolve_swing_params(
        &self,
        opportunity_id: &str,
    ) -> (u32, u32, SwingSupervisionParams) {
        if let Ok(Some(opp)) = self.store.get_opportunity(opportunity_id).await {
            return (
                opp.proposal.horizon_seconds.max(1),
                opp.proposal.cancel_unfilled_after_s.max(1),
                SwingSupervisionParams::from_plan(opp.proposal.swing_plan.as_ref()),
            );
        }
        if let Ok(Some(policy)) = self.store.get_latest_policy().await {
            return (
                policy.risk.default_horizon_seconds.max(1),
                policy.risk.cancel_unfilled_after_s.max(1),
                SwingSupervisionParams::default(),
            );
        }
        let defaults = RiskLimits::default();
        (
            defaults.default_horizon_seconds,
            defaults.cancel_unfilled_after_s,
            SwingSupervisionParams::default(),
        )
    }
}

fn is_terminal_order_status(status: OrderStatus) -> bool {
    matches!(
        status,
        OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Rejected | OrderStatus::Expired
    )
}

fn remaining_notional(intent: &OrderIntent) -> Money {
    let rem_qty = (intent.requested_qty - intent.filled_qty).max(0);
    (intent.limit_price * rem_qty * intent.instrument.multiplier()).round_cents()
}

#[derive(Debug, Clone)]
struct OpenLot {
    signed_qty: i64,
    unit_price: Money,
}

#[derive(Debug, Clone)]
struct TradeLedgerState {
    opportunity_id: String,
    symbol: String,
    instrument: Instrument,
    side: Side,
    lots: VecDeque<OpenLot>,
    total_fees: Money,
}

/// Deterministically rebuilds all open positions from canonical `FinancialPosting`s using FIFO lots.
/// Multiple partial fills for the same `trade_id` (e.g. ALYN 4 + 6 @ $42.06) coalesce into a
/// single reconciled open position with exact weighted average basis.
pub fn reconcile_positions_from_postings(
    postings: &[FinancialPosting],
) -> Vec<ReconciledPosition> {
    let mut by_trade: BTreeMap<&str, TradeLedgerState> = BTreeMap::new();

    for p in postings {
        let state = by_trade
            .entry(p.trade_id.as_str())
            .or_insert_with(|| TradeLedgerState {
                opportunity_id: p.opportunity_id.clone(),
                symbol: p.symbol.clone(),
                instrument: p.instrument.clone(),
                side: p.side,
                lots: VecDeque::new(),
                total_fees: Money::ZERO,
            });

        match p.kind {
            PostingKind::OpeningFill => {
                state.total_fees += p.fee;
                state.lots.push_back(OpenLot {
                    signed_qty: p.signed_qty,
                    unit_price: p.price,
                });
            }
            PostingKind::ClosingFill => {
                let mut remaining_abs = p.signed_qty.abs();
                while remaining_abs > 0 {
                    let Some(front) = state.lots.front_mut() else {
                        break;
                    };
                    let lot_abs = front.signed_qty.abs();
                    let matched = remaining_abs.min(lot_abs);
                    let dir = if front.signed_qty > 0 { 1 } else { -1 };
                    remaining_abs -= matched;
                    if matched == lot_abs {
                        state.lots.pop_front();
                    } else {
                        front.signed_qty -= dir * matched;
                    }
                }
            }
            PostingKind::Fee | PostingKind::Borrow => {
                state.total_fees += p.fee;
            }
            PostingKind::Correction | PostingKind::Bust | PostingKind::ExternalCashFlow => {}
        }
    }

    let mut positions = Vec::new();
    for (trade_id, state) in by_trade {
        let mut net_qty = 0i64;
        let mut total_abs = 0i64;
        let mut total_cost = Decimal::ZERO;
        for lot in &state.lots {
            let abs_q = lot.signed_qty.abs();
            net_qty += lot.signed_qty;
            total_abs += abs_q;
            total_cost += lot.unit_price.0 * Decimal::from(abs_q);
        }
        if net_qty == 0 || total_abs == 0 {
            continue;
        }
        let avg_basis = Money::from_decimal(total_cost / Decimal::from(total_abs));
        positions.push(ReconciledPosition {
            opportunity_id: state.opportunity_id,
            trade_id: trade_id.to_string(),
            symbol: state.symbol,
            instrument: state.instrument,
            side: state.side,
            signed_qty: net_qty,
            avg_basis,
            total_fees: state.total_fees.round_cents(),
        });
    }

    positions
}
