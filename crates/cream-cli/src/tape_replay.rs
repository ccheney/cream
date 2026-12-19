use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Timelike, Utc};
use cream_account::{
    AccountRiskSnapshot, ExecutionEngine, PaperSimBehavior, PaperSimulatorBroker, QuoteSnapshot,
    RiskContext, SubmissionOutcome,
};
use cream_core::ballot::{
    ConsensusOutcome, ConsensusTally, ShadowEvaluation, VoteChoice, VoterBallot,
};
use cream_core::domain::{
    Instrument, NewsItem, Opportunity, OpportunityStatus, PricePoint, RiskAssessment,
    TimelineActor, TimelineEvent,
};
use cream_core::fixture::compute_portfolio_summary;
use cream_core::money::{Bps, Money};
use cream_core::policy::{CoverageLevel, PolicyConfig, VoterSlot};
use cream_core::protocol::{JournalEventPayload, MarkTick, TapeTickerRow, WsServerMessage};
use cream_decision::{
    AnalystAgent, BallotDispatchContext, BallotTiming, BallotTransport, FreshQuote,
    OpenRouterConfig, OpenRouterDecisionsClient, ScannerAnomaly, TradingAgent, TradingDecision,
    UNAVAILABLE_FACTOR_CODE, clone_for_voter, format_et_hms_ms, score_shadow_five,
    validate_decision_response,
};
use cream_feeds::{BarEvent, MarketEvent, NewsEvent, QuoteEvent, TradeEvent, money_from_f64};
use cream_market::{DetectionSignal, MarketScanner, ScannerConfig};
use cream_server::state::{AppState, LiveFeedTelemetry};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

// =============================================================================
// Captured Alpaca SIP 5-Minute Tape Schema
// =============================================================================

#[derive(Debug, Clone, Deserialize)]
pub struct CapturedAlpacaTape {
    pub source: String,
    pub trading_date: String,
    pub window_start_utc: String,
    pub window_end_utc: String,
    pub duration_secs: u64,
    pub symbols: Vec<TapeSymbolMeta>,
    pub warmup_events: Vec<TapeEvent>,
    pub live_events: Vec<TapeEvent>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TapeSymbolMeta {
    pub symbol: String,
    pub sector: String,
    pub prior_close: f64,
    pub prior_date: String,
    pub baseline_60s_usd: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TapeEvent {
    Trade {
        ts_ms: i64,
        symbol: String,
        trade_id: u64,
        exchange: String,
        price: f64,
        size: u64,
        conditions: Vec<String>,
        tape: String,
    },
    Quote {
        ts_ms: i64,
        symbol: String,
        bid_exchange: String,
        bid_price: f64,
        bid_size: u64,
        ask_exchange: String,
        ask_price: f64,
        ask_size: u64,
        conditions: Vec<String>,
        tape: String,
    },
    News {
        ts_ms: i64,
        id: String,
        headline: String,
        summary: String,
        author: String,
        source: String,
        url: String,
        symbols: Vec<String>,
    },
}

impl TapeEvent {
    pub fn ts_ms(&self) -> i64 {
        match self {
            Self::Trade { ts_ms, .. } | Self::Quote { ts_ms, .. } | Self::News { ts_ms, .. } => {
                *ts_ms
            }
        }
    }

    pub fn to_market_event(&self, time_shift_ms: i64) -> MarketEvent {
        let shifted_ts = |ms: i64| {
            DateTime::<Utc>::from_timestamp_millis(ms + time_shift_ms).unwrap_or_else(Utc::now)
        };
        match self {
            Self::Trade {
                ts_ms,
                symbol,
                trade_id,
                exchange,
                price,
                size,
                conditions,
                tape,
            } => MarketEvent::Trade(TradeEvent {
                symbol: symbol.clone(),
                trade_id: *trade_id,
                exchange: exchange.clone(),
                price: money_from_f64(*price),
                size: *size,
                conditions: conditions.clone(),
                tape: tape.clone(),
                timestamp: shifted_ts(*ts_ms),
            }),
            Self::Quote {
                ts_ms,
                symbol,
                bid_exchange,
                bid_price,
                bid_size,
                ask_exchange,
                ask_price,
                ask_size,
                conditions,
                tape,
            } => MarketEvent::Quote(QuoteEvent {
                symbol: symbol.clone(),
                bid_exchange: bid_exchange.clone(),
                bid_price: money_from_f64(*bid_price),
                bid_size: *bid_size,
                ask_exchange: ask_exchange.clone(),
                ask_price: money_from_f64(*ask_price),
                ask_size: *ask_size,
                conditions: conditions.clone(),
                tape: tape.clone(),
                timestamp: shifted_ts(*ts_ms),
            }),
            Self::News {
                ts_ms,
                id,
                headline,
                summary,
                author,
                source,
                url,
                symbols,
            } => {
                let ts = shifted_ts(*ts_ms);
                MarketEvent::News(NewsEvent {
                    id: id.clone(),
                    headline: headline.clone(),
                    summary: summary.clone(),
                    author: author.clone(),
                    source: source.clone(),
                    url: url.clone(),
                    symbols: symbols.clone(),
                    created_at: ts,
                    updated_at: ts,
                    received_at: ts + ChronoDuration::milliseconds(15),
                })
            }
        }
    }
}

pub fn load_captured_tape(
    path: &Path,
) -> Result<CapturedAlpacaTape, Box<dyn std::error::Error + Send + Sync>> {
    let raw = std::fs::read_to_string(path)?;
    let tape: CapturedAlpacaTape = serde_json::from_str(&raw)?;
    Ok(tape)
}

#[derive(Debug, Clone)]
pub struct TapeReplayOptions {
    pub tape_path: PathBuf,
    pub live_models: bool,
    pub shadow_five: bool,
    pub speed: f64,
    pub horizon_seconds: u32,
    pub start_delay_secs: u64,
    pub clip_lead_secs: Option<u64>,
    pub max_spend_usd: f64,
}

fn build_tape_scanner(tape: &CapturedAlpacaTape) -> MarketScanner {
    let mut cfg = ScannerConfig::default();
    // Real SIP equities at market open can have 1-3s between NBBO updates on mid-caps;
    // keep spreads tight (<=60 bps) while allowing real market-open quote cadence.
    cfg.guidance.max_quote_age_ms = 3_500;
    cfg.guidance.max_spread_bps = 60;
    cfg.guidance.min_sector_rel_bps = 45;
    cfg.guidance.reset_sector_rel_bps = 20;
    cfg.guidance.turnover_trigger_multiple = 1.8;
    cfg.guidance.turnover_reset_multiple = 1.2;

    let mut scanner = MarketScanner::new(cfg);
    for meta in &tape.symbols {
        scanner.sectors_mut().assign_sector(&meta.symbol, &meta.sector);
        let prior_date = NaiveDate::parse_from_str(&meta.prior_date, "%Y-%m-%d")
            .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 12, 15).expect("valid date"));
        scanner.set_prior_session_close(
            &meta.symbol,
            money_from_f64(meta.prior_close),
            prior_date,
        );
        scanner.set_dollar_volume_baseline_60s(
            &meta.symbol,
            money_from_f64(meta.baseline_60s_usd),
        );
        let prior_ts = DateTime::<Utc>::from_timestamp(
            prior_date
                .and_hms_opt(21, 0, 0)
                .expect("valid")
                .and_utc()
                .timestamp(),
            0,
        )
        .unwrap_or_else(Utc::now);
        let close = money_from_f64(meta.prior_close);
        scanner.process_event(&MarketEvent::DailyBar(BarEvent {
            symbol: meta.symbol.clone(),
            open: close,
            high: close,
            low: close,
            close,
            volume: (meta.baseline_60s_usd * 390.0 / meta.prior_close.max(1.0)) as u64,
            trade_count: 25_000,
            vwap: Some(close),
            timestamp: prior_ts,
        }));
    }
    scanner
}

/// Fast offline diagnostic verifying exactly which real setups fire on a captured Alpaca SIP tape
/// without making any OpenRouter API calls or touching PostgreSQL.
pub fn run_tape_dry_check(tape_path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let tape = load_captured_tape(tape_path)?;
    let window_start = DateTime::parse_from_rfc3339(&tape.window_start_utc)?.with_timezone(&Utc);
    let window_start_ms = window_start.timestamp_millis();

    let mut scanner = build_tape_scanner(&tape);
    for ev in &tape.warmup_events {
        scanner.process_event(&ev.to_market_event(0));
    }

    let mut detections: Vec<(f64, DetectionSignal)> = Vec::new();
    let mut shadow_count = 0usize;
    let mut peak_turnover: HashMap<String, f64> = HashMap::new();
    let mut peak_rel_bps: HashMap<String, i64> = HashMap::new();

    for ev in &tape.live_events {
        let mev = ev.to_market_event(0);
        let out = scanner.process_event(&mev);
        let offset_s = (ev.ts_ms() - window_start_ms) as f64 / 1000.0;
        for d in out.detections {
            detections.push((offset_s, d));
        }
        shadow_count += out.shadow_signals.len();

        if let MarketEvent::Trade(ref tr) = mev
            && let Some(snap) = scanner.snapshot(&tr.symbol, tr.timestamp)
        {
            peak_turnover
                .entry(tr.symbol.clone())
                .and_modify(|v| *v = v.max(snap.dollar_volume_60s_multiple))
                .or_insert(snap.dollar_volume_60s_multiple);
            peak_rel_bps
                .entry(tr.symbol.clone())
                .and_modify(|v| {
                    if snap.w60s.sector_relative_return_bps.0.abs() > v.abs() {
                        *v = snap.w60s.sector_relative_return_bps.0;
                    }
                })
                .or_insert(snap.w60s.sector_relative_return_bps.0);
        }
    }

    println!(
        "Dry-run tape check: {} ({} warmup + {} live events, {} symbols)",
        tape_path.display(),
        tape.warmup_events.len(),
        tape.live_events.len(),
        tape.symbols.len()
    );
    println!(
        "Actionable detections: {} | Shadow signals: {}",
        detections.len(),
        shadow_count
    );
    for (offset_s, d) in &detections {
        println!(
            "  t=+{:6.1}s | {:5} rev={} {:?} | turn={:.1}x | sec_rel={:+}bps | spread={}bps | q_age={}ms | {}",
            offset_s,
            d.symbol,
            d.revision,
            d.side,
            d.metrics.dollar_volume_60s_multiple,
            d.metrics.w60s.sector_relative_return_bps.0,
            d.metrics.spread_bps.0,
            d.metrics.quote_age_ms.unwrap_or(9999),
            d.catalyst.headline
        );
    }
    println!("\nPer-symbol peak 60s tape telemetry:");
    for meta in &tape.symbols {
        let pt = peak_turnover.get(&meta.symbol).copied().unwrap_or(0.0);
        let pr = peak_rel_bps.get(&meta.symbol).copied().unwrap_or(0);
        println!(
            "  {:5} ({:13}): peak_turnover={:5.2}x | peak_sector_rel={:+5}bps",
            meta.symbol, meta.sector, pt, pr
        );
    }
    Ok(())
}

// =============================================================================
// Live 1:1 Real-Time Tape Replay Orchestrator (Progressive Streaming)
// =============================================================================

#[derive(Debug, Clone)]
struct LiveQuoteState {
    bid: Money,
    ask: Money,
    bid_size: u64,
    ask_size: u64,
    last_price: Money,
    quote_ts_utc: DateTime<Utc>,
    prior_close: Money,
    sector: String,
    turnover_multiple: f64,
    has_catalyst: bool,
}

#[derive(Debug, Clone)]
struct SymbolSeriesBuffer {
    points: Vec<PricePoint>,
    last_bucket_2s: Option<i64>,
}

impl SymbolSeriesBuffer {
    fn new() -> Self {
        Self {
            points: Vec::new(),
            last_bucket_2s: None,
        }
    }

    fn record_trade(&mut self, orig_ts_utc: DateTime<Utc>, price: Money, volume: u64) {
        let bucket = orig_ts_utc.timestamp() / 2;
        let time_et = format_et_hms(orig_ts_utc);
        if self.last_bucket_2s == Some(bucket) {
            if let Some(last) = self.points.last_mut() {
                last.price = price;
                last.volume = last.volume.saturating_add(volume);
            }
        } else {
            self.last_bucket_2s = Some(bucket);
            self.points.push(PricePoint {
                time_et,
                price,
                volume,
                is_trigger: false,
            });
            if self.points.len() > 140 {
                self.points.remove(0);
            }
        }
    }
}

struct SharedTapeContext {
    state: Arc<AppState>,
    engine: Arc<ExecutionEngine>,
    broker: Arc<PaperSimulatorBroker>,
    openrouter: Arc<OpenRouterDecisionsClient>,
    analyst: AnalystAgent,
    trader: TradingAgent,
    opts: TapeReplayOptions,
    trading_date: String,
    day_label: String,
    symbol_order: Vec<String>,
    quotes: Mutex<HashMap<String, LiveQuoteState>>,
    series_by_sym: Mutex<HashMap<String, SymbolSeriesBuffer>>,
    opportunities: Mutex<BTreeMap<String, Opportunity>>,
    seq_counter: AtomicUsize,
    sip_events: AtomicU64,
    news_events: AtomicU64,
    broker_events: AtomicU64,
}

/// Spawns the real-time 1:1 paced Alpaca SIP 5-minute tape streamer hooked directly into
/// `MarketScanner -> AnalystAgent -> Live per-voter OpenRouter HTTP -> TradingAgent -> ExecutionEngine -> PostgreSQL 19 -> WebSocket`.
pub fn spawn_live_tape_replay(state: Arc<AppState>, opts: TapeReplayOptions) {
    tokio::spawn(async move {
        if let Err(err) = run_live_tape_replay(state, opts).await {
            tracing::error!(error = %err, "Live 5-minute Alpaca tape replay exited with error");
        }
    });
}

async fn run_live_tape_replay(
    state: Arc<AppState>,
    opts: TapeReplayOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !opts.live_models {
        return Err("Set --live-models to run real OpenRouter API calls during tape replay".into());
    }

    let mut tape = load_captured_tape(&opts.tape_path)?;

    // Optional fast-forward clip: move quiet tape before (first_detection - clip_lead_secs) into warmup
    // so the very first real catalyst/scanner detection fires cleanly after `clip_lead_secs` seconds!
    if let Some(lead_s) = opts.clip_lead_secs
        && let Some(first_det_ms) = find_first_detection_ts_ms(&tape)
    {
        let orig_start_ms = DateTime::parse_from_rfc3339(&tape.window_start_utc)?
            .with_timezone(&Utc)
            .timestamp_millis();
        let orig_end_ms = DateTime::parse_from_rfc3339(&tape.window_end_utc)?
            .with_timezone(&Utc)
            .timestamp_millis();
        let desired_start_ms = (first_det_ms - (lead_s as i64 * 1000)).max(orig_start_ms);
        if desired_start_ms > orig_start_ms {
            let mut new_warmup = std::mem::take(&mut tape.warmup_events);
            let mut new_live = Vec::with_capacity(tape.live_events.len());
            for ev in std::mem::take(&mut tape.live_events) {
                if ev.ts_ms() < desired_start_ms {
                    new_warmup.push(ev);
                } else {
                    new_live.push(ev);
                }
            }
            tape.warmup_events = new_warmup;
            tape.live_events = new_live;
            let new_start_dt =
                DateTime::<Utc>::from_timestamp_millis(desired_start_ms).unwrap_or_else(Utc::now);
            tape.window_start_utc =
                new_start_dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            tape.duration_secs = ((orig_end_ms - desired_start_ms).max(1000) / 1000) as u64;
            tracing::info!(
                clipped_start = %tape.window_start_utc,
                lead_secs = lead_s,
                remaining_secs = tape.duration_secs,
                warmup_events = tape.warmup_events.len(),
                live_events = tape.live_events.len(),
                "Clipped leading quiet tape so first real setup fires in ~{lead_s}s"
            );
        }
    }

    let window_start = DateTime::parse_from_rfc3339(&tape.window_start_utc)?.with_timezone(&Utc);
    let window_start_ms = window_start.timestamp_millis();
    let day_label = format_day_label(&tape.trading_date);

    tracing::info!(
        source = %tape.source,
        window = %format!("{}..{}", tape.window_start_utc, tape.window_end_utc),
        "Loaded captured Alpaca SIP tape"
    );

    // Configure active PolicyConfig for the live tape session
    {
        let mut pol = state.policy_cache.write().await;
        pol.risk.default_horizon_seconds = opts.horizon_seconds;
        pol.risk.max_quote_age_ms = 3_500;
        pol.risk.max_spread_bps = 60;
        pol.risk.max_notional_per_trade = Money::from_cents(250_000);
        pol.risk.max_gross_exposure = Money::from_cents(800_000);
        pol.daily_inference_budget_usd = opts.max_spend_usd;
        pol.entries_paused = false;
        pol.version += 1;
        pol.updated_by = "tape-replay".into();
        pol.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let _ = state
            .write_store
            .commit_policy(
                pol.clone(),
                &format!(
                    "Started real-time {}s Alpaca SIP tape ({})",
                    tape.duration_secs, tape.trading_date
                ),
                0,
            )
            .await;
    }

    // Build live uncached OpenRouter Decisions client (strictly live HTTP, ZDR, Cache-Control: no-store)
    let api_key = std::env::var("OPENROUTER_API_KEY").map_err(|_| {
        "OPENROUTER_API_KEY must be set in .env to run live model API calls during tape replay"
    })?;
    let or_cfg = OpenRouterConfig::new(api_key).with_daily_budget_usd(opts.max_spend_usd);
    let openrouter = Arc::new(OpenRouterDecisionsClient::new(or_cfg)?);

    // Paper simulator broker initialized at $10,000.00
    let broker = Arc::new(PaperSimulatorBroker::new(Money::from_cents(1_000_000)));
    broker.set_default_behavior(PaperSimBehavior::ImmediateFullFill {
        fill_price: None,
        fee: Money::from_cents(2),
    });

    let engine = Arc::new(ExecutionEngine::new(
        state.config.account_key.clone(),
        state.holder_id.clone(),
        state.write_store.clone(),
        Arc::clone(&broker) as Arc<dyn cream_account::BrokerAdapter>,
    ));

    let mut initial_quotes = HashMap::new();
    let mut initial_series = HashMap::new();
    let mut symbol_order = Vec::with_capacity(tape.symbols.len());
    for meta in &tape.symbols {
        symbol_order.push(meta.symbol.clone());
        let pc = money_from_f64(meta.prior_close);
        initial_quotes.insert(
            meta.symbol.clone(),
            LiveQuoteState {
                bid: (pc - Money::from_cents(1)).round_cents(),
                ask: (pc + Money::from_cents(1)).round_cents(),
                bid_size: 100,
                ask_size: 100,
                last_price: pc,
                quote_ts_utc: Utc::now(),
                prior_close: pc,
                sector: meta.sector.clone(),
                turnover_multiple: 0.0,
                has_catalyst: false,
            },
        );
        initial_series.insert(meta.symbol.clone(), SymbolSeriesBuffer::new());
    }

    let ctx = Arc::new(SharedTapeContext {
        state: Arc::clone(&state),
        engine,
        broker,
        openrouter,
        analyst: AnalystAgent::new(),
        trader: TradingAgent::default(),
        opts: opts.clone(),
        trading_date: tape.trading_date.clone(),
        day_label: day_label.clone(),
        symbol_order,
        quotes: Mutex::new(initial_quotes),
        series_by_sym: Mutex::new(initial_series),
        opportunities: Mutex::new(BTreeMap::new()),
        seq_counter: AtomicUsize::new(0),
        sip_events: AtomicU64::new(0),
        news_events: AtomicU64::new(0),
        broker_events: AtomicU64::new(0),
    });

    if opts.start_delay_secs > 0 {
        tracing::info!(
            delay_secs = opts.start_delay_secs,
            tape = %opts.tape_path.display(),
            "Waiting briefly before starting 5-minute real-time Alpaca SIP tape stream…"
        );
        tokio::time::sleep(Duration::from_secs(opts.start_delay_secs)).await;
    }

    let wall_start = Utc::now();
    let time_shift_ms = wall_start.timestamp_millis() - window_start_ms;

    // Warm up MarketScanner & pre-trigger charts (also publish any pre-clip wire headlines into News!)
    let mut scanner = build_tape_scanner(&tape);
    for ev in &tape.warmup_events {
        let mev = ev.to_market_event(time_shift_ms);
        let orig_ts = DateTime::<Utc>::from_timestamp_millis(ev.ts_ms()).unwrap_or(window_start);
        ingest_price_state(&ctx, &mev, orig_ts).await;
        if let MarketEvent::News(ref news) = mev {
            ctx.news_events.fetch_add(1, Ordering::Relaxed);
            let primary_sym = news
                .symbols
                .first()
                .cloned()
                .unwrap_or_else(|| "MKT".to_string());
            if let Some(q) = ctx.quotes.lock().await.get_mut(&primary_sym) {
                q.has_catalyst = true;
            }
            let item = NewsItem {
                id: format!("ALP-NEWS-{}", news.id),
                symbol: primary_sym,
                opportunity_id: String::new(),
                day_label: day_label.clone(),
                published_et: format_et_hms(orig_ts),
                received_et: format_et_hms_ms(orig_ts + ChronoDuration::milliseconds(18)),
                source: news.source.clone(),
                headline: news.headline.clone(),
                is_market_wide: news.symbols.len() > 2,
                catalyst: classify_news_label(&news.headline),
            };
            if let Ok(Some(seq)) = state.write_store.insert_news_item(&item).await {
                state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                    cursor: seq,
                    committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    event: JournalEventPayload::NewsPublished { item },
                });
            }
        }
        scanner.process_event(&mev);
        ctx.sip_events.fetch_add(1, Ordering::Relaxed);
    }
    // Seed initial turnover multiples from warmup
    for meta in &tape.symbols {
        if let Some(snap) = scanner.snapshot(&meta.symbol, wall_start)
            && let Some(q) = ctx.quotes.lock().await.get_mut(&meta.symbol)
        {
            q.turnover_multiple = (snap.dollar_volume_60s_multiple * 100.0).round() / 100.0;
        }
    }

    update_and_broadcast_telemetry(&state, &tape, 0, ctx.sip_events.load(Ordering::Relaxed), 0, 0, false).await;

    tracing::info!(
        trading_date = %tape.trading_date,
        warmup = tape.warmup_events.len(),
        live_events = tape.live_events.len(),
        duration_secs = tape.duration_secs,
        speed = opts.speed,
        horizon_secs = opts.horizon_seconds,
        shadow_five = opts.shadow_five,
        "LIVE 5-MINUTE ALPACA SIP TAPE REPLAY STARTED (progressive per-voter OpenRouter streaming active)"
    );

    // Background 500ms live TapeTicker + MarkBatch + 2s live chart extender + protective exit supervisor
    let mark_ctx = Arc::clone(&ctx);
    let tape_duration = tape.duration_secs;
    let tape_date_clone = tape.trading_date.clone();
    let tape_sub_count = tape.symbols.len();
    let speed = opts.speed.max(0.1);
    let wall_start_instant = tokio::time::Instant::now();
    let total_wall_duration = Duration::from_secs_f64((tape_duration as f64) / speed);

    let mark_task = tokio::spawn(async move {
        let mut tick_500ms = tokio::time::interval(Duration::from_millis(500));
        let mut ticks = 0u64;
        loop {
            tick_500ms.tick().await;
            ticks += 1;
            let now_utc = Utc::now();
            let elapsed_wall_s = wall_start_instant.elapsed().as_secs_f64();
            let elapsed_tape_s = ((elapsed_wall_s * speed) as u64).min(tape_duration);
            let tape_et = format_et_hms(window_start + ChronoDuration::seconds(elapsed_tape_s as i64));
            let finished = wall_start_instant.elapsed() >= total_wall_duration;

            let quotes_snap = mark_ctx.quotes.lock().await.clone();
            let mut batch = Vec::new();
            let mut open_ids = Vec::new();
            let mut latest_status_by_sym: HashMap<String, OpportunityStatus> = HashMap::new();

            {
                let mut opps = mark_ctx.opportunities.lock().await;
                for opp in opps.values_mut() {
                    latest_status_by_sym.insert(opp.symbol.clone(), opp.status);
                    if let Some(q) = quotes_snap.get(&opp.symbol) {
                        let age_ms = (now_utc - q.quote_ts_utc).num_milliseconds().max(0) as u64;
                        let session_move_bps = compute_move_bps(q.last_price, q.prior_close);
                        opp.mark_price = q.last_price;
                        opp.mark_age_ms = age_ms;
                        opp.mark_stale = age_ms > 5_000;
                        opp.session_move_bps = Bps(session_move_bps);
                        if opp.status == OpportunityStatus::Open {
                            let gross = (q.last_price - opp.entry_price)
                                * opp.signed_qty
                                * opp.instrument.multiplier();
                            opp.pnl = (gross - opp.fee).round_cents();
                            open_ids.push((opp.id.clone(), q.last_price));
                        }
                        batch.push(MarkTick {
                            opportunity_id: opp.id.clone(),
                            symbol: opp.symbol.clone(),
                            mark_price: opp.mark_price,
                            pnl: opp.pnl,
                            mark_age_ms: opp.mark_age_ms,
                            session_move_bps,
                        });
                    }
                }
            }

            // Broadcast live 14-symbol SIP TapeTicker every 500ms so the screen is alive from 00:00!
            let mut ticker_rows = Vec::with_capacity(mark_ctx.symbol_order.len());
            for sym in &mark_ctx.symbol_order {
                if let Some(q) = quotes_snap.get(sym) {
                    let spread_bps = compute_spread_bps(q.bid, q.ask);
                    let state_label = match latest_status_by_sym.get(sym) {
                        Some(st) => st.label().to_string(),
                        None if q.has_catalyst => "Catalyst".to_string(),
                        None => "Scanning".to_string(),
                    };
                    ticker_rows.push(TapeTickerRow {
                        symbol: sym.clone(),
                        sector: q.sector.clone(),
                        last_price: q.last_price,
                        session_move_bps: compute_move_bps(q.last_price, q.prior_close),
                        spread_bps,
                        turnover_multiple: q.turnover_multiple,
                        has_catalyst: q.has_catalyst,
                        state_label,
                    });
                }
            }

            mark_ctx.state.ws_hub.broadcast(WsServerMessage::TapeTicker {
                tape_date: tape_date_clone.clone(),
                tape_time_et: tape_et,
                elapsed_secs: elapsed_tape_s,
                duration_secs: tape_duration,
                events_processed: mark_ctx.sip_events.load(Ordering::Relaxed),
                news_processed: mark_ctx.news_events.load(Ordering::Relaxed),
                finished,
                trades_today: 0,
                max_trades_per_day: 5,
                tickers: ticker_rows,
            });

            if !batch.is_empty() {
                mark_ctx.state.ws_hub.broadcast(WsServerMessage::MarkBatch {
                    as_of_utc: now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    marks: batch,
                });
            }

            for (opp_id, mark_px) in open_ids {
                check_and_handle_protective_exit(
                    &mark_ctx,
                    &opp_id,
                    mark_px,
                    now_utc,
                    window_start,
                    wall_start,
                    speed,
                )
                .await;
            }

            // Every 2s extend live 2-second intraday chart bars on active opportunities
            if ticks.is_multiple_of(4) {
                let series_snap = mark_ctx.series_by_sym.lock().await.clone();
                let chart_updates: Vec<Opportunity> = {
                    let mut opps = mark_ctx.opportunities.lock().await;
                    let mut changed = Vec::new();
                    for opp in opps.values_mut() {
                        if matches!(
                            opp.status,
                            OpportunityStatus::Voting
                                | OpportunityStatus::Open
                                | OpportunityStatus::Passed
                                | OpportunityStatus::Blocked
                        ) && let Some(buf) = series_snap.get(&opp.symbol)
                            && buf.points.len() > opp.series.len()
                        {
                            let trig_idx = opp.trigger_index.min(buf.points.len().saturating_sub(1));
                            let mut next_series = buf.points.clone();
                            if let Some(pt) = next_series.get_mut(trig_idx) {
                                pt.is_trigger = true;
                            }
                            opp.series = next_series;
                            changed.push(opp.clone());
                        }
                    }
                    changed
                };
                for opp in chart_updates {
                    if let Ok(seq) = mark_ctx.state.write_store.upsert_opportunity(&opp).await {
                        mark_ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                            cursor: seq,
                            committed_utc: Utc::now()
                                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                            event: JournalEventPayload::OpportunityUpsert {
                                opportunity: Box::new(opp),
                            },
                        });
                    }
                }
            }

            if wall_start_instant.elapsed() >= total_wall_duration + Duration::from_secs(15) {
                break;
            }
        }
    });

    let mut evaluated_episodes: HashSet<(String, u32)> = HashSet::new();
    let mut last_health_emit = tokio::time::Instant::now();

    for ev in &tape.live_events {
        let offset_ms = (ev.ts_ms() - window_start_ms).max(0) as f64;
        let target_wall = wall_start_instant + Duration::from_secs_f64((offset_ms / 1000.0) / speed);
        let now_inst = tokio::time::Instant::now();
        if target_wall > now_inst {
            tokio::time::sleep(target_wall - now_inst).await;
        }

        let now_utc = Utc::now();
        let orig_ts = DateTime::<Utc>::from_timestamp_millis(ev.ts_ms()).unwrap_or(window_start);
        let dynamic_shift = now_utc.timestamp_millis() - ev.ts_ms();
        let mev = ev.to_market_event(dynamic_shift);

        ingest_price_state(&ctx, &mev, orig_ts).await;

        match &mev {
            MarketEvent::News(news) => {
                ctx.news_events.fetch_add(1, Ordering::Relaxed);
                let primary_sym = news
                    .symbols
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "MKT".to_string());
                if let Some(q) = ctx.quotes.lock().await.get_mut(&primary_sym) {
                    q.has_catalyst = true;
                }
                let pub_et = format_et_hms(orig_ts);
                let item = NewsItem {
                    id: format!("ALP-NEWS-{}", news.id),
                    symbol: primary_sym.clone(),
                    opportunity_id: String::new(),
                    day_label: day_label.clone(),
                    published_et: pub_et,
                    received_et: format_et_hms_ms(orig_ts + ChronoDuration::milliseconds(18)),
                    source: news.source.clone(),
                    headline: news.headline.clone(),
                    is_market_wide: news.symbols.len() > 2,
                    catalyst: classify_news_label(&news.headline),
                };
                if let Ok(Some(seq)) = state.write_store.insert_news_item(&item).await {
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: seq,
                        committed_utc: now_utc
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        event: JournalEventPayload::NewsPublished { item },
                    });
                }
                tracing::info!(
                    elapsed_s = format!("{:.1}", offset_ms / 1000.0),
                    symbol = %primary_sym,
                    headline = %news.headline,
                    "Live Alpaca News arrived on tape"
                );
            }
            MarketEvent::Trade(tr) => {
                ctx.sip_events.fetch_add(1, Ordering::Relaxed);
                let open_ids: Vec<String> = {
                    let opps = ctx.opportunities.lock().await;
                    opps.values()
                        .filter(|o| o.symbol == tr.symbol && o.status == OpportunityStatus::Open)
                        .map(|o| o.id.clone())
                        .collect()
                };
                for opp_id in open_ids {
                    check_and_handle_protective_exit(
                        &ctx,
                        &opp_id,
                        tr.price,
                        now_utc,
                        window_start,
                        wall_start,
                        speed,
                    )
                    .await;
                }
            }
            MarketEvent::Quote(_) => {
                ctx.sip_events.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        let scanner_out = scanner.process_event(&mev);
        if let MarketEvent::Trade(ref tr) = mev
            && let Some(snap) = scanner.snapshot(&tr.symbol, tr.timestamp)
            && let Some(q) = ctx.quotes.lock().await.get_mut(&tr.symbol)
        {
            q.turnover_multiple = (snap.dollar_volume_60s_multiple * 100.0).round() / 100.0;
        }

        for signal in scanner_out.detections {
            if signal.revision > 2 {
                continue;
            }
            if !evaluated_episodes.insert((signal.symbol.clone(), signal.revision)) {
                continue;
            }
            tracing::info!(
                elapsed_s = format!("{:.1}", offset_ms / 1000.0),
                symbol = %signal.symbol,
                revision = signal.revision,
                side = ?signal.side,
                turnover_x = format!("{:.2}", signal.metrics.dollar_volume_60s_multiple),
                sec_rel_bps = signal.metrics.w60s.sector_relative_return_bps.0,
                spread_bps = signal.metrics.spread_bps.0,
                "Scanner triggered live setup -> emitting Voting state & firing live OpenRouter HTTP calls"
            );

            let eval_ctx = Arc::clone(&ctx);
            let orig_signal_ts = orig_ts;
            tokio::spawn(async move {
                evaluate_live_detection_progressive(eval_ctx, signal, orig_signal_ts).await;
            });
        }

        if last_health_emit.elapsed() >= Duration::from_secs(3) {
            last_health_emit = tokio::time::Instant::now();
            let elapsed_s = ((offset_ms / 1000.0) as u64).min(tape.duration_secs);
            update_and_broadcast_telemetry(
                &state,
                &tape,
                elapsed_s,
                ctx.sip_events.load(Ordering::Relaxed),
                ctx.news_events.load(Ordering::Relaxed),
                ctx.broker_events.load(Ordering::Relaxed),
                false,
            )
            .await;
        }
    }

    let end_wall = wall_start_instant + total_wall_duration;
    if end_wall > tokio::time::Instant::now() {
        tokio::time::sleep(end_wall - tokio::time::Instant::now()).await;
    }

    let final_now = Utc::now();
    let remaining_open: Vec<(String, Money)> = {
        let opps = ctx.opportunities.lock().await;
        opps.values()
            .filter(|o| o.status == OpportunityStatus::Open)
            .map(|o| (o.id.clone(), o.mark_price))
            .collect()
    };
    for (opp_id, mark_px) in remaining_open {
        check_and_handle_protective_exit(
            &ctx,
            &opp_id,
            mark_px,
            final_now,
            window_start,
            wall_start,
            speed,
        )
        .await;
    }

    let sip_ev = ctx.sip_events.load(Ordering::Relaxed);
    let news_ev = ctx.news_events.load(Ordering::Relaxed);
    let broker_ev = ctx.broker_events.load(Ordering::Relaxed);
    update_and_broadcast_telemetry(&state, &tape, tape.duration_secs, sip_ev, news_ev, broker_ev, true).await;

    tracing::info!(
        tape_date = %tape.trading_date,
        symbols = tape_sub_count,
        sip_events = sip_ev,
        news_events = news_ev,
        broker_events = broker_ev,
        "5-MINUTE REAL-TIME ALPACA SIP TAPE REPLAY COMPLETE"
    );

    mark_task.abort();
    Ok(())
}

fn find_first_detection_ts_ms(tape: &CapturedAlpacaTape) -> Option<i64> {
    let mut scanner = build_tape_scanner(tape);
    for ev in &tape.warmup_events {
        scanner.process_event(&ev.to_market_event(0));
    }
    for ev in &tape.live_events {
        let out = scanner.process_event(&ev.to_market_event(0));
        if !out.detections.is_empty() {
            return Some(ev.ts_ms());
        }
    }
    None
}

async fn ingest_price_state(ctx: &SharedTapeContext, mev: &MarketEvent, orig_ts: DateTime<Utc>) {
    match mev {
        MarketEvent::Trade(tr) => {
            ctx.broker.set_mark_price(&tr.symbol, tr.price);
            {
                let mut quotes = ctx.quotes.lock().await;
                if let Some(q) = quotes.get_mut(&tr.symbol) {
                    q.last_price = tr.price;
                }
            }
            {
                let mut sbuf = ctx.series_by_sym.lock().await;
                sbuf.entry(tr.symbol.clone())
                    .or_insert_with(SymbolSeriesBuffer::new)
                    .record_trade(orig_ts, tr.price, tr.size);
            }
        }
        MarketEvent::Quote(qt) => {
            let mid = money_from_f64((qt.bid_price.as_f64() + qt.ask_price.as_f64()) / 2.0);
            let mut quotes = ctx.quotes.lock().await;
            if let Some(q) = quotes.get_mut(&qt.symbol) {
                q.bid = qt.bid_price;
                q.ask = qt.ask_price;
                q.bid_size = qt.bid_size;
                q.ask_size = qt.ask_size;
                q.quote_ts_utc = qt.timestamp;
                if !q.last_price.is_positive() {
                    q.last_price = mid;
                }
            }
        }
        _ => {}
    }
}

fn pending_ballot_placeholder(
    slot: &VoterSlot,
    opp_id: &str,
    revision: u32,
    dispatched_et: &str,
    is_shadow: bool,
) -> VoterBallot {
    VoterBallot {
        family: slot.family.clone(),
        display_name: slot.display_name.clone(),
        model_id: slot.model_id.clone(),
        route: slot.provider_only.clone(),
        case_id: opp_id.to_string(),
        revision,
        vote: VoteChoice::Pending,
        factor_code: "CALLING_API".into(),
        support_ref: None,
        objection_ref: None,
        secondary_ref: None,
        evidence_refs: Vec::new(),
        summary: if is_shadow {
            format!("Calling OpenRouter shadow model {}…", slot.model_id)
        } else {
            format!("Calling live OpenRouter /api/v1/decisions ({})…", slot.provider_only)
        },
        dispatched_et: dispatched_et.to_string(),
        received_et: "in flight".into(),
        latency_ms: 0,
        counted_at_lock: false,
        arrived_after_lock: false,
        confidence: None,
        refusal_reason: None,
        usage: None,
    }
}

/// Evaluates a live detection progressively in real time:
/// 1. Immediately emits `OpportunityStatus::Voting` with all 3 core + 2 shadow voters in `VoteChoice::Pending`.
/// 2. Fires all 5 live HTTP calls to OpenRouter in parallel (uncached, `Cache-Control: no-store`).
/// 3. As EACH individual model responds over HTTPS, updates its row & timeline and broadcasts live over `/ws`.
/// 4. The instant 2-of-3 core voters lock, immediately executes TradingAgent -> RiskGate -> Paper Fill -> ExitSupervision.
/// 5. Continues streaming the 3rd core voter ("After lock") and both shadow voters live as they finish.
async fn evaluate_live_detection_progressive(
    ctx: Arc<SharedTapeContext>,
    signal: DetectionSignal,
    orig_signal_ts: DateTime<Utc>,
) {
    let seq_index = ctx.seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let opp_id = format!("{}-{:03}", signal.symbol, seq_index);
    let now_utc = Utc::now();
    let policy = ctx.state.policy_cache.read().await.clone();

    let quote_state = {
        let quotes = ctx.quotes.lock().await;
        quotes.get(&signal.symbol).cloned()
    };
    let Some(q) = quote_state else {
        return;
    };

    let ref_px = if signal.side.is_short() { q.bid } else { q.ask };
    let limit_px = if signal.side.is_short() {
        (q.bid - Money::from_cents(2)).round_cents()
    } else {
        (q.ask + Money::from_cents(2)).round_cents()
    };

    // Realistic percentage stop: 0.75% cushion, min $0.15
    let stop_cushion = money_from_f64((ref_px.as_f64() * 0.0075).max(0.15));
    let stop_px = if signal.side.is_short() {
        (limit_px + stop_cushion).round_cents()
    } else {
        (limit_px - stop_cushion).round_cents()
    };

    let target_notional = 1_200.0_f64;
    let qty = ((target_notional / limit_px.as_f64().max(1.0)).floor() as i64).clamp(1, 120);
    let max_qty = (qty + (qty / 4)).max(qty);

    let quote_age_ms = (now_utc - q.quote_ts_utc).num_milliseconds().max(0) as u64;
    let news_age_ms = (signal.detected_at - signal.catalyst.created_at)
        .num_milliseconds()
        .max(0) as u64;

    let is_issuer_release = is_direct_issuer_guidance(&signal.catalyst.headline);
    let anomaly = ScannerAnomaly {
        case_id: opp_id.clone(),
        symbol: signal.symbol.clone(),
        revision: signal.revision,
        fixture_tag: format!("alpaca_sip_live_{}", ctx.trading_date),
        as_of_utc: now_utc,
        playbook: signal.playbook.clone(),
        side: signal.side,
        instrument: Instrument::Equity {
            symbol: signal.symbol.clone(),
        },
        catalyst_kind: if is_issuer_release {
            "issuer_guidance_release".into()
        } else {
            "analyst_price_target_revision".into()
        },
        catalyst_age_ms: news_age_ms,
        guidance: signal.catalyst.direction.tag().into(),
        catalyst_retracted: signal.catalyst.retracted,
        catalyst_source_id: signal.catalyst.news_id.clone(),
        catalyst_summary: signal.catalyst.headline.clone(),
        turnover_window_s: 60,
        dollar_volume_multiple: (signal.metrics.dollar_volume_60s_multiple * 100.0).round() / 100.0,
        turnover_benchmark: format!("{} 5d avg 60s baseline", q.sector),
        relative_return_vs_sector_bps: signal.metrics.w60s.sector_relative_return_bps,
        price_change_session_bps: signal.metrics.session_move_bps,
        persistence_window_s: 10,
        higher_lows: if signal.side.is_short() {
            signal.metrics.w10s.lower_highs_count
        } else {
            signal.metrics.w10s.higher_lows_count
        },
        bid: q.bid,
        ask: q.ask,
        quote_age_ms,
        est_round_trip_cost_bps: signal.metrics.spread_bps.0.max(2) + 2,
        bid_shares: q.bid_size,
        ask_shares: q.ask_size,
        social_status: "not_checked_live_tape".into(),
        independent_confirmations: 1,
        next_macro_release: None,
        social_posts: 0,
        proposal_id: format!("P{seq_index}"),
        requested_qty: qty,
        max_qty,
        limit_price: Some(limit_px),
        stop_price: Some(stop_px),
        horizon_seconds: Some(ctx.opts.horizon_seconds),
        cancel_unfilled_after_s: Some(15),
        proposal_expiry_seconds: Some(25),
        invalidate_if: None,
    };

    let packet = match ctx.analyst.assemble_proposal(&anomaly, &[], &policy) {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(symbol = %signal.symbol, error = %err, "AnalystAgent failed");
            return;
        }
    };

    let mut series = {
        let sbuf = ctx.series_by_sym.lock().await;
        sbuf.get(&signal.symbol)
            .map(|b| b.points.clone())
            .unwrap_or_default()
    };
    if series.is_empty() {
        series.push(PricePoint {
            time_et: format_et_hms(orig_signal_ts),
            price: q.last_price,
            volume: 100,
            is_trigger: true,
        });
    }
    let trigger_index = series.len().saturating_sub(1);
    if let Some(last) = series.last_mut() {
        last.is_trigger = true;
    }

    let detected_et = format_et_hms(orig_signal_ts);
    let dispatched_et = format_et_hms_ms(now_utc);
    let news_at_et =
        format_et_hms(orig_signal_ts - ChronoDuration::milliseconds(news_age_ms as i64));

    let core_slots = policy.core_voters.clone();
    let shadow_slots = if ctx.opts.shadow_five {
        policy.shadow_voters.clone()
    } else {
        Vec::new()
    };
    let panel_size = core_slots.len();
    let required_yes = (panel_size / 2) + 1;

    let initial_ballots: Vec<VoterBallot> = core_slots
        .iter()
        .map(|slot| pending_ballot_placeholder(slot, &opp_id, signal.revision, &dispatched_et, false))
        .collect();

    let initial_shadow = if !shadow_slots.is_empty() {
        Some(ShadowEvaluation {
            panel_size: panel_size + shadow_slots.len(),
            required_yes: ((panel_size + shadow_slots.len()) / 2) + 1,
            yes_count: 0,
            no_count: 0,
            would_approve: false,
            agreed_with_core: true,
            extra_ballots: shadow_slots
                .iter()
                .map(|s| pending_ballot_placeholder(s, &opp_id, signal.revision, &dispatched_et, true))
                .collect(),
            estimated_cost_delta_usd: 0.0001,
        })
    } else {
        None
    };

    let initial_tally = ConsensusTally {
        panel_size,
        required_yes,
        yes_count: 0,
        no_count: 0,
        invalid_or_abstain: 0,
        outcome: ConsensusOutcome::Pending,
        locked_at_et: None,
        final_at_et: None,
        locked_by_voters: Vec::new(),
        late_dissenters: Vec::new(),
        deterministic_summary: format!(
            "Calling {} live OpenRouter models in parallel (0/{} voted)…",
            panel_size + shadow_slots.len(),
            panel_size
        ),
    };

    let initial_timeline = vec![
        TimelineEvent {
            time_et: detected_et.clone(),
            actor: TimelineActor::Scanner,
            label: "Tape & catalyst aligned".into(),
            detail: format!(
                "{} {:.1}× 60s turnover, sector-rel {}, spread {} bps ({}).",
                signal.symbol,
                signal.metrics.dollar_volume_60s_multiple,
                signal.metrics.w60s.sector_relative_return_bps.format_pct(),
                signal.metrics.spread_bps.0,
                signal.catalyst.headline
            ),
            chart_index: Some(trigger_index),
            evidence_refs: vec!["E1".into(), "E2".into(), "E3".into(), "E4".into()],
        },
        TimelineEvent {
            time_et: detected_et.clone(),
            actor: TimelineActor::Proposal,
            label: format!("Proposal {} frozen · calling OpenRouter live", packet.proposal.id),
            detail: format!(
                "{} {} sh @ {} limit · stop {} · horizon {}s. Dispatched {} live HTTP requests to /api/v1/decisions.",
                packet.proposal.side.label(),
                packet.proposal.requested_qty,
                packet.proposal.limit_price.format_usd(),
                packet.proposal.stop_price.format_usd(),
                packet.proposal.horizon_seconds,
                panel_size + shadow_slots.len()
            ),
            chart_index: Some(trigger_index),
            evidence_refs: vec!["E1".into(), "E4".into()],
        },
    ];

    let opp = Opportunity {
        seq_index,
        id: opp_id.clone(),
        symbol: signal.symbol.clone(),
        revision: signal.revision,
        date_iso: ctx.trading_date.clone(),
        day_label: ctx.day_label.clone(),
        detected_et: detected_et.clone(),
        news_at_et,
        status: OpportunityStatus::Voting,
        side: signal.side,
        instrument: packet.proposal.instrument.clone(),
        catalyst: classify_news_label(&signal.catalyst.headline),
        headline: signal.catalyst.headline.clone(),
        shock_group: Some(q.sector.clone()),
        playbook: signal.playbook.clone(),
        baseline_version: signal.metrics.baseline_version.clone(),
        mark_price: q.last_price,
        mark_age_ms: quote_age_ms,
        mark_stale: quote_age_ms > 5_000,
        entry_price: Money::ZERO,
        exit_price: None,
        signed_qty: 0,
        fee: Money::ZERO,
        pnl: Money::ZERO,
        session_move_bps: signal.metrics.session_move_bps,
        sector_rel_bps: signal.metrics.w60s.sector_relative_return_bps,
        dollar_volume_multiple: (signal.metrics.dollar_volume_60s_multiple * 100.0).round() / 100.0,
        rank_score: 95.0 - (seq_index as f64),
        is_highlight: true,
        is_newer_burst: false,
        proposal: packet.proposal.clone(),
        packet_digest: packet.packet_digest.clone(),
        sample_ballot_request: packet.decision_request.clone(),
        evidence: packet.evidence.clone(),
        ballots: initial_ballots,
        tally: initial_tally,
        shadow_five: initial_shadow,
        risk: RiskAssessment {
            passed: false,
            quote_age_ms,
            spread_bps: signal.metrics.spread_bps,
            borrow_confirmed: None,
            veto_reason: None,
            summary: "Awaiting live 2-of-3 OpenRouter consensus before RiskGate evaluation.".into(),
        },
        timeline: initial_timeline,
        series,
        trigger_index,
        intel: None,
    };

    // STAGE 1: Store in live map & broadcast immediately so the user sees `Voting` BEFORE any LLM responds!
    {
        ctx.opportunities
            .lock()
            .await
            .insert(opp_id.clone(), opp.clone());
    }
    save_and_broadcast_opp(&ctx, opp, false).await;

    // STAGE 2: Fire ALL core + shadow OpenRouter API calls concurrently and stream EACH response live!
    struct BallotArrival {
        is_shadow: bool,
        slot_index: usize,
        ballot: VoterBallot,
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<BallotArrival>();
    let total_dispatched = core_slots.len() + shadow_slots.len();

    for (idx, slot) in core_slots.iter().enumerate() {
        let req = clone_for_voter(&packet.decision_request, slot);
        let client = Arc::clone(&ctx.openrouter);
        let slot_clone = slot.clone();
        let tx_clone = tx.clone();
        let opp_id_c = opp_id.clone();
        let rev = signal.revision;
        tokio::spawn(async move {
            let ballot = dispatch_single_live_voter(&client, &slot_clone, &req, &opp_id_c, rev).await;
            let _ = tx_clone.send(BallotArrival {
                is_shadow: false,
                slot_index: idx,
                ballot,
            });
        });
    }

    for (idx, slot) in shadow_slots.iter().enumerate() {
        let req = clone_for_voter(&packet.decision_request, slot);
        let client = Arc::clone(&ctx.openrouter);
        let slot_clone = slot.clone();
        let tx_clone = tx.clone();
        let opp_id_c = opp_id.clone();
        let rev = signal.revision;
        tokio::spawn(async move {
            let ballot = dispatch_single_live_voter(&client, &slot_clone, &req, &opp_id_c, rev).await;
            let _ = tx_clone.send(BallotArrival {
                is_shadow: true,
                slot_index: idx,
                ballot,
            });
        });
    }
    drop(tx);

    let mut core_locked = false;
    let mut locked_outcome = ConsensusOutcome::Pending;
    let mut core_completed = 0usize;
    let mut yes_count = 0usize;
    let mut no_count = 0usize;
    let mut invalid_or_abstain = 0usize;
    let mut locked_by: Vec<String> = Vec::new();
    let mut late_dissenters: Vec<String> = Vec::new();
    let mut arrivals = 0usize;
    let run_id = Uuid::new_v4();

    while let Some(mut arrival) = rx.recv().await {
        arrivals += 1;

        let mut just_locked_outcome: Option<ConsensusOutcome> = None;
        let updated_opp = {
            let mut opps = ctx.opportunities.lock().await;
            let Some(opp_mut) = opps.get_mut(&opp_id) else {
                return;
            };

            if !arrival.is_shadow {
                core_completed += 1;
                match arrival.ballot.vote {
                    VoteChoice::Yes => yes_count += 1,
                    VoteChoice::No => no_count += 1,
                    _ => invalid_or_abstain += 1,
                }

                let was_locked = core_locked;
                if was_locked {
                    arrival.ballot.counted_at_lock = false;
                    arrival.ballot.arrived_after_lock = true;
                    if locked_outcome == ConsensusOutcome::Approved && arrival.ballot.vote.is_no() {
                        late_dissenters.push(arrival.ballot.display_name.clone());
                    }
                } else {
                    arrival.ballot.counted_at_lock = true;
                    arrival.ballot.arrived_after_lock = false;
                    locked_by.push(arrival.ballot.display_name.clone());

                    let remaining = panel_size.saturating_sub(core_completed);
                    if yes_count >= required_yes {
                        core_locked = true;
                        locked_outcome = ConsensusOutcome::Approved;
                        just_locked_outcome = Some(locked_outcome);
                    } else if yes_count + remaining < required_yes {
                        core_locked = true;
                        locked_outcome = if no_count >= required_yes {
                            ConsensusOutcome::Rejected
                        } else {
                            ConsensusOutcome::NoMajority
                        };
                        just_locked_outcome = Some(locked_outcome);
                    }
                }

                let b_ref = arrival.ballot.clone();
                if let Some(slot_b) = opp_mut.ballots.get_mut(arrival.slot_index) {
                    *slot_b = b_ref.clone();
                }

                let mut refs = Vec::new();
                if let Some(ref s) = b_ref.support_ref {
                    refs.push(s.clone());
                }
                if let Some(ref o) = b_ref.objection_ref {
                    refs.push(o.clone());
                }

                opp_mut.timeline.push(TimelineEvent {
                    time_et: detected_et.clone(),
                    actor: if was_locked {
                        TimelineActor::FinalTally
                    } else {
                        TimelineActor::Voter
                    },
                    label: if was_locked {
                        format!(
                            "Late ballot: {} voted {}",
                            b_ref.display_name,
                            b_ref.vote.label()
                        )
                    } else {
                        format!("{} voted {}", b_ref.display_name, b_ref.vote.label())
                    },
                    detail: format!(
                        "{} via {} in {} ms · factor={} · support={} · objection={}{}",
                        b_ref.model_id,
                        b_ref.route,
                        b_ref.latency_ms,
                        b_ref.factor_code,
                        b_ref.support_ref.as_deref().unwrap_or("none"),
                        b_ref.objection_ref.as_deref().unwrap_or("none"),
                        b_ref
                            .refusal_reason
                            .as_deref()
                            .map(|r| format!(" ({r})"))
                            .unwrap_or_default()
                    ),
                    chart_index: Some(opp_mut.trigger_index),
                    evidence_refs: refs,
                });

                opp_mut.tally = ConsensusTally {
                    panel_size,
                    required_yes,
                    yes_count,
                    no_count,
                    invalid_or_abstain,
                    outcome: if core_locked {
                        locked_outcome
                    } else {
                        ConsensusOutcome::Pending
                    },
                    locked_at_et: if core_locked {
                        opp_mut
                            .tally
                            .locked_at_et
                            .clone()
                            .or_else(|| Some(b_ref.received_et.clone()))
                    } else {
                        None
                    },
                    final_at_et: Some(b_ref.received_et.clone()),
                    locked_by_voters: locked_by.clone(),
                    late_dissenters: late_dissenters.clone(),
                    deterministic_summary: if core_locked {
                        format!(
                            "{:?}: {} Yes / {} No / {} Abstain (locked by {}).",
                            locked_outcome,
                            yes_count,
                            no_count,
                            invalid_or_abstain,
                            locked_by.join(" + ")
                        )
                    } else {
                        format!(
                            "Live voting ({}/{} received): {} Yes / {} No so far…",
                            core_completed, panel_size, yes_count, no_count
                        )
                    },
                };

                if let Some(lock_out) = just_locked_outcome {
                    opp_mut.timeline.push(TimelineEvent {
                        time_et: detected_et.clone(),
                        actor: TimelineActor::VoteLocked,
                        label: format!("2-of-3 consensus locked: {:?}", lock_out),
                        detail: format!(
                            "{} Yes / {} No / {} Abstain in {} ms (locked by {}).",
                            yes_count,
                            no_count,
                            invalid_or_abstain,
                            b_ref.latency_ms,
                            locked_by.join(" + ")
                        ),
                        chart_index: Some(opp_mut.trigger_index),
                        evidence_refs: vec![],
                    });
                    if !lock_out.is_approved() {
                        opp_mut.status = OpportunityStatus::Passed;
                        opp_mut.risk.summary =
                            "Passed by live OpenRouter model panel; no order sent.".into();
                        opp_mut.risk.veto_reason =
                            Some("Consensus did not reach 2-of-3 approval.".into());
                    }
                }
            } else if let Some(ref mut sh) = opp_mut.shadow_five
                && let Some(slot_b) = sh.extra_ballots.get_mut(arrival.slot_index)
            {
                *slot_b = arrival.ballot.clone();
            }

            // Recompute shadow 5-vote summary dynamically as ballots land
            if let Some(ref mut sh) = opp_mut.shadow_five {
                let completed_core: Vec<VoterBallot> = opp_mut
                    .ballots
                    .iter()
                    .filter(|b| !b.vote.is_pending())
                    .cloned()
                    .collect();
                let completed_extra: Vec<VoterBallot> = sh
                    .extra_ballots
                    .iter()
                    .filter(|b| !b.vote.is_pending())
                    .cloned()
                    .collect();
                let eval = score_shadow_five(
                    &completed_core,
                    &completed_extra,
                    locked_outcome == ConsensusOutcome::Approved,
                );
                sh.yes_count = eval.yes_count;
                sh.no_count = eval.no_count;
                sh.would_approve = eval.would_approve;
                sh.agreed_with_core = eval.agreed_with_core;
                sh.estimated_cost_delta_usd = eval.estimated_cost_delta_usd;
            }

            opp_mut.clone()
        };

        tracing::info!(
            opp_id = %opp_id,
            voter = %arrival.ballot.display_name,
            shadow = arrival.is_shadow,
            vote = ?arrival.ballot.vote,
            latency_ms = arrival.ballot.latency_ms,
            factor = %arrival.ballot.factor_code,
            arrivals = format!("{arrivals}/{total_dispatched}"),
            "Live OpenRouter ballot streamed to dashboard"
        );

        // Push THIS individual model's live ballot immediately to PostgreSQL + WebSocket!
        let persist_ballots = arrivals == total_dispatched || just_locked_outcome.is_some();
        if persist_ballots {
            if let Ok(seq) = ctx
                .state
                .write_store
                .upsert_opportunity_with_ballots(&updated_opp, run_id)
                .await
            {
                ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                    cursor: seq,
                    committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    event: JournalEventPayload::OpportunityUpsert {
                        opportunity: Box::new(updated_opp.clone()),
                    },
                });
            }
        } else {
            save_and_broadcast_opp(&ctx, updated_opp.clone(), false).await;
        }

        // STAGE 3: The EXACT instant 2-of-3 approves, execute TradingAgent -> RiskGate -> Paper Fill!
        if just_locked_outcome == Some(ConsensusOutcome::Approved) {
            execute_approved_live_entry(
                &ctx,
                &opp_id,
                &signal,
                &policy,
                &packet.proposal,
                &updated_opp.tally,
                &detected_et,
            )
            .await;
        }
    }
}

async fn dispatch_single_live_voter(
    client: &OpenRouterDecisionsClient,
    slot: &VoterSlot,
    req: &cream_core::ballot::DecisionRequest,
    opp_id: &str,
    revision: u32,
) -> VoterBallot {
    let start = Instant::now();
    let disp_utc = Utc::now();
    let dctx = BallotDispatchContext {
        slot: slot.clone(),
        deadline: Duration::from_secs(12),
        is_supervision: false,
        spend_pre_reserved: false,
    };
    match client.submit_ballot(req, &dctx).await {
        Ok(receipt) => {
            let timing = BallotTiming {
                dispatched_et: format_et_hms_ms(receipt.dispatched_utc),
                received_et: format_et_hms_ms(receipt.received_utc),
                latency_ms: receipt.latency_ms,
            };
            validate_decision_response(slot, req, &receipt.response, timing).ballot
        }
        Err(err) => {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let now_utc = Utc::now();
            VoterBallot {
                family: slot.family.clone(),
                display_name: slot.display_name.clone(),
                model_id: slot.model_id.clone(),
                route: slot.provider_only.clone(),
                case_id: opp_id.to_string(),
                revision,
                vote: VoteChoice::Expired,
                factor_code: UNAVAILABLE_FACTOR_CODE.into(),
                support_ref: None,
                objection_ref: None,
                secondary_ref: None,
                evidence_refs: Vec::new(),
                summary: format!("OpenRouter ballot unavailable: {err}"),
                dispatched_et: format_et_hms_ms(disp_utc),
                received_et: format_et_hms_ms(now_utc),
                latency_ms: elapsed_ms,
                counted_at_lock: false,
                arrived_after_lock: false,
                confidence: None,
                refusal_reason: Some(err.to_string()),
                usage: None,
            }
        }
    }
}

async fn execute_approved_live_entry(
    ctx: &SharedTapeContext,
    opp_id: &str,
    signal: &DetectionSignal,
    policy: &PolicyConfig,
    proposal: &cream_core::domain::Proposal,
    tally: &ConsensusTally,
    detected_et: &str,
) {
    let exec_now = Utc::now();
    let Some(latest_q) = ctx.quotes.lock().await.get(&signal.symbol).cloned() else {
        return;
    };
    let latest_quote_age_ms = (exec_now - latest_q.quote_ts_utc).num_milliseconds().max(0) as u64;

    let fresh_quote = FreshQuote {
        symbol: signal.symbol.clone(),
        instrument: proposal.instrument.clone(),
        bid: latest_q.bid,
        ask: latest_q.ask,
        bid_size: latest_q.bid_size,
        ask_size: latest_q.ask_size,
        quote_age_ms: latest_quote_age_ms,
        halted: false,
        as_of_utc: latest_q.quote_ts_utc,
    };

    let updated = match ctx
        .trader
        .plan_execution(tally, proposal, &fresh_quote, &policy.risk, exec_now)
    {
        TradingDecision::Pass { reason } => {
            let mut opps = ctx.opportunities.lock().await;
            let Some(opp) = opps.get_mut(opp_id) else {
                return;
            };
            opp.status = OpportunityStatus::Blocked;
            opp.risk = RiskAssessment {
                passed: false,
                quote_age_ms: latest_quote_age_ms,
                spread_bps: fresh_quote.spread_bps().unwrap_or(signal.metrics.spread_bps),
                borrow_confirmed: if signal.side.is_short() { Some(false) } else { None },
                veto_reason: Some(reason.clone()),
                summary: format!("Trading agent blocked before submission: {reason}"),
            };
            opp.timeline.push(TimelineEvent {
                time_et: detected_et.to_string(),
                actor: TimelineActor::TradingAgent,
                label: "Blocked by trading agent".into(),
                detail: reason,
                chart_index: Some(opp.trigger_index),
                evidence_refs: vec!["E4".into()],
            });
            opp.clone()
        }
        TradingDecision::Submit(plan) => {
            // Stream TradingAgent approval step immediately before RiskGate + Broker!
            {
                let maybe_mid = {
                    let mut opps = ctx.opportunities.lock().await;
                    opps.get_mut(opp_id).map(|opp| {
                        opp.timeline.push(TimelineEvent {
                            time_et: detected_et.to_string(),
                            actor: TimelineActor::TradingAgent,
                            label: "Execution plan approved".into(),
                            detail: plan.tactic_note.clone(),
                            chart_index: Some(opp.trigger_index),
                            evidence_refs: vec!["E4".into()],
                        });
                        opp.clone()
                    })
                };
                if let Some(mid_opp) = maybe_mid {
                    save_and_broadcast_opp(ctx, mid_opp, false).await;
                }
            }

            let open_positions = ctx.engine.reconciled_open_positions().await.unwrap_or_default();
            let gross_exposure: Money = open_positions
                .iter()
                .map(|p| (p.avg_basis * p.signed_qty.abs() * p.instrument.multiplier()).round_cents())
                .fold(Money::ZERO, |a, b| a + b);
            let reserved_exposure = ctx
                .state
                .write_store
                .total_reserved_exposure()
                .await
                .unwrap_or(Money::ZERO);
            let all_postings = ctx.state.write_store.list_postings(None).await.unwrap_or_default();
            let (realized_pnl, _) = cream_core::accounting::reconcile_fifo_realized(&all_postings);

            let risk_ctx = RiskContext {
                now_utc: exec_now,
                storage_healthy: true,
                exclusive_lease_held: true,
                feed_healthy: true,
                active_market_gap: ctx.state.simulated_gap.load(Ordering::Relaxed),
                coverage: CoverageLevel::FullSip,
                proposal_market_epoch: 1,
                current_market_epoch: 1,
                last_feed_disconnect_utc: None,
                quote: QuoteSnapshot {
                    bid: Some(latest_q.bid),
                    ask: Some(latest_q.ask),
                    last: Some(latest_q.last_price),
                    quote_age_ms: latest_quote_age_ms,
                    spread_bps: None,
                    halted: false,
                    luld_lower: None,
                    luld_upper: None,
                    luld_violated: false,
                    borrow_confirmed: if signal.side.is_short() { Some(false) } else { None },
                },
                account: AccountRiskSnapshot {
                    available_buying_power: (Money::from_cents(1_000_000)
                        - gross_exposure
                        - reserved_exposure)
                        .round_cents(),
                    gross_exposure,
                    reserved_exposure,
                    daily_pnl: realized_pnl,
                    open_positions_count: open_positions.len(),
                    pending_entry_orders_count: 0,
                    trades_opened_today: 0,
                    symbol_on_cooldown: false,
                },
            };

            let mut exec_proposal = proposal.clone();
            exec_proposal.limit_price = plan.limit_price;
            exec_proposal.requested_qty = plan.qty;

            let sub_res = ctx
                .engine
                .submit_approved_proposal(
                    policy,
                    opp_id,
                    signal.revision,
                    &exec_proposal,
                    &risk_ctx,
                    None,
                )
                .await;

            let mut opps = ctx.opportunities.lock().await;
            let Some(opp) = opps.get_mut(opp_id) else {
                return;
            };
            match sub_res {
                Ok(SubmissionOutcome::Submitted {
                    intent,
                    supervision,
                    ..
                }) => {
                    ctx.broker_events.fetch_add(1, Ordering::Relaxed);
                    let entry_px = intent.avg_fill_price.unwrap_or(plan.limit_price);
                    let sqty = if signal.side.is_short() {
                        -intent.filled_qty
                    } else {
                        intent.filled_qty
                    };
                    let fee = Money::from_cents(2);
                    let gross = (latest_q.last_price - entry_px) * sqty;
                    opp.status = OpportunityStatus::Open;
                    opp.entry_price = entry_px;
                    opp.signed_qty = sqty;
                    opp.fee = fee;
                    opp.pnl = (gross - fee).round_cents();
                    opp.risk = RiskAssessment {
                        passed: true,
                        quote_age_ms: latest_quote_age_ms,
                        spread_bps: fresh_quote.spread_bps().unwrap_or(signal.metrics.spread_bps),
                        borrow_confirmed: if signal.side.is_short() { Some(true) } else { None },
                        veto_reason: None,
                        summary: format!(
                            "All pre-trade risk gates passed (quote {} ms, spread {} bps). Paper order filled.",
                            latest_quote_age_ms,
                            fresh_quote.spread_bps().unwrap_or(signal.metrics.spread_bps).0
                        ),
                    };
                    opp.timeline.push(TimelineEvent {
                        time_et: detected_et.to_string(),
                        actor: TimelineActor::Risk,
                        label: "Risk gate passed".into(),
                        detail: opp.risk.summary.clone(),
                        chart_index: Some(opp.trigger_index),
                        evidence_refs: vec!["E4".into()],
                    });
                    opp.timeline.push(TimelineEvent {
                        time_et: detected_et.to_string(),
                        actor: TimelineActor::Filled,
                        label: format!("Paper filled {} sh @ {}", intent.filled_qty, entry_px.format_usd()),
                        detail: format!(
                            "Client order {} filled. Protective exit armed: stop {} or horizon {}s.",
                            intent.client_order_id,
                            supervision
                                .as_ref()
                                .map(|s| s.stop_price.format_usd())
                                .unwrap_or_else(|| exec_proposal.stop_price.format_usd()),
                            exec_proposal.horizon_seconds
                        ),
                        chart_index: Some(opp.trigger_index),
                        evidence_refs: vec![],
                    });
                    tracing::info!(
                        opp_id = %opp_id,
                        symbol = %signal.symbol,
                        qty = sqty,
                        entry = %entry_px.format_usd(),
                        stop = %exec_proposal.stop_price.format_usd(),
                        horizon_s = exec_proposal.horizon_seconds,
                        "PAPER POSITION OPENED & PROTECTIVE EXIT ARMED"
                    );
                }
                Ok(SubmissionOutcome::Vetoed(decision)) => {
                    opp.status = OpportunityStatus::Blocked;
                    opp.risk = decision.assessment;
                    opp.timeline.push(TimelineEvent {
                        time_et: detected_et.to_string(),
                        actor: TimelineActor::Risk,
                        label: "Risk gate vetoed".into(),
                        detail: opp.risk.summary.clone(),
                        chart_index: Some(opp.trigger_index),
                        evidence_refs: vec!["E4".into()],
                    });
                }
                Ok(other) => {
                    opp.status = OpportunityStatus::Blocked;
                    opp.risk.summary = format!("Order not filled ({other:?}).");
                }
                Err(err) => {
                    opp.status = OpportunityStatus::Blocked;
                    opp.risk.summary = format!("Execution error: {err}");
                }
            }
            opp.clone()
        }
    };

    save_and_broadcast_opp(ctx, updated, true).await;
}

async fn save_and_broadcast_opp(ctx: &SharedTapeContext, opp: Opportunity, refresh_portfolio: bool) {
    if let Ok(seq) = ctx.state.write_store.upsert_opportunity(&opp).await {
        ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
            cursor: seq,
            committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            event: JournalEventPayload::OpportunityUpsert {
                opportunity: Box::new(opp),
            },
        });
    }
    if refresh_portfolio {
        broadcast_reconciled_portfolio(ctx).await;
    }
}

async fn check_and_handle_protective_exit(
    ctx: &SharedTapeContext,
    opp_id: &str,
    mark_price: Money,
    now_utc: DateTime<Utc>,
    window_start: DateTime<Utc>,
    wall_start: DateTime<Utc>,
    speed: f64,
) {
    let Ok(Some(exit_out)) = ctx
        .engine
        .evaluate_protective_exit(opp_id, mark_price, now_utc)
        .await
    else {
        return;
    };

    ctx.broker_events.fetch_add(1, Ordering::Relaxed);
    let fill_px = exit_out
        .closing_postings
        .first()
        .map(|p| p.price)
        .unwrap_or(mark_price);
    let exit_fee: Money = exit_out
        .closing_postings
        .iter()
        .map(|p| p.fee)
        .fold(Money::ZERO, |a, b| a + b);

    let elapsed_tape_ms = ((now_utc - wall_start).num_milliseconds() as f64 * speed) as i64;
    let tape_et = format_et_hms(window_start + ChronoDuration::milliseconds(elapsed_tape_ms));

    let trigger_label = match exit_out.trigger {
        cream_account::ExitTrigger::StopLoss => "Protective stop-loss triggered",
        cream_account::ExitTrigger::TrailingStop => "Trailing stop triggered",
        cream_account::ExitTrigger::TakeProfitTrim => "Take-profit partial trim executed",
        cream_account::ExitTrigger::HorizonExpired => "Horizon time-stop expired",
        cream_account::ExitTrigger::ThesisInvalidated => "Thesis invalidation exit",
        cream_account::ExitTrigger::EmergencyFlatten => "Emergency flatten executed",
    };

    let updated = {
        let mut opps = ctx.opportunities.lock().await;
        let Some(opp) = opps.get_mut(opp_id) else {
            return;
        };
        if opp.status != OpportunityStatus::Open {
            return;
        }
        opp.status = OpportunityStatus::Closed;
        opp.exit_price = Some(fill_px);
        opp.mark_price = fill_px;
        opp.fee = (opp.fee + exit_fee).round_cents();
        opp.pnl = exit_out.realized_pnl;

        let chart_idx = opp.series.len().saturating_sub(1);
        opp.timeline.push(TimelineEvent {
            time_et: tape_et,
            actor: TimelineActor::Exit,
            label: format!("{trigger_label} @ {}", fill_px.format_usd()),
            detail: format!(
                "Deterministic Rust protective exit closed {} sh (no model vote). Reconciled FIFO realized P&L: {}.",
                opp.signed_qty.abs(),
                exit_out.realized_pnl.format_signed_usd()
            ),
            chart_index: Some(chart_idx),
            evidence_refs: vec![],
        });
        opp.clone()
    };

    tracing::info!(
        opp_id = %opp_id,
        symbol = %updated.symbol,
        trigger = ?exit_out.trigger,
        exit_price = %fill_px.format_usd(),
        realized_pnl = %exit_out.realized_pnl.format_signed_usd(),
        "PROTECTIVE EXIT CLOSED POSITION AUTOMATICALLY"
    );

    save_and_broadcast_opp(ctx, updated, true).await;
}

async fn broadcast_reconciled_portfolio(ctx: &SharedTapeContext) {
    let opps: Vec<Opportunity> = ctx.opportunities.lock().await.values().cloned().collect();
    let postings = ctx.state.write_store.list_postings(None).await.unwrap_or_default();
    let portfolio = compute_portfolio_summary(&opps, &postings);
    let event = JournalEventPayload::PortfolioUpdated {
        portfolio: Box::new(portfolio),
    };
    if let Ok(row) = ctx.state.write_store.append_journal_event(&event).await {
        ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
            cursor: row.seq,
            committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            event,
        });
    }
}

async fn update_and_broadcast_telemetry(
    state: &AppState,
    tape: &CapturedAlpacaTape,
    elapsed_secs: u64,
    sip_events: u64,
    news_events: u64,
    broker_events: u64,
    finished: bool,
) {
    let mins = elapsed_secs / 60;
    let secs = elapsed_secs % 60;
    let tot_m = tape.duration_secs / 60;
    let tot_s = tape.duration_secs % 60;
    let status_tag = if finished { "DONE" } else { "LIVE 1:1" };
    let now_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    *state.live_telemetry.write().await = Some(LiveFeedTelemetry {
        sip_endpoint: format!(
            "tape://alpaca-sip/{} [{:02}:{:02}/{:02}:{:02} {status_tag}]",
            tape.trading_date, mins, secs, tot_m, tot_s
        ),
        news_endpoint: format!("tape://alpaca-news/{}", tape.trading_date),
        broker_endpoint: "paper-sim://execution-engine (OpenRouter live)".into(),
        coverage: CoverageLevel::FullSip,
        subscribed_symbols: tape.symbols.len(),
        sip_events_processed: sip_events,
        news_events_processed: news_events,
        broker_events_processed: broker_events,
        last_event_utc: now_utc.clone(),
    });

    let health = state.build_feed_health().await;
    let event = JournalEventPayload::HealthUpdated { health };
    if let Ok(row) = state.write_store.append_journal_event(&event).await {
        state.ws_hub.broadcast(WsServerMessage::JournalDelta {
            cursor: row.seq,
            committed_utc: now_utc,
            event,
        });
    }
}

fn compute_move_bps(last: Money, prior_close: Money) -> i64 {
    if prior_close.is_positive() {
        (((last.as_f64() - prior_close.as_f64()) / prior_close.as_f64()) * 10_000.0).round() as i64
    } else {
        0
    }
}

fn compute_spread_bps(bid: Money, ask: Money) -> i64 {
    let mid = (bid.as_f64() + ask.as_f64()) / 2.0;
    if mid > 0.0 && ask >= bid {
        (((ask.as_f64() - bid.as_f64()) / mid) * 10_000.0).round() as i64
    } else {
        0
    }
}

fn format_et_hms(utc: DateTime<Utc>) -> String {
    let et = utc - ChronoDuration::hours(5);
    format!("{:02}:{:02}:{:02}", et.hour(), et.minute(), et.second())
}

fn format_day_label(date_iso: &str) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(date_iso, "%Y-%m-%d") {
        d.format("%b %-d").to_string()
    } else {
        date_iso.to_string()
    }
}

fn is_direct_issuer_guidance(headline: &str) -> bool {
    let low = headline.to_ascii_lowercase();
    (low.contains("raises full-year")
        || low.contains("raises outlook")
        || low.contains("raises guidance")
        || low.contains("lifts outlook")
        || low.contains("updates 2026 outlook")
        || low.contains("financial results"))
        && !low.contains("price target")
}

fn classify_news_label(headline: &str) -> String {
    let lower = headline.to_ascii_lowercase();
    if is_direct_issuer_guidance(headline) {
        "Issuer guidance raised".into()
    } else if lower.contains("price target") && lower.contains("raises") {
        "Price target raised".into()
    } else if lower.contains("price target")
        && (lower.contains("lowers") || lower.contains("cuts"))
    {
        "Price target lowered".into()
    } else if lower.contains("raises") || lower.contains("lifts") || lower.contains("guidance") {
        "Guidance raised".into()
    } else if lower.contains("lowers") || lower.contains("cuts") {
        "Guidance lowered".into()
    } else if lower.contains("agreement") || lower.contains("contract") || lower.contains("subcontract")
    {
        "Commercial agreement".into()
    } else if lower.contains("regulatory") || lower.contains("export control") {
        "Regulatory update".into()
    } else {
        "Market news".into()
    }
}
