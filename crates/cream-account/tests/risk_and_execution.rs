use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cream_account::{
    AccountRiskSnapshot, AlpacaConfig, AlpacaPaperBroker, BrokerAdapter, BrokerError,
    ExecutionEngine, ExitTrigger, PaperSimBehavior, PaperSimulatorBroker, QuoteSnapshot,
    RiskContext, RiskGate, RiskVetoCode, SubmissionOutcome, deterministic_client_order_id,
    deterministic_exit_client_order_id,
};
use cream_core::accounting::{OrderStatus, reconcile_fifo_realized};
use cream_core::domain::{HorizonTier, Instrument, Proposal, Side, SwingPlan};
use cream_core::money::{Bps, Money};
use cream_core::policy::{CoverageLevel, EngineMode, PolicyConfig};
use cream_store::{AdvisoryLockGuard, WriteStore};
use std::sync::Arc;
use std::time::Duration;

const WRITER_URL: &str = "postgres://cream:cream_local@127.0.0.1:5432/cream_test";
const TEST_DB_ADVISORY_LOCK_KEY: i64 = 774_123_456;

struct AccountTestDb {
    _lock: AdvisoryLockGuard,
    store: WriteStore,
}

impl AccountTestDb {
    async fn setup_clean() -> Self {
        let store = WriteStore::connect(WRITER_URL)
            .await
            .expect("connect WriteStore");
        let lock = store
            .acquire_advisory_lock(TEST_DB_ADVISORY_LOCK_KEY)
            .await
            .expect("acquire test advisory lock");
        store.migrate().await.expect("run migrations");
        store
            .truncate_all_tables_for_tests()
            .await
            .expect("truncate tables");
        store
            .ensure_default_policy()
            .await
            .expect("seed default policy");

        Self { _lock: lock, store }
    }
}

fn paper_policy() -> PolicyConfig {
    PolicyConfig {
        mode: EngineMode::Paper,
        entries_paused: false,
        ..Default::default()
    }
}

fn alyn_proposal(now: DateTime<Utc>) -> Proposal {
    Proposal {
        id: "P1".into(),
        action: Side::LongEquity.action_code().into(),
        symbol: "ALYN".into(),
        instrument: Instrument::Equity {
            symbol: "ALYN".into(),
        },
        side: Side::LongEquity,
        requested_qty: 10,
        max_qty: 10,
        limit_price: Money::from_cents(4208),
        stop_price: Money::from_cents(4178),
        cancel_unfilled_after_s: 15,
        horizon_seconds: 300,
        horizon_anchor: "entry_fill".into(),
        exit_by_horizon: true,
        invalidate_if: vec!["guidance_retracted".into()],
        question: "Open a long position in 10 ALYN shares with a $42.08 buy limit?".into(),
        playbook: "guidance_continuation_v1".into(),
        as_of_utc: (now - ChronoDuration::seconds(1)).to_rfc3339(),
        expires_utc: (now + ChronoDuration::seconds(15)).to_rfc3339(),
        swing_plan: None,
    }
}

fn short_thrn_proposal(now: DateTime<Utc>) -> Proposal {
    Proposal {
        id: "P1".into(),
        action: Side::ShortEquity.action_code().into(),
        symbol: "THRN".into(),
        instrument: Instrument::Equity {
            symbol: "THRN".into(),
        },
        side: Side::ShortEquity,
        requested_qty: 4,
        max_qty: 4,
        limit_price: Money::from_cents(8119),
        stop_price: Money::from_cents(8243),
        cancel_unfilled_after_s: 15,
        horizon_seconds: 1800,
        horizon_anchor: "entry_fill".into(),
        exit_by_horizon: true,
        invalidate_if: vec![],
        question: "Open a short position in 4 THRN shares at $81.19?".into(),
        playbook: "guidance_continuation_v1".into(),
        as_of_utc: (now - ChronoDuration::seconds(1)).to_rfc3339(),
        expires_utc: (now + ChronoDuration::seconds(15)).to_rfc3339(),
        swing_plan: None,
    }
}

fn healthy_ctx(now: DateTime<Utc>) -> RiskContext {
    RiskContext {
        now_utc: now,
        storage_healthy: true,
        exclusive_lease_held: true,
        feed_healthy: true,
        active_market_gap: false,
        coverage: CoverageLevel::FullSip,
        proposal_market_epoch: 1,
        current_market_epoch: 1,
        last_feed_disconnect_utc: None,
        quote: QuoteSnapshot {
            bid: Some(Money::from_cents(4205)),
            ask: Some(Money::from_cents(4208)),
            last: Some(Money::from_cents(4206)),
            quote_age_ms: 84,
            spread_bps: None,
            halted: false,
            luld_lower: Some(Money::from_cents(3900)),
            luld_upper: Some(Money::from_cents(4600)),
            luld_violated: false,
            borrow_confirmed: None,
        },
        account: AccountRiskSnapshot {
            available_buying_power: Money::from_cents(1_000_000),
            gross_exposure: Money::from_cents(100_000),
            reserved_exposure: Money::ZERO,
            daily_pnl: Money::ZERO,
            open_positions_count: 1,
            pending_entry_orders_count: 0,
            trades_opened_today: 0,
            symbol_on_cooldown: false,
        },
    }
}

// =============================================================================
// RiskGate Unit Tests
// =============================================================================

#[test]
fn stale_quote_2400ms_vs_500ms_is_vetoed() {
    let now = Utc::now();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);
    let mut ctx = healthy_ctx(now);
    ctx.quote.quote_age_ms = 2400; // 2.4 s vs 500 ms limit

    let decision = RiskGate::new().evaluate(&policy, &proposal, &ctx);
    assert!(!decision.passed);
    assert_eq!(decision.veto_code, Some(RiskVetoCode::StaleQuote));
    let reason = decision.veto_reason.expect("veto reason");
    assert!(reason.contains("2.4 s"));
    assert!(reason.contains("500 ms"));
}

#[test]
fn unconfirmed_short_borrow_is_vetoed_and_confirmed_borrow_passes() {
    let now = Utc::now();
    let mut policy = paper_policy();
    policy.risk.allow_short_equities = true;
    let proposal = short_thrn_proposal(now);
    let mut ctx = healthy_ctx(now);
    ctx.quote.bid = Some(Money::from_cents(8118));
    ctx.quote.ask = Some(Money::from_cents(8122));
    ctx.quote.last = Some(Money::from_cents(8121));
    ctx.quote.luld_lower = Some(Money::from_cents(7500));
    ctx.quote.luld_upper = Some(Money::from_cents(8800));

    // Unconfirmed (None) -> vetoed
    ctx.quote.borrow_confirmed = None;
    let d1 = RiskGate::new().evaluate(&policy, &proposal, &ctx);
    assert!(!d1.passed);
    assert_eq!(d1.veto_code, Some(RiskVetoCode::BorrowUnconfirmed));

    // Explicitly false -> vetoed
    ctx.quote.borrow_confirmed = Some(false);
    let d2 = RiskGate::new().evaluate(&policy, &proposal, &ctx);
    assert!(!d2.passed);
    assert_eq!(d2.veto_code, Some(RiskVetoCode::BorrowUnconfirmed));

    // Confirmed true -> passes
    ctx.quote.borrow_confirmed = Some(true);
    let d3 = RiskGate::new().evaluate(&policy, &proposal, &ctx);
    assert!(d3.passed, "expected confirmed short borrow to pass: {d3:?}");
    assert_eq!(d3.assessment.borrow_confirmed, Some(true));

    // Disallowed in policy -> vetoed
    policy.risk.allow_short_equities = false;
    let d4 = RiskGate::new().evaluate(&policy, &proposal, &ctx);
    assert!(!d4.passed);
    assert_eq!(d4.veto_code, Some(RiskVetoCode::ShortEquitiesDisallowed));
}

#[test]
fn risk_gate_enforces_all_fail_closed_pretrade_invariants() {
    let now = Utc::now();
    let gate = RiskGate::new();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);
    let base_ctx = healthy_ctx(now);

    // Baseline passes
    assert!(gate.evaluate(&policy, &proposal, &base_ctx).passed);

    // 1. entries_paused
    let mut paused = policy.clone();
    paused.entries_paused = true;
    assert_eq!(
        gate.evaluate(&paused, &proposal, &base_ctx).veto_code,
        Some(RiskVetoCode::EntriesPaused)
    );

    // 2. storage_healthy = false
    let mut bad_storage = base_ctx.clone();
    bad_storage.storage_healthy = false;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &bad_storage).veto_code,
        Some(RiskVetoCode::StorageUnhealthy)
    );

    // 3. exclusive_lease_held = false
    let mut no_lease = base_ctx.clone();
    no_lease.exclusive_lease_held = false;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &no_lease).veto_code,
        Some(RiskVetoCode::LeaseNotHeld)
    );

    // 4. one-sided quote
    let mut one_sided = base_ctx.clone();
    one_sided.quote.ask = None;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &one_sided).veto_code,
        Some(RiskVetoCode::OneSidedOrInvalidQuote)
    );

    // 5. halted & LULD band violation
    let mut halted = base_ctx.clone();
    halted.quote.halted = true;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &halted).veto_code,
        Some(RiskVetoCode::SymbolHalted)
    );

    let mut luld = base_ctx.clone();
    luld.quote.luld_upper = Some(Money::from_cents(4200));
    assert_eq!(
        gate.evaluate(&policy, &proposal, &luld).veto_code,
        Some(RiskVetoCode::LuldViolation)
    );

    // 6. wide spread (> 35 bps)
    let mut wide_spread = base_ctx.clone();
    wide_spread.quote.spread_bps = Some(Bps(52));
    assert_eq!(
        gate.evaluate(&policy, &proposal, &wide_spread).veto_code,
        Some(RiskVetoCode::SpreadTooWide)
    );

    // 7. buying power, per-trade notional, gross exposure, daily loss, max open positions
    let mut low_bp = base_ctx.clone();
    low_bp.account.available_buying_power = Money::from_cents(10000);
    assert_eq!(
        gate.evaluate(&policy, &proposal, &low_bp).veto_code,
        Some(RiskVetoCode::InsufficientBuyingPower)
    );

    let mut low_trade_cap = policy.clone();
    low_trade_cap.risk.max_notional_per_trade = Money::from_cents(20000);
    assert_eq!(
        gate.evaluate(&low_trade_cap, &proposal, &base_ctx)
            .veto_code,
        Some(RiskVetoCode::MaxNotionalExceeded)
    );

    let mut high_gross = base_ctx.clone();
    high_gross.account.gross_exposure = Money::from_cents(780_000);
    assert_eq!(
        gate.evaluate(&policy, &proposal, &high_gross).veto_code,
        Some(RiskVetoCode::MaxGrossExposureExceeded)
    );

    let mut daily_loss = base_ctx.clone();
    daily_loss.account.daily_pnl = Money::from_cents(-25_000);
    assert_eq!(
        gate.evaluate(&policy, &proposal, &daily_loss).veto_code,
        Some(RiskVetoCode::DailyLossLimitReached)
    );

    let mut max_pos = base_ctx.clone();
    max_pos.account.open_positions_count = 7;
    max_pos.account.pending_entry_orders_count = 1;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &max_pos).veto_code,
        Some(RiskVetoCode::MaxOpenPositionsReached)
    );

    // 8. invalid exit plan (stop on wrong side or zero horizon)
    let mut bad_stop = proposal.clone();
    bad_stop.stop_price = Money::from_cents(4300); // above long entry limit!
    assert_eq!(
        gate.evaluate(&policy, &bad_stop, &base_ctx).veto_code,
        Some(RiskVetoCode::InvalidExitPlan)
    );

    let mut zero_horizon = proposal.clone();
    zero_horizon.horizon_seconds = 0;
    assert_eq!(
        gate.evaluate(&policy, &zero_horizon, &base_ctx).veto_code,
        Some(RiskVetoCode::InvalidExitPlan)
    );
}

#[tokio::test]
async fn alpaca_broker_refuses_when_disabled_and_redacts_secrets_from_debug() {
    let cfg = AlpacaConfig {
        base_url: "https://paper-api.alpaca.markets".into(),
        api_key: "PK-TOP-SECRET-KEY".into(),
        api_secret: "SK-TOP-SECRET-VALUE".into(),
        enabled: false,
    };
    let debug_str = format!("{cfg:?}");
    assert!(!debug_str.contains("PK-TOP-SECRET-KEY"));
    assert!(!debug_str.contains("SK-TOP-SECRET-VALUE"));
    assert!(debug_str.contains("[REDACTED]"));

    let broker = AlpacaPaperBroker::new(cfg).expect("construct AlpacaPaperBroker");
    let err = broker
        .get_account()
        .await
        .expect_err("disabled Alpaca broker must refuse requests");
    assert!(matches!(err, BrokerError::Disabled(_)));
}

// =============================================================================
// Postgres + ExecutionEngine Integration Tests
// =============================================================================

#[tokio::test]
async fn market_feed_disconnect_before_risk_approval_rejects_old_decision() {
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-1", Duration::from_secs(30))
        .await
        .expect("acquire lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    let engine = ExecutionEngine::new("paper-main", "engine-1", db.store.clone(), broker.clone());

    let now = Utc::now();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);

    // Case A: Market feed disconnected at risk check time
    let mut ctx_disc = healthy_ctx(now);
    ctx_disc.feed_healthy = false;
    ctx_disc.coverage = CoverageLevel::Disconnected;
    let out_a = engine
        .submit_approved_proposal(&policy, "ALYN-DISC-A", 1, &proposal, &ctx_disc, None)
        .await
        .expect("evaluate disconnected");
    match out_a {
        SubmissionOutcome::Vetoed(dec) => {
            assert_eq!(dec.veto_code, Some(RiskVetoCode::FeedUnhealthy));
        }
        other => panic!("expected FeedUnhealthy veto, got {other:?}"),
    }

    // Case B: Feed disconnected AFTER decision packet and even reconnected before risk approval
    // (epoch advanced 1 -> 2 and last_feed_disconnect_utc > proposal.as_of_utc)
    let mut ctx_post_disc = healthy_ctx(now);
    ctx_post_disc.proposal_market_epoch = 1;
    ctx_post_disc.current_market_epoch = 2;
    ctx_post_disc.last_feed_disconnect_utc = Some(now - ChronoDuration::milliseconds(200));
    let out_b = engine
        .submit_approved_proposal(&policy, "ALYN-DISC-B", 1, &proposal, &ctx_post_disc, None)
        .await
        .expect("evaluate post-disconnect");
    match out_b {
        SubmissionOutcome::Vetoed(dec) => {
            assert_eq!(
                dec.veto_code,
                Some(RiskVetoCode::FeedDisconnectedSinceDecision)
            );
        }
        other => panic!("expected FeedDisconnectedSinceDecision veto, got {other:?}"),
    }

    // Verify ZERO orders were committed or sent to broker
    assert_eq!(broker.total_submit_calls(), 0);
    assert!(
        db.store
            .list_unresolved_order_intents()
            .await
            .expect("list unresolved")
            .is_empty()
    );
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("reserved exposure"),
        Money::ZERO
    );
}

#[tokio::test]
async fn alyn_4_plus_6_partial_fill_arms_exit_immediately_and_reconciles_single_position_and_exact_pnl()
{
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-alyn", Duration::from_secs(30))
        .await
        .expect("acquire lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    let client_id = deterministic_client_order_id("ALYN-031", 3);
    assert_eq!(client_id, "cream-ALYN-031-v3");

    // Script ALYN 4 + 6 @ $42.06 split partial fill
    broker.script_client_order(
        client_id.clone(),
        PaperSimBehavior::SplitPartialFill {
            legs: vec![(4, Money::from_cents(4206)), (6, Money::from_cents(4206))],
            fee_per_leg: Money::ZERO,
            auto_complete_on_submit: false,
        },
    );

    let engine = ExecutionEngine::new(
        "paper-main",
        "engine-alyn",
        db.store.clone(),
        broker.clone(),
    );

    let now = Utc::now();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);
    let ctx = healthy_ctx(now);

    // Step 1: Submit approved proposal -> first partial fill of 4 @ $42.06 arrives immediately
    let outcome = engine
        .submit_approved_proposal(&policy, "ALYN-031", 3, &proposal, &ctx, None)
        .await
        .expect("submit ALYN-031");

    let first_sup = match outcome {
        SubmissionOutcome::Submitted {
            intent,
            supervision,
            ..
        } => {
            assert_eq!(intent.client_order_id, "cream-ALYN-031-v3");
            assert_eq!(intent.filled_qty, 4);
            assert_eq!(intent.avg_fill_price, Some(Money::from_cents(4206)));
            assert_eq!(intent.status, OrderStatus::PartiallyFilled);
            supervision.expect("protective exit supervision MUST arm on first partial fill")
        }
        other => panic!("expected Submitted, got {other:?}"),
    };

    assert!(first_sup.active);
    assert_eq!(first_sup.signed_qty, 4);
    assert_eq!(first_sup.remainder_qty, 6);
    assert_eq!(first_sup.stop_price, Money::from_cents(4178));
    assert!(first_sup.cancel_remainder_at_utc.is_some());

    // Exposure reservation should now hold ONLY the remaining 6 shares (6 * $42.08 = $252.48)
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("reserved after partial"),
        Money::from_cents(25248)
    );

    // Step 2: Deliver second leg (6 @ $42.06) and feed into handle_full_fill
    let (_, second_fill) = broker
        .deliver_next_fill(&client_id)
        .expect("deliver 2nd fill")
        .expect("2nd leg exists");
    assert_eq!(second_fill.qty, 6);

    let full_outcome = engine
        .handle_full_fill(
            &client_id,
            second_fill.clone(),
            &proposal,
            now + ChronoDuration::milliseconds(318),
        )
        .await
        .expect("handle_full_fill");
    assert!(full_outcome.posting_inserted);
    assert_eq!(full_outcome.intent.filled_qty, 10);
    assert_eq!(
        full_outcome.intent.avg_fill_price,
        Some(Money::from_cents(4206))
    );
    assert_eq!(full_outcome.intent.status, OrderStatus::Filled);
    assert_eq!(full_outcome.supervision.signed_qty, 10);
    assert_eq!(full_outcome.supervision.remainder_qty, 0);
    assert!(full_outcome.supervision.cancel_remainder_at_utc.is_none());

    // Full fill releases remaining reservation completely
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("reserved after full fill"),
        Money::ZERO
    );

    // Replaying the same fill is strictly idempotent (zero duplicate posting or double qty)
    let replay = engine
        .handle_full_fill(
            &client_id,
            second_fill,
            &proposal,
            now + ChronoDuration::milliseconds(350),
        )
        .await
        .expect("idempotent replay");
    assert!(!replay.posting_inserted);
    assert_eq!(replay.intent.filled_qty, 10);

    // Verify EXACT single reconciled position & exact unrealized P&L (+$0.80 at $42.14 mark)
    let positions = engine
        .reconciled_open_positions()
        .await
        .expect("reconciled open positions");
    assert_eq!(positions.len(), 1);
    let pos = &positions[0];
    assert_eq!(pos.opportunity_id, "ALYN-031");
    assert_eq!(pos.symbol, "ALYN");
    assert_eq!(pos.signed_qty, 10);
    assert_eq!(pos.avg_basis, Money::from_cents(4206));
    assert_eq!(
        pos.unrealized_pnl(Money::from_cents(4214)),
        Money::from_cents(80)
    );

    // Step 3: Protective horizon exit executes WITHOUT waiting for model consensus
    let exit_out = engine
        .evaluate_protective_exit(
            "ALYN-031",
            Money::from_cents(4214),
            now + ChronoDuration::seconds(301),
        )
        .await
        .expect("evaluate horizon exit")
        .expect("horizon exit must trigger");
    assert_eq!(exit_out.trigger, ExitTrigger::HorizonExpired);
    // Gross ($42.14 - $42.06) * 10 = +$0.80 minus $0.02 exit fee = +$0.78 exact realized P&L
    assert_eq!(exit_out.realized_pnl, Money::from_cents(78));
    assert!(engine.active_supervision("ALYN-031").is_none());
    assert!(
        engine
            .reconciled_open_positions()
            .await
            .expect("positions after exit")
            .is_empty()
    );

    let all_postings = db.store.list_postings(Some("ALYN-031")).await.unwrap();
    let (fifo_realized, total_fees) = reconcile_fifo_realized(&all_postings);
    assert_eq!(fifo_realized, Money::from_cents(78));
    assert_eq!(total_fees, Money::from_cents(2));
}

#[tokio::test]
async fn crash_mid_order_and_restart_queries_by_client_order_id_with_zero_duplicate_submission() {
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-before-crash", Duration::from_secs(30))
        .await
        .expect("acquire writer 1 lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    let client_id = deterministic_client_order_id("ALYN-CRASH", 1);

    // Simulate broker accepting & filling 4+6 @ $42.06 BEFORE client crashes prior to ack!
    broker.script_client_order(
        client_id.clone(),
        PaperSimBehavior::CrashAfterBrokerAccept {
            fill_legs: vec![(4, Money::from_cents(4206)), (6, Money::from_cents(4206))],
            fee: Money::ZERO,
        },
    );

    let now = Utc::now();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);
    let ctx = healthy_ctx(now);

    // Phase 1: Engine 1 commits OrderIntent before calling broker, then crashes mid-order
    {
        let engine1 = ExecutionEngine::new(
            "paper-main",
            "engine-before-crash",
            db.store.clone(),
            broker.clone(),
        );
        let outcome = engine1
            .submit_approved_proposal(&policy, "ALYN-CRASH", 1, &proposal, &ctx, None)
            .await
            .expect("submit mid-order crash");
        match outcome {
            SubmissionOutcome::UnknownNeedsReconcile { intent, .. } => {
                assert_eq!(intent.client_order_id, client_id);
                assert_eq!(intent.status, OrderStatus::UnknownNeedsReconcile);
            }
            other => panic!("expected UnknownNeedsReconcile, got {other:?}"),
        }
        assert_eq!(broker.submit_call_count(&client_id), 1);
        // Exposure MUST stay reserved while unknown!
        assert_eq!(
            db.store
                .total_reserved_exposure()
                .await
                .expect("reserved during unknown"),
            Money::from_cents(42080)
        );
    }

    // Release writer 1 lease and start a brand-new restarted writer 2 instance
    db.store
        .release_lease("paper-main", "engine-before-crash")
        .await
        .expect("release lease 1");
    db.store
        .acquire_lease("paper-main", "engine-after-restart", Duration::from_secs(30))
        .await
        .expect("acquire lease 2");

    // Phase 2: Engine 2 restarts and runs reconcile_after_restart
    let engine2 = ExecutionEngine::new(
        "paper-main",
        "engine-after-restart",
        db.store.clone(),
        broker.clone(),
    );
    let report = engine2
        .reconcile_after_restart(now + ChronoDuration::seconds(3))
        .await
        .expect("reconcile after restart");

    // CRITICAL INVARIANTS:
    // 1. Broker was queried by client_order_id — NEVER resent!
    assert_eq!(broker.submit_call_count(&client_id), 1);
    assert_eq!(broker.total_submit_calls(), 1);

    // 2. Reconciled into exact single position with both fill legs persisted idempotently
    assert_eq!(report.intents_inspected, 1);
    assert_eq!(report.intents_reconciled, 1);
    assert_eq!(report.intents_closed_unsubmitted, 0);
    assert_eq!(report.postings_recorded, 2);
    assert_eq!(report.open_positions.len(), 1);
    assert_eq!(report.open_positions[0].opportunity_id, "ALYN-CRASH");
    assert_eq!(report.open_positions[0].symbol, "ALYN");
    assert_eq!(report.open_positions[0].signed_qty, 10);
    assert_eq!(
        report.open_positions[0].avg_basis,
        Money::from_cents(4206)
    );
    assert_eq!(
        report.open_positions[0].unrealized_pnl(Money::from_cents(4214)),
        Money::from_cents(80)
    );

    // 3. Reservation released & protective exit supervision armed on restarted engine
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("reserved after reconcile"),
        Money::ZERO
    );
    let sup = engine2
        .active_supervision("ALYN-CRASH")
        .expect("restarted engine MUST arm exit supervision on recovered position");
    assert_eq!(sup.signed_qty, 10);
    assert_eq!(sup.stop_price, Money::from_cents(4178));

    // 4. Attempting to re-submit the same approved proposal prevents duplicate submission
    let dup = engine2
        .submit_approved_proposal(&policy, "ALYN-CRASH", 1, &proposal, &ctx, None)
        .await
        .expect("duplicate submit prevention");
    assert!(matches!(dup, SubmissionOutcome::DuplicatePrevented { .. }));
    assert_eq!(broker.submit_call_count(&client_id), 1);
}

#[tokio::test]
async fn partial_fill_cancel_remainder_race_and_stop_loss_protective_exit() {
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-race", Duration::from_secs(30))
        .await
        .expect("acquire lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    let client_id = deterministic_client_order_id("ALYN-RACE", 1);

    // 4 shares fill immediately; 2 more shares fill DURING cancel race; remaining 4 canceled!
    broker.script_client_order(
        client_id.clone(),
        PaperSimBehavior::WorkingThenCancelRace {
            partial_before_cancel: Some((4, Money::from_cents(4206))),
            fill_during_cancel: Some((2, Money::from_cents(4206))),
            fee: Money::ZERO,
        },
    );

    let engine = ExecutionEngine::new(
        "paper-main",
        "engine-race",
        db.store.clone(),
        broker.clone(),
    );

    let now = Utc::now();
    let policy = paper_policy();
    let proposal = alyn_proposal(now);
    let ctx = healthy_ctx(now);

    let sub = engine
        .submit_approved_proposal(&policy, "ALYN-RACE", 1, &proposal, &ctx, None)
        .await
        .expect("submit race order");
    assert!(matches!(sub, SubmissionOutcome::Submitted { .. }));

    // Cancel remainder after cancel_unfilled_after_s (15s) elapses
    let cancel_out = engine
        .cancel_expired_remainder(&client_id, now + ChronoDuration::seconds(16), false)
        .await
        .expect("cancel remainder");
    assert_eq!(cancel_out.race_fills_recorded, 1);
    assert_eq!(cancel_out.intent.filled_qty, 6);
    assert_eq!(cancel_out.intent.status, OrderStatus::Canceled);
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("reservation released after cancel"),
        Money::ZERO
    );

    let sup = cancel_out
        .supervision
        .expect("supervision stays active for 6 filled shares");
    assert_eq!(sup.signed_qty, 6);
    assert_eq!(sup.remainder_qty, 0);

    // Price breaches stop ($41.78) -> immediate protective stop-loss exit for all 6 shares
    let stop_exit = engine
        .evaluate_protective_exit(
            "ALYN-RACE",
            Money::from_cents(4178),
            now + ChronoDuration::seconds(45),
        )
        .await
        .expect("evaluate stop loss")
        .expect("stop loss triggers");
    assert_eq!(stop_exit.trigger, ExitTrigger::StopLoss);
    // ($41.78 - $42.06) * 6 = -$1.68 minus $0.02 fee = -$1.70
    assert_eq!(stop_exit.realized_pnl, Money::from_cents(-170));
    assert!(
        engine
            .reconciled_open_positions()
            .await
            .expect("open positions empty after stop")
            .is_empty()
    );
}

#[tokio::test]
async fn execution_engine_blocks_unleased_writer_and_reconciles_unsubmitted_crash_and_short_stop() {
    let db = AccountTestDb::setup_clean().await;

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    let now = Utc::now();
    let mut policy = paper_policy();
    policy.risk.allow_short_equities = true;

    // 1. Writer WITHOUT Postgres lease is fail-closed vetoed even if caller passes exclusive_lease_held=true
    let unleased = ExecutionEngine::new("paper-main", "rogue-writer", db.store.clone(), broker.clone());
    let proposal = alyn_proposal(now);
    let ctx = healthy_ctx(now);
    let out = unleased
        .submit_approved_proposal(&policy, "ALYN-NOLEASE", 1, &proposal, &ctx, None)
        .await
        .expect("unleased submit");
    assert!(matches!(
        out,
        SubmissionOutcome::Vetoed(ref d) if d.veto_code == Some(RiskVetoCode::LeaseNotHeld)
    ));
    assert_eq!(broker.total_submit_calls(), 0);

    // 2. Acquire lease and simulate a PendingCommit intent that crashed BEFORE reaching broker
    db.store
        .acquire_lease("paper-main", "engine-active", Duration::from_secs(30))
        .await
        .expect("acquire lease");
    let orphan_intent = cream_core::accounting::OrderIntent {
        client_order_id: deterministic_client_order_id("ORPHAN-001", 1),
        broker_order_id: None,
        opportunity_id: "ORPHAN-001".into(),
        revision: 1,
        policy_version: 1,
        symbol: "ALYN".into(),
        instrument: Instrument::Equity {
            symbol: "ALYN".into(),
        },
        side: Side::LongEquity,
        limit_price: Money::from_cents(4208),
        stop_price: Money::from_cents(4178),
        requested_qty: 10,
        filled_qty: 0,
        avg_fill_price: None,
        status: OrderStatus::PendingCommit,
        created_utc: now.to_rfc3339(),
        updated_utc: now.to_rfc3339(),
    };
    db.store
        .commit_order_intent(&orphan_intent, Money::from_cents(42080), None)
        .await
        .expect("commit orphan intent");

    let engine = ExecutionEngine::new("paper-main", "engine-active", db.store.clone(), broker.clone());
    let report = engine
        .reconcile_after_restart(now + ChronoDuration::seconds(2))
        .await
        .expect("reconcile orphan");
    assert_eq!(report.intents_inspected, 1);
    assert_eq!(report.intents_closed_unsubmitted, 1);
    assert_eq!(broker.total_submit_calls(), 0);
    assert_eq!(
        db.store
            .total_reserved_exposure()
            .await
            .expect("orphan reservation released"),
        Money::ZERO
    );

    // 3. Confirmed short equity entry + protective stop-loss exit (stop ABOVE entry!)
    let short_prop = short_thrn_proposal(now);
    let mut short_ctx = healthy_ctx(now);
    short_ctx.quote.bid = Some(Money::from_cents(8118));
    short_ctx.quote.ask = Some(Money::from_cents(8122));
    short_ctx.quote.last = Some(Money::from_cents(8120));
    short_ctx.quote.luld_lower = Some(Money::from_cents(7500));
    short_ctx.quote.luld_upper = Some(Money::from_cents(8800));
    short_ctx.quote.borrow_confirmed = Some(true);

    broker.script_symbol(
        "THRN",
        PaperSimBehavior::ImmediateFullFill {
            fill_price: Some(Money::from_cents(8119)),
            fee: Money::ZERO,
        },
    );

    let short_sub = engine
        .submit_approved_proposal(&policy, "THRN-036", 1, &short_prop, &short_ctx, None)
        .await
        .expect("submit confirmed short");
    assert!(matches!(short_sub, SubmissionOutcome::Submitted { .. }));

    let positions = engine.reconciled_open_positions().await.unwrap();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].signed_qty, -4);
    assert_eq!(positions[0].avg_basis, Money::from_cents(8119));
    // Price falls $1.00 to $80.19 -> short gains +$4.00
    assert_eq!(
        positions[0].unrealized_pnl(Money::from_cents(8019)),
        Money::from_cents(400)
    );

    // Price spikes to stop ($82.43) -> protective stop triggers immediately (no model consensus)
    let stop_out = engine
        .evaluate_protective_exit(
            "THRN-036",
            Money::from_cents(8243),
            now + ChronoDuration::seconds(30),
        )
        .await
        .expect("short stop exit")
        .expect("stop triggered");
    assert_eq!(stop_out.trigger, ExitTrigger::StopLoss);
    // ($82.43 - $81.19) * -4 = -$4.96 minus $0.02 fee = -$4.98
    assert_eq!(stop_out.realized_pnl, Money::from_cents(-498));
}

// =============================================================================
// Swing RiskGate & Multi-Day/Week Execution Lifecycle Tests
// =============================================================================

fn nvda_swing_proposal(now: DateTime<Utc>, qty: i64) -> Proposal {
    Proposal {
        id: "P1".into(),
        action: Side::LongEquity.action_code().into(),
        symbol: "NVDA".into(),
        instrument: Instrument::Equity {
            symbol: "NVDA".into(),
        },
        side: Side::LongEquity,
        requested_qty: qty,
        max_qty: qty,
        limit_price: Money::from_cents(10000),
        stop_price: Money::from_cents(9400), // 6.0% stop inside [2%, 15%]
        cancel_unfilled_after_s: 60,
        horizon_seconds: 21 * 86_400,
        horizon_anchor: "first_fill".into(),
        exit_by_horizon: true,
        invalidate_if: vec!["guidance_cut".into(), "price_below_94.00_usd".into()],
        question: "Open a long 21-day swing position in NVDA at $100.00?".into(),
        playbook: "swing_catalyst_banger_v1".into(),
        as_of_utc: (now - ChronoDuration::seconds(1)).to_rfc3339(),
        expires_utc: (now + ChronoDuration::seconds(90)).to_rfc3339(),
        swing_plan: Some(SwingPlan {
            horizon_tier: HorizonTier::PositionWeeks,
            horizon_days: 21,
            take_profit_price: Some(Money::from_cents(11200)), // +12%
            trim_fraction_pct: Some(50),
            trailing_stop_trigger_pct: Some(10.0),
            trailing_stop_distance_pct: Some(5.0),
            researcher_model: "anthropic/claude-sonnet-5.5".into(),
            researcher_thesis: "Raised Blackwell Ultra FY27 rack shipment outlook.".into(),
            conviction_score: 0.86,
            entry_rationale: "Institutional volume breakout above 20d base.".into(),
            segment: "AI, Semis & Cloud".into(),
        }),
    }
}

fn nvda_swing_ctx(now: DateTime<Utc>) -> RiskContext {
    let mut ctx = healthy_ctx(now);
    ctx.quote.bid = Some(Money::from_cents(9998));
    ctx.quote.ask = Some(Money::from_cents(10002));
    ctx.quote.last = Some(Money::from_cents(10000));
    ctx.quote.luld_lower = Some(Money::from_cents(9000));
    ctx.quote.luld_upper = Some(Money::from_cents(11000));
    ctx
}

#[test]
fn swing_risk_gate_enforces_daily_cap_cooldown_and_stop_bounds() {
    let now = Utc::now();
    let gate = RiskGate::new();
    let mut policy = PolicyConfig::swing_banger_default();
    policy.mode = EngineMode::Paper;

    let proposal = nvda_swing_proposal(now, 10);
    let base_ctx = nvda_swing_ctx(now);

    // Baseline swing proposal passes
    assert!(gate.evaluate(&policy, &proposal, &base_ctx).passed);

    // 1. Daily trade cap reached (5/5) -> DailyTradeCapReached
    let mut capped = base_ctx.clone();
    capped.account.trades_opened_today = policy.risk.max_new_trades_per_day;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &capped).veto_code,
        Some(RiskVetoCode::DailyTradeCapReached)
    );

    // 2. Symbol on cooldown -> SymbolOnCooldown
    let mut cooled = base_ctx.clone();
    cooled.account.symbol_on_cooldown = true;
    assert_eq!(
        gate.evaluate(&policy, &proposal, &cooled).veto_code,
        Some(RiskVetoCode::SymbolOnCooldown)
    );

    // 3. Swing stop too tight (< 2.0%) -> StopOutsideSwingBounds
    let mut tight_stop = proposal.clone();
    tight_stop.stop_price = Money::from_cents(9900); // 1.0% stop
    assert_eq!(
        gate.evaluate(&policy, &tight_stop, &base_ctx).veto_code,
        Some(RiskVetoCode::StopOutsideSwingBounds)
    );

    // 4. Swing stop too wide (> 15.0%) -> StopOutsideSwingBounds
    let mut wide_stop = proposal.clone();
    wide_stop.stop_price = Money::from_cents(8000); // 20.0% stop
    assert_eq!(
        gate.evaluate(&policy, &wide_stop, &base_ctx).veto_code,
        Some(RiskVetoCode::StopOutsideSwingBounds)
    );

    // 5. Exit client order IDs for new swing triggers
    assert_eq!(
        deterministic_exit_client_order_id("NVDA-01", ExitTrigger::TrailingStop),
        "cream-exit-NVDA-01-trail"
    );
    assert_eq!(
        deterministic_exit_client_order_id("NVDA-01", ExitTrigger::TakeProfitTrim),
        "cream-exit-NVDA-01-trim"
    );
    assert_eq!(
        deterministic_exit_client_order_id("NVDA-01", ExitTrigger::ThesisInvalidated),
        "cream-exit-NVDA-01-invalidated"
    );
}

#[tokio::test]
async fn swing_partial_trim_breakeven_stop_and_ratcheting_trailing_stop_runner_lifecycle() {
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-swing", Duration::from_secs(30))
        .await
        .expect("acquire lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    broker.script_symbol(
        "NVDA",
        PaperSimBehavior::ImmediateFullFill {
            fill_price: Some(Money::from_cents(10000)),
            fee: Money::ZERO,
        },
    );

    let engine = ExecutionEngine::new(
        "paper-main",
        "engine-swing",
        db.store.clone(),
        broker.clone(),
    );

    let now = Utc::now();
    let mut policy = PolicyConfig::swing_banger_default();
    policy.mode = EngineMode::Paper;

    let proposal = nvda_swing_proposal(now, 10);
    let ctx = nvda_swing_ctx(now);

    // 1. Open 10 NVDA @ $100.00 -> supervision armed with swing fields
    let sub = engine
        .submit_approved_proposal(&policy, "NVDA-SWING-1", 1, &proposal, &ctx, None)
        .await
        .expect("submit swing proposal");
    let sup0 = match sub {
        SubmissionOutcome::Submitted { supervision, .. } => supervision.expect("supervision armed"),
        other => panic!("expected Submitted, got {other:?}"),
    };
    assert_eq!(sup0.signed_qty, 10);
    assert_eq!(sup0.stop_price, Money::from_cents(9400));
    assert_eq!(sup0.take_profit_price, Some(Money::from_cents(11200)));
    assert_eq!(sup0.trim_fraction_pct, Some(50));
    assert_eq!(sup0.trailing_stop_trigger_pct, Some(10.0));
    assert_eq!(sup0.trailing_stop_distance_pct, Some(5.0));
    assert_eq!(sup0.high_water_mark, Money::from_cents(10000));
    assert!(!sup0.trimmed);
    assert!(sup0.trailing_stop_price.is_none());

    // 2. Price rises to $108.00 (+8% < 10% trail trigger, < $112 TP) -> no exit, HWM updates
    let tick1 = engine
        .evaluate_protective_exit(
            "NVDA-SWING-1",
            Money::from_cents(10800),
            now + ChronoDuration::days(2),
        )
        .await
        .expect("tick 1");
    assert!(tick1.is_none());
    let sup1 = engine.active_supervision("NVDA-SWING-1").unwrap();
    assert_eq!(sup1.high_water_mark, Money::from_cents(10800));
    assert!(sup1.trailing_stop_price.is_none());

    // 3. Price hits $112.00 (+12% -> arms trail @ $106.40 AND hits TP $112.00 -> TakeProfitTrim!)
    let trim_out = engine
        .evaluate_protective_exit(
            "NVDA-SWING-1",
            Money::from_cents(11200),
            now + ChronoDuration::days(4),
        )
        .await
        .expect("tick 2 trim")
        .expect("TakeProfitTrim must trigger");
    assert_eq!(trim_out.trigger, ExitTrigger::TakeProfitTrim);
    assert_eq!(trim_out.broker_state.filled_qty, 5);
    // Realized on 5 trimmed shares: ($112 - $100) * 5 - $0.02 = +$59.98
    assert_eq!(trim_out.realized_pnl, Money::from_cents(5998));

    // Remaining 5 runner shares MUST stay open in BOTH broker and ledger, with stop moved to breakeven $100.00!
    let broker_pos = broker.list_positions().await.unwrap();
    assert_eq!(broker_pos.len(), 1);
    assert_eq!(broker_pos[0].signed_qty, 5);
    assert_eq!(broker_pos[0].avg_entry_price, Money::from_cents(10000));

    let ledger_pos = engine.reconciled_open_positions().await.unwrap();
    assert_eq!(ledger_pos.len(), 1);
    assert_eq!(ledger_pos[0].signed_qty, 5);
    assert_eq!(ledger_pos[0].avg_basis, Money::from_cents(10000));

    let sup_after_trim = engine
        .active_supervision("NVDA-SWING-1")
        .expect("runner supervision MUST stay active after partial trim");
    assert_eq!(sup_after_trim.signed_qty, 5);
    assert!(sup_after_trim.trimmed);
    assert_eq!(sup_after_trim.stop_price, Money::from_cents(10000)); // moved to breakeven!
    assert_eq!(
        sup_after_trim.trailing_stop_price,
        Some(Money::from_cents(10640))
    );

    // 4. Runner rallies to $130.00 -> ratchets trailing stop to $123.50 (NO second trim!)
    let tick3 = engine
        .evaluate_protective_exit(
            "NVDA-SWING-1",
            Money::from_cents(13000),
            now + ChronoDuration::days(9),
        )
        .await
        .expect("tick 3 rally");
    assert!(tick3.is_none());
    let sup_rally = engine.active_supervision("NVDA-SWING-1").unwrap();
    assert_eq!(sup_rally.high_water_mark, Money::from_cents(13000));
    assert_eq!(sup_rally.trailing_stop_price, Some(Money::from_cents(12350)));

    // 5. Pullback to $125.00 -> trail holds at $123.50, no exit
    let tick4 = engine
        .evaluate_protective_exit(
            "NVDA-SWING-1",
            Money::from_cents(12500),
            now + ChronoDuration::days(10),
        )
        .await
        .expect("tick 4 pullback");
    assert!(tick4.is_none());

    // 6. Pullback hits $123.50 -> TrailingStop exits remaining 5 runner shares cleanly!
    let trail_out = engine
        .evaluate_protective_exit(
            "NVDA-SWING-1",
            Money::from_cents(12350),
            now + ChronoDuration::days(11),
        )
        .await
        .expect("tick 5 trail exit")
        .expect("TrailingStop must trigger");
    assert_eq!(trail_out.trigger, ExitTrigger::TrailingStop);
    assert_eq!(trail_out.broker_state.filled_qty, 5);
    // Cumulative FIFO realized: $59.98 + ($123.50 - $100.00)*5 - $0.02 = $59.98 + $117.48 = $177.46
    assert_eq!(trail_out.realized_pnl, Money::from_cents(17746));
    assert!(engine.active_supervision("NVDA-SWING-1").is_none());
    assert!(broker.list_positions().await.unwrap().is_empty());
    assert!(engine.reconciled_open_positions().await.unwrap().is_empty());
}

#[tokio::test]
async fn single_share_skips_take_profit_trim_and_adverse_news_thesis_invalidation_exits_cleanly() {
    let db = AccountTestDb::setup_clean().await;
    db.store
        .acquire_lease("paper-main", "engine-inval", Duration::from_secs(30))
        .await
        .expect("acquire lease");

    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    broker.script_symbol(
        "NVDA",
        PaperSimBehavior::ImmediateFullFill {
            fill_price: Some(Money::from_cents(10000)),
            fee: Money::ZERO,
        },
    );

    let engine = ExecutionEngine::new(
        "paper-main",
        "engine-inval",
        db.store.clone(),
        broker.clone(),
    );

    let now = Utc::now();
    let mut policy = PolicyConfig::swing_banger_default();
    policy.mode = EngineMode::Paper;

    // 1-share swing position: TakeProfitTrim MUST NOT fire because signed_qty.abs() < 2
    let prop_1sh = nvda_swing_proposal(now, 1);
    let ctx = nvda_swing_ctx(now);
    engine
        .submit_approved_proposal(&policy, "NVDA-1SH", 1, &prop_1sh, &ctx, None)
        .await
        .expect("submit 1-share swing");

    let at_tp = engine
        .evaluate_protective_exit(
            "NVDA-1SH",
            Money::from_cents(11500),
            now + ChronoDuration::days(3),
        )
        .await
        .expect("evaluate 1-share at TP");
    assert!(
        at_tp.is_none(),
        "1-share position must not trigger partial TakeProfitTrim"
    );

    // Adverse-news LLM invalidates thesis -> execute_thesis_invalidation_exit closes cleanly
    let inval_out = engine
        .execute_thesis_invalidation_exit(
            "NVDA-1SH",
            Money::from_cents(9750),
            now + ChronoDuration::days(4),
        )
        .await
        .expect("execute thesis invalidation exit");
    assert_eq!(inval_out.trigger, ExitTrigger::ThesisInvalidated);
    assert_eq!(inval_out.broker_state.filled_qty, 1);
    // ($97.50 - $100.00) * 1 - $0.02 = -$2.52
    assert_eq!(inval_out.realized_pnl, Money::from_cents(-252));
    assert!(engine.active_supervision("NVDA-1SH").is_none());
    assert!(engine.reconciled_open_positions().await.unwrap().is_empty());
}
