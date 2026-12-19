use chrono::{DateTime, Utc};
use cream_core::domain::Side;
use cream_core::money::{Bps, Money};
use cream_feeds::{AlpacaErrorCode, LuldBandEvent, MarketEvent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LuldBreachSide {
    LimitUp,
    LimitDown,
    BandIndicator,
}

/// High-priority safety and position-protection events emitted on a dedicated fast-path channel
/// directly to `account`, completely bypassing scanner analysis queues.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FastPathEvent {
    Halt {
        symbol: String,
        status_code: String,
        reason_code: String,
        message: String,
        timestamp: DateTime<Utc>,
    },
    LuldViolation {
        symbol: String,
        price: Money,
        limit_up: Money,
        limit_down: Money,
        side_breached: LuldBreachSide,
        timestamp: DateTime<Utc>,
    },
    FeedGap {
        channel: String,
        reason: String,
        error_code: Option<AlpacaErrorCode>,
        timestamp: DateTime<Utc>,
    },
    AdverseOpenPositionMove {
        symbol: String,
        opportunity_id: String,
        side: Side,
        entry_price: Money,
        stop_price: Money,
        current_price: Money,
        adverse_bps: Bps,
        stop_breached: bool,
        timestamp: DateTime<Utc>,
    },
    ExposureAlert {
        gross_exposure: Money,
        max_gross_exposure: Money,
        unrealized_pnl: Money,
        max_daily_loss: Money,
        reason: String,
        timestamp: DateTime<Utc>,
    },
}

/// Open position tracked on the fast-path ingress monitor for immediate adverse move / exposure alerts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackedPosition {
    pub opportunity_id: String,
    pub symbol: String,
    pub side: Side,
    pub signed_qty: i64,
    pub multiplier: i64,
    pub entry_price: Money,
    pub stop_price: Money,
    pub last_mark: Money,
    /// Adverse move threshold in bps from entry that triggers an immediate fast-path alert even before stop.
    pub adverse_alert_bps: i64,
}

impl TrackedPosition {
    pub fn notional_at(&self, price: Money) -> Money {
        (price * (self.signed_qty.abs() * self.multiplier.max(1))).round_cents()
    }

    pub fn unrealized_pnl_at(&self, price: Money) -> Money {
        ((price - self.entry_price) * (self.signed_qty * self.multiplier.max(1))).round_cents()
    }

    pub fn is_stop_breached(&self, price: Money) -> bool {
        if self.side.is_short() {
            price >= self.stop_price
        } else {
            price <= self.stop_price
        }
    }

    /// Positive bps means price moved adversely against the position.
    pub fn adverse_move_bps(&self, price: Money) -> Bps {
        if !self.entry_price.is_positive() {
            return Bps(0);
        }
        let raw_bps = ((price.as_f64() - self.entry_price.as_f64()) / self.entry_price.as_f64())
            * 10_000.0;
        let adverse = if self.side.is_short() {
            raw_bps
        } else {
            -raw_bps
        };
        Bps(adverse.round() as i64)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FastPathLimits {
    pub max_gross_exposure: Money,
    pub max_daily_loss: Money,
}

impl Default for FastPathLimits {
    fn default() -> Self {
        Self {
            max_gross_exposure: Money::from_cents(800_000), // $8,000.00
            max_daily_loss: Money::from_cents(25_000),      // $250.00
        }
    }
}

/// Lightweight, lock-minimal fast-path evaluator executed on ingress BEFORE analysis queues.
#[derive(Debug, Clone, Default)]
pub struct FastPathMonitor {
    limits: FastPathLimits,
    active_lulds: HashMap<String, LuldBandEvent>,
    positions: HashMap<String, TrackedPosition>,
}

impl FastPathMonitor {
    pub fn new(limits: FastPathLimits) -> Self {
        Self {
            limits,
            active_lulds: HashMap::new(),
            positions: HashMap::new(),
        }
    }

    pub fn set_limits(&mut self, limits: FastPathLimits) {
        self.limits = limits;
    }

    pub fn track_position(&mut self, pos: TrackedPosition) {
        self.positions.insert(pos.symbol.clone(), pos);
    }

    pub fn untrack_position(&mut self, symbol: &str) {
        self.positions.remove(symbol);
    }

    pub fn positions(&self) -> &HashMap<String, TrackedPosition> {
        &self.positions
    }

    /// Inspects a raw incoming `MarketEvent` immediately on ingress and returns zero or more
    /// `FastPathEvent`s to dispatch to `account` without waiting on per-symbol analysis.
    pub fn inspect(&mut self, event: &MarketEvent) -> Vec<FastPathEvent> {
        let mut out = Vec::new();
        match event {
            MarketEvent::TradingStatus(status) => {
                if status.is_halted() {
                    out.push(FastPathEvent::Halt {
                        symbol: status.symbol.clone(),
                        status_code: status.status_code.clone(),
                        reason_code: status.reason_code.clone(),
                        message: if status.reason_message.is_empty() {
                            status.status_message.clone()
                        } else {
                            format!("{}: {}", status.status_message, status.reason_message)
                        },
                        timestamp: status.timestamp,
                    });
                }
            }
            MarketEvent::LuldBand(band) => {
                // Indicators "A"/"B"/"C"/"D" or limit-state codes indicate active limit state
                let ind = band.indicator.to_ascii_uppercase();
                let is_limit_state = matches!(ind.as_str(), "C" | "D" | "E" | "F" | "LIMIT_UP" | "LIMIT_DOWN");
                if is_limit_state {
                    let side = match ind.as_str() {
                        "C" | "E" | "LIMIT_DOWN" => LuldBreachSide::LimitDown,
                        "D" | "F" | "LIMIT_UP" => LuldBreachSide::LimitUp,
                        _ => LuldBreachSide::BandIndicator,
                    };
                    out.push(FastPathEvent::LuldViolation {
                        symbol: band.symbol.clone(),
                        price: match side {
                            LuldBreachSide::LimitUp => band.limit_up,
                            _ => band.limit_down,
                        },
                        limit_up: band.limit_up,
                        limit_down: band.limit_down,
                        side_breached: side,
                        timestamp: band.timestamp,
                    });
                }
                self.active_lulds.insert(band.symbol.clone(), band.clone());
            }
            MarketEvent::FeedGap(gap) => {
                if !gap.recovered {
                    out.push(FastPathEvent::FeedGap {
                        channel: gap.channel.clone(),
                        reason: gap.reason.clone(),
                        error_code: gap.error_code,
                        timestamp: gap.detected_at,
                    });
                }
            }
            MarketEvent::Trade(trade) => {
                self.check_price_fast_path(&trade.symbol, trade.price, trade.timestamp, &mut out);
            }
            MarketEvent::Quote(quote) => {
                if let Some(mid) = quote.mid_price() {
                    self.check_price_fast_path(&quote.symbol, mid, quote.timestamp, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    fn check_price_fast_path(
        &mut self,
        symbol: &str,
        price: Money,
        timestamp: DateTime<Utc>,
        out: &mut Vec<FastPathEvent>,
    ) {
        if let Some(band) = self.active_lulds.get(symbol) {
            if band.limit_up.is_positive() && price >= band.limit_up {
                out.push(FastPathEvent::LuldViolation {
                    symbol: symbol.to_string(),
                    price,
                    limit_up: band.limit_up,
                    limit_down: band.limit_down,
                    side_breached: LuldBreachSide::LimitUp,
                    timestamp,
                });
            } else if band.limit_down.is_positive() && price <= band.limit_down {
                out.push(FastPathEvent::LuldViolation {
                    symbol: symbol.to_string(),
                    price,
                    limit_up: band.limit_up,
                    limit_down: band.limit_down,
                    side_breached: LuldBreachSide::LimitDown,
                    timestamp,
                });
            }
        }

        let mut updated_pos = false;
        if let Some(pos) = self.positions.get_mut(symbol) {
            pos.last_mark = price;
            updated_pos = true;
            let stop_breached = pos.is_stop_breached(price);
            let adverse_bps = pos.adverse_move_bps(price);
            if stop_breached || adverse_bps.0 >= pos.adverse_alert_bps {
                out.push(FastPathEvent::AdverseOpenPositionMove {
                    symbol: pos.symbol.clone(),
                    opportunity_id: pos.opportunity_id.clone(),
                    side: pos.side,
                    entry_price: pos.entry_price,
                    stop_price: pos.stop_price,
                    current_price: price,
                    adverse_bps,
                    stop_breached,
                    timestamp,
                });
            }
        }

        if updated_pos {
            let mut gross = Money::ZERO;
            let mut unrealized = Money::ZERO;
            for p in self.positions.values() {
                gross += p.notional_at(p.last_mark);
                unrealized += p.unrealized_pnl_at(p.last_mark);
            }
            let loss_breached =
                self.limits.max_daily_loss.is_positive() && unrealized <= -self.limits.max_daily_loss;
            let gross_breached =
                self.limits.max_gross_exposure.is_positive() && gross > self.limits.max_gross_exposure;
            if loss_breached || gross_breached {
                let reason = if loss_breached && gross_breached {
                    "gross exposure and daily loss limits breached".to_string()
                } else if loss_breached {
                    format!(
                        "unrealized loss {} breached daily loss limit {}",
                        unrealized.format_signed_usd(),
                        self.limits.max_daily_loss.format_usd()
                    )
                } else {
                    format!(
                        "gross exposure {} exceeded max gross exposure {}",
                        gross.format_usd(),
                        self.limits.max_gross_exposure.format_usd()
                    )
                };
                out.push(FastPathEvent::ExposureAlert {
                    gross_exposure: gross,
                    max_gross_exposure: self.limits.max_gross_exposure,
                    unrealized_pnl: unrealized,
                    max_daily_loss: self.limits.max_daily_loss,
                    reason,
                    timestamp,
                });
            }
        }
    }
}
