use crate::buckets::{BaselineInvalidation, RollingTapeState, SymbolMetricsSnapshot, WindowKind};
use crate::detector::{
    ActiveCatalyst, DetectionSignal, GuidanceContinuationDetector, GuidanceDetectorConfig,
    ShadowDetector, ShadowDetectorConfig, ShadowSignal, classify_guidance_news,
};
use crate::fast_path::{FastPathEvent, FastPathLimits, FastPathMonitor, TrackedPosition};
use crate::ranking::{HighlightRankConfig, RankedHighlights, rank_highlights};
use chrono::{DateTime, NaiveDate, Utc};
use cream_core::domain::Opportunity;
use cream_core::money::{Bps, Money};
use cream_feeds::MarketEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum MarketError {
    #[error("invalid scanner configuration: {0}")]
    InvalidConfig(String),
    #[error("scanner channel closed")]
    ChannelClosed,
}

/// Configuration for `MarketScanner`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScannerConfig {
    pub default_dollar_volume_baseline_60s: Money,
    pub guidance: GuidanceDetectorConfig,
    pub shadow: ShadowDetectorConfig,
    pub fast_path_limits: FastPathLimits,
    pub ranking: HighlightRankConfig,
}

impl ScannerConfig {
    pub fn validate(&self) -> Result<(), MarketError> {
        if !self.default_dollar_volume_baseline_60s.is_positive() {
            return Err(MarketError::InvalidConfig(
                "default_dollar_volume_baseline_60s must be positive".into(),
            ));
        }
        if self.guidance.turnover_reset_multiple >= self.guidance.turnover_trigger_multiple {
            return Err(MarketError::InvalidConfig(
                "hysteresis turnover_reset_multiple must be strictly less than turnover_trigger_multiple"
                    .into(),
            ));
        }
        if self.guidance.reset_sector_rel_bps >= self.guidance.min_sector_rel_bps {
            return Err(MarketError::InvalidConfig(
                "hysteresis reset_sector_rel_bps must be strictly less than min_sector_rel_bps"
                    .into(),
            ));
        }
        Ok(())
    }
}

impl Default for ScannerConfig {
    fn default() -> Self {
        Self {
            default_dollar_volume_baseline_60s: Money::from_cents(10_000_000), // $100,000 / 60s
            guidance: GuidanceDetectorConfig::default(),
            shadow: ShadowDetectorConfig::default(),
            fast_path_limits: FastPathLimits::default(),
            ranking: HighlightRankConfig::default(),
        }
    }
}

/// Output emitted for each processed `MarketEvent`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScannerOutput {
    /// Immediate high-priority safety events (evaluated BEFORE analysis).
    pub fast_path_events: Vec<FastPathEvent>,
    /// Actionable `guidance_continuation_v1` signals (with episode revision tracking).
    pub detections: Vec<DetectionSignal>,
    /// Observation-only shadow signals (unexplained price shocks, unusual option prints).
    pub shadow_signals: Vec<ShadowSignal>,
    /// Baseline invalidations caused by corporate actions (splits, symbol changes).
    pub baseline_invalidations: Vec<BaselineInvalidation>,
}

/// Isolated deterministic state owned by a single per-symbol worker.
#[derive(Debug, Clone)]
pub struct SymbolWorkerState {
    pub tape: RollingTapeState,
    pub active_catalyst: Option<ActiveCatalyst>,
    pub detector: GuidanceContinuationDetector,
    pub halted: bool,
    pub symbol_alias: Option<String>,
}

impl SymbolWorkerState {
    pub fn new(
        symbol: impl Into<String>,
        baseline_60s: Money,
        guidance_cfg: GuidanceDetectorConfig,
    ) -> Self {
        Self {
            tape: RollingTapeState::new(symbol, baseline_60s),
            active_catalyst: None,
            detector: GuidanceContinuationDetector::new(guidance_cfg),
            halted: false,
            symbol_alias: None,
        }
    }
}

/// Tracks sector membership and rolling sector benchmark returns so each symbol worker can
/// compute `sector_relative_return_bps` deterministically across `1s`, `10s`, `60s`, and `5m`.
#[derive(Debug, Clone, Default)]
pub struct SectorTracker {
    symbol_to_sector: HashMap<String, String>,
    /// Optional explicit sector benchmark returns (e.g. from sector ETFs or test fixtures).
    sector_override_bps: HashMap<(String, WindowKind), Bps>,
    /// Latest symbol returns per sector for equal-weighted peer return computation.
    latest_returns: HashMap<(String, WindowKind), Bps>,
}

impl SectorTracker {
    pub fn assign_sector(&mut self, symbol: impl Into<String>, sector: impl Into<String>) {
        self.symbol_to_sector.insert(symbol.into(), sector.into());
    }

    pub fn set_sector_return(&mut self, sector: impl Into<String>, window: WindowKind, ret: Bps) {
        self.sector_override_bps.insert((sector.into(), window), ret);
    }

    pub fn sector_for(&self, symbol: &str) -> Option<&str> {
        self.symbol_to_sector.get(symbol).map(String::as_str)
    }

    pub fn record_symbol_return(&mut self, symbol: &str, window: WindowKind, ret: Bps) {
        self.latest_returns.insert((symbol.to_string(), window), ret);
    }

    /// Computes sector return in bps for `symbol`'s sector over `window`.
    /// Uses explicit sector override (e.g. sector ETF) if configured, otherwise equal-weighted
    /// average of other peer symbols in the same sector, defaulting to `0 bps`.
    pub fn sector_return_bps(&self, symbol: &str, window: WindowKind) -> Bps {
        let Some(sector) = self.symbol_to_sector.get(symbol) else {
            return Bps(0);
        };
        if let Some(&override_ret) = self.sector_override_bps.get(&(sector.clone(), window)) {
            return override_ret;
        }
        let mut sum: i64 = 0;
        let mut count: i64 = 0;
        for (peer, peer_sector) in &self.symbol_to_sector {
            if peer_sector == sector && peer != symbol
                && let Some(&ret) = self.latest_returns.get(&(peer.clone(), window))
            {
                sum += ret.0;
                count += 1;
            }
        }
        if count > 0 {
            Bps(sum / count)
        } else {
            Bps(0)
        }
    }
}

/// Deterministic per-symbol market scanner consuming normalized `MarketEvent`s from live or
/// replay feeds, maintaining rolling `1s`/`10s`/`60s`/`5m` buckets, running `guidance_continuation_v1`
/// and shadow detectors, and emitting immediate fast-path bypass alerts.
#[derive(Debug, Clone)]
pub struct MarketScanner {
    config: ScannerConfig,
    symbols: BTreeMap<String, SymbolWorkerState>,
    sectors: SectorTracker,
    fast_path: FastPathMonitor,
    shadow: ShadowDetector,
    recorded_shadows: Vec<ShadowSignal>,
}

impl MarketScanner {
    pub fn new(config: ScannerConfig) -> Self {
        let fast_path = FastPathMonitor::new(config.fast_path_limits.clone());
        let shadow = ShadowDetector::new(config.shadow.clone());
        Self {
            config,
            symbols: BTreeMap::new(),
            sectors: SectorTracker::default(),
            fast_path,
            shadow,
            recorded_shadows: Vec::new(),
        }
    }

    pub fn config(&self) -> &ScannerConfig {
        &self.config
    }

    pub fn sectors_mut(&mut self) -> &mut SectorTracker {
        &mut self.sectors
    }

    pub fn track_open_position(&mut self, pos: TrackedPosition) {
        self.fast_path.track_position(pos);
    }

    pub fn untrack_open_position(&mut self, symbol: &str) {
        self.fast_path.untrack_position(symbol);
    }

    pub fn set_prior_session_close(&mut self, symbol: &str, close: Money, session_date: NaiveDate) {
        self.worker_mut(symbol)
            .tape
            .set_prior_session_close(close, session_date);
    }

    pub fn set_dollar_volume_baseline_60s(&mut self, symbol: &str, baseline: Money) {
        self.worker_mut(symbol)
            .tape
            .set_dollar_volume_baseline_60s(baseline);
    }

    pub fn symbol_state(&self, symbol: &str) -> Option<&SymbolWorkerState> {
        self.symbols.get(symbol)
    }

    pub fn recorded_shadow_signals(&self) -> &[ShadowSignal] {
        &self.recorded_shadows
    }

    pub fn snapshot(&self, symbol: &str, as_of: DateTime<Utc>) -> Option<SymbolMetricsSnapshot> {
        let worker = self.symbols.get(symbol)?;
        Some(
            worker
                .tape
                .snapshot(as_of, |w| self.sectors.sector_return_bps(symbol, w)),
        )
    }

    /// Ranks opportunities into prioritized highlights using this scanner's ranking config.
    pub fn rank_highlights(&self, opportunities: &[Opportunity]) -> RankedHighlights {
        rank_highlights(opportunities, &self.config.ranking)
    }

    /// Processes one normalized `MarketEvent` deterministically:
    /// 1. Evaluates the fast-path bypass FIRST (halt, LULD, feed gap, adverse open position, exposure).
    /// 2. Updates per-symbol rolling buckets, VWAP, baseline, or catalyst state.
    /// 3. Runs `guidance_continuation_v1` and observation-only shadow detectors.
    pub fn process_event(&mut self, event: &MarketEvent) -> ScannerOutput {
        // STEP 1: Immediate Fast-Path Bypass (never delayed behind analysis)
        let mut out = ScannerOutput {
            fast_path_events: self.fast_path.inspect(event),
            ..Default::default()
        };

        // STEP 2 & 3: Per-symbol deterministic worker update + detectors
        match event {
            MarketEvent::Trade(trade) => {
                let symbol = trade.symbol.clone();
                let ts = trade.timestamp;
                {
                    let worker = self.worker_mut(&symbol);
                    worker.tape.apply_trade(trade);
                }
                self.update_sector_returns_for(&symbol, ts);
                self.evaluate_symbol_detectors(&symbol, ts, &mut out);
            }
            MarketEvent::TradeCancel(cancel) => {
                let symbol = cancel.symbol.clone();
                let ts = cancel.timestamp;
                {
                    let worker = self.worker_mut(&symbol);
                    worker.tape.apply_trade_cancel(cancel);
                }
                self.update_sector_returns_for(&symbol, ts);
            }
            MarketEvent::TradeCorrection(corr) => {
                let symbol = corr.symbol.clone();
                let ts = corr.timestamp;
                {
                    let worker = self.worker_mut(&symbol);
                    worker.tape.apply_trade_correction(corr);
                }
                self.update_sector_returns_for(&symbol, ts);
                self.evaluate_symbol_detectors(&symbol, ts, &mut out);
            }
            MarketEvent::Quote(quote) => {
                let symbol = quote.symbol.clone();
                let ts = quote.timestamp;
                {
                    let worker = self.worker_mut(&symbol);
                    worker.tape.apply_quote(quote);
                }
                self.update_sector_returns_for(&symbol, ts);
                self.evaluate_symbol_detectors(&symbol, ts, &mut out);
            }
            MarketEvent::DailyBar(bar) => {
                let worker = self.worker_mut(&bar.symbol);
                worker.tape.apply_daily_bar(bar);
            }
            MarketEvent::TradingStatus(status) => {
                let worker = self.worker_mut(&status.symbol);
                if status.is_halted() {
                    worker.halted = true;
                } else if status.is_resumed() {
                    worker.halted = false;
                }
            }
            MarketEvent::CorporateAction(ca) => {
                let inv = {
                    let worker = self.worker_mut(&ca.symbol);
                    let inv = worker.tape.apply_corporate_action(ca);
                    if inv.is_some() {
                        worker.active_catalyst = None;
                        if let Some(ref new_sym) = ca.new_symbol {
                            worker.symbol_alias = Some(new_sym.clone());
                        }
                    }
                    inv
                };
                if let Some(invalidation) = inv {
                    if let Some(ref new_sym) = ca.new_symbol {
                        let new_worker = self.worker_mut(new_sym);
                        new_worker.tape.baseline_invalidated = true;
                        new_worker.tape.baseline_invalidation_reason =
                            Some(invalidation.reason.clone());
                    }
                    out.baseline_invalidations.push(invalidation);
                }
            }
            MarketEvent::News(news) => {
                if let Some(cat) = classify_guidance_news(news) {
                    for sym in &news.symbols {
                        let eval_ts = {
                            let worker = self.worker_mut(sym);
                            worker.active_catalyst = Some(cat.clone());
                            worker
                                .tape
                                .last_event_time
                                .map_or(news.created_at, |t| t.max(news.created_at))
                        };
                        // Order independence: if tape already surged before news arrived, trigger now!
                        self.evaluate_symbol_detectors(sym, eval_ts, &mut out);
                    }
                }
            }
            MarketEvent::OptionTrade(opt_trade) => {
                if let Some(shadow) = self.shadow.check_unusual_option_print(opt_trade) {
                    self.recorded_shadows.push(shadow.clone());
                    out.shadow_signals.push(shadow);
                }
            }
            MarketEvent::Bar(_)
            | MarketEvent::UpdatedBar(_)
            | MarketEvent::LuldBand(_)
            | MarketEvent::Imbalance(_)
            | MarketEvent::OptionQuote(_)
            | MarketEvent::OrderTradeUpdate(_)
            | MarketEvent::ActivityPosting(_)
            | MarketEvent::FeedGap(_)
            | MarketEvent::CoverageChanged(_) => {}
        }

        out
    }

    fn worker_mut(&mut self, symbol: &str) -> &mut SymbolWorkerState {
        if !self.symbols.contains_key(symbol) {
            let worker = SymbolWorkerState::new(
                symbol,
                self.config.default_dollar_volume_baseline_60s,
                self.config.guidance.clone(),
            );
            self.symbols.insert(symbol.to_string(), worker);
        }
        self.symbols.get_mut(symbol).expect("inserted")
    }

    fn update_sector_returns_for(&mut self, symbol: &str, as_of: DateTime<Utc>) {
        if let Some(worker) = self.symbols.get(symbol) {
            for w in WindowKind::ALL {
                let metrics = worker.tape.window_metrics(w, as_of, Bps(0));
                self.sectors
                    .record_symbol_return(symbol, w, metrics.mid_price_return_bps);
            }
        }
    }

    fn evaluate_symbol_detectors(
        &mut self,
        symbol: &str,
        as_of: DateTime<Utc>,
        out: &mut ScannerOutput,
    ) {
        let sector_w1s = self.sectors.sector_return_bps(symbol, WindowKind::OneSec);
        let sector_w10s = self.sectors.sector_return_bps(symbol, WindowKind::TenSec);
        let sector_w60s = self.sectors.sector_return_bps(symbol, WindowKind::SixtySec);
        let sector_w5m = self.sectors.sector_return_bps(symbol, WindowKind::FiveMin);

        let (snapshot, detection, has_fresh_catalyst) = {
            let Some(worker) = self.symbols.get_mut(symbol) else {
                return;
            };
            if worker.halted {
                return;
            }
            let snap = worker.tape.snapshot(as_of, |w| match w {
                WindowKind::OneSec => sector_w1s,
                WindowKind::TenSec => sector_w10s,
                WindowKind::SixtySec => sector_w60s,
                WindowKind::FiveMin => sector_w5m,
            });
            let fresh_cat = worker.active_catalyst.as_ref().is_some_and(|c| {
                !c.retracted
                    && (as_of - c.created_at).num_seconds()
                        <= worker.detector.config().max_news_age_secs
            });
            let det = worker
                .detector
                .evaluate(worker.active_catalyst.as_ref(), &snap);
            (snap, det, fresh_cat)
        };

        if let Some(sig) = detection {
            out.detections.push(sig);
        }
        if let Some(shadow) = self
            .shadow
            .check_unexplained_price_shock(has_fresh_catalyst, &snapshot)
        {
            self.recorded_shadows.push(shadow.clone());
            out.shadow_signals.push(shadow);
        }
    }
}

/// Output channels emitted by the async `ScannerRuntime`.
pub struct ScannerChannels {
    /// Dedicated high-priority bypass channel directly to `account`, NEVER blocked behind analysis.
    pub fast_path_rx: mpsc::Receiver<FastPathEvent>,
    /// Actionable `guidance_continuation_v1` detections for `decision`.
    pub detection_rx: mpsc::Receiver<DetectionSignal>,
    /// Observation-only shadow signals for telemetry/audit.
    pub shadow_rx: mpsc::Receiver<ShadowSignal>,
    /// Baseline invalidation notices from corporate actions.
    pub invalidation_rx: mpsc::Receiver<BaselineInvalidation>,
}

/// Async scanner runtime separating ingress fast-path evaluation from per-symbol analysis so
/// halts, LULD violations, feed gaps, and adverse open position moves reach `account` immediately
/// even if the analysis queue is saturated or slow.
pub struct ScannerRuntime {
    fast_path: Arc<RwLock<FastPathMonitor>>,
    scanner: Arc<tokio::sync::Mutex<MarketScanner>>,
}

impl ScannerRuntime {
    pub fn new(config: ScannerConfig) -> Self {
        let fast_path = Arc::new(RwLock::new(FastPathMonitor::new(
            config.fast_path_limits.clone(),
        )));
        let scanner = Arc::new(tokio::sync::Mutex::new(MarketScanner::new(config)));
        Self { fast_path, scanner }
    }

    pub async fn track_open_position(&self, pos: TrackedPosition) {
        if let Ok(mut fp) = self.fast_path.write() {
            fp.track_position(pos.clone());
        }
        self.scanner.lock().await.track_open_position(pos);
    }

    pub async fn untrack_open_position(&self, symbol: &str) {
        if let Ok(mut fp) = self.fast_path.write() {
            fp.untrack_position(symbol);
        }
        self.scanner.lock().await.untrack_open_position(symbol);
    }

    pub fn scanner(&self) -> Arc<tokio::sync::Mutex<MarketScanner>> {
        Arc::clone(&self.scanner)
    }

    /// Spawns the ingress router + analysis worker. Fast-path events are dispatched on `fast_path_tx`
    /// synchronously on ingress BEFORE forwarding events onto the bounded analysis queue!
    pub fn spawn(
        self,
        mut event_rx: mpsc::Receiver<MarketEvent>,
        analysis_queue_capacity: usize,
        fast_path_capacity: usize,
    ) -> (ScannerChannels, tokio::task::JoinHandle<()>) {
        let (fast_path_tx, fast_path_rx) = mpsc::channel(fast_path_capacity.max(16));
        let (detection_tx, detection_rx) = mpsc::channel(256);
        let (shadow_tx, shadow_rx) = mpsc::channel(256);
        let (invalidation_tx, invalidation_rx) = mpsc::channel(64);
        let (analysis_tx, mut analysis_rx) =
            mpsc::channel::<MarketEvent>(analysis_queue_capacity.max(16));

        let scanner_for_worker = Arc::clone(&self.scanner);
        let analysis_task = tokio::spawn(async move {
            while let Some(ev) = analysis_rx.recv().await {
                let output = {
                    let mut guard = scanner_for_worker.lock().await;
                    guard.process_event(&ev)
                };
                for det in output.detections {
                    if detection_tx.send(det).await.is_err() {
                        break;
                    }
                }
                for sh in output.shadow_signals {
                    let _ = shadow_tx.try_send(sh);
                }
                for inv in output.baseline_invalidations {
                    let _ = invalidation_tx.try_send(inv);
                }
            }
        });

        let fast_path = Arc::clone(&self.fast_path);
        let ingress_task = tokio::spawn(async move {
            while let Some(ev) = event_rx.recv().await {
                // 1. Fast-path bypass ALWAYS executes immediately on ingress
                let fp_events = match fast_path.write() {
                    Ok(mut fp) => fp.inspect(&ev),
                    Err(_) => Vec::new(),
                };
                for fp_ev in fp_events {
                    if fast_path_tx.try_send(fp_ev.clone()).is_err() {
                        // Fall back to async send on dedicated fast-path channel (never blocks on analysis)
                        if fast_path_tx.send(fp_ev).await.is_err() {
                            warn!("fast-path receiver dropped");
                            break;
                        }
                    }
                }

                // 2. Forward to analysis queue without letting slow analysis block fast-path ingress
                if analysis_tx.try_send(ev).is_err() {
                    debug!("analysis queue full; dropping stale event from slow analysis path while preserving fast-path");
                }
            }
            drop(analysis_tx);
            let _ = analysis_task.await;
        });

        (
            ScannerChannels {
                fast_path_rx,
                detection_rx,
                shadow_rx,
                invalidation_rx,
            },
            ingress_task,
        )
    }
}
