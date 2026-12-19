use crate::conditions::{TradeEligibility, classify_trade_conditions};
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use cream_core::money::{Bps, Money};
use cream_feeds::{
    BarEvent, CorporateActionEvent, CorporateActionKind, QuoteEvent, TradeCancelEvent,
    TradeCorrectionEvent, TradeEvent, money_from_f64,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

/// Supported rolling event-time windows for market microstructure analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    OneSec,
    TenSec,
    SixtySec,
    FiveMin,
}

impl WindowKind {
    pub const ALL: [WindowKind; 4] = [
        WindowKind::OneSec,
        WindowKind::TenSec,
        WindowKind::SixtySec,
        WindowKind::FiveMin,
    ];

    pub fn secs(self) -> i64 {
        match self {
            Self::OneSec => 1,
            Self::TenSec => 10,
            Self::SixtySec => 60,
            Self::FiveMin => 300,
        }
    }

    /// Sub-bucket duration used to measure higher-lows / lower-highs persistence inside the window.
    pub fn sub_bucket_ms(self) -> i64 {
        match self {
            Self::OneSec => 250,
            Self::TenSec => 2_000,
            Self::SixtySec => 10_000,
            Self::FiveMin => 30_000,
        }
    }
}

/// Deterministic event-time metrics computed over a rolling window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollingWindowMetrics {
    pub window: WindowKind,
    pub window_secs: u64,
    pub eligible_dollar_volume: Money,
    pub eligible_share_volume: u64,
    pub print_count: u64,
    pub mid_price_return_bps: Bps,
    pub realized_volatility_bps: f64,
    pub spread_bps: Bps,
    pub anchored_vwap: Option<Money>,
    pub sector_relative_return_bps: Bps,
    pub higher_lows_count: u32,
    pub lower_highs_count: u32,
}

/// Snapshot across all four rolling horizons (`1s`, `10s`, `60s`, `5m`) plus session state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolMetricsSnapshot {
    pub symbol: String,
    pub as_of: DateTime<Utc>,
    pub baseline_version: String,
    pub baseline_invalidated: bool,
    pub prior_session_close: Option<Money>,
    pub last_price: Option<Money>,
    pub session_move_bps: Bps,
    pub dollar_volume_baseline_60s: Money,
    pub dollar_volume_60s_multiple: f64,
    pub quote_age_ms: Option<u64>,
    pub quote_two_sided: bool,
    pub bid_price: Option<Money>,
    pub ask_price: Option<Money>,
    pub spread_bps: Bps,
    pub anchored_vwap: Option<Money>,
    pub w1s: RollingWindowMetrics,
    pub w10s: RollingWindowMetrics,
    pub w60s: RollingWindowMetrics,
    pub w5m: RollingWindowMetrics,
}

#[derive(Debug, Clone)]
struct RecordedTrade {
    trade_id: u64,
    timestamp: DateTime<Utc>,
    price: Money,
    size: u64,
    eligibility: TradeEligibility,
    canceled: bool,
}

#[derive(Debug, Clone)]
struct RecordedMid {
    timestamp: DateTime<Utc>,
    mid: Money,
}

#[derive(Debug, Clone)]
struct VwapEntry {
    dollar_value: Decimal,
    shares: u64,
    eligible: bool,
    canceled: bool,
}

/// Notice emitted when a corporate action (split, reverse split, symbol change) invalidates
/// a symbol's baseline metrics and increments its `baseline_version`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineInvalidation {
    pub symbol: String,
    pub new_symbol: Option<String>,
    pub kind: CorporateActionKind,
    pub previous_version: String,
    pub new_version: String,
    pub reason: String,
    pub timestamp: DateTime<Utc>,
}

/// Per-symbol deterministic event-time tape, quote, VWAP, and rolling window engine.
#[derive(Debug, Clone)]
pub struct RollingTapeState {
    pub symbol: String,
    pub session_date: Option<NaiveDate>,
    /// Prior completed trading session close — strictly separated from intraday running `dailyBar`.
    pub prior_session_close: Option<Money>,
    /// Running intraday `dailyBar` for the active session.
    pub running_daily_bar: Option<BarEvent>,
    pub baseline_revision: u32,
    pub baseline_version: String,
    pub baseline_invalidated: bool,
    pub baseline_invalidation_reason: Option<String>,
    /// Historical same-minute 60-second dollar volume baseline used for turnover multiples.
    pub dollar_volume_baseline_60s: Money,

    trades_5m: VecDeque<RecordedTrade>,
    mids_5m: VecDeque<RecordedMid>,
    /// Exact trade ledger for session-anchored VWAP so cancels/corrections reverse accurately
    /// even if the original print is older than 5 minutes.
    vwap_ledger: HashMap<u64, VwapEntry>,
    vwap_dollar_sum: Decimal,
    vwap_share_sum: u64,

    pub last_quote: Option<QuoteEvent>,
    pub last_eligible_price: Option<Money>,
    pub last_event_time: Option<DateTime<Utc>>,
}

impl RollingTapeState {
    pub fn new(symbol: impl Into<String>, dollar_volume_baseline_60s: Money) -> Self {
        let sym = symbol.into();
        Self {
            symbol: sym,
            session_date: None,
            prior_session_close: None,
            running_daily_bar: None,
            baseline_revision: 1,
            baseline_version: "init.r1".to_string(),
            baseline_invalidated: false,
            baseline_invalidation_reason: None,
            dollar_volume_baseline_60s: if dollar_volume_baseline_60s.is_positive() {
                dollar_volume_baseline_60s
            } else {
                Money::from_cents(10_000_000) // $100,000 default 60s baseline
            },
            trades_5m: VecDeque::new(),
            mids_5m: VecDeque::new(),
            vwap_ledger: HashMap::new(),
            vwap_dollar_sum: Decimal::ZERO,
            vwap_share_sum: 0,
            last_quote: None,
            last_eligible_price: None,
            last_event_time: None,
        }
    }

    pub fn set_prior_session_close(&mut self, close: Money, session_date: NaiveDate) {
        self.prior_session_close = Some(close);
        self.session_date = Some(session_date);
        self.baseline_version = format!("{}.r{}", session_date.format("%Y-%m-%d"), self.baseline_revision);
        self.baseline_invalidated = false;
        self.baseline_invalidation_reason = None;
    }

    pub fn set_dollar_volume_baseline_60s(&mut self, baseline: Money) {
        if baseline.is_positive() {
            self.dollar_volume_baseline_60s = baseline;
        }
    }

    /// Processes a `DailyBar` while strictly keeping `prior_session_close` separate from the
    /// current session's running `dailyBar`.
    pub fn apply_daily_bar(&mut self, bar: &BarEvent) {
        let bar_date = bar.timestamp.date_naive();
        match self.session_date {
            None => {
                // First daily bar seen: if no prior close exists yet and no intraday trades arrived,
                // treat this completed bar as the prior session close until a newer session date arrives.
                if self.prior_session_close.is_none() && self.trades_5m.is_empty() {
                    self.prior_session_close = Some(bar.close);
                    self.running_daily_bar = None;
                } else {
                    self.session_date = Some(bar_date);
                    self.running_daily_bar = Some(bar.clone());
                }
            }
            Some(active_date) => {
                if bar_date < active_date {
                    // Explicit historical prior session bar
                    self.prior_session_close = Some(bar.close);
                } else if bar_date > active_date {
                    // Rolled over to a new trading session: previous running daily bar becomes prior close
                    if let Some(prev) = self.running_daily_bar.take() {
                        self.prior_session_close = Some(prev.close);
                    }
                    self.session_date = Some(bar_date);
                    self.baseline_version =
                        format!("{}.r{}", bar_date.format("%Y-%m-%d"), self.baseline_revision);
                    self.running_daily_bar = Some(bar.clone());
                } else {
                    // Same session: update running dailyBar WITHOUT touching prior_session_close!
                    self.running_daily_bar = Some(bar.clone());
                }
            }
        }
    }

    pub fn apply_quote(&mut self, quote: &QuoteEvent) {
        self.advance_session_if_needed(quote.timestamp);
        self.last_event_time = Some(
            self.last_event_time
                .map_or(quote.timestamp, |prev| prev.max(quote.timestamp)),
        );
        self.last_quote = Some(quote.clone());
        if let Some(mid) = quote.mid_price() {
            self.mids_5m.push_back(RecordedMid {
                timestamp: quote.timestamp,
                mid,
            });
        }
        self.prune_old(quote.timestamp);
    }

    pub fn apply_trade(&mut self, trade: &TradeEvent) -> TradeEligibility {
        self.advance_session_if_needed(trade.timestamp);
        self.last_event_time = Some(
            self.last_event_time
                .map_or(trade.timestamp, |prev| prev.max(trade.timestamp)),
        );

        let eligibility = classify_trade_conditions(&trade.conditions, trade.size);
        let dollar_val = trade.price.0 * Decimal::from(trade.size);

        if eligibility.vwap_eligible {
            self.vwap_dollar_sum += dollar_val;
            self.vwap_share_sum = self.vwap_share_sum.saturating_add(trade.size);
        }
        if eligibility.price_eligible {
            self.last_eligible_price = Some(trade.price);
        }

        self.vwap_ledger.insert(
            trade.trade_id,
            VwapEntry {
                dollar_value: dollar_val,
                shares: trade.size,
                eligible: eligibility.vwap_eligible,
                canceled: false,
            },
        );

        self.trades_5m.push_back(RecordedTrade {
            trade_id: trade.trade_id,
            timestamp: trade.timestamp,
            price: trade.price,
            size: trade.size,
            eligibility: eligibility.clone(),
            canceled: false,
        });

        self.prune_old(trade.timestamp);
        eligibility
    }

    /// Reverses an exact prior print by `trade_id` from both rolling windows and anchored VWAP.
    /// Returns `true` if a matching active print was found and reversed.
    pub fn apply_trade_cancel(&mut self, cancel: &TradeCancelEvent) -> bool {
        self.last_event_time = Some(
            self.last_event_time
                .map_or(cancel.timestamp, |prev| prev.max(cancel.timestamp)),
        );
        let mut reversed = false;

        if let Some(entry) = self.vwap_ledger.get_mut(&cancel.trade_id)
            && !entry.canceled
        {
            entry.canceled = true;
            if entry.eligible {
                self.vwap_dollar_sum -= entry.dollar_value;
                if self.vwap_dollar_sum < Decimal::ZERO {
                    self.vwap_dollar_sum = Decimal::ZERO;
                }
                self.vwap_share_sum = self.vwap_share_sum.saturating_sub(entry.shares);
            }
            reversed = true;
        }

        for rec in &mut self.trades_5m {
            if rec.trade_id == cancel.trade_id && !rec.canceled {
                rec.canceled = true;
                reversed = true;
            }
        }

        // Refresh last_eligible_price from remaining active prints if needed
        if reversed {
            self.recompute_last_eligible_price();
        }
        reversed
    }

    /// Reverses the original print (`original_trade_id`) and applies the corrected print
    /// (`corrected_trade_id`, price, size, conditions) atomically across buckets and VWAP.
    pub fn apply_trade_correction(&mut self, corr: &TradeCorrectionEvent) -> bool {
        self.last_event_time = Some(
            self.last_event_time
                .map_or(corr.timestamp, |prev| prev.max(corr.timestamp)),
        );

        let mut original_ts = corr.timestamp;
        let mut found = false;

        if let Some(entry) = self.vwap_ledger.get_mut(&corr.original_trade_id)
            && !entry.canceled
        {
            entry.canceled = true;
            if entry.eligible {
                self.vwap_dollar_sum -= entry.dollar_value;
                if self.vwap_dollar_sum < Decimal::ZERO {
                    self.vwap_dollar_sum = Decimal::ZERO;
                }
                self.vwap_share_sum = self.vwap_share_sum.saturating_sub(entry.shares);
            }
            found = true;
        }

        for rec in &mut self.trades_5m {
            if rec.trade_id == corr.original_trade_id && !rec.canceled {
                rec.canceled = true;
                original_ts = rec.timestamp;
                found = true;
            }
        }

        // Insert the corrected print at the original event time so rolling windows reflect
        // the exact corrected print in the proper bucket.
        let corrected_elig =
            classify_trade_conditions(&corr.corrected_conditions, corr.corrected_size);
        let new_dollar = corr.corrected_price.0 * Decimal::from(corr.corrected_size);

        if corrected_elig.vwap_eligible {
            self.vwap_dollar_sum += new_dollar;
            self.vwap_share_sum = self.vwap_share_sum.saturating_add(corr.corrected_size);
        }

        self.vwap_ledger.insert(
            corr.corrected_trade_id,
            VwapEntry {
                dollar_value: new_dollar,
                shares: corr.corrected_size,
                eligible: corrected_elig.vwap_eligible,
                canceled: false,
            },
        );

        self.trades_5m.push_back(RecordedTrade {
            trade_id: corr.corrected_trade_id,
            timestamp: original_ts,
            price: corr.corrected_price,
            size: corr.corrected_size,
            eligibility: corrected_elig,
            canceled: false,
        });

        // Keep chronological order after in-place timestamp reinsertion
        self.trades_5m
            .make_contiguous()
            .sort_by_key(|t| (t.timestamp, t.trade_id));

        self.recompute_last_eligible_price();
        found
    }

    /// Handles a corporate action. Splits, reverse splits, symbol changes, mergers, and spinoffs
    /// invalidate pre-event baselines, clear stale unadjusted tape state, and bump `baseline_version`.
    pub fn apply_corporate_action(
        &mut self,
        ca: &CorporateActionEvent,
    ) -> Option<BaselineInvalidation> {
        if !ca.kind.invalidates_price_baseline() {
            return None;
        }

        let prev_ver = self.baseline_version.clone();
        self.baseline_revision += 1;
        let date_tag = self
            .session_date
            .unwrap_or_else(|| ca.timestamp.date_naive())
            .format("%Y-%m-%d");
        self.baseline_version = format!("{date_tag}.r{}", self.baseline_revision);
        self.baseline_invalidated = true;

        let reason = match ca.kind {
            CorporateActionKind::ForwardSplit | CorporateActionKind::ReverseSplit => {
                // Adjust prior_session_close by split ratio if rates are present, otherwise clear it
                if let (Some(old_r), Some(new_r)) = (ca.old_rate, ca.new_rate)
                    && old_r > 0.0
                    && new_r > 0.0
                {
                    if let Some(prev_close) = self.prior_session_close {
                        let ratio = old_r / new_r;
                        self.prior_session_close =
                            Some(money_from_f64(prev_close.as_f64() * ratio).round_cents());
                    }
                    format!(
                        "{:?} ({old_r}:{new_r}) invalidated pre-split tape & VWAP baseline",
                        ca.kind
                    )
                } else {
                    self.prior_session_close = None;
                    format!("{:?} invalidated price & volume baseline", ca.kind)
                }
            }
            CorporateActionKind::SymbolChange => {
                self.prior_session_close = None;
                format!(
                    "symbol_change {} -> {} invalidated baseline",
                    ca.symbol,
                    ca.new_symbol.as_deref().unwrap_or("unknown")
                )
            }
            _ => {
                self.prior_session_close = None;
                format!("{:?} invalidated baseline", ca.kind)
            }
        };

        // Clear stale unadjusted rolling tape & session VWAP so no artificial price shock fires!
        self.trades_5m.clear();
        self.mids_5m.clear();
        self.vwap_ledger.clear();
        self.vwap_dollar_sum = Decimal::ZERO;
        self.vwap_share_sum = 0;
        self.last_eligible_price = None;
        self.running_daily_bar = None;
        self.baseline_invalidation_reason = Some(reason.clone());

        Some(BaselineInvalidation {
            symbol: ca.symbol.clone(),
            new_symbol: ca.new_symbol.clone(),
            kind: ca.kind.clone(),
            previous_version: prev_ver,
            new_version: self.baseline_version.clone(),
            reason,
            timestamp: ca.timestamp,
        })
    }

    pub fn anchored_vwap(&self) -> Option<Money> {
        if self.vwap_share_sum == 0 {
            return None;
        }
        let vwap = self.vwap_dollar_sum / Decimal::from(self.vwap_share_sum);
        Some(Money::from_decimal(vwap))
    }

    /// Computes rolling metrics for a single window at event-time `as_of`, subtracting
    /// `sector_return_bps` to compute `sector_relative_return_bps`.
    pub fn window_metrics(
        &self,
        window: WindowKind,
        as_of: DateTime<Utc>,
        sector_return_bps: Bps,
    ) -> RollingWindowMetrics {
        let cutoff = as_of - ChronoDuration::seconds(window.secs());
        let mut dollar_sum = Decimal::ZERO;
        let mut share_sum: u64 = 0;
        let mut print_count: u64 = 0;

        let mut price_points: Vec<(DateTime<Utc>, f64)> = Vec::new();
        for t in &self.trades_5m {
            if t.canceled || t.timestamp < cutoff || t.timestamp > as_of {
                continue;
            }
            if t.eligibility.volume_eligible {
                dollar_sum += t.price.0 * Decimal::from(t.size);
                share_sum = share_sum.saturating_add(t.size);
                print_count += 1;
            }
            if t.eligibility.price_eligible {
                price_points.push((t.timestamp, t.price.as_f64()));
            }
        }

        // Mid-price series for return calculation (falls back to eligible trade prices if quotes absent)
        let mids: Vec<f64> = self
            .mids_5m
            .iter()
            .filter(|m| m.timestamp >= cutoff && m.timestamp <= as_of)
            .map(|m| m.mid.as_f64())
            .collect();

        let mid_price_return_bps = if mids.len() >= 2 && mids[0] > 0.0 {
            let ret = (mids[mids.len() - 1] - mids[0]) / mids[0] * 10_000.0;
            Bps(ret.round() as i64)
        } else if price_points.len() >= 2 && price_points[0].1 > 0.0 {
            let ret = (price_points[price_points.len() - 1].1 - price_points[0].1)
                / price_points[0].1
                * 10_000.0;
            Bps(ret.round() as i64)
        } else {
            Bps(0)
        };

        // Realized volatility in bps from consecutive eligible print returns
        let realized_volatility_bps = compute_realized_vol_bps(&price_points);

        // Sub-bucket higher-lows & lower-highs persistence
        let (higher_lows_count, lower_highs_count) =
            compute_persistence(&price_points, cutoff, window.sub_bucket_ms());

        let spread_bps = self
            .last_quote
            .as_ref()
            .and_then(QuoteEvent::spread_bps)
            .map(Bps)
            .unwrap_or(Bps(0));

        RollingWindowMetrics {
            window,
            window_secs: window.secs() as u64,
            eligible_dollar_volume: Money(dollar_sum.round_dp(2)),
            eligible_share_volume: share_sum,
            print_count,
            mid_price_return_bps,
            realized_volatility_bps,
            spread_bps,
            anchored_vwap: self.anchored_vwap(),
            sector_relative_return_bps: Bps(mid_price_return_bps.0 - sector_return_bps.0),
            higher_lows_count,
            lower_highs_count,
        }
    }

    /// Computes full metrics across `1s`, `10s`, `60s`, and `5m` windows at event time `as_of`.
    pub fn snapshot(
        &self,
        as_of: DateTime<Utc>,
        sector_returns: impl Fn(WindowKind) -> Bps,
    ) -> SymbolMetricsSnapshot {
        let w1s = self.window_metrics(WindowKind::OneSec, as_of, sector_returns(WindowKind::OneSec));
        let w10s = self.window_metrics(WindowKind::TenSec, as_of, sector_returns(WindowKind::TenSec));
        let w60s =
            self.window_metrics(WindowKind::SixtySec, as_of, sector_returns(WindowKind::SixtySec));
        let w5m =
            self.window_metrics(WindowKind::FiveMin, as_of, sector_returns(WindowKind::FiveMin));

        let last_price = self
            .last_eligible_price
            .or_else(|| self.last_quote.as_ref().and_then(QuoteEvent::mid_price));

        let session_move_bps = match (self.prior_session_close, last_price) {
            (Some(prior), Some(curr)) if prior.is_positive() => {
                let pct = (curr.as_f64() - prior.as_f64()) / prior.as_f64() * 10_000.0;
                Bps(pct.round() as i64)
            }
            _ => Bps(0),
        };

        let baseline_f = self.dollar_volume_baseline_60s.0.to_f64().unwrap_or(100_000.0);
        let dv60_f = w60s.eligible_dollar_volume.0.to_f64().unwrap_or(0.0);
        let dollar_volume_60s_multiple = if baseline_f > 0.0 {
            dv60_f / baseline_f
        } else {
            0.0
        };

        let (quote_age_ms, quote_two_sided, bid_price, ask_price, spread_bps) =
            match &self.last_quote {
                Some(q) => {
                    let age = (as_of - q.timestamp).num_milliseconds().max(0) as u64;
                    (
                        Some(age),
                        q.is_valid_two_sided(),
                        Some(q.bid_price),
                        Some(q.ask_price),
                        q.spread_bps().map(Bps).unwrap_or(Bps(0)),
                    )
                }
                None => (None, false, None, None, Bps(0)),
            };

        SymbolMetricsSnapshot {
            symbol: self.symbol.clone(),
            as_of,
            baseline_version: self.baseline_version.clone(),
            baseline_invalidated: self.baseline_invalidated,
            prior_session_close: self.prior_session_close,
            last_price,
            session_move_bps,
            dollar_volume_baseline_60s: self.dollar_volume_baseline_60s,
            dollar_volume_60s_multiple,
            quote_age_ms,
            quote_two_sided,
            bid_price,
            ask_price,
            spread_bps,
            anchored_vwap: self.anchored_vwap(),
            w1s,
            w10s,
            w60s,
            w5m,
        }
    }

    fn advance_session_if_needed(&mut self, ts: DateTime<Utc>) {
        let d = ts.date_naive();
        match self.session_date {
            None => {
                self.session_date = Some(d);
                self.baseline_version =
                    format!("{}.r{}", d.format("%Y-%m-%d"), self.baseline_revision);
            }
            Some(prev) if d > prev => {
                if let Some(prev_bar) = self.running_daily_bar.take() {
                    self.prior_session_close = Some(prev_bar.close);
                } else if let Some(last_px) = self.last_eligible_price {
                    self.prior_session_close = Some(last_px);
                }
                self.session_date = Some(d);
                self.baseline_version =
                    format!("{}.r{}", d.format("%Y-%m-%d"), self.baseline_revision);
                self.vwap_ledger.clear();
                self.vwap_dollar_sum = Decimal::ZERO;
                self.vwap_share_sum = 0;
            }
            _ => {}
        }
    }

    fn recompute_last_eligible_price(&mut self) {
        self.last_eligible_price = self
            .trades_5m
            .iter()
            .rev()
            .find(|t| !t.canceled && t.eligibility.price_eligible)
            .map(|t| t.price);
    }

    fn prune_old(&mut self, now: DateTime<Utc>) {
        // Retain slightly more than 5 minutes (5m + 5s grace) so boundary queries are exact
        let cutoff = now - ChronoDuration::seconds(305);
        while let Some(front) = self.trades_5m.front() {
            if front.timestamp < cutoff {
                self.trades_5m.pop_front();
            } else {
                break;
            }
        }
        while let Some(front) = self.mids_5m.front() {
            if front.timestamp < cutoff {
                self.mids_5m.pop_front();
            } else {
                break;
            }
        }
    }
}

fn compute_realized_vol_bps(points: &[(DateTime<Utc>, f64)]) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let mut returns_bps = Vec::with_capacity(points.len() - 1);
    for pair in points.windows(2) {
        let p0 = pair[0].1;
        let p1 = pair[1].1;
        if p0 > 0.0 && p1 > 0.0 {
            returns_bps.push(((p1 / p0).ln()) * 10_000.0);
        }
    }
    if returns_bps.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = returns_bps.iter().map(|r| r * r).sum();
    sum_sq.sqrt()
}

fn compute_persistence(
    points: &[(DateTime<Utc>, f64)],
    window_start: DateTime<Utc>,
    sub_bucket_ms: i64,
) -> (u32, u32) {
    if points.len() < 2 || sub_bucket_ms <= 0 {
        return (0, 0);
    }

    let mut buckets: Vec<(i64, f64, f64)> = Vec::new(); // (bucket_idx, min_px, max_px)
    for &(ts, px) in points {
        let elapsed_ms = (ts - window_start).num_milliseconds().max(0);
        let idx = elapsed_ms / sub_bucket_ms;
        if let Some(last) = buckets.last_mut()
            && last.0 == idx
        {
            if px < last.1 {
                last.1 = px;
            }
            if px > last.2 {
                last.2 = px;
            }
        } else {
            buckets.push((idx, px, px));
        }
    }

    if buckets.len() < 2 {
        return (0, 0);
    }

    let mut higher_lows = 0u32;
    let mut lower_highs = 0u32;
    for pair in buckets.windows(2) {
        if pair[1].1 > pair[0].1 {
            higher_lows += 1;
        }
        if pair[1].2 < pair[0].2 {
            lower_highs += 1;
        }
    }
    (higher_lows, lower_highs)
}
