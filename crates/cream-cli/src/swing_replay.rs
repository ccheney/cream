use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use cream_account::{
    AccountRiskSnapshot, ExecutionEngine, ExitTrigger, PaperSimBehavior, PaperSimulatorBroker,
    QuoteSnapshot, RiskContext, SubmissionOutcome,
};
use cream_core::ballot::{
    ConsensusOutcome, ConsensusTally, DecisionRequest, ShadowEvaluation, VoteChoice, VoterBallot,
};
use cream_core::domain::{
    ExternalIntelDossier, Instrument, NewsItem, Opportunity, OpportunityStatus, PricePoint,
    Proposal, RiskAssessment, Side, TimelineActor, TimelineEvent,
};
use cream_core::fixture::compute_portfolio_summary;
use cream_core::money::{Bps, Money};
use cream_core::policy::{CoverageLevel, PolicyConfig, VoterSlot};
use cream_core::protocol::{JournalEventPayload, MarkTick, TapeTickerRow, WsServerMessage};
use cream_core::universe::{CURATED_UNIVERSE, MarketSegment, lookup_ticker};
use cream_decision::{
    AdverseNewsVerdict, BallotDispatchContext, BallotTiming, BallotTransport,
    EnvelopeResearcherClient, FreshQuote, OpenRouterConfig, OpenRouterDecisionsClient,
    ResearcherDecision, SwingCandidateContext, TradingAgent, TradingDecision,
    UNAVAILABLE_FACTOR_CODE, clone_for_voter, format_et_hms_ms, score_shadow_five,
    swing_investment_committee_questions, validate_decision_response,
};
use cream_feeds::{
    AlpacaNewsStream, AlpacaStockStream, ExternalIntelClient, IntelProgressUpdate, IntelRequest,
    MarketEvent, NewsStreamConfig, StockFeedTier, StockStreamConfig, StockSubscription,
    money_from_f64,
};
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
// Captured 30-Day Real Multi-Segment Alpaca Swing Tape Schema
// =============================================================================

#[derive(Debug, Clone, Deserialize)]
pub struct CapturedSwingTape {
    pub source: String,
    pub warmup_dates: Vec<String>,
    pub replay_dates: Vec<String>,
    pub symbols: Vec<SwingSymbolSeries>,
    pub news: Vec<SwingNewsItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SwingSymbolSeries {
    pub symbol: String,
    pub company: String,
    pub segment: MarketSegment,
    pub bars: Vec<DailyBarRec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DailyBarRec {
    pub d: String,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SwingNewsItem {
    pub id: String,
    pub date: String,
    pub created_at: String,
    pub symbol: String,
    pub symbols: Vec<String>,
    pub source: String,
    pub headline: String,
    pub summary: String,
    #[allow(dead_code)]
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct SwingReplayOptions {
    pub tape_path: PathBuf,
    pub secs_per_day: f64,
    pub start_delay_secs: u64,
    pub shadow_five: bool,
    pub max_trades_per_day: usize,
    pub max_spend_usd: f64,
    pub max_candidates_per_day: usize,
}

pub fn load_swing_tape(
    path: &Path,
) -> Result<CapturedSwingTape, Box<dyn std::error::Error + Send + Sync>> {
    let raw = std::fs::read_to_string(path)?;
    let tape: CapturedSwingTape = serde_json::from_str(&raw)?;
    Ok(tape)
}

#[derive(Debug, Clone)]
struct LiveSwingPrice {
    symbol: String,
    #[allow(dead_code)]
    company: String,
    segment: MarketSegment,
    price: Money,
    prev_close: Money,
    rel_vol: f64,
    has_catalyst: bool,
}

struct SwingContext {
    state: Arc<AppState>,
    engine: Arc<ExecutionEngine>,
    broker: Arc<PaperSimulatorBroker>,
    intel_client: Arc<ExternalIntelClient>,
    researcher: Arc<EnvelopeResearcherClient>,
    openrouter_panel: Arc<OpenRouterDecisionsClient>,
    trader: TradingAgent,
    shadow_five: bool,
    opportunities: Mutex<BTreeMap<String, Opportunity>>,
    prices: Mutex<HashMap<String, LiveSwingPrice>>,
    /// Tracks last trading day index a symbol was traded/evaluated to enforce multi-day cooldowns.
    last_symbol_day: Mutex<HashMap<String, usize>>,
    /// Tracks number of positions opened on each trading day (`0..=max_new_trades_per_day`).
    trades_by_day: Mutex<HashMap<String, usize>>,
    /// Tracks realized P&L already locked on partial Target-1 trims so open runner marks preserve total P&L.
    realized_pnl_by_opp: Mutex<HashMap<String, Money>>,
    seq_counter: AtomicUsize,
    events_processed: AtomicU64,
    news_processed: AtomicU64,
    broker_events: AtomicU64,
}

/// Spawns the compressed 30-trading-day real 6-segment Alpaca swing replay (~3 min)
/// with REAL live external intel (Grok X.com, Kalshi, Polymarket, FINRA, FRED, OpenAlex/S2),
/// REAL Tier 1 Researcher LLM (`anthropic/claude-sonnet-5.5`), and REAL Tier 2 OpenRouter 3+2 voting!
pub fn spawn_swing_replay(state: Arc<AppState>, opts: SwingReplayOptions) {
    tokio::spawn(async move {
        if let Err(err) = run_swing_replay(state, opts).await {
            tracing::error!(error = %err, "30-day compressed swing replay exited with error");
        }
    });
}

async fn run_swing_replay(
    state: Arc<AppState>,
    opts: SwingReplayOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let tape = load_swing_tape(&opts.tape_path)?;

    // Commit swing policy atomically
    let policy = {
        let mut pol = PolicyConfig::swing_banger_default();
        pol.mode = state.config.mode;
        pol.risk.max_new_trades_per_day = opts.max_trades_per_day;
        pol.daily_inference_budget_usd = opts.max_spend_usd;
        pol.version = state.policy_cache.read().await.version + 1;
        pol.updated_by = "swing-replay".into();
        pol.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let _ = state
            .write_store
            .commit_policy(
                pol.clone(),
                &format!(
                    "Started 30-day 6-segment swing replay (0-{} trades/day, researcher={})",
                    pol.risk.max_new_trades_per_day, pol.researcher_model
                ),
                0,
            )
            .await;
        *state.policy_cache.write().await = pol.clone();
        pol
    };

    let api_key = std::env::var("OPENROUTER_API_KEY").map_err(|_| {
        "OPENROUTER_API_KEY must be set in .env for Tier 1 Researcher LLM + Tier 2 Decision Panel"
    })?;
    let or_cfg = OpenRouterConfig::new(api_key).with_daily_budget_usd(opts.max_spend_usd);
    let openrouter_panel = Arc::new(OpenRouterDecisionsClient::new(or_cfg)?);
    let researcher = Arc::new(EnvelopeResearcherClient::from_env()?);
    let intel_client = Arc::new(ExternalIntelClient::from_env());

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

    // Build quick lookup: symbol -> (series, date->bar_idx)
    let mut bar_index_by_sym: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut series_by_sym: HashMap<String, SwingSymbolSeries> = HashMap::new();
    let mut initial_prices: HashMap<String, LiveSwingPrice> = HashMap::new();

    for entry in &tape.symbols {
        let mut idx_map = HashMap::new();
        for (i, b) in entry.bars.iter().enumerate() {
            idx_map.insert(b.d.clone(), i);
        }
        bar_index_by_sym.insert(entry.symbol.clone(), idx_map);
        series_by_sym.insert(entry.symbol.clone(), entry.clone());

        // Seed initial price from last warmup bar
        let last_warm = tape
            .warmup_dates
            .last()
            .and_then(|wd| entry.bars.iter().find(|b| &b.d == wd))
            .or_else(|| entry.bars.first());
        if let Some(b) = last_warm {
            let px = money_from_f64(b.c);
            broker.set_mark_price(&entry.symbol, px);
            initial_prices.insert(
                entry.symbol.clone(),
                LiveSwingPrice {
                    symbol: entry.symbol.clone(),
                    company: entry.company.clone(),
                    segment: entry.segment,
                    price: px,
                    prev_close: px,
                    rel_vol: 1.0,
                    has_catalyst: false,
                },
            );
        }
    }

    // Group real Alpaca news by replay trading day
    let mut news_by_day: HashMap<String, Vec<SwingNewsItem>> = HashMap::new();
    for item in &tape.news {
        news_by_day
            .entry(item.date.clone())
            .or_default()
            .push(item.clone());
    }

    let ctx = Arc::new(SwingContext {
        state: Arc::clone(&state),
        engine,
        broker,
        intel_client,
        researcher,
        openrouter_panel,
        trader: TradingAgent::default(),
        shadow_five: opts.shadow_five,
        opportunities: Mutex::new(BTreeMap::new()),
        prices: Mutex::new(initial_prices),
        last_symbol_day: Mutex::new(HashMap::new()),
        trades_by_day: Mutex::new(HashMap::new()),
        realized_pnl_by_opp: Mutex::new(HashMap::new()),
        seq_counter: AtomicUsize::new(0),
        events_processed: AtomicU64::new((tape.warmup_dates.len() * tape.symbols.len()) as u64),
        news_processed: AtomicU64::new(0),
        broker_events: AtomicU64::new(0),
    });

    if opts.start_delay_secs > 0 {
        tracing::info!(
            delay_secs = opts.start_delay_secs,
            days = tape.replay_dates.len(),
            symbols = tape.symbols.len(),
            "Waiting briefly before starting 30-day 6-segment live swing replay…"
        );
        tokio::time::sleep(Duration::from_secs(opts.start_delay_secs)).await;
    }

    let total_days = tape.replay_dates.len();
    let step_duration = Duration::from_secs_f64((opts.secs_per_day / 4.0).max(0.35));

    tracing::info!(
        source = %tape.source,
        replay_days = total_days,
        symbols = tape.symbols.len(),
        news = tape.news.len(),
        max_trades_per_day = opts.max_trades_per_day,
        researcher_model = %policy.researcher_model,
        "30-DAY 6-SEGMENT SWING REPLAY STARTED (Live Grok X.com + Kalshi + Polymarket + FINRA + FRED + Papers + Claude Researcher + 5-Model OpenRouter Committee)"
    );

    for (day_idx, day_iso) in tape.replay_dates.iter().enumerate() {
        let day_num = (day_idx + 1) as u64;
        let sim_day_dt = parse_date_market_dt(day_iso, 10, 0);
        let day_news = news_by_day.get(day_iso).cloned().unwrap_or_default();

        // Publish standout day wire headlines (up to 6 most relevant per day so feed stays sharp)
        let mut catalyst_news_by_sym: HashMap<String, Vec<SwingNewsItem>> = HashMap::new();
        let mut published_today = 0usize;
        for n in &day_news {
            if is_swing_catalyst_headline(&n.headline) {
                catalyst_news_by_sym
                    .entry(n.symbol.clone())
                    .or_default()
                    .push(n.clone());
                if published_today < 6 {
                    published_today += 1;
                    ctx.news_processed.fetch_add(1, Ordering::Relaxed);
                    let item = NewsItem {
                        id: format!("SWING-NEWS-{}", n.id),
                        symbol: n.symbol.clone(),
                        opportunity_id: String::new(),
                        day_label: format_day_label(day_iso),
                        published_et: format_time_from_iso(&n.created_at),
                        received_et: format_time_from_iso(&n.created_at),
                        source: n.source.clone(),
                        headline: n.headline.clone(),
                        is_market_wide: n.symbols.len() > 2,
                        catalyst: classify_swing_catalyst(&n.headline),
                    };
                    if let Ok(Some(seq)) = state.write_store.insert_news_item(&item).await {
                        state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                            cursor: seq,
                            committed_utc: Utc::now()
                                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                            event: JournalEventPayload::NewsPublished { item },
                        });
                    }
                }
            }
        }

        // Check breaking adverse news against any currently OPEN swing position!
        let open_positions_today: Vec<(String, String, String, Money, i64)> = {
            let opps = ctx.opportunities.lock().await;
            opps.values()
                .filter(|o| o.status == OpportunityStatus::Open)
                .map(|o| {
                    let thesis = o
                        .proposal
                        .swing_plan
                        .as_ref()
                        .map(|sp| sp.researcher_thesis.clone())
                        .unwrap_or_else(|| o.headline.clone());
                    (o.id.clone(), o.symbol.clone(), thesis, o.entry_price, o.signed_qty)
                })
                .collect()
        };
        for (opp_id, sym, thesis, entry_px, sqty) in &open_positions_today {
            if let Some(adverse) = day_news
                .iter()
                .find(|n| n.symbol == *sym && is_adverse_headline(&n.headline))
            {
                let cur_px = ctx
                    .prices
                    .lock()
                    .await
                    .get(sym)
                    .map(|p| p.price)
                    .unwrap_or(*entry_px);
                let pnl_pct = if entry_px.is_positive() {
                    let sign = if *sqty < 0 { -1.0 } else { 1.0 };
                    sign * ((cur_px.as_f64() - entry_px.as_f64()) / entry_px.as_f64()) * 100.0
                } else {
                    0.0
                };
                tracing::info!(
                    day = %day_iso,
                    opp_id = %opp_id,
                    symbol = %sym,
                    headline = %adverse.headline,
                    "Adverse news on open swing position -> running live Researcher thesis invalidation review"
                );
                let verdict = ctx
                    .researcher
                    .review_adverse_news(&policy, sym, thesis, &adverse.headline, pnl_pct)
                    .await;
                match verdict {
                    AdverseNewsVerdict::ExitInvalidated { reason, latency_ms } => {
                        if let Ok(exit_out) = ctx
                            .engine
                            .execute_thesis_invalidation_exit(opp_id, cur_px, sim_day_dt)
                            .await
                        {
                            apply_swing_exit_update(
                                &ctx,
                                opp_id,
                                exit_out,
                                day_iso,
                                Some(format!("Thesis invalidated ({latency_ms} ms): {reason}")),
                            )
                            .await;
                        }
                    }
                    AdverseNewsVerdict::Hold { reason, latency_ms } => {
                        let maybe_opp = {
                            let mut opps = ctx.opportunities.lock().await;
                            opps.get_mut(opp_id).map(|opp| {
                                opp.timeline.push(TimelineEvent {
                                    time_et: format!("{} 10:00", format_day_label(day_iso)),
                                    actor: TimelineActor::Researcher,
                                    label: format!("Adverse news reviewed -> HOLD ({latency_ms} ms)"),
                                    detail: format!("Headline: \"{}\" · Verdict: {reason}", adverse.headline),
                                    chart_index: Some(opp.series.len().saturating_sub(1)),
                                    evidence_refs: vec![],
                                });
                                opp.clone()
                            })
                        };
                        if let Some(o) = maybe_opp {
                            save_and_broadcast_opp(&ctx, o, false).await;
                        }
                    }
                }
            }
        }

        // Step the real trading day in 4 live phases: 09:45 Open, 11:30 Midday, 14:00 Afternoon, 16:00 Close
        let phases = [
            ("09:45", 0usize),
            ("11:30", 1usize),
            ("14:00", 2usize),
            ("16:00", 3usize),
        ];

        // Track candidate discovery once per day right after 11:30 intraday momentum confirmation
        let mut evaluated_day_candidates = false;

        for (phase_et, phase_idx) in phases {
            let phase_dt = parse_date_market_dt(
                day_iso,
                match phase_idx {
                    0 => 9,
                    1 => 11,
                    2 => 14,
                    _ => 16,
                },
                if phase_idx == 0 { 45 } else if phase_idx == 1 { 30 } else { 0 },
            );

            // Advance all 60 symbols' prices along the real Alpaca daily OHLC bar
            {
                let mut prices = ctx.prices.lock().await;
                for entry in &tape.symbols {
                    if let Some(&bidx) = bar_index_by_sym
                        .get(&entry.symbol)
                        .and_then(|m| m.get(day_iso))
                    {
                        let bar = &entry.bars[bidx];
                        let prev_close = if bidx > 0 {
                            money_from_f64(entry.bars[bidx - 1].c)
                        } else {
                            money_from_f64(bar.o)
                        };
                        let avg_vol = if bidx >= 20 {
                            entry.bars[bidx - 20..bidx]
                                .iter()
                                .map(|x| x.v as f64)
                                .sum::<f64>()
                                / 20.0
                        } else {
                            bar.v.max(1) as f64
                        };
                        let rel_vol = (bar.v as f64 / avg_vol.max(1.0) * 100.0).round() / 100.0;
                        // Realistic intraday path through real Open -> Low/High -> Close
                        let px_f = match phase_idx {
                            0 => bar.o,
                            1 => if bar.c >= bar.o { bar.l } else { bar.h },
                            2 => if bar.c >= bar.o { bar.h } else { bar.l },
                            _ => bar.c,
                        };
                        let px = money_from_f64(px_f);
                        ctx.broker.set_mark_price(&entry.symbol, px);
                        ctx.events_processed.fetch_add(1, Ordering::Relaxed);
                        prices.insert(
                            entry.symbol.clone(),
                            LiveSwingPrice {
                                symbol: entry.symbol.clone(),
                                company: entry.company.clone(),
                                segment: entry.segment,
                                price: px,
                                prev_close,
                                rel_vol,
                                has_catalyst: catalyst_news_by_sym.contains_key(&entry.symbol),
                            },
                        );
                    }
                }
            }

            // Update marks, check multi-day protective stops / partial trims / trailing stops / horizon exits
            tick_open_swing_positions(&ctx, day_iso, phase_et, phase_dt, phase_idx == 3, &bar_index_by_sym, &series_by_sym).await;

            // Broadcast TapeTicker + Telemetry for the live 6-segment dashboard header & scanner board
            broadcast_swing_tape_ticker(&ctx, &tape, day_num, total_days as u64, day_iso, phase_et, false, &policy).await;

            // At phase 1 (11:30 ET) of each trading day, screen all 60 stocks across all 6 segments
            // for genuine multi-day/week catalyst bangers! (Quiet days naturally produce 0 candidates.)
            if phase_idx == 1 && !evaluated_day_candidates {
                evaluated_day_candidates = true;
                let candidates = screen_day_swing_candidates(
                    &ctx,
                    &tape,
                    day_idx,
                    day_iso,
                    &bar_index_by_sym,
                    &catalyst_news_by_sym,
                    &policy,
                    opts.max_candidates_per_day,
                )
                .await;

                if candidates.is_empty() {
                    tracing::debug!(day = %day_iso, "Quiet trading day — 0 standout swing catalysts (0 trades)");
                } else {
                    for cand in candidates {
                        // Run full live Tier 1 (6 External Intel APIs + Frontier Researcher LLM)
                        // -> Tier 2 (5-Model OpenRouter Investment Committee) -> Tier 3 (RiskGate + Paper Fill)
                        // synchronously per candidate so the day-clock pauses while the user watches
                        // every single API call and LLM ballot stream into the UI in real time!
                        evaluate_swing_candidate_live(
                            &ctx,
                            &policy,
                            cand,
                            day_idx,
                            day_iso,
                            phase_dt,
                            &bar_index_by_sym,
                            &series_by_sym,
                        )
                        .await;
                        broadcast_swing_tape_ticker(&ctx, &tape, day_num, total_days as u64, day_iso, phase_et, false, &policy).await;
                    }
                }
            }

            tokio::time::sleep(step_duration).await;
        }
    }

    // Final completion broadcast
    if let Some(last_day) = tape.replay_dates.last() {
        broadcast_swing_tape_ticker(
            &ctx,
            &tape,
            total_days as u64,
            total_days as u64,
            last_day,
            "16:00",
            true,
            &policy,
        )
        .await;
    }

    tracing::info!(
        days = total_days,
        events = ctx.events_processed.load(Ordering::Relaxed),
        news = ctx.news_processed.load(Ordering::Relaxed),
        broker_events = ctx.broker_events.load(Ordering::Relaxed),
        "30-DAY 6-SEGMENT SWING REPLAY COMPLETE"
    );

    Ok(())
}

#[derive(Debug, Clone)]
struct ScreenedCandidate {
    symbol: String,
    company: String,
    segment: MarketSegment,
    score: f64,
    bar_idx: usize,
    ret_1d_bps: i64,
    ret_5d_bps: i64,
    ret_20d_bps: i64,
    segment_ret_1d_bps: i64,
    segment_ret_5d_bps: i64,
    segment_ret_20d_bps: i64,
    market_ret_1d_bps: i64,
    market_ret_5d_bps: i64,
    market_ret_20d_bps: i64,
    rel_vol: f64,
    atr_14_pct: f64,
    pct_from_20d_high: f64,
    headline: String,
    catalyst_summary: Option<String>,
    recent_headlines: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
async fn screen_day_swing_candidates(
    ctx: &SwingContext,
    tape: &CapturedSwingTape,
    day_idx: usize,
    day_iso: &str,
    bar_index_by_sym: &HashMap<String, HashMap<String, usize>>,
    catalyst_news_by_sym: &HashMap<String, Vec<SwingNewsItem>>,
    policy: &PolicyConfig,
    max_per_day: usize,
) -> Vec<ScreenedCandidate> {
    let trades_today = ctx
        .trades_by_day
        .lock()
        .await
        .get(day_iso)
        .copied()
        .unwrap_or(0);
    if trades_today >= policy.risk.max_new_trades_per_day {
        return Vec::new();
    }

    let open_syms: HashSet<String> = ctx
        .opportunities
        .lock()
        .await
        .values()
        .filter(|o| o.status == OpportunityStatus::Open)
        .map(|o| o.symbol.clone())
        .collect();
    let cooldowns = ctx.last_symbol_day.lock().await.clone();

    // Precompute equal-weighted 1d/5d/20d returns per segment and across the broad 6-segment universe
    // so the Researcher LLM, Investment Committee, and `vs. sector` UI receive true relative strength.
    let mut seg_acc: HashMap<MarketSegment, (i64, i64, i64, i64)> = HashMap::new();
    let (mut mkt_1d_sum, mut mkt_5d_sum, mut mkt_20d_sum, mut mkt_cnt) = (0i64, 0i64, 0i64, 0i64);
    for entry in &tape.symbols {
        let Some(&bidx) = bar_index_by_sym
            .get(&entry.symbol)
            .and_then(|m| m.get(day_iso))
        else {
            continue;
        };
        if bidx < 20 {
            continue;
        }
        let bar = &entry.bars[bidx];
        let prev = &entry.bars[bidx - 1];
        let prev5 = &entry.bars[bidx - 5];
        let prev20 = &entry.bars[bidx - 20];
        let r1 = (((bar.c - prev.c) / prev.c.max(0.01)) * 10_000.0).round() as i64;
        let r5 = (((bar.c - prev5.c) / prev5.c.max(0.01)) * 10_000.0).round() as i64;
        let r20 = (((bar.c - prev20.c) / prev20.c.max(0.01)) * 10_000.0).round() as i64;
        let slot = seg_acc.entry(entry.segment).or_insert((0, 0, 0, 0));
        slot.0 += r1;
        slot.1 += r5;
        slot.2 += r20;
        slot.3 += 1;
        mkt_1d_sum += r1;
        mkt_5d_sum += r5;
        mkt_20d_sum += r20;
        mkt_cnt += 1;
    }
    let market_ret_1d_bps = if mkt_cnt > 0 { mkt_1d_sum / mkt_cnt } else { 0 };
    let market_ret_5d_bps = if mkt_cnt > 0 { mkt_5d_sum / mkt_cnt } else { 0 };
    let market_ret_20d_bps = if mkt_cnt > 0 { mkt_20d_sum / mkt_cnt } else { 0 };

    let mut scored = Vec::new();
    for entry in &tape.symbols {
        if !policy.enabled_segments.contains(&entry.segment) {
            continue;
        }
        if open_syms.contains(&entry.symbol) {
            continue;
        }
        if let Some(&last_d) = cooldowns.get(&entry.symbol)
            && day_idx.saturating_sub(last_d) < policy.risk.symbol_cooldown_days as usize
        {
            continue;
        }

        let Some(news_list) = catalyst_news_by_sym.get(&entry.symbol) else {
            continue;
        };
        let Some(&bidx) = bar_index_by_sym
            .get(&entry.symbol)
            .and_then(|m| m.get(day_iso))
        else {
            continue;
        };
        if bidx < 20 {
            continue;
        }

        let bar = &entry.bars[bidx];
        let prev = &entry.bars[bidx - 1];
        let prev5 = &entry.bars[bidx - 5];
        let prev20 = &entry.bars[bidx - 20];

        let ret_1d_bps = (((bar.c - prev.c) / prev.c.max(0.01)) * 10_000.0).round() as i64;
        let ret_5d_bps = (((bar.c - prev5.c) / prev5.c.max(0.01)) * 10_000.0).round() as i64;
        let ret_20d_bps = (((bar.c - prev20.c) / prev20.c.max(0.01)) * 10_000.0).round() as i64;

        let avg_vol: f64 = entry.bars[bidx - 20..bidx]
            .iter()
            .map(|x| x.v as f64)
            .sum::<f64>()
            / 20.0;
        let rel_vol = bar.v as f64 / avg_vol.max(1.0);

        // Compute true 14-day ATR %
        let mut tr_sum = 0.0_f64;
        for k in (bidx - 13)..=bidx {
            let cur = &entry.bars[k];
            let pc = entry.bars[k - 1].c;
            let tr = (cur.h - cur.l)
                .max((cur.h - pc).abs())
                .max((cur.l - pc).abs());
            tr_sum += tr;
        }
        let atr_14_pct = ((tr_sum / 14.0) / bar.c.max(0.01)) * 100.0;

        let high_20d = entry.bars[bidx - 20..=bidx]
            .iter()
            .map(|x| x.h)
            .fold(0.0_f64, f64::max);
        let pct_from_20d_high = ((bar.c - high_20d) / high_20d.max(0.01)) * 100.0;

        // Selective "banger" multi-day screener: real catalyst + >=1.7x daily volume + >=3.5% move
        if rel_vol < 1.7 || ret_1d_bps < 350 {
            continue;
        }

        // Rank by volume surge + breakout strength + direct guidance/earnings/contract bonus
        let best_news = &news_list[0];
        let low = best_news.headline.to_ascii_lowercase();
        let catalyst_bonus = if low.contains("raises")
            || low.contains("contract")
            || low.contains("acquisition")
            || low.contains("fda")
            || low.contains("phase 3")
        {
            25.0
        } else {
            10.0
        };
        let score = (rel_vol * 10.0) + (ret_1d_bps as f64 / 50.0) + catalyst_bonus;

        let (segment_ret_1d_bps, segment_ret_5d_bps, segment_ret_20d_bps) = seg_acc
            .get(&entry.segment)
            .filter(|t| t.3 > 0)
            .map(|t| (t.0 / t.3, t.1 / t.3, t.2 / t.3))
            .unwrap_or((market_ret_1d_bps, market_ret_5d_bps, market_ret_20d_bps));

        let catalyst_summary = Some(best_news.summary.trim().to_string()).filter(|s| !s.is_empty());
        let recent_headlines = news_list
            .iter()
            .take(5)
            .map(|n| {
                let sum = n.summary.trim();
                if sum.is_empty() {
                    n.headline.clone()
                } else {
                    format!("{} — {}", n.headline, sum)
                }
            })
            .collect();

        scored.push(ScreenedCandidate {
            symbol: entry.symbol.clone(),
            company: entry.company.clone(),
            segment: entry.segment,
            score,
            bar_idx: bidx,
            ret_1d_bps,
            ret_5d_bps,
            ret_20d_bps,
            segment_ret_1d_bps,
            segment_ret_5d_bps,
            segment_ret_20d_bps,
            market_ret_1d_bps,
            market_ret_5d_bps,
            market_ret_20d_bps,
            rel_vol: (rel_vol * 100.0).round() / 100.0,
            atr_14_pct: (atr_14_pct * 100.0).round() / 100.0,
            pct_from_20d_high: (pct_from_20d_high * 100.0).round() / 100.0,
            headline: best_news.headline.clone(),
            catalyst_summary,
            recent_headlines,
        });
    }

    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    scored.truncate(max_per_day);
    scored
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_swing_candidate_live(
    ctx: &SwingContext,
    policy: &PolicyConfig,
    cand: ScreenedCandidate,
    day_idx: usize,
    day_iso: &str,
    sim_dt: DateTime<Utc>,
    bar_index_by_sym: &HashMap<String, HashMap<String, usize>>,
    series_by_sym: &HashMap<String, SwingSymbolSeries>,
) {
    let symbol_on_cooldown = {
        let mut cd = ctx.last_symbol_day.lock().await;
        let on_cd = cd
            .get(&cand.symbol)
            .is_some_and(|&last_d| day_idx.saturating_sub(last_d) < policy.risk.symbol_cooldown_days as usize);
        cd.insert(cand.symbol.clone(), day_idx);
        on_cd
    };

    let seq_index = ctx.seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let opp_id = format!("{}-{:03}", cand.symbol, seq_index);
    let day_label = format_day_label(day_iso);
    let now_utc = Utc::now();

    let (mark_price, bid, ask, series) = {
        let Some(sym_series) = series_by_sym.get(&cand.symbol) else {
            return;
        };
        let bar = &sym_series.bars[cand.bar_idx];
        let px = money_from_f64(bar.c);
        let half_spread = money_from_f64((bar.c * 0.0004).max(0.01));
        let bid = (px - half_spread).round_cents();
        let ask = (px + half_spread).round_cents();

        let start_i = cand.bar_idx.saturating_sub(25);
        let mut pts: Vec<PricePoint> = sym_series.bars[start_i..=cand.bar_idx]
            .iter()
            .enumerate()
            .map(|(offset, b)| PricePoint {
                time_et: format_day_label(&b.d),
                price: money_from_f64(b.c),
                volume: b.v,
                is_trigger: start_i + offset == cand.bar_idx,
            })
            .collect();
        if pts.is_empty() {
            pts.push(PricePoint {
                time_et: day_label.clone(),
                price: px,
                volume: bar.v,
                is_trigger: true,
            });
        }
        (px, bid, ask, pts)
    };
    let trigger_index = series.len().saturating_sub(1);

    let mut pending_sources = vec![
        "X.com (Grok)".to_string(),
        "Kalshi".to_string(),
        "Polymarket".to_string(),
        "FINRA".to_string(),
        "FRED Macro".to_string(),
    ];
    if cand.segment.benefits_from_academic_papers() {
        pending_sources.push("Papers (OpenAlex/S2)".to_string());
    }

    let initial_intel = ExternalIntelDossier {
        sources_pending: pending_sources,
        ..Default::default()
    };

    let placeholder_proposal = Proposal {
        id: format!("P{seq_index}"),
        action: Side::LongEquity.action_code().into(),
        symbol: cand.symbol.clone(),
        instrument: Instrument::Equity {
            symbol: cand.symbol.clone(),
        },
        side: Side::LongEquity,
        requested_qty: 0,
        max_qty: 0,
        limit_price: ask,
        stop_price: money_from_f64(mark_price.as_f64() * 0.94),
        cancel_unfilled_after_s: policy.risk.cancel_unfilled_after_s,
        horizon_seconds: policy.risk.default_horizon_seconds,
        horizon_anchor: "first_fill".into(),
        exit_by_horizon: true,
        invalidate_if: vec![],
        question: format!(
            "Gathering external intelligence for {} ({}) before Tier 1 Researcher LLM drafts swing envelope…",
            cand.symbol, cand.company
        ),
        playbook: policy.strategy_version.clone(),
        as_of_utc: now_utc.to_rfc3339(),
        expires_utc: (now_utc + ChronoDuration::seconds(120)).to_rfc3339(),
        swing_plan: None,
    };

    let placeholder_req = DecisionRequest {
        model: policy
            .core_voters
            .first()
            .map(|v| v.model_id.clone())
            .unwrap_or_else(|| "typesafe/jev-1.16".into()),
        provider: cream_core::ballot::ProviderRouting {
            only: vec![
                policy
                    .core_voters
                    .first()
                    .map(|v| v.provider_only.clone())
                    .unwrap_or_else(|| "typesafe/zdr".into()),
            ],
            allow_fallbacks: false,
        },
        state: cream_core::ballot::BallotState {
            fixture: "swing_live".into(),
            case: opp_id.clone(),
            revision: 1,
            as_of_utc: now_utc.to_rfc3339(),
            expires_utc: (now_utc + ChronoDuration::seconds(120)).to_rfc3339(),
            playbook: policy.strategy_version.clone(),
            proposal: cream_core::ballot::BallotProposal {
                id: placeholder_proposal.id.clone(),
                action: placeholder_proposal.action.clone(),
                symbol: cand.symbol.clone(),
                max_entry_usd: ask.format_plain_2dp(),
                max_shares: 0,
                horizon_seconds: policy.risk.default_horizon_seconds,
                invalidate_if: vec![],
                cancel_unfilled_after_s: policy.risk.cancel_unfilled_after_s,
                exit_by_horizon: true,
                requested_shares: 0,
                horizon_anchor: "first_fill".into(),
                question: placeholder_proposal.question.clone(),
            },
            facts: BTreeMap::new(),
        },
        questions: swing_investment_committee_questions(),
    };

    let opp = Opportunity {
        seq_index,
        id: opp_id.clone(),
        symbol: cand.symbol.clone(),
        revision: 1,
        date_iso: day_iso.to_string(),
        day_label: day_label.clone(),
        detected_et: "11:30:00".into(),
        news_at_et: "09:30:00".into(),
        status: OpportunityStatus::Researching,
        side: Side::LongEquity,
        instrument: Instrument::Equity {
            symbol: cand.symbol.clone(),
        },
        catalyst: classify_swing_catalyst(&cand.headline),
        headline: cand.headline.clone(),
        shock_group: Some(cand.segment.label().to_string()),
        playbook: policy.strategy_version.clone(),
        baseline_version: "alpaca_20d_daily_v1".into(),
        mark_price,
        mark_age_ms: 42,
        mark_stale: false,
        entry_price: Money::ZERO,
        exit_price: None,
        signed_qty: 0,
        fee: Money::ZERO,
        pnl: Money::ZERO,
        session_move_bps: Bps(cand.ret_1d_bps),
        sector_rel_bps: Bps(cand.ret_1d_bps - cand.segment_ret_1d_bps),
        dollar_volume_multiple: cand.rel_vol,
        rank_score: cand.score,
        is_highlight: true,
        is_newer_burst: false,
        proposal: placeholder_proposal,
        packet_digest: "pending_researcher".into(),
        sample_ballot_request: placeholder_req,
        evidence: vec![],
        ballots: vec![],
        tally: ConsensusTally {
            panel_size: policy.core_voters.len(),
            required_yes: (policy.core_voters.len() / 2) + 1,
            yes_count: 0,
            no_count: 0,
            invalid_or_abstain: 0,
            outcome: ConsensusOutcome::Pending,
            locked_at_et: None,
            final_at_et: None,
            locked_by_voters: vec![],
            late_dissenters: vec![],
            deterministic_summary:
                "Stage 1: Gathering live X.com, Kalshi, Polymarket, FINRA, FRED & academic intel…"
                    .into(),
        },
        shadow_five: None,
        risk: RiskAssessment {
            passed: false,
            quote_age_ms: 42,
            spread_bps: Bps(8),
            borrow_confirmed: None,
            veto_reason: None,
            summary: "Awaiting Tier 1 Researcher LLM envelope & Tier 2 committee consensus.".into(),
        },
        timeline: vec![TimelineEvent {
            time_et: format!("{day_label} 11:30"),
            actor: TimelineActor::Scanner,
            label: format!(
                "{} flagged ({:.1}× vol, {:+.1}% 1d)",
                cand.symbol,
                cand.rel_vol,
                cand.ret_1d_bps as f64 / 100.0
            ),
            detail: format!(
                "{} [{}]: {} · ATR14 {:.1}% · 20d return {:+.1}%.",
                cand.company,
                cand.segment.label(),
                cand.headline,
                cand.atr_14_pct,
                cand.ret_20d_bps as f64 / 100.0
            ),
            chart_index: Some(trigger_index),
            evidence_refs: vec![],
        }],
        series,
        trigger_index,
        intel: Some(initial_intel),
    };

    // STAGE 1: Immediately broadcast `Researching…` card BEFORE any external API returns!
    {
        ctx.opportunities
            .lock()
            .await
            .insert(opp_id.clone(), opp.clone());
    }
    save_and_broadcast_opp(ctx, opp, false).await;

    tracing::info!(
        day = %day_iso,
        opp_id = %opp_id,
        symbol = %cand.symbol,
        segment = %cand.segment.label(),
        rel_vol = cand.rel_vol,
        ret_1d_pct = format!("{:+.1}%", cand.ret_1d_bps as f64 / 100.0),
        "Stage 1 [Researching]: Firing live parallel external intel (Grok X.com, Kalshi, Polymarket, FINRA, FRED, Papers)"
    );

    // Stream EACH external intelligence source live into the Opportunity Dossier as it returns!
    let (intel_tx, mut intel_rx) = mpsc::unbounded_channel::<IntelProgressUpdate>();
    let intel_req = IntelRequest {
        symbol: cand.symbol.clone(),
        company: cand.company.clone(),
        segment: cand.segment,
        headline: cand.headline.clone(),
        as_of_date: Some(day_iso.to_string()),
    };
    let intel_client = Arc::clone(&ctx.intel_client);
    let intel_handle = tokio::spawn(async move {
        intel_client.gather_live(&intel_req, Some(intel_tx)).await
    });

    while let Some(update) = intel_rx.recv().await {
        tracing::info!(
            opp_id = %opp_id,
            source = %update.source_name,
            summary = %update.summary,
            "External intel source resolved live"
        );
        let maybe_opp = {
            let mut opps = ctx.opportunities.lock().await;
            opps.get_mut(&opp_id).map(|o| {
                o.intel = Some(update.dossier.clone());
                o.timeline.push(TimelineEvent {
                    time_et: format!("{day_label} 11:30"),
                    actor: TimelineActor::Context,
                    label: format!("{} received", update.source_name),
                    detail: update.summary.clone(),
                    chart_index: Some(o.trigger_index),
                    evidence_refs: vec![],
                });
                o.clone()
            })
        };
        if let Some(o) = maybe_opp {
            save_and_broadcast_opp(ctx, o, false).await;
        }
    }

    let final_dossier = intel_handle.await.unwrap_or_default();

    // STAGE 2: Call Tier 1 Frontier Researcher LLM (`anthropic/claude-sonnet-5.5`) to synthesize thesis & envelope!
    let trades_today = ctx
        .trades_by_day
        .lock()
        .await
        .get(day_iso)
        .copied()
        .unwrap_or(0);
    let open_positions = ctx.engine.reconciled_open_positions().await.unwrap_or_default();
    let gross_exposure: Money = open_positions
        .iter()
        .map(|p| (p.avg_basis * p.signed_qty.abs() * p.instrument.multiplier()).round_cents())
        .fold(Money::ZERO, |a, b| a + b);
    let avail_bp = (Money::from_cents(1_000_000) - gross_exposure).round_cents();

    let researcher_ctx = SwingCandidateContext {
        case_id: opp_id.clone(),
        symbol: cand.symbol.clone(),
        company: cand.company.clone(),
        segment: cand.segment,
        as_of_utc: sim_dt,
        trade_date_iso: day_iso.to_string(),
        last_price: mark_price,
        bid,
        ask,
        ret_1d_bps: cand.ret_1d_bps,
        ret_5d_bps: cand.ret_5d_bps,
        ret_20d_bps: cand.ret_20d_bps,
        relative_daily_volume: cand.rel_vol,
        atr_14_pct: cand.atr_14_pct,
        pct_from_20d_high: cand.pct_from_20d_high,
        catalyst_headline: cand.headline.clone(),
        catalyst_summary: cand.catalyst_summary.clone(),
        recent_headlines: cand.recent_headlines.clone(),
        segment_ret_1d_bps: Some(cand.segment_ret_1d_bps),
        segment_ret_5d_bps: Some(cand.segment_ret_5d_bps),
        segment_ret_20d_bps: Some(cand.segment_ret_20d_bps),
        market_ret_1d_bps: Some(cand.market_ret_1d_bps),
        market_ret_5d_bps: Some(cand.market_ret_5d_bps),
        market_ret_20d_bps: Some(cand.market_ret_20d_bps),
        is_historical_replay: true,
        intel: final_dossier.clone(),
        trades_opened_today: trades_today,
        max_trades_per_day: policy.risk.max_new_trades_per_day,
        open_positions_count: open_positions.len(),
        available_buying_power: avail_bp,
    };

    tracing::info!(
        opp_id = %opp_id,
        model = %EnvelopeResearcherClient::resolve_model(policy),
        "Stage 2 [Researcher LLM]: Calling live OpenRouter frontier model to author thesis & swing envelope"
    );

    let researcher_res = ctx
        .researcher
        .evaluate_candidate(policy, &researcher_ctx)
        .await;

    let (proposal, evidence, mut decision_request, packet_digest, researcher_model, res_latency_ms, raw_thesis) =
        match researcher_res {
            Ok(ResearcherDecision::Propose {
                proposal,
                evidence,
                decision_request,
                packet_digest,
                researcher_model,
                latency_ms,
                raw_thesis,
            }) => (
                proposal,
                evidence,
                decision_request,
                packet_digest,
                researcher_model,
                latency_ms,
                raw_thesis,
            ),
            Ok(ResearcherDecision::Pass {
                reason,
                conviction_score,
                researcher_model,
                latency_ms,
            }) => {
                tracing::info!(
                    opp_id = %opp_id,
                    symbol = %cand.symbol,
                    conviction = format!("{:.2}", conviction_score),
                    latency_ms,
                    reason = %reason,
                    "Stage 2 [Researcher LLM]: PASSED (saving today's 0-5 trade slots)"
                );
                let maybe_opp = {
                    let mut opps = ctx.opportunities.lock().await;
                    opps.get_mut(&opp_id).map(|o| {
                        o.status = OpportunityStatus::Passed;
                        o.intel = Some(final_dossier.clone());
                        o.tally.outcome = ConsensusOutcome::Rejected;
                        o.tally.deterministic_summary = format!(
                            "Researcher LLM ({researcher_model}) passed before committee vote (conviction {:.0}%): {reason}",
                            conviction_score * 100.0
                        );
                        o.risk.summary =
                            "Filtered out by Tier 1 Researcher LLM; daily trade slot preserved."
                                .into();
                        o.timeline.push(TimelineEvent {
                            time_et: format!("{day_label} 11:30"),
                            actor: TimelineActor::Researcher,
                            label: format!(
                                "Researcher passed ({:.0}% conviction · {latency_ms} ms)",
                                conviction_score * 100.0
                            ),
                            detail: reason,
                            chart_index: Some(o.trigger_index),
                            evidence_refs: vec![],
                        });
                        o.clone()
                    })
                };
                if let Some(o) = maybe_opp {
                    save_and_broadcast_opp(ctx, o, false).await;
                }
                return;
            }
            Err(err) => {
                tracing::warn!(opp_id = %opp_id, error = %err, "Stage 2 [Researcher LLM] failed; passing safely");
                let maybe_opp = {
                    let mut opps = ctx.opportunities.lock().await;
                    opps.get_mut(&opp_id).map(|o| {
                        o.status = OpportunityStatus::Passed;
                        o.tally.outcome = ConsensusOutcome::Expired;
                        o.tally.deterministic_summary =
                            format!("Researcher LLM unavailable ({err}); failing closed.");
                        o.risk.summary = "No order submitted (Tier 1 researcher error).".into();
                        o.clone()
                    })
                };
                if let Some(o) = maybe_opp {
                    save_and_broadcast_opp(ctx, o, false).await;
                }
                return;
            }
        };

    // Refresh ballot wall-clock expiry so OpenRouterDecisionsClient's live expiry guard passes
    // even when replaying historical multi-week trading days (`sim_dt`).
    decision_request.state.expires_utc = (Utc::now() + ChronoDuration::seconds(120))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    // STAGE 3: Transition Researching -> Voting with Researcher LLM's Swing Envelope + 5 Pending OpenRouter Ballots!
    let core_slots = policy.core_voters.clone();
    let shadow_slots = if ctx.shadow_five {
        policy.shadow_voters.clone()
    } else {
        Vec::new()
    };
    let panel_size = core_slots.len();
    let required_yes = (panel_size / 2) + 1;
    let dispatched_et = format_et_hms_ms(Utc::now());

    let initial_ballots: Vec<VoterBallot> = core_slots
        .iter()
        .map(|s| pending_ballot(s, &opp_id, 1, &dispatched_et, false))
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
                .map(|s| pending_ballot(s, &opp_id, 1, &dispatched_et, true))
                .collect(),
            estimated_cost_delta_usd: 0.0001,
        })
    } else {
        None
    };

    let horizon_desc = proposal
        .swing_plan
        .as_ref()
        .map(|sp| format!("{} · {} trading days", sp.horizon_tier.label(), sp.horizon_days))
        .unwrap_or_else(|| "Multi-day swing".into());

    let voting_opp = {
        let mut opps = ctx.opportunities.lock().await;
        let Some(o) = opps.get_mut(&opp_id) else {
            return;
        };
        o.status = OpportunityStatus::Voting;
        o.side = proposal.side;
        o.proposal = proposal.clone();
        o.evidence = evidence.clone();
        o.sample_ballot_request = decision_request.clone();
        o.packet_digest = packet_digest.clone();
        o.intel = Some(final_dossier.clone());
        o.ballots = initial_ballots;
        o.shadow_five = initial_shadow;
        o.tally = ConsensusTally {
            panel_size,
            required_yes,
            yes_count: 0,
            no_count: 0,
            invalid_or_abstain: 0,
            outcome: ConsensusOutcome::Pending,
            locked_at_et: None,
            final_at_et: None,
            locked_by_voters: vec![],
            late_dissenters: vec![],
            deterministic_summary: format!(
                "Stage 3: Calling {} independent OpenRouter decision models to audit {}'s swing envelope…",
                panel_size + shadow_slots.len(),
                researcher_model
            ),
        };
        o.timeline.push(TimelineEvent {
            time_et: format!("{day_label} 11:30"),
            actor: TimelineActor::Researcher,
            label: format!(
                "Envelope authored by {} ({res_latency_ms} ms)",
                researcher_model
            ),
            detail: format!(
                "{horizon_desc} · Limit {} · Stop {} · Target {} · Thesis: {}",
                proposal.limit_price.format_usd(),
                proposal.stop_price.format_usd(),
                proposal
                    .swing_plan
                    .as_ref()
                    .and_then(|s| s.take_profit_price)
                    .map(|m| m.format_usd())
                    .unwrap_or_else(|| "Trail".into()),
                raw_thesis
            ),
            chart_index: Some(o.trigger_index),
            evidence_refs: vec!["E1".into(), "E3".into(), "E4".into()],
        });
        o.clone()
    };

    tracing::info!(
        opp_id = %opp_id,
        symbol = %cand.symbol,
        horizon = %horizon_desc,
        limit = %proposal.limit_price.format_usd(),
        stop = %proposal.stop_price.format_usd(),
        latency_ms = res_latency_ms,
        "Stage 3 [Voting]: Researcher LLM proposed swing envelope -> dispatching 3+2 OpenRouter Investment Committee"
    );
    save_and_broadcast_opp(ctx, voting_opp, false).await;

    // Fire all 3 core + 2 shadow live OpenRouter /api/v1/decisions calls in parallel and stream EACH response live!
    struct BallotArrival {
        is_shadow: bool,
        slot_index: usize,
        ballot: VoterBallot,
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<BallotArrival>();
    let total_dispatched = core_slots.len() + shadow_slots.len();

    for (idx, slot) in core_slots.iter().enumerate() {
        let req = clone_for_voter(&decision_request, slot);
        let client = Arc::clone(&ctx.openrouter_panel);
        let slot_c = slot.clone();
        let tx_c = tx.clone();
        let oid = opp_id.clone();
        tokio::spawn(async move {
            let ballot = dispatch_live_voter(&client, &slot_c, &req, &oid, 1).await;
            let _ = tx_c.send(BallotArrival {
                is_shadow: false,
                slot_index: idx,
                ballot,
            });
        });
    }
    for (idx, slot) in shadow_slots.iter().enumerate() {
        let req = clone_for_voter(&decision_request, slot);
        let client = Arc::clone(&ctx.openrouter_panel);
        let slot_c = slot.clone();
        let tx_c = tx.clone();
        let oid = opp_id.clone();
        tokio::spawn(async move {
            let ballot = dispatch_live_voter(&client, &slot_c, &req, &oid, 1).await;
            let _ = tx_c.send(BallotArrival {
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
        let mut just_locked: Option<ConsensusOutcome> = None;

        let updated = {
            let mut opps = ctx.opportunities.lock().await;
            let Some(o) = opps.get_mut(&opp_id) else {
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
                    let rem = panel_size.saturating_sub(core_completed);
                    if yes_count >= required_yes {
                        core_locked = true;
                        locked_outcome = ConsensusOutcome::Approved;
                        just_locked = Some(locked_outcome);
                    } else if yes_count + rem < required_yes {
                        core_locked = true;
                        locked_outcome = if no_count >= required_yes {
                            ConsensusOutcome::Rejected
                        } else {
                            ConsensusOutcome::NoMajority
                        };
                        just_locked = Some(locked_outcome);
                    }
                }

                let b_ref = arrival.ballot.clone();
                if let Some(slot_b) = o.ballots.get_mut(arrival.slot_index) {
                    *slot_b = b_ref.clone();
                }
                let mut refs = Vec::new();
                if let Some(ref s) = b_ref.support_ref {
                    refs.push(s.clone());
                }
                if let Some(ref ob) = b_ref.objection_ref {
                    refs.push(ob.clone());
                }
                o.timeline.push(TimelineEvent {
                    time_et: format!("{day_label} 11:30"),
                    actor: if was_locked {
                        TimelineActor::FinalTally
                    } else {
                        TimelineActor::Voter
                    },
                    label: if was_locked {
                        format!("Late ballot: {} -> {}", b_ref.display_name, b_ref.vote.label())
                    } else {
                        format!("{} voted {}", b_ref.display_name, b_ref.vote.label())
                    },
                    detail: format!(
                        "{} via {} in {} ms · factor={} · support={} · objection={}",
                        b_ref.model_id,
                        b_ref.route,
                        b_ref.latency_ms,
                        b_ref.factor_code,
                        b_ref.support_ref.as_deref().unwrap_or("none"),
                        b_ref.objection_ref.as_deref().unwrap_or("none"),
                    ),
                    chart_index: Some(o.trigger_index),
                    evidence_refs: refs,
                });

                o.tally = ConsensusTally {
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
                        o.tally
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
                            "Committee voting ({}/{} received): {} Yes / {} No…",
                            core_completed, panel_size, yes_count, no_count
                        )
                    },
                };

                if let Some(lock_out) = just_locked {
                    o.timeline.push(TimelineEvent {
                        time_et: format!("{day_label} 11:30"),
                        actor: TimelineActor::VoteLocked,
                        label: format!("Investment Committee locked: {:?}", lock_out),
                        detail: format!(
                            "{} Yes / {} No in {} ms (locked by {}).",
                            yes_count,
                            no_count,
                            b_ref.latency_ms,
                            locked_by.join(" + ")
                        ),
                        chart_index: Some(o.trigger_index),
                        evidence_refs: vec![],
                    });
                    if !lock_out.is_approved() {
                        o.status = OpportunityStatus::Passed;
                        o.risk.summary =
                            "Passed by Investment Committee; daily trade slot preserved.".into();
                        o.risk.veto_reason =
                            Some("Committee did not reach 2-of-3 approval.".into());
                    }
                }
            } else if let Some(ref mut sh) = o.shadow_five
                && let Some(slot_b) = sh.extra_ballots.get_mut(arrival.slot_index)
            {
                *slot_b = arrival.ballot.clone();
            }

            if let Some(ref mut sh) = o.shadow_five {
                let comp_core: Vec<VoterBallot> = o
                    .ballots
                    .iter()
                    .filter(|b| !b.vote.is_pending())
                    .cloned()
                    .collect();
                let comp_extra: Vec<VoterBallot> = sh
                    .extra_ballots
                    .iter()
                    .filter(|b| !b.vote.is_pending())
                    .cloned()
                    .collect();
                let eval = score_shadow_five(
                    &comp_core,
                    &comp_extra,
                    locked_outcome == ConsensusOutcome::Approved,
                );
                sh.yes_count = eval.yes_count;
                sh.no_count = eval.no_count;
                sh.would_approve = eval.would_approve;
                sh.agreed_with_core = eval.agreed_with_core;
                sh.estimated_cost_delta_usd = eval.estimated_cost_delta_usd;
            }

            o.clone()
        };

        tracing::info!(
            opp_id = %opp_id,
            voter = %arrival.ballot.display_name,
            shadow = arrival.is_shadow,
            vote = ?arrival.ballot.vote,
            latency_ms = arrival.ballot.latency_ms,
            factor = %arrival.ballot.factor_code,
            arrivals = format!("{arrivals}/{total_dispatched}"),
            "Swing Committee ballot streamed live"
        );

        if arrivals == total_dispatched || just_locked.is_some() {
            if let Ok(seq) = ctx
                .state
                .write_store
                .upsert_opportunity_with_ballots(&updated, run_id)
                .await
            {
                ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                    cursor: seq,
                    committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    event: JournalEventPayload::OpportunityUpsert {
                        opportunity: Box::new(updated.clone()),
                    },
                });
            }
        } else {
            save_and_broadcast_opp(ctx, updated.clone(), false).await;
        }

        // STAGE 4: On 2-of-3 Approval -> TradingAgent -> Fail-Closed RiskGate (0-5/day cap!) -> Paper Fill!
        if just_locked == Some(ConsensusOutcome::Approved) {
            execute_approved_swing_entry(
                ctx,
                &opp_id,
                policy,
                &proposal,
                &updated.tally,
                day_iso,
                sim_dt,
                bid,
                ask,
                mark_price,
                symbol_on_cooldown,
                bar_index_by_sym,
                series_by_sym,
            )
            .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_approved_swing_entry(
    ctx: &SwingContext,
    opp_id: &str,
    policy: &PolicyConfig,
    proposal: &Proposal,
    tally: &ConsensusTally,
    day_iso: &str,
    sim_dt: DateTime<Utc>,
    bid: Money,
    ask: Money,
    mark_price: Money,
    symbol_on_cooldown: bool,
    _bar_index_by_sym: &HashMap<String, HashMap<String, usize>>,
    _series_by_sym: &HashMap<String, SwingSymbolSeries>,
) {
    let exec_now = sim_dt;
    let day_label = format_day_label(day_iso);
    let fresh_quote = FreshQuote {
        symbol: proposal.symbol.clone(),
        instrument: proposal.instrument.clone(),
        bid,
        ask,
        bid_size: 500,
        ask_size: 500,
        quote_age_ms: 42,
        halted: false,
        as_of_utc: exec_now,
    };

    let updated = match ctx
        .trader
        .plan_execution(tally, proposal, &fresh_quote, &policy.risk, exec_now)
    {
        TradingDecision::Pass { reason } => {
            let mut opps = ctx.opportunities.lock().await;
            let Some(o) = opps.get_mut(opp_id) else {
                return;
            };
            o.status = OpportunityStatus::Blocked;
            o.risk.passed = false;
            o.risk.veto_reason = Some(reason.clone());
            o.risk.summary = format!("Trading agent blocked: {reason}");
            o.timeline.push(TimelineEvent {
                time_et: format!("{day_label} 11:30"),
                actor: TimelineActor::TradingAgent,
                label: "Blocked by trading agent".into(),
                detail: reason,
                chart_index: Some(o.trigger_index),
                evidence_refs: vec!["E5".into()],
            });
            o.clone()
        }
        TradingDecision::Submit(plan) => {
            let trades_today = ctx
                .trades_by_day
                .lock()
                .await
                .get(day_iso)
                .copied()
                .unwrap_or(0);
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
                now_utc: sim_dt,
                storage_healthy: true,
                exclusive_lease_held: true,
                feed_healthy: true,
                active_market_gap: ctx.state.simulated_gap.load(Ordering::Relaxed),
                coverage: CoverageLevel::FullSip,
                proposal_market_epoch: 1,
                current_market_epoch: 1,
                last_feed_disconnect_utc: None,
                quote: QuoteSnapshot {
                    bid: Some(bid),
                    ask: Some(ask),
                    last: Some(mark_price),
                    quote_age_ms: 42,
                    spread_bps: None,
                    halted: false,
                    luld_lower: None,
                    luld_upper: None,
                    luld_violated: false,
                    borrow_confirmed: if proposal.side.is_short() { Some(false) } else { None },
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
                    trades_opened_today: trades_today,
                    symbol_on_cooldown,
                },
            };

            let mut exec_proposal = proposal.clone();
            exec_proposal.limit_price = plan.limit_price;
            exec_proposal.requested_qty = plan.qty;
            // Align expiry to sim_dt so RiskGate checks against replay calendar cleanly
            exec_proposal.as_of_utc = (sim_dt - ChronoDuration::seconds(5)).to_rfc3339();
            exec_proposal.expires_utc = (sim_dt + ChronoDuration::seconds(120)).to_rfc3339();

            let sub = ctx
                .engine
                .submit_approved_proposal(policy, opp_id, 1, &exec_proposal, &risk_ctx, None)
                .await;

            let mut opps = ctx.opportunities.lock().await;
            let Some(o) = opps.get_mut(opp_id) else {
                return;
            };
            match sub {
                Ok(SubmissionOutcome::Submitted {
                    intent,
                    supervision,
                    ..
                }) => {
                    ctx.broker_events.fetch_add(1, Ordering::Relaxed);
                    *ctx.trades_by_day
                        .lock()
                        .await
                        .entry(day_iso.to_string())
                        .or_insert(0) += 1;

                    let entry_px = intent.avg_fill_price.unwrap_or(plan.limit_price);
                    let sqty = if proposal.side.is_short() {
                        -intent.filled_qty
                    } else {
                        intent.filled_qty
                    };
                    let fee = Money::from_cents(2);
                    o.status = OpportunityStatus::Open;
                    o.entry_price = entry_px;
                    o.signed_qty = sqty;
                    o.fee = fee;
                    o.pnl = ((mark_price - entry_px) * sqty - fee).round_cents();
                    o.risk = RiskAssessment {
                        passed: true,
                        quote_age_ms: 42,
                        spread_bps: fresh_quote.spread_bps().unwrap_or(Bps(8)),
                        borrow_confirmed: None,
                        veto_reason: None,
                        summary: format!(
                            "All swing risk gates passed (slot {}/{} today). Paper swing filled & protective stops armed.",
                            trades_today + 1,
                            policy.risk.max_new_trades_per_day
                        ),
                    };
                    o.timeline.push(TimelineEvent {
                        time_et: format!("{day_label} 11:30"),
                        actor: TimelineActor::Risk,
                        label: format!(
                            "Risk gate passed (trade {}/{} today)",
                            trades_today + 1,
                            policy.risk.max_new_trades_per_day
                        ),
                        detail: o.risk.summary.clone(),
                        chart_index: Some(o.trigger_index),
                        evidence_refs: vec!["E5".into()],
                    });
                    let stop_str = supervision
                        .as_ref()
                        .map(|s| s.stop_price.format_usd())
                        .unwrap_or_else(|| exec_proposal.stop_price.format_usd());
                    let tp_str = supervision
                        .as_ref()
                        .and_then(|s| s.take_profit_price)
                        .map(|p| p.format_usd())
                        .unwrap_or_else(|| "Trailing".into());
                    o.timeline.push(TimelineEvent {
                        time_et: format!("{day_label} 11:30"),
                        actor: TimelineActor::Filled,
                        label: format!("Opened {} sh @ {}", intent.filled_qty, entry_px.format_usd()),
                        detail: format!(
                            "Structural stop {} · Target 1 trim {} · Trailing stop armed on winners · Horizon {}d.",
                            stop_str,
                            tp_str,
                            exec_proposal
                                .swing_plan
                                .as_ref()
                                .map(|s| s.horizon_days)
                                .unwrap_or(14)
                        ),
                        chart_index: Some(o.trigger_index),
                        evidence_refs: vec![],
                    });
                    tracing::info!(
                        day = %day_iso,
                        opp_id = %opp_id,
                        symbol = %proposal.symbol,
                        qty = sqty,
                        entry = %entry_px.format_usd(),
                        stop = %stop_str,
                        target1 = %tp_str,
                        slot = format!("{}/{}", trades_today + 1, policy.risk.max_new_trades_per_day),
                        "SWING POSITION OPENED & MULTI-DAY EXIT SUPERVISION ARMED"
                    );
                }
                Ok(SubmissionOutcome::Vetoed(dec)) => {
                    o.status = OpportunityStatus::Blocked;
                    o.risk = dec.assessment;
                    o.timeline.push(TimelineEvent {
                        time_et: format!("{day_label} 11:30"),
                        actor: TimelineActor::Risk,
                        label: "Risk gate vetoed".into(),
                        detail: o.risk.summary.clone(),
                        chart_index: Some(o.trigger_index),
                        evidence_refs: vec!["E5".into()],
                    });
                }
                Ok(other) => {
                    o.status = OpportunityStatus::Blocked;
                    o.risk.summary = format!("Order not filled ({other:?}).");
                }
                Err(err) => {
                    o.status = OpportunityStatus::Blocked;
                    o.risk.summary = format!("Execution error: {err}");
                }
            }
            o.clone()
        }
    };

    save_and_broadcast_opp(ctx, updated, true).await;
}

async fn tick_open_swing_positions(
    ctx: &SwingContext,
    day_iso: &str,
    _phase_et: &str,
    phase_dt: DateTime<Utc>,
    append_daily_bar: bool,
    bar_index_by_sym: &HashMap<String, HashMap<String, usize>>,
    series_by_sym: &HashMap<String, SwingSymbolSeries>,
) {
    let prices_snap = ctx.prices.lock().await.clone();
    let realized_snap = ctx.realized_pnl_by_opp.lock().await.clone();
    let mut marks = Vec::new();
    let mut open_to_check = Vec::new();
    let mut chart_updates = Vec::new();

    {
        let mut opps = ctx.opportunities.lock().await;
        for opp in opps.values_mut() {
            let Some(p) = prices_snap.get(&opp.symbol) else {
                continue;
            };
            opp.mark_price = p.price;
            opp.session_move_bps = Bps(compute_move_bps(p.price, p.prev_close));
            if opp.status == OpportunityStatus::Open {
                let locked = realized_snap.get(&opp.id).copied().unwrap_or(Money::ZERO);
                let gross = (p.price - opp.entry_price)
                    * opp.signed_qty
                    * opp.instrument.multiplier();
                opp.pnl = (locked + gross - opp.fee).round_cents();
                // Reflect any ratcheted trailing stop visually on the opportunity stop line
                if let Some(sup) = ctx.engine.active_supervision(&opp.id)
                    && let Some(trail) = sup.trailing_stop_price
                {
                    let is_long = opp.signed_qty >= 0;
                    if (is_long && trail > opp.proposal.stop_price)
                        || (!is_long && trail < opp.proposal.stop_price)
                    {
                        opp.proposal.stop_price = trail;
                    }
                }
                open_to_check.push((opp.id.clone(), p.price));
            }
            marks.push(MarkTick {
                opportunity_id: opp.id.clone(),
                symbol: opp.symbol.clone(),
                mark_price: opp.mark_price,
                pnl: opp.pnl,
                mark_age_ms: 42,
                session_move_bps: opp.session_move_bps.0,
            });

            if append_daily_bar
                && let Some(&bidx) = bar_index_by_sym
                    .get(&opp.symbol)
                    .and_then(|m| m.get(day_iso))
                && let Some(ss) = series_by_sym.get(&opp.symbol)
            {
                let bar = &ss.bars[bidx];
                let lbl = format_day_label(day_iso);
                if opp.series.last().map(|pt| pt.time_et.as_str()) != Some(lbl.as_str()) {
                    opp.series.push(PricePoint {
                        time_et: lbl,
                        price: money_from_f64(bar.c),
                        volume: bar.v,
                        is_trigger: false,
                    });
                    chart_updates.push(opp.clone());
                }
            }
        }
    }

    if !marks.is_empty() {
        ctx.state.ws_hub.broadcast(WsServerMessage::MarkBatch {
            as_of_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            marks,
        });
    }

    for opp in chart_updates {
        save_and_broadcast_opp(ctx, opp, false).await;
    }

    for (opp_id, mark_px) in open_to_check {
        if let Ok(Some(exit_out)) = ctx
            .engine
            .evaluate_protective_exit(&opp_id, mark_px, phase_dt)
            .await
        {
            apply_swing_exit_update(ctx, &opp_id, exit_out, day_iso, None).await;
        }
    }
}

async fn apply_swing_exit_update(
    ctx: &SwingContext,
    opp_id: &str,
    exit_out: cream_account::ExitOutcome,
    day_iso: &str,
    custom_note: Option<String>,
) {
    ctx.broker_events.fetch_add(1, Ordering::Relaxed);
    let fill_px = exit_out
        .closing_postings
        .first()
        .map(|p| p.price)
        .unwrap_or(Money::ZERO);
    let closed_shares: i64 = exit_out
        .closing_postings
        .iter()
        .map(|p| p.signed_qty.abs())
        .sum();
    let exit_fee: Money = exit_out
        .closing_postings
        .iter()
        .map(|p| p.fee)
        .fold(Money::ZERO, |a, b| a + b);
    let day_label = format_day_label(day_iso);

    let active_sup = ctx.engine.active_supervision(opp_id);
    let is_partial_trim = exit_out.trigger == ExitTrigger::TakeProfitTrim && active_sup.is_some();

    let updated = {
        let mut opps = ctx.opportunities.lock().await;
        let Some(o) = opps.get_mut(opp_id) else {
            return;
        };
        o.fee = (o.fee + exit_fee).round_cents();
        o.mark_price = fill_px;

        let chart_idx = o.series.len().saturating_sub(1);
        if is_partial_trim {
            let rem_qty = active_sup.as_ref().map(|s| s.signed_qty).unwrap_or(0);
            let total_locked = {
                let mut map = ctx.realized_pnl_by_opp.lock().await;
                let entry = map.entry(opp_id.to_string()).or_insert(Money::ZERO);
                *entry = (*entry + exit_out.realized_pnl).round_cents();
                *entry
            };
            o.signed_qty = rem_qty;
            o.proposal.stop_price = active_sup
                .as_ref()
                .map(|s| s.stop_price)
                .unwrap_or(o.entry_price);
            let runner_unreal =
                (fill_px - o.entry_price) * rem_qty * o.instrument.multiplier();
            o.pnl = (total_locked + runner_unreal - o.fee).round_cents();
            o.timeline.push(TimelineEvent {
                time_et: format!("{day_label} 14:00"),
                actor: TimelineActor::PartialFill,
                label: format!(
                    "Target 1 partial trim: sold {closed_shares} sh @ {}",
                    fill_px.format_usd()
                ),
                detail: format!(
                    "Locked realized P&L {} · Stop raised to breakeven {} · {} runner sh riding trailing stop.",
                    exit_out.realized_pnl.format_signed_usd(),
                    o.entry_price.format_usd(),
                    rem_qty.abs()
                ),
                chart_index: Some(chart_idx),
                evidence_refs: vec![],
            });
            tracing::info!(
                day = %day_iso,
                opp_id = %opp_id,
                symbol = %o.symbol,
                trimmed = closed_shares,
                remaining = rem_qty,
                price = %fill_px.format_usd(),
                realized = %exit_out.realized_pnl.format_signed_usd(),
                "TARGET 1 PARTIAL TRIM EXECUTED -> STOP AT BREAKEVEN, RUNNER ON TRAILING STOP"
            );
        } else {
            o.status = OpportunityStatus::Closed;
            o.exit_price = Some(fill_px);
            o.pnl = exit_out.realized_pnl;
            let label = match exit_out.trigger {
                ExitTrigger::StopLoss => format!("Structural stop-loss hit @ {}", fill_px.format_usd()),
                ExitTrigger::TrailingStop => format!("Trailing stop locked gains @ {}", fill_px.format_usd()),
                ExitTrigger::TakeProfitTrim => format!("Take-profit closed @ {}", fill_px.format_usd()),
                ExitTrigger::HorizonExpired => format!("Swing horizon expired @ {}", fill_px.format_usd()),
                ExitTrigger::ThesisInvalidated => format!("Thesis invalidated exit @ {}", fill_px.format_usd()),
                ExitTrigger::EmergencyFlatten => format!("Emergency flatten @ {}", fill_px.format_usd()),
            };
            let detail = custom_note.unwrap_or_else(|| {
                format!(
                    "Deterministic swing exit closed {closed_shares} sh. Reconciled FIFO realized P&L: {}.",
                    exit_out.realized_pnl.format_signed_usd()
                )
            });
            o.timeline.push(TimelineEvent {
                time_et: format!("{day_label} 16:00"),
                actor: TimelineActor::Exit,
                label,
                detail,
                chart_index: Some(chart_idx),
                evidence_refs: vec![],
            });
            tracing::info!(
                day = %day_iso,
                opp_id = %opp_id,
                symbol = %o.symbol,
                trigger = ?exit_out.trigger,
                exit_price = %fill_px.format_usd(),
                realized_pnl = %exit_out.realized_pnl.format_signed_usd(),
                "SWING POSITION CLOSED AUTOMATICALLY"
            );
        }
        o.clone()
    };

    save_and_broadcast_opp(ctx, updated, true).await;
}

#[allow(clippy::too_many_arguments)]
async fn broadcast_swing_tape_ticker(
    ctx: &SwingContext,
    tape: &CapturedSwingTape,
    day_num: u64,
    total_days: u64,
    day_iso: &str,
    phase_et: &str,
    finished: bool,
    policy: &PolicyConfig,
) {
    let prices_snap = ctx.prices.lock().await.clone();
    let latest_status_by_sym: HashMap<String, OpportunityStatus> = ctx
        .opportunities
        .lock()
        .await
        .values()
        .map(|o| (o.symbol.clone(), o.status))
        .collect();
    let trades_today = ctx
        .trades_by_day
        .lock()
        .await
        .get(day_iso)
        .copied()
        .unwrap_or(0);

    // Show top 16 most active / catalyst / open tickers across all 6 segments in the live tape bar
    let mut rows: Vec<(f64, TapeTickerRow)> = prices_snap
        .values()
        .map(|p| {
            let status = latest_status_by_sym.get(&p.symbol).copied();
            let state_label = match status {
                Some(st) => st.label().to_string(),
                None if p.has_catalyst => "Catalyst".to_string(),
                None => "Scanning".to_string(),
            };
            let priority = match status {
                Some(OpportunityStatus::Researching | OpportunityStatus::Voting) => 1000.0,
                Some(OpportunityStatus::Open) => 500.0,
                _ if p.has_catalyst => 200.0 + p.rel_vol * 10.0,
                _ => p.rel_vol * 10.0,
            };
            let row = TapeTickerRow {
                symbol: p.symbol.clone(),
                sector: p.segment.label().to_string(),
                last_price: p.price,
                session_move_bps: compute_move_bps(p.price, p.prev_close),
                spread_bps: 8,
                turnover_multiple: p.rel_vol,
                has_catalyst: p.has_catalyst,
                state_label,
            };
            (priority, row)
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let tickers: Vec<TapeTickerRow> = rows.into_iter().take(16).map(|(_, r)| r).collect();

    let ev_cnt = ctx.events_processed.load(Ordering::Relaxed);
    let news_cnt = ctx.news_processed.load(Ordering::Relaxed);
    let broker_cnt = ctx.broker_events.load(Ordering::Relaxed);

    ctx.state.ws_hub.broadcast(WsServerMessage::TapeTicker {
        tape_date: format!("Day {day_num}/{total_days} · {}", format_day_label(day_iso)),
        tape_time_et: phase_et.to_string(),
        elapsed_secs: day_num,
        duration_secs: total_days,
        events_processed: ev_cnt,
        news_processed: news_cnt,
        finished,
        trades_today,
        max_trades_per_day: policy.risk.max_new_trades_per_day,
        tickers,
    });

    let now_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    *ctx.state.live_telemetry.write().await = Some(LiveFeedTelemetry {
        sip_endpoint: format!(
            "swing://alpaca-6seg [Day {day_num}/{total_days} · {day_iso} {}]",
            if finished { "DONE" } else { "LIVE" }
        ),
        news_endpoint: "intel://grok-x+kalshi+polymarket+finra+fred+papers".into(),
        broker_endpoint: format!("paper-swing://{} (0-5/day)", policy.researcher_model),
        coverage: CoverageLevel::FullSip,
        subscribed_symbols: tape.symbols.len(),
        sip_events_processed: ev_cnt,
        news_events_processed: news_cnt,
        broker_events_processed: broker_cnt,
        last_event_utc: now_utc.clone(),
    });
}

// =============================================================================
// Live Monday-Ready 6-Segment Paper Swing Engine (`cream serve --live-swing`)
// =============================================================================

/// Connects directly to live Alpaca SIP (`wss://stream.data.alpaca.markets/v2/sip`) and Alpaca News
/// (`wss://stream.data.alpaca.markets/v1beta1/news`) across all 180 curated 6-segment US equities,
/// running the exact 3-tier External Intel -> Researcher LLM -> OpenRouter 3+2 Committee -> Swing RiskGate pipeline.
pub fn spawn_live_swing_engine(state: Arc<AppState>, max_trades_per_day: usize, max_spend_usd: f64) {
    tokio::spawn(async move {
        if let Err(err) = run_live_swing_engine(state, max_trades_per_day, max_spend_usd).await {
            tracing::error!(error = %err, "Live 6-segment Alpaca swing engine stopped");
        }
    });
}

async fn run_live_swing_engine(
    state: Arc<AppState>,
    max_trades_per_day: usize,
    max_spend_usd: f64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let pol = {
        let mut p = PolicyConfig::swing_banger_default();
        p.mode = state.config.mode;
        p.risk.max_new_trades_per_day = max_trades_per_day;
        p.daily_inference_budget_usd = max_spend_usd;
        p.version = state.policy_cache.read().await.version + 1;
        p.updated_by = "live-swing".into();
        p.updated_utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let _ = state
            .write_store
            .commit_policy(
                p.clone(),
                &format!(
                    "Started live 6-segment Alpaca swing engine (0-{max_trades_per_day} trades/day, researcher={})",
                    p.researcher_model
                ),
                0,
            )
            .await;
        *state.policy_cache.write().await = p.clone();
        p
    };

    let api_key = std::env::var("OPENROUTER_API_KEY").map_err(|_| {
        "OPENROUTER_API_KEY must be set in .env for Tier 1 Researcher LLM + Tier 2 Decision Panel"
    })?;
    let or_cfg = OpenRouterConfig::new(api_key).with_daily_budget_usd(max_spend_usd);
    let openrouter_panel = Arc::new(OpenRouterDecisionsClient::new(or_cfg)?);
    let researcher = Arc::new(EnvelopeResearcherClient::from_env()?);
    let intel_client = Arc::new(ExternalIntelClient::from_env());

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

    let universe: Vec<&'static cream_core::universe::SegmentTicker> = CURATED_UNIVERSE
        .iter()
        .filter(|t| pol.enabled_segments.contains(&t.segment))
        .collect();
    let symbols: Vec<String> = universe.iter().map(|t| t.symbol.to_string()).collect();

    // Bootstrap 25-day historical daily bars from Alpaca REST so live intraday scanner has true
    // 20d avg daily volume, 14d ATR %, 5d/20d returns, 20d high, and segment/market breadth from 09:30 ET!
    let mut series_by_sym = bootstrap_alpaca_daily_baselines(&universe).await;
    let mut initial_prices = HashMap::new();
    let mut live_vol_today: HashMap<String, u64> = HashMap::new();
    let mut live_nbbo: HashMap<String, (Money, Money)> = HashMap::new();

    for t in &universe {
        if let Some(ss) = series_by_sym.get(t.symbol)
            && let Some(last_b) = ss.bars.last()
        {
            let px = money_from_f64(last_b.c);
            broker.set_mark_price(t.symbol, px);
            initial_prices.insert(
                t.symbol.to_string(),
                LiveSwingPrice {
                    symbol: t.symbol.to_string(),
                    company: t.company.to_string(),
                    segment: t.segment,
                    price: px,
                    prev_close: px,
                    rel_vol: 1.0,
                    has_catalyst: false,
                },
            );
        }
    }

    let ctx = Arc::new(SwingContext {
        state: Arc::clone(&state),
        engine,
        broker,
        intel_client,
        researcher,
        openrouter_panel,
        trader: TradingAgent::default(),
        shadow_five: true,
        opportunities: Mutex::new(BTreeMap::new()),
        prices: Mutex::new(initial_prices),
        last_symbol_day: Mutex::new(HashMap::new()),
        trades_by_day: Mutex::new(HashMap::new()),
        realized_pnl_by_opp: Mutex::new(HashMap::new()),
        seq_counter: AtomicUsize::new(0),
        events_processed: AtomicU64::new(0),
        news_processed: AtomicU64::new(0),
        broker_events: AtomicU64::new(0),
    });

    let mut stock_cfg = StockStreamConfig::from_env(StockFeedTier::Sip)?;
    stock_cfg.subscription = StockSubscription {
        trades: symbols.clone(),
        quotes: symbols.clone(),
        bars: symbols.clone(),
        daily_bars: symbols.clone(),
        ..Default::default()
    };
    let mut news_cfg = NewsStreamConfig::from_env()?;
    news_cfg.symbols = symbols.clone();

    tracing::info!(
        symbols = symbols.len(),
        bootstrapped_baselines = series_by_sym.len(),
        segments = pol.enabled_segments.len(),
        max_trades_per_day,
        researcher = %pol.researcher_model,
        "Live 6-segment Alpaca SIP + News swing engine wired end-to-end and listening (Monday-ready)"
    );

    let (tx, mut rx) = mpsc::channel::<MarketEvent>(4096);
    let tx_stock = tx.clone();
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(2);
        loop {
            let stream = AlpacaStockStream::new(stock_cfg.clone());
            match stream.run_once(&tx_stock).await {
                Ok(()) => backoff = Duration::from_secs(2),
                Err(err) => {
                    tracing::warn!(error = %err, retry_secs = backoff.as_secs(), "Alpaca SIP stream disconnected; reconnecting");
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    });
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(2);
        loop {
            let stream = AlpacaNewsStream::new(news_cfg.clone());
            match stream.run_once(&tx).await {
                Ok(()) => backoff = Duration::from_secs(2),
                Err(err) => {
                    tracing::warn!(error = %err, retry_secs = backoff.as_secs(), "Alpaca News stream disconnected; reconnecting");
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    });

    let universe_set: HashSet<String> = symbols.iter().cloned().collect();
    let evaluating_syms: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let mut recent_news_by_sym: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut last_ticker_broadcast = Instant::now();

    while let Some(ev) = rx.recv().await {
        let now_utc = Utc::now();
        let today_iso = now_utc.format("%Y-%m-%d").to_string();
        let day_ord = now_utc.date_naive().to_epoch_days().max(0) as usize;

        match ev {
            MarketEvent::Quote(q) => {
                ctx.events_processed.fetch_add(1, Ordering::Relaxed);
                if q.bid_price.is_positive() && q.ask_price.is_positive() {
                    live_nbbo.insert(q.symbol.clone(), (q.bid_price, q.ask_price));
                }
            }
            MarketEvent::Trade(tr) => {
                let ev_cnt = ctx.events_processed.fetch_add(1, Ordering::Relaxed) + 1;
                let cum_vol = live_vol_today.entry(tr.symbol.clone()).or_insert(0);
                *cum_vol = cum_vol.saturating_add(tr.size);
                ctx.broker.set_mark_price(&tr.symbol, tr.price);

                let rel_vol = series_by_sym
                    .get(&tr.symbol)
                    .map(|ss| {
                        let avg = average_daily_volume(&ss.bars);
                        (*cum_vol as f64 / avg.max(1.0)).max(0.1)
                    })
                    .unwrap_or(1.0);

                if let Some(lp) = ctx.prices.lock().await.get_mut(&tr.symbol) {
                    lp.price = tr.price;
                    lp.rel_vol = rel_vol;
                }

                // Evaluate protective exits & trailing stops on any open position for this symbol
                let open_id = {
                    let opps = ctx.opportunities.lock().await;
                    opps.values()
                        .find(|o| o.symbol == tr.symbol && o.status == OpportunityStatus::Open)
                        .map(|o| o.id.clone())
                };
                if let Some(opp_id) = open_id
                    && let Ok(Some(exit_out)) = ctx
                        .engine
                        .evaluate_protective_exit(&opp_id, tr.price, now_utc)
                        .await
                {
                    apply_swing_exit_update(&ctx, &opp_id, exit_out, &today_iso, None).await;
                }

                if ev_cnt.is_multiple_of(500) || last_ticker_broadcast.elapsed() >= Duration::from_secs(2) {
                    last_ticker_broadcast = Instant::now();
                    broadcast_live_swing_ticker(&ctx, &today_iso, symbols.len(), &pol).await;
                }
            }
            MarketEvent::DailyBar(db) => {
                ctx.events_processed.fetch_add(1, Ordering::Relaxed);
                live_vol_today.insert(db.symbol.clone(), db.volume);
                if let Some(ss) = series_by_sym.get_mut(&db.symbol) {
                    let rec = DailyBarRec {
                        d: today_iso.clone(),
                        o: db.open.as_f64(),
                        h: db.high.as_f64(),
                        l: db.low.as_f64(),
                        c: db.close.as_f64(),
                        v: db.volume,
                    };
                    if ss.bars.last().is_some_and(|b| b.d == today_iso) {
                        *ss.bars.last_mut().unwrap() = rec;
                    } else {
                        ss.bars.push(rec);
                    }
                }
            }
            MarketEvent::News(news) => {
                ctx.news_processed.fetch_add(1, Ordering::Relaxed);
                let matched_syms: Vec<String> = news
                    .symbols
                    .iter()
                    .filter(|s| universe_set.contains(*s))
                    .cloned()
                    .collect();
                let primary_sym = matched_syms
                    .first()
                    .cloned()
                    .or_else(|| news.symbols.first().cloned())
                    .unwrap_or_else(|| "MKT".into());
                let item = NewsItem {
                    id: format!("LIVE-NEWS-{}", news.id),
                    symbol: primary_sym.clone(),
                    opportunity_id: String::new(),
                    day_label: now_utc.format("%b %-d").to_string(),
                    published_et: format_et_hms_ms(news.created_at),
                    received_et: format_et_hms_ms(news.received_at),
                    source: news.source.clone(),
                    headline: news.headline.clone(),
                    is_market_wide: news.symbols.len() > 2,
                    catalyst: classify_swing_catalyst(&news.headline),
                };
                if let Ok(Some(seq)) = state.write_store.insert_news_item(&item).await {
                    state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                        cursor: seq,
                        committed_utc: now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        event: JournalEventPayload::NewsPublished { item },
                    });
                }

                for sym in matched_syms {
                    recent_news_by_sym
                        .entry(sym.clone())
                        .or_default()
                        .insert(0, (news.headline.clone(), news.summary.clone()));
                    if let Some(lp) = ctx.prices.lock().await.get_mut(&sym) {
                        lp.has_catalyst = true;
                    }

                    // 1. Check live adverse news against an existing OPEN swing position
                    let open_match = {
                        let opps = ctx.opportunities.lock().await;
                        opps.values()
                            .find(|o| o.symbol == sym && o.status == OpportunityStatus::Open)
                            .map(|o| {
                                let thesis = o
                                    .proposal
                                    .swing_plan
                                    .as_ref()
                                    .map(|sp| sp.researcher_thesis.clone())
                                    .unwrap_or_else(|| o.headline.clone());
                                (o.id.clone(), thesis, o.entry_price, o.signed_qty)
                            })
                    };
                    if let Some((opp_id, thesis, entry_px, sqty)) = open_match {
                        if is_adverse_headline(&news.headline) {
                            let cur_px = ctx
                                .prices
                                .lock()
                                .await
                                .get(&sym)
                                .map(|p| p.price)
                                .unwrap_or(entry_px);
                            let pnl_pct = if entry_px.is_positive() {
                                let sign = if sqty < 0 { -1.0 } else { 1.0 };
                                sign * ((cur_px.as_f64() - entry_px.as_f64()) / entry_px.as_f64())
                                    * 100.0
                            } else {
                                0.0
                            };
                            let ctx_c = Arc::clone(&ctx);
                            let pol_c = pol.clone();
                            let h_c = news.headline.clone();
                            let sym_c = sym.clone();
                            let day_c = today_iso.clone();
                            tokio::spawn(async move {
                                match ctx_c
                                    .researcher
                                    .review_adverse_news(&pol_c, &sym_c, &thesis, &h_c, pnl_pct)
                                    .await
                                {
                                    AdverseNewsVerdict::ExitInvalidated { reason, latency_ms } => {
                                        if let Ok(exit_out) = ctx_c
                                            .engine
                                            .execute_thesis_invalidation_exit(&opp_id, cur_px, Utc::now())
                                            .await
                                        {
                                            apply_swing_exit_update(
                                                &ctx_c,
                                                &opp_id,
                                                exit_out,
                                                &day_c,
                                                Some(format!(
                                                    "Thesis invalidated ({latency_ms} ms): {reason}"
                                                )),
                                            )
                                            .await;
                                        }
                                    }
                                    AdverseNewsVerdict::Hold { reason, latency_ms } => {
                                        let maybe_opp = {
                                            let mut opps = ctx_c.opportunities.lock().await;
                                            opps.get_mut(&opp_id).map(|opp| {
                                                opp.timeline.push(TimelineEvent {
                                                    time_et: format_et_hms_ms(Utc::now()),
                                                    actor: TimelineActor::Researcher,
                                                    label: format!(
                                                        "Adverse news reviewed -> HOLD ({latency_ms} ms)"
                                                    ),
                                                    detail: format!(
                                                        "Headline: \"{h_c}\" · Verdict: {reason}"
                                                    ),
                                                    chart_index: Some(
                                                        opp.series.len().saturating_sub(1),
                                                    ),
                                                    evidence_refs: vec![],
                                                });
                                                opp.clone()
                                            })
                                        };
                                        if let Some(o) = maybe_opp {
                                            save_and_broadcast_opp(&ctx_c, o, false).await;
                                        }
                                    }
                                }
                            });
                        }
                        continue;
                    }

                    // 2. Otherwise check if this live breaking catalyst triggers the selective 0-5/day pipeline!
                    if !is_swing_catalyst_headline(&news.headline) {
                        continue;
                    }
                    let trades_today = ctx
                        .trades_by_day
                        .lock()
                        .await
                        .get(&today_iso)
                        .copied()
                        .unwrap_or(0);
                    if trades_today >= pol.risk.max_new_trades_per_day {
                        continue;
                    }
                    let on_cd = ctx.last_symbol_day.lock().await.get(&sym).is_some_and(|&d| {
                        day_ord.saturating_sub(d) < pol.risk.symbol_cooldown_days as usize
                    });
                    if on_cd {
                        continue;
                    }
                    if !evaluating_syms.lock().await.insert(sym.clone()) {
                        continue;
                    }

                    let Some(ticker_meta) = lookup_ticker(&sym) else {
                        evaluating_syms.lock().await.remove(&sym);
                        continue;
                    };
                    let Some(lp) = ctx.prices.lock().await.get(&sym).cloned() else {
                        evaluating_syms.lock().await.remove(&sym);
                        continue;
                    };
                    let ret_1d_bps = compute_move_bps(lp.price, lp.prev_close);
                    // Require selective live confirmation: >= 3.0% move and >= 1.5x daily volume (or early-session surge)
                    if ret_1d_bps < 300 || lp.rel_vol < 1.5 {
                        evaluating_syms.lock().await.remove(&sym);
                        continue;
                    }

                    let (bid, ask) = live_nbbo.get(&sym).copied().unwrap_or_else(|| {
                        let half = money_from_f64((lp.price.as_f64() * 0.0004).max(0.01));
                        ((lp.price - half).round_cents(), (lp.price + half).round_cents())
                    });
                    let (ret_5d_bps, ret_20d_bps, atr_14_pct, pct_from_20d_high, series_pts) =
                        compute_live_symbol_metrics(
                            series_by_sym.get(&sym),
                            lp.price,
                            *live_vol_today.get(&sym).unwrap_or(&0),
                            &today_iso,
                        );
                    let (seg_1d, mkt_1d) = compute_live_breadth(&ctx, ticker_meta.segment).await;

                    let news_entries = recent_news_by_sym.get(&sym).cloned().unwrap_or_default();
                    let recent_headlines: Vec<String> = news_entries
                        .iter()
                        .take(5)
                        .map(|(h, s)| {
                            if s.trim().is_empty() {
                                h.clone()
                            } else {
                                format!("{h} — {}", s.trim())
                            }
                        })
                        .collect();
                    let catalyst_summary =
                        Some(news.summary.trim().to_string()).filter(|s| !s.is_empty());

                    let ctx_c = Arc::clone(&ctx);
                    let pol_c = pol.clone();
                    let eval_guard = Arc::clone(&evaluating_syms);
                    let sym_c = sym.clone();
                    let company_c = ticker_meta.company.to_string();
                    let segment_c = ticker_meta.segment;
                    let headline_c = news.headline.clone();
                    let day_c = today_iso.clone();

                    tokio::spawn(async move {
                        let live_cand = LiveRuntimeCandidate {
                            symbol: sym_c.clone(),
                            company: company_c,
                            segment: segment_c,
                            day_ord,
                            day_iso: day_c,
                            mark_price: lp.price,
                            bid,
                            ask,
                            ret_1d_bps,
                            ret_5d_bps,
                            ret_20d_bps,
                            segment_ret_1d_bps: seg_1d,
                            market_ret_1d_bps: mkt_1d,
                            rel_vol: lp.rel_vol,
                            atr_14_pct,
                            pct_from_20d_high,
                            headline: headline_c,
                            catalyst_summary,
                            recent_headlines,
                            series: series_pts,
                        };
                        evaluate_live_market_candidate(&ctx_c, &pol_c, live_cand).await;
                        eval_guard.lock().await.remove(&sym_c);
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

struct LiveRuntimeCandidate {
    symbol: String,
    company: String,
    segment: MarketSegment,
    day_ord: usize,
    day_iso: String,
    mark_price: Money,
    bid: Money,
    ask: Money,
    ret_1d_bps: i64,
    ret_5d_bps: i64,
    ret_20d_bps: i64,
    segment_ret_1d_bps: i64,
    market_ret_1d_bps: i64,
    rel_vol: f64,
    atr_14_pct: f64,
    pct_from_20d_high: f64,
    headline: String,
    catalyst_summary: Option<String>,
    recent_headlines: Vec<String>,
    series: Vec<PricePoint>,
}

async fn evaluate_live_market_candidate(
    ctx: &SwingContext,
    policy: &PolicyConfig,
    cand: LiveRuntimeCandidate,
) {
    let now_utc = Utc::now();
    let day_label = format_day_label(&cand.day_iso);
    let symbol_on_cooldown = {
        let mut cd = ctx.last_symbol_day.lock().await;
        let on_cd = cd
            .get(&cand.symbol)
            .is_some_and(|&d| cand.day_ord.saturating_sub(d) < policy.risk.symbol_cooldown_days as usize);
        cd.insert(cand.symbol.clone(), cand.day_ord);
        on_cd
    };

    let seq_index = ctx.seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let opp_id = format!("{}-{:03}", cand.symbol, seq_index);
    let trigger_index = cand.series.len().saturating_sub(1);
    let mut pending_sources = vec![
        "X.com (Grok)".to_string(),
        "Kalshi".to_string(),
        "Polymarket".to_string(),
        "FINRA".to_string(),
        "FRED Macro".to_string(),
    ];
    if cand.segment.benefits_from_academic_papers() {
        pending_sources.push("Papers (OpenAlex/S2)".to_string());
    }

    let placeholder_proposal = Proposal {
        id: format!("P{seq_index}"),
        action: Side::LongEquity.action_code().into(),
        symbol: cand.symbol.clone(),
        instrument: Instrument::Equity {
            symbol: cand.symbol.clone(),
        },
        side: Side::LongEquity,
        requested_qty: 0,
        max_qty: 0,
        limit_price: cand.ask,
        stop_price: money_from_f64(cand.mark_price.as_f64() * 0.94),
        cancel_unfilled_after_s: policy.risk.cancel_unfilled_after_s,
        horizon_seconds: policy.risk.default_horizon_seconds,
        horizon_anchor: "first_fill".into(),
        exit_by_horizon: true,
        invalidate_if: vec![],
        question: format!(
            "Gathering live external intelligence for {} ({}) before Tier 1 Researcher LLM drafts swing envelope…",
            cand.symbol, cand.company
        ),
        playbook: policy.strategy_version.clone(),
        as_of_utc: now_utc.to_rfc3339(),
        expires_utc: (now_utc + ChronoDuration::seconds(120)).to_rfc3339(),
        swing_plan: None,
    };
    let placeholder_req = DecisionRequest {
        model: policy
            .core_voters
            .first()
            .map(|v| v.model_id.clone())
            .unwrap_or_else(|| "typesafe/jev-1.16".into()),
        provider: cream_core::ballot::ProviderRouting {
            only: vec![
                policy
                    .core_voters
                    .first()
                    .map(|v| v.provider_only.clone())
                    .unwrap_or_else(|| "typesafe/zdr".into()),
            ],
            allow_fallbacks: false,
        },
        state: cream_core::ballot::BallotState {
            fixture: "live_swing".into(),
            case: opp_id.clone(),
            revision: 1,
            as_of_utc: now_utc.to_rfc3339(),
            expires_utc: (now_utc + ChronoDuration::seconds(120)).to_rfc3339(),
            playbook: policy.strategy_version.clone(),
            proposal: cream_core::ballot::BallotProposal {
                id: placeholder_proposal.id.clone(),
                action: placeholder_proposal.action.clone(),
                symbol: cand.symbol.clone(),
                max_entry_usd: cand.ask.format_plain_2dp(),
                max_shares: 0,
                horizon_seconds: policy.risk.default_horizon_seconds,
                invalidate_if: vec![],
                cancel_unfilled_after_s: policy.risk.cancel_unfilled_after_s,
                exit_by_horizon: true,
                requested_shares: 0,
                horizon_anchor: "first_fill".into(),
                question: placeholder_proposal.question.clone(),
            },
            facts: BTreeMap::new(),
        },
        questions: swing_investment_committee_questions(),
    };

    let opp = Opportunity {
        seq_index,
        id: opp_id.clone(),
        symbol: cand.symbol.clone(),
        revision: 1,
        date_iso: cand.day_iso.clone(),
        day_label: day_label.clone(),
        detected_et: format_et_hms_ms(now_utc)[..8].to_string(),
        news_at_et: format_et_hms_ms(now_utc)[..8].to_string(),
        status: OpportunityStatus::Researching,
        side: Side::LongEquity,
        instrument: Instrument::Equity {
            symbol: cand.symbol.clone(),
        },
        catalyst: classify_swing_catalyst(&cand.headline),
        headline: cand.headline.clone(),
        shock_group: Some(cand.segment.label().to_string()),
        playbook: policy.strategy_version.clone(),
        baseline_version: "alpaca_live_20d_v1".into(),
        mark_price: cand.mark_price,
        mark_age_ms: 42,
        mark_stale: false,
        entry_price: Money::ZERO,
        exit_price: None,
        signed_qty: 0,
        fee: Money::ZERO,
        pnl: Money::ZERO,
        session_move_bps: Bps(cand.ret_1d_bps),
        sector_rel_bps: Bps(cand.ret_1d_bps - cand.segment_ret_1d_bps),
        dollar_volume_multiple: cand.rel_vol,
        rank_score: 90.0,
        is_highlight: true,
        is_newer_burst: true,
        proposal: placeholder_proposal,
        packet_digest: "pending_researcher".into(),
        sample_ballot_request: placeholder_req,
        evidence: vec![],
        ballots: vec![],
        tally: ConsensusTally {
            panel_size: policy.core_voters.len(),
            required_yes: (policy.core_voters.len() / 2) + 1,
            yes_count: 0,
            no_count: 0,
            invalid_or_abstain: 0,
            outcome: ConsensusOutcome::Pending,
            locked_at_et: None,
            final_at_et: None,
            locked_by_voters: vec![],
            late_dissenters: vec![],
            deterministic_summary:
                "Stage 1: Gathering live X.com, Kalshi, Polymarket, FINRA, FRED & academic intel…"
                    .into(),
        },
        shadow_five: None,
        risk: RiskAssessment {
            passed: false,
            quote_age_ms: 42,
            spread_bps: Bps(8),
            borrow_confirmed: None,
            veto_reason: None,
            summary: "Awaiting Tier 1 Researcher LLM envelope & Tier 2 committee consensus.".into(),
        },
        timeline: vec![TimelineEvent {
            time_et: format_et_hms_ms(now_utc)[..8].to_string(),
            actor: TimelineActor::Scanner,
            label: format!(
                "{} live catalyst ({:.1}× vol, {:+.1}%)",
                cand.symbol,
                cand.rel_vol,
                cand.ret_1d_bps as f64 / 100.0
            ),
            detail: cand.headline.clone(),
            chart_index: Some(trigger_index),
            evidence_refs: vec![],
        }],
        series: cand.series,
        trigger_index,
        intel: Some(ExternalIntelDossier {
            sources_pending: pending_sources,
            ..Default::default()
        }),
    };
    ctx.opportunities.lock().await.insert(opp_id.clone(), opp.clone());
    save_and_broadcast_opp(ctx, opp, false).await;

    // Stage 1: Live parallel External Intelligence (as_of_date = None -> real-time live wall clock)
    let (intel_tx, mut intel_rx) = mpsc::unbounded_channel::<IntelProgressUpdate>();
    let intel_req = IntelRequest {
        symbol: cand.symbol.clone(),
        company: cand.company.clone(),
        segment: cand.segment,
        headline: cand.headline.clone(),
        as_of_date: None,
    };
    let intel_client = Arc::clone(&ctx.intel_client);
    let intel_handle =
        tokio::spawn(async move { intel_client.gather_live(&intel_req, Some(intel_tx)).await });
    while let Some(update) = intel_rx.recv().await {
        let maybe_opp = {
            let mut opps = ctx.opportunities.lock().await;
            opps.get_mut(&opp_id).map(|o| {
                o.intel = Some(update.dossier.clone());
                o.timeline.push(TimelineEvent {
                    time_et: format_et_hms_ms(Utc::now())[..8].to_string(),
                    actor: TimelineActor::Context,
                    label: format!("{} received", update.source_name),
                    detail: update.summary.clone(),
                    chart_index: Some(o.trigger_index),
                    evidence_refs: vec![],
                });
                o.clone()
            })
        };
        if let Some(o) = maybe_opp {
            save_and_broadcast_opp(ctx, o, false).await;
        }
    }
    let final_dossier = intel_handle.await.unwrap_or_default();

    // Stage 2: Tier 1 Frontier Researcher LLM
    let trades_today = ctx
        .trades_by_day
        .lock()
        .await
        .get(&cand.day_iso)
        .copied()
        .unwrap_or(0);
    let open_positions = ctx.engine.reconciled_open_positions().await.unwrap_or_default();
    let gross_exposure: Money = open_positions
        .iter()
        .map(|p| (p.avg_basis * p.signed_qty.abs() * p.instrument.multiplier()).round_cents())
        .fold(Money::ZERO, |a, b| a + b);
    let avail_bp = (Money::from_cents(1_000_000) - gross_exposure).round_cents();

    let researcher_ctx = SwingCandidateContext {
        case_id: opp_id.clone(),
        symbol: cand.symbol.clone(),
        company: cand.company.clone(),
        segment: cand.segment,
        as_of_utc: Utc::now(),
        trade_date_iso: cand.day_iso.clone(),
        last_price: cand.mark_price,
        bid: cand.bid,
        ask: cand.ask,
        ret_1d_bps: cand.ret_1d_bps,
        ret_5d_bps: cand.ret_5d_bps,
        ret_20d_bps: cand.ret_20d_bps,
        relative_daily_volume: cand.rel_vol,
        atr_14_pct: cand.atr_14_pct,
        pct_from_20d_high: cand.pct_from_20d_high,
        catalyst_headline: cand.headline.clone(),
        catalyst_summary: cand.catalyst_summary.clone(),
        recent_headlines: cand.recent_headlines.clone(),
        segment_ret_1d_bps: Some(cand.segment_ret_1d_bps),
        segment_ret_5d_bps: None,
        segment_ret_20d_bps: None,
        market_ret_1d_bps: Some(cand.market_ret_1d_bps),
        market_ret_5d_bps: None,
        market_ret_20d_bps: None,
        is_historical_replay: false,
        intel: final_dossier.clone(),
        trades_opened_today: trades_today,
        max_trades_per_day: policy.risk.max_new_trades_per_day,
        open_positions_count: open_positions.len(),
        available_buying_power: avail_bp,
    };

    let (proposal, evidence, decision_request, packet_digest, researcher_model, res_latency_ms, raw_thesis) =
        match ctx.researcher.evaluate_candidate(policy, &researcher_ctx).await {
            Ok(ResearcherDecision::Propose {
                proposal,
                evidence,
                decision_request,
                packet_digest,
                researcher_model,
                latency_ms,
                raw_thesis,
            }) => (
                proposal,
                evidence,
                decision_request,
                packet_digest,
                researcher_model,
                latency_ms,
                raw_thesis,
            ),
            Ok(ResearcherDecision::Pass {
                reason,
                conviction_score,
                researcher_model,
                latency_ms,
            }) => {
                let maybe_opp = {
                    let mut opps = ctx.opportunities.lock().await;
                    opps.get_mut(&opp_id).map(|o| {
                        o.status = OpportunityStatus::Passed;
                        o.intel = Some(final_dossier.clone());
                        o.tally.outcome = ConsensusOutcome::Rejected;
                        o.tally.deterministic_summary = format!(
                            "Researcher LLM ({researcher_model}) passed before committee vote (conviction {:.0}%): {reason}",
                            conviction_score * 100.0
                        );
                        o.risk.summary =
                            "Filtered out by Tier 1 Researcher LLM; daily trade slot preserved."
                                .into();
                        o.timeline.push(TimelineEvent {
                            time_et: format_et_hms_ms(Utc::now())[..8].to_string(),
                            actor: TimelineActor::Researcher,
                            label: format!(
                                "Researcher passed ({:.0}% conviction · {latency_ms} ms)",
                                conviction_score * 100.0
                            ),
                            detail: reason,
                            chart_index: Some(o.trigger_index),
                            evidence_refs: vec![],
                        });
                        o.clone()
                    })
                };
                if let Some(o) = maybe_opp {
                    save_and_broadcast_opp(ctx, o, false).await;
                }
                return;
            }
            Err(err) => {
                tracing::warn!(opp_id = %opp_id, error = %err, "Live Researcher LLM failed; failing closed");
                return;
            }
        };

    // Stage 3: Live 3+2 OpenRouter Investment Committee
    let core_slots = policy.core_voters.clone();
    let shadow_slots = policy.shadow_voters.clone();
    let panel_size = core_slots.len();
    let required_yes = (panel_size / 2) + 1;
    let dispatched_et = format_et_hms_ms(Utc::now());
    let voting_opp = {
        let mut opps = ctx.opportunities.lock().await;
        let Some(o) = opps.get_mut(&opp_id) else {
            return;
        };
        o.status = OpportunityStatus::Voting;
        o.side = proposal.side;
        o.proposal = proposal.clone();
        o.evidence = evidence.clone();
        o.sample_ballot_request = decision_request.clone();
        o.packet_digest = packet_digest.clone();
        o.intel = Some(final_dossier.clone());
        o.ballots = core_slots
            .iter()
            .map(|s| pending_ballot(s, &opp_id, 1, &dispatched_et, false))
            .collect();
        o.shadow_five = Some(ShadowEvaluation {
            panel_size: panel_size + shadow_slots.len(),
            required_yes: ((panel_size + shadow_slots.len()) / 2) + 1,
            yes_count: 0,
            no_count: 0,
            would_approve: false,
            agreed_with_core: true,
            extra_ballots: shadow_slots
                .iter()
                .map(|s| pending_ballot(s, &opp_id, 1, &dispatched_et, true))
                .collect(),
            estimated_cost_delta_usd: 0.0001,
        });
        o.timeline.push(TimelineEvent {
            time_et: format_et_hms_ms(Utc::now())[..8].to_string(),
            actor: TimelineActor::Researcher,
            label: format!("Envelope authored by {researcher_model} ({res_latency_ms} ms)"),
            detail: raw_thesis,
            chart_index: Some(o.trigger_index),
            evidence_refs: vec!["E1".into(), "E4".into(), "E5".into()],
        });
        o.clone()
    };
    save_and_broadcast_opp(ctx, voting_opp, false).await;

    struct LiveBallotArrival {
        is_shadow: bool,
        slot_index: usize,
        ballot: VoterBallot,
    }
    let (btx, mut brx) = mpsc::unbounded_channel::<LiveBallotArrival>();
    for (idx, slot) in core_slots.iter().enumerate() {
        let req = clone_for_voter(&decision_request, slot);
        let client = Arc::clone(&ctx.openrouter_panel);
        let slot_c = slot.clone();
        let tx_c = btx.clone();
        let oid = opp_id.clone();
        tokio::spawn(async move {
            let ballot = dispatch_live_voter(&client, &slot_c, &req, &oid, 1).await;
            let _ = tx_c.send(LiveBallotArrival {
                is_shadow: false,
                slot_index: idx,
                ballot,
            });
        });
    }
    for (idx, slot) in shadow_slots.iter().enumerate() {
        let req = clone_for_voter(&decision_request, slot);
        let client = Arc::clone(&ctx.openrouter_panel);
        let slot_c = slot.clone();
        let tx_c = btx.clone();
        let oid = opp_id.clone();
        tokio::spawn(async move {
            let ballot = dispatch_live_voter(&client, &slot_c, &req, &oid, 1).await;
            let _ = tx_c.send(LiveBallotArrival {
                is_shadow: true,
                slot_index: idx,
                ballot,
            });
        });
    }
    drop(btx);

    let mut core_locked = false;
    let mut locked_outcome = ConsensusOutcome::Pending;
    let (mut core_completed, mut yes_count, mut no_count, mut invalid_or_abstain) = (0, 0, 0, 0);
    let mut locked_by = Vec::new();
    let run_id = Uuid::new_v4();
    let empty_idx = HashMap::new();
    let empty_series = HashMap::new();

    while let Some(mut arrival) = brx.recv().await {
        let mut just_locked = None;
        let updated = {
            let mut opps = ctx.opportunities.lock().await;
            let Some(o) = opps.get_mut(&opp_id) else {
                return;
            };
            if !arrival.is_shadow {
                core_completed += 1;
                match arrival.ballot.vote {
                    VoteChoice::Yes => yes_count += 1,
                    VoteChoice::No => no_count += 1,
                    _ => invalid_or_abstain += 1,
                }
                if core_locked {
                    arrival.ballot.counted_at_lock = false;
                    arrival.ballot.arrived_after_lock = true;
                } else {
                    arrival.ballot.counted_at_lock = true;
                    locked_by.push(arrival.ballot.display_name.clone());
                    let rem = panel_size.saturating_sub(core_completed);
                    if yes_count >= required_yes {
                        core_locked = true;
                        locked_outcome = ConsensusOutcome::Approved;
                        just_locked = Some(locked_outcome);
                    } else if yes_count + rem < required_yes {
                        core_locked = true;
                        locked_outcome = if no_count >= required_yes {
                            ConsensusOutcome::Rejected
                        } else {
                            ConsensusOutcome::NoMajority
                        };
                        just_locked = Some(locked_outcome);
                    }
                }
                if let Some(sb) = o.ballots.get_mut(arrival.slot_index) {
                    *sb = arrival.ballot.clone();
                }
                o.tally = ConsensusTally {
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
                        o.tally
                            .locked_at_et
                            .clone()
                            .or_else(|| Some(arrival.ballot.received_et.clone()))
                    } else {
                        None
                    },
                    final_at_et: Some(arrival.ballot.received_et.clone()),
                    locked_by_voters: locked_by.clone(),
                    late_dissenters: vec![],
                    deterministic_summary: format!(
                        "{:?}: {yes_count} Yes / {no_count} No / {invalid_or_abstain} Abstain.",
                        if core_locked {
                            locked_outcome
                        } else {
                            ConsensusOutcome::Pending
                        }
                    ),
                };
                if let Some(out) = just_locked
                    && !out.is_approved()
                {
                    o.status = OpportunityStatus::Passed;
                    o.risk.summary =
                        "Passed by Investment Committee; daily trade slot preserved.".into();
                }
            } else if let Some(ref mut sh) = o.shadow_five
                && let Some(sb) = sh.extra_ballots.get_mut(arrival.slot_index)
            {
                *sb = arrival.ballot.clone();
            }
            if let Some(ref mut sh) = o.shadow_five {
                let comp_core: Vec<VoterBallot> =
                    o.ballots.iter().filter(|b| !b.vote.is_pending()).cloned().collect();
                let comp_extra: Vec<VoterBallot> =
                    sh.extra_ballots.iter().filter(|b| !b.vote.is_pending()).cloned().collect();
                let eval = score_shadow_five(
                    &comp_core,
                    &comp_extra,
                    locked_outcome == ConsensusOutcome::Approved,
                );
                sh.yes_count = eval.yes_count;
                sh.no_count = eval.no_count;
                sh.would_approve = eval.would_approve;
                sh.agreed_with_core = eval.agreed_with_core;
            }
            o.clone()
        };
        if let Ok(seq) = ctx
            .state
            .write_store
            .upsert_opportunity_with_ballots(&updated, run_id)
            .await
        {
            ctx.state.ws_hub.broadcast(WsServerMessage::JournalDelta {
                cursor: seq,
                committed_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                event: JournalEventPayload::OpportunityUpsert {
                    opportunity: Box::new(updated.clone()),
                },
            });
        }
        if just_locked == Some(ConsensusOutcome::Approved) {
            execute_approved_swing_entry(
                ctx,
                &opp_id,
                policy,
                &proposal,
                &updated.tally,
                &cand.day_iso,
                Utc::now(),
                cand.bid,
                cand.ask,
                cand.mark_price,
                symbol_on_cooldown,
                &empty_idx,
                &empty_series,
            )
            .await;
        }
    }
    let _ = day_label;
}

/// Fetches the prior ~35 calendar days (~25 trading days) of daily bars from Alpaca REST `/v2/stocks/bars`
/// for all 6-segment universe symbols so the live Monday engine starts with full 20d volume/ATR/return baselines.
async fn bootstrap_alpaca_daily_baselines(
    universe: &[&'static cream_core::universe::SegmentTicker],
) -> HashMap<String, SwingSymbolSeries> {
    let mut out = HashMap::new();
    let (Ok(api_key), Ok(api_secret)) = (
        std::env::var("ALPACA_KEY").or_else(|_| std::env::var("APCA_API_KEY_ID")),
        std::env::var("ALPACA_SECRET").or_else(|_| std::env::var("APCA_API_SECRET_KEY")),
    ) else {
        return out;
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let start_iso = (Utc::now() - ChronoDuration::days(40))
        .format("%Y-%m-%d")
        .to_string();

    for chunk in universe.chunks(45) {
        let syms_csv = chunk.iter().map(|t| t.symbol).collect::<Vec<_>>().join(",");
        let url = format!(
            "https://data.alpaca.markets/v2/stocks/bars?symbols={syms_csv}&timeframe=1Day&start={start_iso}&limit=5000&adjustment=split&feed=sip"
        );
        let Ok(resp) = http
            .get(&url)
            .header("APCA-API-KEY-ID", &api_key)
            .header("APCA-API-SECRET-KEY", &api_secret)
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(val) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let Some(bars_obj) = val.get("bars").and_then(|v| v.as_object()) else {
            continue;
        };
        for t in chunk {
            let Some(arr) = bars_obj.get(t.symbol).and_then(|v| v.as_array()) else {
                continue;
            };
            let bars: Vec<DailyBarRec> = arr
                .iter()
                .filter_map(|b| {
                    let ts = b.get("t")?.as_str()?;
                    let d = ts.get(..10)?.to_string();
                    Some(DailyBarRec {
                        d,
                        o: b.get("o")?.as_f64()?,
                        h: b.get("h")?.as_f64()?,
                        l: b.get("l")?.as_f64()?,
                        c: b.get("c")?.as_f64()?,
                        v: b.get("v")?.as_u64()?,
                    })
                })
                .collect();
            if !bars.is_empty() {
                out.insert(
                    t.symbol.to_string(),
                    SwingSymbolSeries {
                        symbol: t.symbol.to_string(),
                        company: t.company.to_string(),
                        segment: t.segment,
                        bars,
                    },
                );
            }
        }
    }
    out
}

fn average_daily_volume(bars: &[DailyBarRec]) -> f64 {
    let take = bars.len().min(20);
    if take == 0 {
        return 1.0;
    }
    bars[bars.len() - take..]
        .iter()
        .map(|b| b.v as f64)
        .sum::<f64>()
        / take as f64
}

fn compute_live_symbol_metrics(
    series: Option<&SwingSymbolSeries>,
    live_px: Money,
    live_vol: u64,
    today_iso: &str,
) -> (i64, i64, f64, f64, Vec<PricePoint>) {
    let px_f = live_px.as_f64();
    let Some(ss) = series else {
        return (
            0,
            0,
            3.5,
            0.0,
            vec![PricePoint {
                time_et: format_day_label(today_iso),
                price: live_px,
                volume: live_vol,
                is_trigger: true,
            }],
        );
    };
    let n = ss.bars.len();
    let prev5 = if n >= 5 { ss.bars[n - 5].c } else { px_f };
    let prev20 = if n >= 20 { ss.bars[n - 20].c } else { ss.bars[0].c };
    let ret_5d_bps = (((px_f - prev5) / prev5.max(0.01)) * 10_000.0).round() as i64;
    let ret_20d_bps = (((px_f - prev20) / prev20.max(0.01)) * 10_000.0).round() as i64;

    let atr_14_pct = if n >= 15 {
        let mut tr_sum = 0.0;
        for k in (n - 14)..n {
            let cur = &ss.bars[k];
            let pc = ss.bars[k - 1].c;
            tr_sum += (cur.h - cur.l)
                .max((cur.h - pc).abs())
                .max((cur.l - pc).abs());
        }
        ((tr_sum / 14.0) / px_f.max(0.01)) * 100.0
    } else {
        3.5
    };
    let high_20d = ss.bars[n.saturating_sub(20)..]
        .iter()
        .map(|b| b.h)
        .fold(px_f, f64::max);
    let pct_from_20d_high = ((px_f - high_20d) / high_20d.max(0.01)) * 100.0;

    let start = n.saturating_sub(25);
    let mut pts: Vec<PricePoint> = ss.bars[start..]
        .iter()
        .map(|b| PricePoint {
            time_et: format_day_label(&b.d),
            price: money_from_f64(b.c),
            volume: b.v,
            is_trigger: false,
        })
        .collect();
    pts.push(PricePoint {
        time_et: format_day_label(today_iso),
        price: live_px,
        volume: live_vol,
        is_trigger: true,
    });
    (ret_5d_bps, ret_20d_bps, atr_14_pct, pct_from_20d_high, pts)
}

async fn compute_live_breadth(ctx: &SwingContext, segment: MarketSegment) -> (i64, i64) {
    let prices = ctx.prices.lock().await;
    let (mut seg_sum, mut seg_cnt) = (0i64, 0i64);
    let (mut mkt_sum, mut mkt_cnt) = (0i64, 0i64);
    for p in prices.values() {
        let mv = compute_move_bps(p.price, p.prev_close);
        mkt_sum += mv;
        mkt_cnt += 1;
        if p.segment == segment {
            seg_sum += mv;
            seg_cnt += 1;
        }
    }
    let mkt = if mkt_cnt > 0 { mkt_sum / mkt_cnt } else { 0 };
    let seg = if seg_cnt > 0 { seg_sum / seg_cnt } else { mkt };
    (seg, mkt)
}

async fn broadcast_live_swing_ticker(
    ctx: &SwingContext,
    today_iso: &str,
    total_syms: usize,
    policy: &PolicyConfig,
) {
    let prices_snap = ctx.prices.lock().await.clone();
    let latest_status: HashMap<String, OpportunityStatus> = ctx
        .opportunities
        .lock()
        .await
        .values()
        .map(|o| (o.symbol.clone(), o.status))
        .collect();
    let trades_today = ctx
        .trades_by_day
        .lock()
        .await
        .get(today_iso)
        .copied()
        .unwrap_or(0);
    let mut rows: Vec<(f64, TapeTickerRow)> = prices_snap
        .values()
        .map(|p| {
            let st = latest_status.get(&p.symbol).copied();
            let priority = match st {
                Some(OpportunityStatus::Researching | OpportunityStatus::Voting) => 1000.0,
                Some(OpportunityStatus::Open) => 500.0,
                _ if p.has_catalyst => 200.0 + p.rel_vol * 10.0,
                _ => p.rel_vol * 10.0,
            };
            (
                priority,
                TapeTickerRow {
                    symbol: p.symbol.clone(),
                    sector: p.segment.label().to_string(),
                    last_price: p.price,
                    session_move_bps: compute_move_bps(p.price, p.prev_close),
                    spread_bps: 8,
                    turnover_multiple: p.rel_vol,
                    has_catalyst: p.has_catalyst,
                    state_label: match st {
                        Some(s) => s.label().to_string(),
                        None if p.has_catalyst => "Catalyst".into(),
                        None => "Scanning".into(),
                    },
                },
            )
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let tickers: Vec<TapeTickerRow> = rows.into_iter().take(16).map(|(_, r)| r).collect();
    let ev_cnt = ctx.events_processed.load(Ordering::Relaxed);
    let news_cnt = ctx.news_processed.load(Ordering::Relaxed);
    let broker_cnt = ctx.broker_events.load(Ordering::Relaxed);

    ctx.state.ws_hub.broadcast(WsServerMessage::TapeTicker {
        tape_date: format!("LIVE · {}", format_day_label(today_iso)),
        tape_time_et: format_et_hms_ms(Utc::now())[..8].to_string(),
        elapsed_secs: 0,
        duration_secs: 0,
        events_processed: ev_cnt,
        news_processed: news_cnt,
        finished: false,
        trades_today,
        max_trades_per_day: policy.risk.max_new_trades_per_day,
        tickers,
    });
    *ctx.state.live_telemetry.write().await = Some(LiveFeedTelemetry {
        sip_endpoint: "wss://stream.data.alpaca.markets/v2/sip (6-seg live)".into(),
        news_endpoint: "wss://stream.data.alpaca.markets/v1beta1/news".into(),
        broker_endpoint: format!("paper-swing://{} (0-5/day)", policy.researcher_model),
        coverage: CoverageLevel::FullSip,
        subscribed_symbols: total_syms,
        sip_events_processed: ev_cnt,
        news_events_processed: news_cnt,
        broker_events_processed: broker_cnt,
        last_event_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
}

// =============================================================================
// Shared Helpers
// =============================================================================

async fn save_and_broadcast_opp(ctx: &SwingContext, opp: Opportunity, refresh_portfolio: bool) {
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
}

fn pending_ballot(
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
            format!("Calling OpenRouter shadow voter {}…", slot.model_id)
        } else {
            format!("Auditing Researcher swing envelope ({})…", slot.provider_only)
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

async fn dispatch_live_voter(
    client: &OpenRouterDecisionsClient,
    slot: &VoterSlot,
    req: &DecisionRequest,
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
        Err(err) => VoterBallot {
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
            summary: format!("OpenRouter voter unavailable: {err}"),
            dispatched_et: format_et_hms_ms(disp_utc),
            received_et: format_et_hms_ms(Utc::now()),
            latency_ms: start.elapsed().as_millis() as u64,
            counted_at_lock: false,
            arrived_after_lock: false,
            confidence: None,
            refusal_reason: Some(err.to_string()),
            usage: None,
        },
    }
}

fn compute_move_bps(last: Money, prev: Money) -> i64 {
    if prev.is_positive() {
        (((last.as_f64() - prev.as_f64()) / prev.as_f64()) * 10_000.0).round() as i64
    } else {
        0
    }
}

fn format_day_label(date_iso: &str) -> String {
    NaiveDate::parse_from_str(date_iso, "%Y-%m-%d")
        .map(|d| d.format("%b %-d").to_string())
        .unwrap_or_else(|_| date_iso.to_string())
}

fn format_time_from_iso(iso: &str) -> String {
    DateTime::parse_from_rfc3339(iso)
        .map(|dt| format_et_hms_ms(dt.with_timezone(&Utc))[..8].to_string())
        .unwrap_or_else(|_| "09:30:00".to_string())
}

fn parse_date_market_dt(date_iso: &str, hour_et: u32, min: u32) -> DateTime<Utc> {
    let d = NaiveDate::parse_from_str(date_iso, "%Y-%m-%d")
        .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 12, 18).expect("valid"));
    let naive = d
        .and_hms_opt((hour_et + 5).min(23), min, 0)
        .expect("valid hms");
    DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc)
}

fn is_swing_catalyst_headline(headline: &str) -> bool {
    let low = headline.to_ascii_lowercase();
    if low.contains("price target") || low.contains("schedules") || low.contains("webcast date") {
        return false;
    }
    const KWS: &[&str] = &[
        "raises full-year",
        "raises outlook",
        "raises guidance",
        "raises ai revenue",
        "lifts outlook",
        "financial results",
        "quarterly results",
        "q1 ",
        "q2 ",
        "q3 ",
        "q4 ",
        "earnings",
        "contract",
        "awarded",
        "secures over",
        "acquisition",
        "fda",
        "phase 3",
        "partnership",
        "launch",
        "mission",
    ];
    KWS.iter().any(|k| low.contains(k))
}

fn is_adverse_headline(headline: &str) -> bool {
    let low = headline.to_ascii_lowercase();
    const KWS: &[&str] = &[
        "withdraws financial guidance",
        "withdraws guidance",
        "cuts guidance",
        "lowers outlook",
        "investigates",
        "class action",
        "recall",
        "probe",
        "secures investigation",
        "misses",
        "slashes outlook",
    ];
    KWS.iter().any(|k| low.contains(k))
}

fn classify_swing_catalyst(headline: &str) -> String {
    let low = headline.to_ascii_lowercase();
    if low.contains("raises") && (low.contains("outlook") || low.contains("guidance") || low.contains("revenue")) {
        "Guidance raised".into()
    } else if low.contains("acquisition") {
        "M&A catalyst".into()
    } else if low.contains("contract") || low.contains("awarded") || low.contains("mission") {
        "Major contract".into()
    } else if low.contains("fda") || low.contains("phase 3") {
        "Clinical / FDA".into()
    } else if low.contains("financial results") || low.contains("earnings") {
        "Earnings inflection".into()
    } else if low.contains("partnership") || low.contains("development") {
        "Strategic catalyst".into()
    } else {
        "Catalyst event".into()
    }
}
