use chrono::{DateTime, Utc};
use cream_core::domain::{Proposal, RiskAssessment};
use cream_core::money::{Bps, Money};
use cream_core::policy::{CoverageLevel, EngineMode, PolicyConfig};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

/// Machine-readable reason code for a fail-closed pre-trade `RiskGate` veto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskVetoCode {
    EntriesPaused,
    ObserveOnlyMode,
    StorageUnhealthy,
    LeaseNotHeld,
    FeedUnhealthy,
    ActiveMarketGap,
    FeedDisconnectedSinceDecision,
    ProposalExpired,
    InvalidQuantityOrPrice,
    InvalidExitPlan,
    SymbolHalted,
    LuldViolation,
    StaleQuote,
    OneSidedOrInvalidQuote,
    SpreadTooWide,
    OptionsDisallowed,
    ShortEquitiesDisallowed,
    BorrowUnconfirmed,
    InsufficientBuyingPower,
    MaxNotionalExceeded,
    MaxGrossExposureExceeded,
    DailyLossLimitReached,
    MaxOpenPositionsReached,
    DailyTradeCapReached,
    SymbolOnCooldown,
    StopOutsideSwingBounds,
}

/// Real-time quote and marketability snapshot checked immediately prior to order commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuoteSnapshot {
    pub bid: Option<Money>,
    pub ask: Option<Money>,
    pub last: Option<Money>,
    pub quote_age_ms: u64,
    /// Optional explicit spread in basis points; when `None`, derived from `bid` and `ask`.
    pub spread_bps: Option<Bps>,
    pub halted: bool,
    pub luld_lower: Option<Money>,
    pub luld_upper: Option<Money>,
    pub luld_violated: bool,
    /// Required `Some(true)` for short equity entries.
    pub borrow_confirmed: Option<bool>,
}

impl QuoteSnapshot {
    /// Computes spread in basis points from `spread_bps` override or two-sided `bid`/`ask`.
    pub fn effective_spread_bps(&self) -> Option<Bps> {
        if let Some(explicit) = self.spread_bps {
            return Some(explicit);
        }
        let bid = self.bid?;
        let ask = self.ask?;
        if !bid.is_positive() || !ask.is_positive() || ask < bid {
            return None;
        }
        let mid = (bid.0 + ask.0) / Decimal::from(2);
        if mid <= Decimal::ZERO {
            return None;
        }
        let bps_dec = ((ask.0 - bid.0) / mid * Decimal::from(10_000)).round();
        Some(Bps(bps_dec.to_i64()?))
    }

    pub fn has_valid_two_sided_quote(&self) -> bool {
        matches!((self.bid, self.ask), (Some(b), Some(a)) if b.is_positive() && a.is_positive() && a >= b)
    }

    pub fn mid_price(&self) -> Option<Money> {
        let bid = self.bid?;
        let ask = self.ask?;
        if !bid.is_positive() || !ask.is_positive() || ask < bid {
            return None;
        }
        Some(Money::from_decimal((bid.0 + ask.0) / Decimal::from(2)))
    }
}

/// Current account exposure, buying power, and daily loss snapshot for pre-trade gating.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountRiskSnapshot {
    pub available_buying_power: Money,
    pub gross_exposure: Money,
    pub reserved_exposure: Money,
    /// Signed session P&L (realized + unrealized). Negative values count against `max_daily_loss`.
    pub daily_pnl: Money,
    pub open_positions_count: usize,
    pub pending_entry_orders_count: usize,
    /// Number of new positions already opened today (enforced against `max_new_trades_per_day`).
    #[serde(default)]
    pub trades_opened_today: usize,
    /// Whether this candidate's symbol is currently within its cooldown window.
    #[serde(default)]
    pub symbol_on_cooldown: bool,
}

/// Complete fail-closed pre-trade context passed to `RiskGate::evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskContext {
    pub now_utc: DateTime<Utc>,
    pub storage_healthy: bool,
    pub exclusive_lease_held: bool,
    pub feed_healthy: bool,
    pub active_market_gap: bool,
    pub coverage: CoverageLevel,
    /// Monotonic feed connection epoch captured when the decision packet was assembled.
    pub proposal_market_epoch: u64,
    /// Current feed connection epoch at risk-check time. Any mismatch invalidates the old decision.
    pub current_market_epoch: u64,
    /// Timestamp of the most recent market feed disconnect, if any.
    pub last_feed_disconnect_utc: Option<DateTime<Utc>>,
    pub quote: QuoteSnapshot,
    pub account: AccountRiskSnapshot,
}

/// Outcome of `RiskGate::evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskDecision {
    pub passed: bool,
    pub veto_code: Option<RiskVetoCode>,
    pub veto_reason: Option<String>,
    pub reserved_notional: Money,
    pub assessment: RiskAssessment,
}

/// Deterministic, fail-closed pre-trade risk gate.
/// Every check defaults to rejecting when state is missing, stale, degraded, or unconfirmed.
#[derive(Debug, Clone, Default)]
pub struct RiskGate;

impl RiskGate {
    pub fn new() -> Self {
        Self
    }

    /// Evaluates every pre-trade safety invariant in strict fail-closed order.
    pub fn evaluate(
        &self,
        policy: &PolicyConfig,
        proposal: &Proposal,
        ctx: &RiskContext,
    ) -> RiskDecision {
        let spread = ctx.quote.effective_spread_bps().unwrap_or(Bps(i64::MAX));
        let notional = if proposal.requested_qty > 0 && proposal.limit_price.is_positive() {
            (proposal.limit_price * proposal.requested_qty * proposal.instrument.multiplier())
                .round_cents()
        } else {
            Money::ZERO
        };

        let veto = |code: RiskVetoCode, reason: String| RiskDecision {
            passed: false,
            veto_code: Some(code),
            veto_reason: Some(reason.clone()),
            reserved_notional: Money::ZERO,
            assessment: RiskAssessment {
                passed: false,
                quote_age_ms: ctx.quote.quote_age_ms,
                spread_bps: spread,
                borrow_confirmed: if proposal.side.is_short() {
                    ctx.quote.borrow_confirmed
                } else {
                    None
                },
                veto_reason: Some(reason.clone()),
                summary: format!("{reason} Blocked before submission."),
            },
        };

        // 1. Entries pause switch & Observe-only mode
        if policy.entries_paused {
            return veto(
                RiskVetoCode::EntriesPaused,
                "New entries are paused by operator policy.".to_string(),
            );
        }
        if policy.mode == EngineMode::Observe {
            return veto(
                RiskVetoCode::ObserveOnlyMode,
                "Engine is in observe-only mode; order submission is disabled.".to_string(),
            );
        }

        // 2. Durable storage health & exclusive single-writer lease
        if !ctx.storage_healthy {
            return veto(
                RiskVetoCode::StorageUnhealthy,
                "Storage health check failed; refusing to submit order without durable journal."
                    .to_string(),
            );
        }
        if !ctx.exclusive_lease_held {
            return veto(
                RiskVetoCode::LeaseNotHeld,
                "Exclusive single-writer engine lease is not held.".to_string(),
            );
        }

        // 3. Feed health, active market gaps, and post-decision disconnect invalidation
        if !ctx.feed_healthy || matches!(ctx.coverage, CoverageLevel::Disconnected) {
            return veto(
                RiskVetoCode::FeedUnhealthy,
                "Market data feed is unhealthy or disconnected; rejecting decision.".to_string(),
            );
        }
        if ctx.active_market_gap || matches!(ctx.coverage, CoverageLevel::DegradedGap) {
            return veto(
                RiskVetoCode::ActiveMarketGap,
                "Active market data gap detected; new entries are inhibited.".to_string(),
            );
        }
        if ctx.current_market_epoch != ctx.proposal_market_epoch {
            return veto(
                RiskVetoCode::FeedDisconnectedSinceDecision,
                format!(
                    "Market feed epoch changed ({} -> {}) after decision; stale decision rejected.",
                    ctx.proposal_market_epoch, ctx.current_market_epoch
                ),
            );
        }
        if let Some(disc_utc) = ctx.last_feed_disconnect_utc {
            match DateTime::parse_from_rfc3339(&proposal.as_of_utc) {
                Ok(as_of) if disc_utc >= as_of.with_timezone(&Utc) => {
                    return veto(
                        RiskVetoCode::FeedDisconnectedSinceDecision,
                        "Market feed disconnected after proposal cutoff; old decision rejected."
                            .to_string(),
                    );
                }
                Err(_) => {
                    return veto(
                        RiskVetoCode::FeedDisconnectedSinceDecision,
                        "Proposal as_of_utc timestamp is unparseable after recent feed disconnect."
                            .to_string(),
                    );
                }
                _ => {}
            }
        }

        // 4. Proposal expiration (fail closed on invalid timestamp)
        match DateTime::parse_from_rfc3339(&proposal.expires_utc) {
            Ok(expires_at) => {
                if ctx.now_utc > expires_at.with_timezone(&Utc) {
                    return veto(
                        RiskVetoCode::ProposalExpired,
                        format!(
                            "Proposal expired at {} (current time {}).",
                            proposal.expires_utc,
                            ctx.now_utc.to_rfc3339()
                        ),
                    );
                }
            }
            Err(_) => {
                return veto(
                    RiskVetoCode::ProposalExpired,
                    format!("Proposal has invalid expires_utc `{}`.", proposal.expires_utc),
                );
            }
        }

        // 5. Quantity & limit price bounds
        if proposal.requested_qty <= 0
            || proposal.requested_qty > proposal.max_qty
            || !proposal.limit_price.is_positive()
        {
            return veto(
                RiskVetoCode::InvalidQuantityOrPrice,
                format!(
                    "Invalid order sizing/price: qty={} (max {}), limit={}.",
                    proposal.requested_qty, proposal.max_qty, proposal.limit_price
                ),
            );
        }

        // 6. Valid protective exit plan (stop & horizon & cancel timeout)
        if proposal.horizon_seconds == 0
            || !proposal.exit_by_horizon
            || proposal.cancel_unfilled_after_s == 0
            || !proposal.stop_price.is_positive()
        {
            return veto(
                RiskVetoCode::InvalidExitPlan,
                "Missing or invalid protective exit plan (stop, horizon, and remainder cancel timeout required)."
                    .to_string(),
            );
        }
        let stop_valid_direction = if proposal.side.is_short() {
            proposal.stop_price > proposal.limit_price
        } else {
            proposal.stop_price < proposal.limit_price
        };
        if !stop_valid_direction {
            return veto(
                RiskVetoCode::InvalidExitPlan,
                format!(
                    "Stop price {} is on the wrong side of limit {} for {}.",
                    proposal.stop_price.format_usd(),
                    proposal.limit_price.format_usd(),
                    proposal.side.label()
                ),
            );
        }
        if proposal.swing_plan.is_some() {
            let entry_f = proposal.limit_price.as_f64();
            let stop_f = proposal.stop_price.as_f64();
            let stop_dist_pct = if entry_f > 0.0 {
                ((entry_f - stop_f).abs() / entry_f) * 100.0
            } else {
                0.0
            };
            if stop_dist_pct < policy.risk.min_stop_pct || stop_dist_pct > policy.risk.max_stop_pct
            {
                return veto(
                    RiskVetoCode::StopOutsideSwingBounds,
                    format!(
                        "Swing stop distance {:.2}% is outside policy bounds [{:.2}%, {:.2}%].",
                        stop_dist_pct, policy.risk.min_stop_pct, policy.risk.max_stop_pct
                    ),
                );
            }
        }

        // 7. Halt & LULD band protection
        if ctx.quote.halted {
            return veto(
                RiskVetoCode::SymbolHalted,
                format!("{} is currently trading-halted.", proposal.symbol),
            );
        }
        if ctx.quote.luld_violated {
            return veto(
                RiskVetoCode::LuldViolation,
                format!("{} triggered an LULD band violation.", proposal.symbol),
            );
        }
        if let Some(lower) = ctx.quote.luld_lower
            && (proposal.limit_price < lower
                || ctx.quote.last.is_some_and(|p| p < lower)
                || ctx.quote.mid_price().is_some_and(|p| p < lower))
        {
            return veto(
                RiskVetoCode::LuldViolation,
                format!("Price violates lower LULD band {}.", lower.format_usd()),
            );
        }
        if let Some(upper) = ctx.quote.luld_upper
            && (proposal.limit_price > upper
                || ctx.quote.last.is_some_and(|p| p > upper)
                || ctx.quote.mid_price().is_some_and(|p| p > upper))
        {
            return veto(
                RiskVetoCode::LuldViolation,
                format!("Price violates upper LULD band {}.", upper.format_usd()),
            );
        }

        // 8. Quote freshness & two-sided market check
        if ctx.quote.quote_age_ms > policy.risk.max_quote_age_ms {
            let age_secs = (ctx.quote.quote_age_ms as f64) / 1000.0;
            return veto(
                RiskVetoCode::StaleQuote,
                format!(
                    "Quote age {age_secs:.1} s exceeded the {} ms limit.",
                    policy.risk.max_quote_age_ms
                ),
            );
        }
        if policy.risk.require_two_sided_quote && !ctx.quote.has_valid_two_sided_quote() {
            return veto(
                RiskVetoCode::OneSidedOrInvalidQuote,
                "Valid two-sided quote (bid and ask > 0 with ask >= bid) is required.".to_string(),
            );
        }

        // 9. Spread bound check (fail closed if spread cannot be computed)
        let Some(effective_spread) = ctx.quote.effective_spread_bps() else {
            return veto(
                RiskVetoCode::SpreadTooWide,
                "Could not determine bid-ask spread; failing closed.".to_string(),
            );
        };
        if effective_spread.0 < 0 || effective_spread.0 > policy.risk.max_spread_bps {
            return veto(
                RiskVetoCode::SpreadTooWide,
                format!(
                    "Spread {} bps exceeded the {} bps limit.",
                    effective_spread.0, policy.risk.max_spread_bps
                ),
            );
        }

        // 10. Instrument & short equity borrow confirmation
        if proposal.instrument.is_option() && !policy.risk.allow_long_options {
            return veto(
                RiskVetoCode::OptionsDisallowed,
                "Long options entries are disabled in active risk policy.".to_string(),
            );
        }
        if proposal.side.is_short() {
            if !policy.risk.allow_short_equities {
                return veto(
                    RiskVetoCode::ShortEquitiesDisallowed,
                    "Short equity entries are disabled in active risk policy.".to_string(),
                );
            }
            if ctx.quote.borrow_confirmed != Some(true) {
                return veto(
                    RiskVetoCode::BorrowUnconfirmed,
                    "Borrow availability could not be confirmed.".to_string(),
                );
            }
        }

        // 11. Buying power, per-trade notional, gross exposure, daily loss, max open positions
        if notional > ctx.account.available_buying_power {
            return veto(
                RiskVetoCode::InsufficientBuyingPower,
                format!(
                    "Order notional {} exceeds available buying power {}.",
                    notional.format_usd(),
                    ctx.account.available_buying_power.format_usd()
                ),
            );
        }
        if notional > policy.risk.max_notional_per_trade {
            return veto(
                RiskVetoCode::MaxNotionalExceeded,
                format!(
                    "Order notional {} exceeds per-trade limit {}.",
                    notional.format_usd(),
                    policy.risk.max_notional_per_trade.format_usd()
                ),
            );
        }
        let projected_gross =
            (ctx.account.gross_exposure + ctx.account.reserved_exposure + notional).round_cents();
        if projected_gross > policy.risk.max_gross_exposure {
            return veto(
                RiskVetoCode::MaxGrossExposureExceeded,
                format!(
                    "Projected gross exposure {} exceeds limit {}.",
                    projected_gross.format_usd(),
                    policy.risk.max_gross_exposure.format_usd()
                ),
            );
        }
        if ctx.account.daily_pnl.is_negative()
            && ctx.account.daily_pnl.abs() >= policy.risk.max_daily_loss
        {
            return veto(
                RiskVetoCode::DailyLossLimitReached,
                format!(
                    "Daily P&L {} reached daily loss limit {}.",
                    ctx.account.daily_pnl.format_signed_usd(),
                    policy.risk.max_daily_loss.format_usd()
                ),
            );
        }
        let projected_positions =
            ctx.account.open_positions_count + ctx.account.pending_entry_orders_count;
        if projected_positions >= policy.risk.max_open_positions {
            return veto(
                RiskVetoCode::MaxOpenPositionsReached,
                format!(
                    "Open + pending positions ({projected_positions}) reached limit {}.",
                    policy.risk.max_open_positions
                ),
            );
        }
        if ctx.account.trades_opened_today >= policy.risk.max_new_trades_per_day {
            return veto(
                RiskVetoCode::DailyTradeCapReached,
                format!(
                    "Daily new-trade cap reached ({}/{} trades opened today).",
                    ctx.account.trades_opened_today, policy.risk.max_new_trades_per_day
                ),
            );
        }
        if ctx.account.symbol_on_cooldown {
            return veto(
                RiskVetoCode::SymbolOnCooldown,
                format!(
                    "{} is within its {}-day symbol cooldown window.",
                    proposal.symbol, policy.risk.symbol_cooldown_days
                ),
            );
        }

        let summary = format!(
            "Quote age {} ms. Spread {} bps, exposure and buying power passed.{}",
            ctx.quote.quote_age_ms,
            effective_spread.0,
            if proposal.side.is_short() {
                " Borrow confirmed."
            } else {
                ""
            }
        );

        RiskDecision {
            passed: true,
            veto_code: None,
            veto_reason: None,
            reserved_notional: notional,
            assessment: RiskAssessment {
                passed: true,
                quote_age_ms: ctx.quote.quote_age_ms,
                spread_bps: effective_spread,
                borrow_confirmed: if proposal.side.is_short() {
                    Some(true)
                } else {
                    None
                },
                veto_reason: None,
                summary,
            },
        }
    }
}
