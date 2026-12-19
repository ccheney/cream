use crate::domain::{Instrument, Side};
use crate::money::Money;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    PendingCommit,
    Submitted,
    Accepted,
    PartiallyFilled,
    Filled,
    CancelRequested,
    Canceled,
    Rejected,
    Expired,
    UnknownNeedsReconcile,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderIntent {
    pub client_order_id: String,
    pub broker_order_id: Option<String>,
    pub opportunity_id: String,
    pub revision: u32,
    pub policy_version: u64,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub limit_price: Money,
    pub stop_price: Money,
    pub requested_qty: i64,
    pub filled_qty: i64,
    pub avg_fill_price: Option<Money>,
    pub status: OrderStatus,
    pub created_utc: String,
    pub updated_utc: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostingKind {
    OpeningFill,
    ClosingFill,
    Fee,
    Borrow,
    Correction,
    Bust,
    ExternalCashFlow,
}

/// Authoritative canonical financial posting persisted once per account + `ref_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinancialPosting {
    pub event_id: String,
    pub ref_id: String,
    pub trade_id: String,
    pub opportunity_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub kind: PostingKind,
    /// Signed shares/contracts (+ buy, - sell/short)
    pub signed_qty: i64,
    pub price: Money,
    pub fee: Money,
    pub cash_delta: Money,
    pub occurred_et: String,
    pub date_iso: String,
    pub linked_ref_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenPosition {
    pub opportunity_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub opened_et: String,
    pub signed_qty: i64,
    pub avg_basis: Money,
    pub mark_price: Money,
    pub mark_age_ms: u64,
    pub mark_stale: bool,
    pub market_value: Money,
    pub stop_price: Money,
    pub horizon_minutes: u32,
    pub unrealized_pnl: Money,
    pub entry_fees: Money,
    pub pending_exposure: Money,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EquityPoint {
    pub index: usize,
    pub label: String,
    pub date_iso: String,
    pub cumulative_realized: Money,
    pub equity: Money,
    pub drawdown_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioSummary {
    pub as_of_label: String,
    pub timezone: String,
    pub starting_equity: Money,
    pub equity: Money,
    pub cash: Money,
    pub gross_exposure: Money,
    pub net_exposure: Money,
    pub realized_pnl: Money,
    pub unrealized_pnl: Money,
    pub total_fees: Money,
    pub net_pnl: Money,
    pub return_pct: f64,
    pub max_drawdown_pct: f64,
    pub closed_trades_count: usize,
    pub closed_wins: usize,
    pub closed_losses: usize,
    pub open_positions: Vec<OpenPosition>,
    pub working_orders_count: usize,
    pub equity_curve: Vec<EquityPoint>,
    pub reconciled: bool,
}

#[derive(Debug, Clone)]
struct OpenLot {
    signed_qty: i64,
    unit_price: Money,
    multiplier: i64,
}

/// Rebuilds FIFO realized P&L from canonical postings to verify ledger reconciliation.
pub fn reconcile_fifo_realized(postings: &[FinancialPosting]) -> (Money, Money) {
    let mut lots_by_trade: BTreeMap<&str, VecDeque<OpenLot>> = BTreeMap::new();
    let mut realized = Money::ZERO;
    let mut total_fees = Money::ZERO;

    for p in postings {
        total_fees += p.fee;
        match p.kind {
            PostingKind::OpeningFill => {
                lots_by_trade
                    .entry(p.trade_id.as_str())
                    .or_default()
                    .push_back(OpenLot {
                        signed_qty: p.signed_qty,
                        unit_price: p.price,
                        multiplier: p.instrument.multiplier(),
                    });
            }
            PostingKind::ClosingFill => {
                let mut remaining_abs = p.signed_qty.unsigned_abs() as i64;
                let queue = lots_by_trade.entry(p.trade_id.as_str()).or_default();
                while remaining_abs > 0 {
                    let Some(front) = queue.front_mut() else {
                        break;
                    };
                    let lot_abs = front.signed_qty.unsigned_abs() as i64;
                    let matched = remaining_abs.min(lot_abs);
                    let dir = if front.signed_qty > 0 { 1 } else { -1 };
                    let diff = (p.price - front.unit_price) * (dir * matched * front.multiplier);
                    realized += diff;
                    remaining_abs -= matched;
                    if matched == lot_abs {
                        queue.pop_front();
                    } else {
                        front.signed_qty -= dir * matched;
                    }
                }
                realized -= p.fee;
            }
            PostingKind::Fee | PostingKind::Borrow => {
                realized -= p.fee;
            }
            PostingKind::Correction | PostingKind::Bust => {
                realized += p.cash_delta;
            }
            PostingKind::ExternalCashFlow => {}
        }
    }

    (realized.round_cents(), total_fees.round_cents())
}

/// Computes time-weighted return and max drawdown from a sequence of equity points.
pub fn compute_drawdown(starting_equity: Money, realized_series: &[(String, String, Money)]) -> (Vec<EquityPoint>, f64) {
    let mut curve = Vec::with_capacity(realized_series.len() + 1);
    let mut peak = starting_equity.0;
    let mut max_dd_pct = 0.0_f64;

    curve.push(EquityPoint {
        index: 0,
        label: "Start".to_string(),
        date_iso: "2026-12-01".to_string(),
        cumulative_realized: Money::ZERO,
        equity: starting_equity,
        drawdown_pct: 0.0,
    });

    for (idx, (label, date_iso, cum_realized)) in realized_series.iter().enumerate() {
        let eq = (starting_equity + *cum_realized).round_cents();
        if eq.0 > peak {
            peak = eq.0;
        }
        let dd_pct = if peak > Decimal::ZERO {
            let dd = (peak - eq.0) / peak * Decimal::from(100);
            Money(dd).as_f64()
        } else {
            0.0
        };
        if dd_pct > max_dd_pct {
            max_dd_pct = dd_pct;
        }
        curve.push(EquityPoint {
            index: idx + 1,
            label: label.clone(),
            date_iso: date_iso.clone(),
            cumulative_realized: cum_realized.round_cents(),
            equity: eq,
            drawdown_pct: dd_pct,
        });
    }

    (curve, max_dd_pct)
}
