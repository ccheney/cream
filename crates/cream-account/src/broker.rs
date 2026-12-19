use chrono::Utc;
use cream_core::accounting::OrderStatus;
use cream_core::domain::{Instrument, Side};
use cream_core::money::Money;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::RwLock;
use thiserror::Error;
use uuid::Uuid;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Reason a protective exit was triggered (always independent of model consensus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitTrigger {
    StopLoss,
    TrailingStop,
    TakeProfitTrim,
    ThesisInvalidated,
    HorizonExpired,
    EmergencyFlatten,
}

#[derive(Debug, Error)]
pub enum BrokerError {
    #[error("broker is disabled: {0}")]
    Disabled(String),

    #[error("broker rejected order: {0}")]
    Rejected(String),

    #[error("broker transport interrupted before acknowledgement: {0}")]
    TransportInterrupted(String),

    #[error("broker resource not found: {0}")]
    NotFound(String),

    #[error("broker HTTP/API error: {0}")]
    Http(String),

    #[error("broker configuration error: {0}")]
    Config(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerOrderRequest {
    pub client_order_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub qty: i64,
    pub limit_price: Money,
    pub stop_price: Money,
    pub time_in_force: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerExitRequest {
    pub client_order_id: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub position_side: Side,
    pub qty: i64,
    pub limit_price: Option<Money>,
    pub reason: ExitTrigger,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerFill {
    pub fill_id: String,
    pub qty: i64,
    pub price: Money,
    pub fee: Money,
    pub filled_at_utc: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerOrderState {
    pub client_order_id: String,
    pub broker_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub requested_qty: i64,
    pub filled_qty: i64,
    pub avg_fill_price: Option<Money>,
    pub status: OrderStatus,
    pub fills: Vec<BrokerFill>,
    pub updated_utc: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerPosition {
    pub symbol: String,
    pub signed_qty: i64,
    pub avg_entry_price: Money,
    pub market_price: Money,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokerAccountInfo {
    pub account_id: String,
    pub cash: Money,
    pub buying_power: Money,
    pub equity: Money,
    pub shorting_enabled: bool,
}

/// Object-safe async broker adapter trait implemented by `PaperSimulatorBroker` and
/// `AlpacaPaperBroker`.
pub trait BrokerAdapter: Send + Sync {
    fn name(&self) -> &'static str;

    fn submit_order<'a>(
        &'a self,
        req: &'a BrokerOrderRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>>;

    fn get_order_by_client_id<'a>(
        &'a self,
        client_order_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<BrokerOrderState>, BrokerError>>;

    fn cancel_order<'a>(
        &'a self,
        broker_order_id: &'a str,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>>;

    fn submit_exit_order<'a>(
        &'a self,
        req: &'a BrokerExitRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>>;

    fn list_positions<'a>(&'a self) -> BoxFuture<'a, Result<Vec<BrokerPosition>, BrokerError>>;

    fn get_account<'a>(&'a self) -> BoxFuture<'a, Result<BrokerAccountInfo, BrokerError>>;
}

// =============================================================================
// PaperSimulatorBroker
// =============================================================================

/// Configurable execution scenario for `PaperSimulatorBroker`.
#[derive(Debug, Clone, PartialEq)]
pub enum PaperSimBehavior {
    /// Immediately fills the full requested quantity at `fill_price` (or `limit_price`).
    ImmediateFullFill {
        fill_price: Option<Money>,
        fee: Money,
    },
    /// Executes across explicit fill legs `(qty, price)`, e.g. ALYN 4 @ $42.06 + 6 @ $42.06.
    /// When `auto_complete_on_submit` is `false`, `submit_order` fills only the first leg and
    /// leaves subsequent legs pending until `deliver_next_fill` or `cancel_order` is invoked.
    SplitPartialFill {
        legs: Vec<(i64, Money)>,
        fee_per_leg: Money,
        auto_complete_on_submit: bool,
    },
    /// Accepts the order (optionally filling `partial_before_cancel`) and, when `cancel_order`
    /// arrives, optionally executes `fill_during_cancel` to simulate an exchange cancel race.
    WorkingThenCancelRace {
        partial_before_cancel: Option<(i64, Money)>,
        fill_during_cancel: Option<(i64, Money)>,
        fee: Money,
    },
    /// Broker accepts and executes `fill_legs` internally, then drops the transport connection
    /// BEFORE returning an acknowledgement to the client (`BrokerError::TransportInterrupted`).
    /// On restart, `get_order_by_client_id` returns the accepted/filled broker order.
    CrashAfterBrokerAccept {
        fill_legs: Vec<(i64, Money)>,
        fee: Money,
    },
    /// Definitively rejects the order on submission.
    Reject { reason: String },
}

impl Default for PaperSimBehavior {
    fn default() -> Self {
        Self::ImmediateFullFill {
            fill_price: None,
            fee: Money::ZERO,
        }
    }
}

#[derive(Debug, Clone)]
struct SimOrderRecord {
    state: BrokerOrderState,
    multiplier: i64,
    pending_legs: Vec<(i64, Money, Money)>, // (qty, price, fee)
    cancel_race_fill: Option<(i64, Money, Money)>,
    next_fill_seq: usize,
}

#[derive(Debug, Clone)]
struct SimPositionRecord {
    signed_qty: i64,
    avg_entry_price: Money,
    multiplier: i64,
}

#[derive(Debug)]
struct PaperSimInner {
    cash: Money,
    default_behavior: PaperSimBehavior,
    scripted_by_client_id: BTreeMap<String, PaperSimBehavior>,
    scripted_by_symbol: BTreeMap<String, PaperSimBehavior>,
    orders_by_client_id: BTreeMap<String, SimOrderRecord>,
    client_id_by_broker_id: BTreeMap<String, String>,
    positions: BTreeMap<String, SimPositionRecord>,
    mark_prices: BTreeMap<String, Money>,
    submit_counts: BTreeMap<String, usize>,
    total_submits: usize,
    order_seq: u64,
}

/// Deterministic in-memory paper broker simulator supporting normal fills, split partial fills,
/// cancel races, and mid-order crash/disconnect injection for end-to-end fault testing.
#[derive(Debug)]
pub struct PaperSimulatorBroker {
    inner: RwLock<PaperSimInner>,
}

impl PaperSimulatorBroker {
    pub fn new(starting_cash: Money) -> Self {
        Self {
            inner: RwLock::new(PaperSimInner {
                cash: starting_cash.round_cents(),
                default_behavior: PaperSimBehavior::default(),
                scripted_by_client_id: BTreeMap::new(),
                scripted_by_symbol: BTreeMap::new(),
                orders_by_client_id: BTreeMap::new(),
                client_id_by_broker_id: BTreeMap::new(),
                positions: BTreeMap::new(),
                mark_prices: BTreeMap::new(),
                submit_counts: BTreeMap::new(),
                total_submits: 0,
                order_seq: 0,
            }),
        }
    }

    pub fn set_default_behavior(&self, behavior: PaperSimBehavior) {
        let mut inner = self.inner.write().expect("paper sim lock poisoned");
        inner.default_behavior = behavior;
    }

    pub fn script_client_order(
        &self,
        client_order_id: impl Into<String>,
        behavior: PaperSimBehavior,
    ) {
        let mut inner = self.inner.write().expect("paper sim lock poisoned");
        inner
            .scripted_by_client_id
            .insert(client_order_id.into(), behavior);
    }

    pub fn script_symbol(&self, symbol: impl Into<String>, behavior: PaperSimBehavior) {
        let mut inner = self.inner.write().expect("paper sim lock poisoned");
        inner.scripted_by_symbol.insert(symbol.into(), behavior);
    }

    pub fn set_mark_price(&self, symbol: impl Into<String>, price: Money) {
        let mut inner = self.inner.write().expect("paper sim lock poisoned");
        inner.mark_prices.insert(symbol.into(), price);
    }

    /// Number of times `submit_order` was invoked for a specific `client_order_id`.
    pub fn submit_call_count(&self, client_order_id: &str) -> usize {
        let inner = self.inner.read().expect("paper sim lock poisoned");
        inner
            .submit_counts
            .get(client_order_id)
            .copied()
            .unwrap_or(0)
    }

    /// Total number of `submit_order` calls received by the simulated broker.
    pub fn total_submit_calls(&self) -> usize {
        let inner = self.inner.read().expect("paper sim lock poisoned");
        inner.total_submits
    }

    /// Delivers the next queued partial fill leg for a working `SplitPartialFill` order.
    pub fn deliver_next_fill(
        &self,
        client_order_id: &str,
    ) -> Result<Option<(BrokerOrderState, BrokerFill)>, BrokerError> {
        let mut inner = self.inner.write().expect("paper sim lock poisoned");
        let Some(rec) = inner.orders_by_client_id.get(client_order_id) else {
            return Err(BrokerError::NotFound(client_order_id.to_string()));
        };
        if matches!(
            rec.state.status,
            OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Rejected | OrderStatus::Expired
        ) || rec.pending_legs.is_empty()
        {
            return Ok(None);
        }

        let (qty, price, fee) = {
            let rec_mut = inner
                .orders_by_client_id
                .get_mut(client_order_id)
                .expect("checked above");
            rec_mut.pending_legs.remove(0)
        };

        let fill = apply_sim_fill(&mut inner, client_order_id, qty, price, fee);
        let state = inner
            .orders_by_client_id
            .get(client_order_id)
            .expect("checked above")
            .state
            .clone();
        Ok(Some((state, fill)))
    }
}

fn apply_sim_fill(
    inner: &mut PaperSimInner,
    client_order_id: &str,
    qty: i64,
    price: Money,
    fee: Money,
) -> BrokerFill {
    let now = Utc::now().to_rfc3339();
    let (symbol, side, multiplier, fill_seq) = {
        let rec = inner
            .orders_by_client_id
            .get_mut(client_order_id)
            .expect("order exists");
        rec.next_fill_seq += 1;
        (
            rec.state.symbol.clone(),
            rec.state.side,
            rec.multiplier,
            rec.next_fill_seq,
        )
    };

    let fill = BrokerFill {
        fill_id: format!("FILL-{client_order_id}-{fill_seq}"),
        qty,
        price,
        fee,
        filled_at_utc: now.clone(),
    };

    let signed_delta = if side.is_short() { -qty } else { qty };
    update_sim_position_and_cash(inner, &symbol, signed_delta, price, fee, multiplier);

    let rec = inner
        .orders_by_client_id
        .get_mut(client_order_id)
        .expect("order exists");
    rec.state.fills.push(fill.clone());
    rec.state.filled_qty += qty;
    rec.state.avg_fill_price = weighted_avg_fill_price(&rec.state.fills);
    rec.state.status = if rec.state.filled_qty >= rec.state.requested_qty {
        OrderStatus::Filled
    } else {
        OrderStatus::PartiallyFilled
    };
    rec.state.updated_utc = now;
    fill
}

fn update_sim_position_and_cash(
    inner: &mut PaperSimInner,
    symbol: &str,
    signed_delta: i64,
    price: Money,
    fee: Money,
    multiplier: i64,
) {
    let cash_delta = -(price * signed_delta * multiplier) - fee;
    inner.cash = (inner.cash + cash_delta).round_cents();
    inner.mark_prices.entry(symbol.to_string()).or_insert(price);

    let entry = inner
        .positions
        .entry(symbol.to_string())
        .or_insert(SimPositionRecord {
            signed_qty: 0,
            avg_entry_price: price,
            multiplier,
        });

    let old_qty = entry.signed_qty;
    let new_qty = old_qty + signed_delta;
    if new_qty == 0 {
        inner.positions.remove(symbol);
    } else if old_qty == 0 || old_qty.signum() == signed_delta.signum() {
        let total_abs = old_qty.abs() + signed_delta.abs();
        let total_cost = entry.avg_entry_price.0 * Decimal::from(old_qty.abs())
            + price.0 * Decimal::from(signed_delta.abs());
        entry.avg_entry_price = Money::from_decimal(total_cost / Decimal::from(total_abs));
        entry.signed_qty = new_qty;
    } else if old_qty.signum() == new_qty.signum() {
        // Partial close: keep existing avg basis
        entry.signed_qty = new_qty;
    } else {
        // Flipped side: remaining qty opens at new price
        entry.signed_qty = new_qty;
        entry.avg_entry_price = price;
    }
}

fn weighted_avg_fill_price(fills: &[BrokerFill]) -> Option<Money> {
    let mut total_qty = 0i64;
    let mut total_notional = Decimal::ZERO;
    for f in fills {
        total_qty += f.qty;
        total_notional += f.price.0 * Decimal::from(f.qty);
    }
    if total_qty <= 0 {
        return None;
    }
    Some(Money::from_decimal(total_notional / Decimal::from(total_qty)))
}

impl BrokerAdapter for PaperSimulatorBroker {
    fn name(&self) -> &'static str {
        "paper_simulator"
    }

    fn submit_order<'a>(
        &'a self,
        req: &'a BrokerOrderRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            let mut inner = self.inner.write().expect("paper sim lock poisoned");
            inner.total_submits += 1;
            *inner
                .submit_counts
                .entry(req.client_order_id.clone())
                .or_insert(0) += 1;

            // Broker-side idempotency guard on client_order_id
            if let Some(existing) = inner.orders_by_client_id.get(&req.client_order_id) {
                return Ok(existing.state.clone());
            }

            let behavior = inner
                .scripted_by_client_id
                .get(&req.client_order_id)
                .or_else(|| inner.scripted_by_symbol.get(&req.symbol))
                .cloned()
                .unwrap_or_else(|| inner.default_behavior.clone());

            if let PaperSimBehavior::Reject { reason } = behavior {
                return Err(BrokerError::Rejected(reason));
            }

            inner.order_seq += 1;
            let broker_order_id = format!("PAPER-ORD-{:06}", inner.order_seq);
            let now = Utc::now().to_rfc3339();
            let multiplier = req.instrument.multiplier();

            let initial_state = BrokerOrderState {
                client_order_id: req.client_order_id.clone(),
                broker_order_id: broker_order_id.clone(),
                symbol: req.symbol.clone(),
                side: req.side,
                requested_qty: req.qty,
                filled_qty: 0,
                avg_fill_price: None,
                status: OrderStatus::Accepted,
                fills: Vec::new(),
                updated_utc: now,
            };

            inner
                .client_id_by_broker_id
                .insert(broker_order_id, req.client_order_id.clone());
            inner.orders_by_client_id.insert(
                req.client_order_id.clone(),
                SimOrderRecord {
                    state: initial_state,
                    multiplier,
                    pending_legs: Vec::new(),
                    cancel_race_fill: None,
                    next_fill_seq: 0,
                },
            );

            match behavior {
                PaperSimBehavior::ImmediateFullFill { fill_price, fee } => {
                    let px = fill_price.unwrap_or(req.limit_price);
                    apply_sim_fill(&mut inner, &req.client_order_id, req.qty, px, fee);
                }
                PaperSimBehavior::SplitPartialFill {
                    legs,
                    fee_per_leg,
                    auto_complete_on_submit,
                } => {
                    if auto_complete_on_submit {
                        for (qty, px) in legs {
                            apply_sim_fill(
                                &mut inner,
                                &req.client_order_id,
                                qty,
                                px,
                                fee_per_leg,
                            );
                        }
                    } else if let Some(((first_qty, first_px), rest)) = legs.split_first() {
                        apply_sim_fill(
                            &mut inner,
                            &req.client_order_id,
                            *first_qty,
                            *first_px,
                            fee_per_leg,
                        );
                        if let Some(rec) = inner.orders_by_client_id.get_mut(&req.client_order_id) {
                            rec.pending_legs = rest
                                .iter()
                                .map(|&(q, p)| (q, p, fee_per_leg))
                                .collect();
                        }
                    }
                }
                PaperSimBehavior::WorkingThenCancelRace {
                    partial_before_cancel,
                    fill_during_cancel,
                    fee,
                } => {
                    if let Some((q, px)) = partial_before_cancel {
                        apply_sim_fill(&mut inner, &req.client_order_id, q, px, fee);
                    }
                    if let Some((q, px)) = fill_during_cancel
                        && let Some(rec) = inner.orders_by_client_id.get_mut(&req.client_order_id)
                    {
                        rec.cancel_race_fill = Some((q, px, fee));
                    }
                }
                PaperSimBehavior::CrashAfterBrokerAccept { fill_legs, fee } => {
                    for (idx, (q, px)) in fill_legs.into_iter().enumerate() {
                        let leg_fee = if idx == 0 { fee } else { Money::ZERO };
                        apply_sim_fill(&mut inner, &req.client_order_id, q, px, leg_fee);
                    }
                    return Err(BrokerError::TransportInterrupted(
                        "simulated client crash after broker acceptance and fill".to_string(),
                    ));
                }
                PaperSimBehavior::Reject { .. } => unreachable!(),
            }

            let state = inner
                .orders_by_client_id
                .get(&req.client_order_id)
                .expect("order inserted")
                .state
                .clone();
            Ok(state)
        })
    }

    fn get_order_by_client_id<'a>(
        &'a self,
        client_order_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<BrokerOrderState>, BrokerError>> {
        Box::pin(async move {
            let inner = self.inner.read().expect("paper sim lock poisoned");
            Ok(inner
                .orders_by_client_id
                .get(client_order_id)
                .map(|r| r.state.clone()))
        })
    }

    fn cancel_order<'a>(
        &'a self,
        broker_order_id: &'a str,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            let mut inner = self.inner.write().expect("paper sim lock poisoned");
            let Some(client_id) = inner.client_id_by_broker_id.get(broker_order_id).cloned()
            else {
                return Err(BrokerError::NotFound(broker_order_id.to_string()));
            };

            let race_fill = inner
                .orders_by_client_id
                .get_mut(&client_id)
                .and_then(|rec| rec.cancel_race_fill.take());

            if let Some((q, px, fee)) = race_fill {
                let remaining = {
                    let rec = inner.orders_by_client_id.get(&client_id).expect("exists");
                    (rec.state.requested_qty - rec.state.filled_qty).max(0)
                };
                let exec_qty = q.min(remaining);
                if exec_qty > 0 {
                    apply_sim_fill(&mut inner, &client_id, exec_qty, px, fee);
                }
            }

            let rec = inner
                .orders_by_client_id
                .get_mut(&client_id)
                .expect("exists");
            rec.pending_legs.clear();
            if rec.state.filled_qty >= rec.state.requested_qty {
                rec.state.status = OrderStatus::Filled;
            } else {
                rec.state.status = OrderStatus::Canceled;
            }
            rec.state.updated_utc = Utc::now().to_rfc3339();
            Ok(rec.state.clone())
        })
    }

    fn submit_exit_order<'a>(
        &'a self,
        req: &'a BrokerExitRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            let mut inner = self.inner.write().expect("paper sim lock poisoned");
            if let Some(existing) = inner.orders_by_client_id.get(&req.client_order_id) {
                return Ok(existing.state.clone());
            }
            if req.qty <= 0 {
                return Err(BrokerError::Rejected(format!(
                    "exit quantity must be positive, got {}",
                    req.qty
                )));
            }
            if let Some(pos) = inner.positions.get(&req.symbol)
                && req.qty > pos.signed_qty.abs()
            {
                return Err(BrokerError::Rejected(format!(
                    "exit quantity {} exceeds open position size {} for {}",
                    req.qty,
                    pos.signed_qty.abs(),
                    req.symbol
                )));
            }

            inner.order_seq += 1;
            let broker_order_id = format!("PAPER-EXIT-{:06}", inner.order_seq);
            let now = Utc::now().to_rfc3339();
            let exec_price = req
                .limit_price
                .or_else(|| inner.mark_prices.get(&req.symbol).copied())
                .or_else(|| {
                    inner
                        .positions
                        .get(&req.symbol)
                        .map(|p| p.avg_entry_price)
                })
                .unwrap_or(Money::from_cents(100));

            let signed_close_delta = if req.position_side.is_short() {
                req.qty
            } else {
                -req.qty
            };
            let multiplier = req.instrument.multiplier();
            let fee = Money::from_cents(2);

            update_sim_position_and_cash(
                &mut inner,
                &req.symbol,
                signed_close_delta,
                exec_price,
                fee,
                multiplier,
            );

            let fill = BrokerFill {
                fill_id: format!("EXIT-{}", req.client_order_id),
                qty: req.qty,
                price: exec_price,
                fee,
                filled_at_utc: now.clone(),
            };

            let state = BrokerOrderState {
                client_order_id: req.client_order_id.clone(),
                broker_order_id: broker_order_id.clone(),
                symbol: req.symbol.clone(),
                side: req.position_side,
                requested_qty: req.qty,
                filled_qty: req.qty,
                avg_fill_price: Some(exec_price),
                status: OrderStatus::Filled,
                fills: vec![fill],
                updated_utc: now,
            };

            inner
                .client_id_by_broker_id
                .insert(broker_order_id, req.client_order_id.clone());
            inner.orders_by_client_id.insert(
                req.client_order_id.clone(),
                SimOrderRecord {
                    state: state.clone(),
                    multiplier,
                    pending_legs: Vec::new(),
                    cancel_race_fill: None,
                    next_fill_seq: 1,
                },
            );
            Ok(state)
        })
    }

    fn list_positions<'a>(&'a self) -> BoxFuture<'a, Result<Vec<BrokerPosition>, BrokerError>> {
        Box::pin(async move {
            let inner = self.inner.read().expect("paper sim lock poisoned");
            let positions = inner
                .positions
                .iter()
                .map(|(sym, rec)| BrokerPosition {
                    symbol: sym.clone(),
                    signed_qty: rec.signed_qty,
                    avg_entry_price: rec.avg_entry_price,
                    market_price: inner
                        .mark_prices
                        .get(sym)
                        .copied()
                        .unwrap_or(rec.avg_entry_price),
                })
                .collect();
            Ok(positions)
        })
    }

    fn get_account<'a>(&'a self) -> BoxFuture<'a, Result<BrokerAccountInfo, BrokerError>> {
        Box::pin(async move {
            let inner = self.inner.read().expect("paper sim lock poisoned");
            let mut market_value = Money::ZERO;
            for (sym, rec) in &inner.positions {
                let mark = inner
                    .mark_prices
                    .get(sym)
                    .copied()
                    .unwrap_or(rec.avg_entry_price);
                market_value += mark * rec.signed_qty * rec.multiplier;
            }
            let equity = (inner.cash + market_value).round_cents();
            Ok(BrokerAccountInfo {
                account_id: "paper-sim-default".to_string(),
                cash: inner.cash,
                buying_power: inner.cash.max(Money::ZERO),
                equity,
                shorting_enabled: true,
            })
        })
    }
}

// =============================================================================
// AlpacaPaperBroker
// =============================================================================

/// Configuration for Alpaca Paper REST v2 execution.
/// Secrets are redacted from `Debug` output.
#[derive(Clone)]
pub struct AlpacaConfig {
    pub base_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub enabled: bool,
}

impl fmt::Debug for AlpacaConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpacaConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl AlpacaConfig {
    /// Loads Alpaca Paper credentials from `ALPACA_BASE_URL`, `ALPACA_KEY`, and `ALPACA_SECRET`.
    pub fn from_env(enabled: bool) -> Result<Self, BrokerError> {
        let base_url = std::env::var("ALPACA_BASE_URL")
            .unwrap_or_else(|_| "https://paper-api.alpaca.markets".to_string());
        let api_key = std::env::var("ALPACA_KEY")
            .map_err(|_| BrokerError::Config("ALPACA_KEY is not set".to_string()))?;
        let api_secret = std::env::var("ALPACA_SECRET")
            .map_err(|_| BrokerError::Config("ALPACA_SECRET is not set".to_string()))?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            api_secret,
            enabled,
        })
    }
}

/// Real Alpaca Paper REST v2 broker client (`/v2/orders`, `/v2/orders:by_client_order_id`,
/// `/v2/positions`, `/v2/account`). Refuses execution unless `config.enabled == true`.
#[derive(Debug, Clone)]
pub struct AlpacaPaperBroker {
    config: AlpacaConfig,
    http: reqwest::Client,
}

impl AlpacaPaperBroker {
    pub fn new(config: AlpacaConfig) -> Result<Self, BrokerError> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| BrokerError::Config(format!("failed to build reqwest client: {e}")))?;
        Ok(Self { config, http })
    }

    fn require_enabled(&self) -> Result<(), BrokerError> {
        if !self.config.enabled {
            return Err(BrokerError::Disabled(
                "AlpacaPaperBroker is not explicitly enabled".to_string(),
            ));
        }
        Ok(())
    }

    fn auth_headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("APCA-API-KEY-ID", &self.config.api_key)
            .header("APCA-API-SECRET-KEY", &self.config.api_secret)
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.config.base_url.trim_end_matches('/'), path)
    }
}

#[derive(Debug, Deserialize)]
struct AlpacaOrderResponse {
    id: String,
    client_order_id: String,
    symbol: String,
    side: String,
    #[serde(default)]
    qty: Option<String>,
    #[serde(default)]
    filled_qty: Option<String>,
    #[serde(default)]
    filled_avg_price: Option<String>,
    status: String,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    filled_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlpacaPositionResponse {
    symbol: String,
    qty: String,
    avg_entry_price: String,
    #[serde(default)]
    current_price: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlpacaAccountResponse {
    id: String,
    cash: String,
    buying_power: String,
    equity: String,
    #[serde(default)]
    shorting_enabled: bool,
}

fn map_alpaca_status(status: &str) -> OrderStatus {
    match status.to_ascii_lowercase().as_str() {
        "pending_new" | "accepted_for_bidding" => OrderStatus::Submitted,
        "new" | "accepted" | "held" | "calculated" => OrderStatus::Accepted,
        "partially_filled" => OrderStatus::PartiallyFilled,
        "filled" => OrderStatus::Filled,
        "pending_cancel" => OrderStatus::CancelRequested,
        "canceled" | "done_for_day" | "replaced" => OrderStatus::Canceled,
        "expired" => OrderStatus::Expired,
        "rejected" | "suspended" => OrderStatus::Rejected,
        _ => OrderStatus::UnknownNeedsReconcile,
    }
}

fn parse_alpaca_qty(val: Option<&str>) -> i64 {
    val.and_then(|s| s.parse::<Decimal>().ok())
        .and_then(|d| d.trunc().to_string().parse::<i64>().ok())
        .unwrap_or(0)
}

fn convert_alpaca_order(ord: AlpacaOrderResponse, fallback_side: Option<Side>) -> BrokerOrderState {
    let status = map_alpaca_status(&ord.status);
    let requested_qty = parse_alpaca_qty(ord.qty.as_deref());
    let filled_qty = parse_alpaca_qty(ord.filled_qty.as_deref());
    let avg_fill_price = ord
        .filled_avg_price
        .as_deref()
        .and_then(|s| Money::parse(s).ok());
    let side = fallback_side.unwrap_or_else(|| {
        if ord.side.eq_ignore_ascii_case("sell") {
            Side::ShortEquity
        } else {
            Side::LongEquity
        }
    });
    let updated_utc = ord
        .updated_at
        .or(ord.filled_at.clone())
        .unwrap_or_else(|| Utc::now().to_rfc3339());

    // Synthesize an aggregate fill receipt when filled_qty > 0 and avg price is known.
    let fills = if filled_qty > 0 {
        if let Some(px) = avg_fill_price {
            vec![BrokerFill {
                fill_id: format!("ALPACA-{}-AGG-{}", ord.id, filled_qty),
                qty: filled_qty,
                price: px,
                fee: Money::ZERO,
                filled_at_utc: ord.filled_at.unwrap_or_else(|| updated_utc.clone()),
            }]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    BrokerOrderState {
        client_order_id: ord.client_order_id,
        broker_order_id: ord.id,
        symbol: ord.symbol,
        side,
        requested_qty,
        filled_qty,
        avg_fill_price,
        status,
        fills,
        updated_utc,
    }
}

impl BrokerAdapter for AlpacaPaperBroker {
    fn name(&self) -> &'static str {
        "alpaca_paper"
    }

    fn submit_order<'a>(
        &'a self,
        req: &'a BrokerOrderRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let order_symbol = match &req.instrument {
                Instrument::Equity { symbol } => symbol.as_str(),
                Instrument::Option(opt) => opt.occ_symbol.as_str(),
            };
            let alpaca_side = if req.side.is_short() { "sell" } else { "buy" };
            let body = serde_json::json!({
                "symbol": order_symbol,
                "qty": req.qty.to_string(),
                "side": alpaca_side,
                "type": "limit",
                "time_in_force": req.time_in_force,
                "limit_price": req.limit_price.format_plain_2dp(),
                "client_order_id": req.client_order_id,
            });

            let resp = self
                .auth_headers(self.http.post(self.endpoint("/v2/orders")).json(&body))
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;

            let status_code = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;

            if status_code.is_client_error() {
                return Err(BrokerError::Rejected(format!(
                    "Alpaca rejected order ({status_code}): {text}"
                )));
            }
            if !status_code.is_success() {
                return Err(BrokerError::TransportInterrupted(format!(
                    "Alpaca returned server status {status_code}: {text}"
                )));
            }

            let parsed: AlpacaOrderResponse = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca order: {e}")))?;
            Ok(convert_alpaca_order(parsed, Some(req.side)))
        })
    }

    fn get_order_by_client_id<'a>(
        &'a self,
        client_order_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<BrokerOrderState>, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let resp = self
                .auth_headers(
                    self.http
                        .get(self.endpoint("/v2/orders:by_client_order_id"))
                        .query(&[("client_order_id", client_order_id)]),
                )
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;

            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let status_code = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            if !status_code.is_success() {
                return Err(BrokerError::Http(format!(
                    "Alpaca order lookup failed ({status_code}): {text}"
                )));
            }

            let parsed: AlpacaOrderResponse = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca order: {e}")))?;
            Ok(Some(convert_alpaca_order(parsed, None)))
        })
    }

    fn cancel_order<'a>(
        &'a self,
        broker_order_id: &'a str,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let del_resp = self
                .auth_headers(
                    self.http
                        .delete(self.endpoint(&format!("/v2/orders/{broker_order_id}"))),
                )
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;

            if del_resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(BrokerError::NotFound(broker_order_id.to_string()));
            }
            if !del_resp.status().is_success() && del_resp.status() != reqwest::StatusCode::UNPROCESSABLE_ENTITY {
                let code = del_resp.status();
                let body = del_resp.text().await.unwrap_or_default();
                return Err(BrokerError::Http(format!(
                    "Alpaca cancel failed ({code}): {body}"
                )));
            }

            // Fetch authoritative post-cancel order state (captures cancel-race fills).
            let get_resp = self
                .auth_headers(
                    self.http
                        .get(self.endpoint(&format!("/v2/orders/{broker_order_id}"))),
                )
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            let code = get_resp.status();
            let text = get_resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            if !code.is_success() {
                return Err(BrokerError::Http(format!(
                    "Alpaca get order after cancel failed ({code}): {text}"
                )));
            }
            let parsed: AlpacaOrderResponse = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca order: {e}")))?;
            Ok(convert_alpaca_order(parsed, None))
        })
    }

    fn submit_exit_order<'a>(
        &'a self,
        req: &'a BrokerExitRequest,
    ) -> BoxFuture<'a, Result<BrokerOrderState, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let order_symbol = match &req.instrument {
                Instrument::Equity { symbol } => symbol.as_str(),
                Instrument::Option(opt) => opt.occ_symbol.as_str(),
            };
            let alpaca_side = if req.position_side.is_short() {
                "buy"
            } else {
                "sell"
            };
            let body = if let Some(limit_px) = req.limit_price {
                serde_json::json!({
                    "symbol": order_symbol,
                    "qty": req.qty.to_string(),
                    "side": alpaca_side,
                    "type": "limit",
                    "time_in_force": "day",
                    "limit_price": limit_px.format_plain_2dp(),
                    "client_order_id": req.client_order_id,
                })
            } else {
                serde_json::json!({
                    "symbol": order_symbol,
                    "qty": req.qty.to_string(),
                    "side": alpaca_side,
                    "type": "market",
                    "time_in_force": "day",
                    "client_order_id": req.client_order_id,
                })
            };

            let resp = self
                .auth_headers(self.http.post(self.endpoint("/v2/orders")).json(&body))
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            let status_code = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            if !status_code.is_success() {
                return Err(BrokerError::Http(format!(
                    "Alpaca exit order failed ({status_code}): {text}"
                )));
            }
            let parsed: AlpacaOrderResponse = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca exit order: {e}")))?;
            Ok(convert_alpaca_order(parsed, Some(req.position_side)))
        })
    }

    fn list_positions<'a>(&'a self) -> BoxFuture<'a, Result<Vec<BrokerPosition>, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let resp = self
                .auth_headers(self.http.get(self.endpoint("/v2/positions")))
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            let code = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            if !code.is_success() {
                return Err(BrokerError::Http(format!(
                    "Alpaca list positions failed ({code}): {text}"
                )));
            }
            let parsed: Vec<AlpacaPositionResponse> = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca positions: {e}")))?;
            Ok(parsed
                .into_iter()
                .map(|p| {
                    let avg = Money::parse(&p.avg_entry_price).unwrap_or(Money::ZERO);
                    let mark = p
                        .current_price
                        .as_deref()
                        .and_then(|s| Money::parse(s).ok())
                        .unwrap_or(avg);
                    BrokerPosition {
                        symbol: p.symbol,
                        signed_qty: parse_alpaca_qty(Some(&p.qty)),
                        avg_entry_price: avg,
                        market_price: mark,
                    }
                })
                .collect())
        })
    }

    fn get_account<'a>(&'a self) -> BoxFuture<'a, Result<BrokerAccountInfo, BrokerError>> {
        Box::pin(async move {
            self.require_enabled()?;
            let resp = self
                .auth_headers(self.http.get(self.endpoint("/v2/account")))
                .send()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            let code = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| BrokerError::TransportInterrupted(e.to_string()))?;
            if !code.is_success() {
                return Err(BrokerError::Http(format!(
                    "Alpaca get account failed ({code}): {text}"
                )));
            }
            let parsed: AlpacaAccountResponse = serde_json::from_str(&text)
                .map_err(|e| BrokerError::Http(format!("failed to parse Alpaca account: {e}")))?;
            Ok(BrokerAccountInfo {
                account_id: parsed.id,
                cash: Money::parse(&parsed.cash).unwrap_or(Money::ZERO),
                buying_power: Money::parse(&parsed.buying_power).unwrap_or(Money::ZERO),
                equity: Money::parse(&parsed.equity).unwrap_or(Money::ZERO),
                shorting_enabled: parsed.shorting_enabled,
            })
        })
    }
}

/// Generates a unique deterministic exit client order ID for an opportunity + trigger.
pub fn deterministic_exit_client_order_id(opportunity_id: &str, trigger: ExitTrigger) -> String {
    let suffix = match trigger {
        ExitTrigger::StopLoss => "stop",
        ExitTrigger::TrailingStop => "trail",
        ExitTrigger::TakeProfitTrim => "trim",
        ExitTrigger::ThesisInvalidated => "invalidated",
        ExitTrigger::HorizonExpired => "horizon",
        ExitTrigger::EmergencyFlatten => "flatten",
    };
    format!("cream-exit-{opportunity_id}-{suffix}")
}

/// Helper for generating unique event IDs for canonical financial postings.
pub(crate) fn new_posting_event_id(prefix: &str, opportunity_id: &str) -> String {
    let short = Uuid::new_v4().simple().to_string();
    format!("EVT-{prefix}-{opportunity_id}-{}", &short[..8])
}
