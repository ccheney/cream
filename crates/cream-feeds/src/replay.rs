use crate::events::{
    ActivityPostingEvent, BarEvent, CoverageChangedEvent, FeedError, MarketEvent, NewsEvent,
    OptionQuoteEvent, OptionTradeEvent, OrderTradeUpdateEvent, QuoteEvent, TradeEvent,
    money_from_f64,
};
use crate::fred::eastern_to_utc;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, NaiveTime, Utc};
use cream_core::accounting::{FinancialPosting, PostingKind};
use cream_core::domain::{Instrument, Opportunity, OpportunityStatus};
use cream_core::fixture::{SyntheticSession, generate_synthetic_session};
use cream_core::money::Money;
use cream_core::policy::CoverageLevel;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ReplayConfig {
    /// Bounded Tokio channel capacity when using `spawn`.
    pub channel_capacity: usize,
    /// Optional delay between emitted events (`Duration::ZERO` for instant deterministic replay).
    pub event_delay: Duration,
    /// Optional cap on number of opportunities to replay (`None` = all 100 cases).
    pub max_opportunities: Option<usize>,
    /// Whether to include historical postings as broker `OrderTradeUpdate` + `ActivityPosting` events.
    pub include_broker_postings: bool,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            channel_capacity: 1024,
            event_delay: Duration::ZERO,
            max_opportunities: None,
            include_broker_postings: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayStats {
    pub opportunities_replayed: usize,
    pub events_emitted: usize,
    pub trades_emitted: usize,
    pub quotes_emitted: usize,
    pub news_emitted: usize,
    pub option_events_emitted: usize,
    pub broker_events_emitted: usize,
}

/// Converts Cream's 100-case `SyntheticSession` into normalized `MarketEvent` packets and streams
/// them through bounded Tokio channels using the exact same event schema as live Alpaca/OPRA feeds.
#[derive(Debug, Clone)]
pub struct ReplayFeedDriver {
    session: SyntheticSession,
    config: ReplayConfig,
}

impl ReplayFeedDriver {
    pub fn from_default_session(config: ReplayConfig) -> Self {
        Self {
            session: generate_synthetic_session(),
            config,
        }
    }

    pub fn new(session: SyntheticSession, config: ReplayConfig) -> Self {
        Self { session, config }
    }

    pub fn session(&self) -> &SyntheticSession {
        &self.session
    }

    /// Builds the full deterministic sequence of normalized `MarketEvent` packets for this session.
    pub fn build_events(&self) -> Vec<MarketEvent> {
        let mut events = Vec::new();
        let opps_slice = match self.config.max_opportunities {
            Some(limit) => &self.session.opportunities[..limit.min(self.session.opportunities.len())],
            None => &self.session.opportunities[..],
        };

        let mut postings_by_opp: HashMap<&str, Vec<&FinancialPosting>> = HashMap::new();
        for p in &self.session.postings {
            postings_by_opp
                .entry(p.opportunity_id.as_str())
                .or_default()
                .push(p);
        }

        let start_ts = opps_slice
            .first()
            .map(|o| parse_et_datetime(&o.date_iso, &o.detected_et))
            .unwrap_or_else(Utc::now);

        events.push(MarketEvent::CoverageChanged(CoverageChangedEvent {
            channel: "replay_synthetic".into(),
            coverage: CoverageLevel::ReplaySynthetic,
            subscribed_count: opps_slice.len(),
            reason: format!("replaying {} synthetic session cases", opps_slice.len()),
            timestamp: start_ts - ChronoDuration::seconds(600),
        }));

        let mut next_trade_id: u64 = 1_000_000;

        for (opp_idx, opp) in opps_slice.iter().enumerate() {
            let prior_close = compute_prior_session_close(opp);
            let session_date = NaiveDate::parse_from_str(&opp.date_iso, "%Y-%m-%d")
                .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 12, 18).expect("valid"));
            let prior_date = session_date
                .pred_opt()
                .unwrap_or(session_date);
            let prior_ts = eastern_to_utc(
                prior_date,
                NaiveTime::from_hms_opt(16, 0, 0).expect("valid"),
            )
            .unwrap_or(start_ts);

            // 1. Prior completed session close bar (dated prior session)
            events.push(MarketEvent::DailyBar(BarEvent {
                symbol: opp.symbol.clone(),
                open: prior_close,
                high: prior_close,
                low: prior_close,
                close: prior_close,
                volume: 250_000,
                trade_count: 1_200,
                vwap: Some(prior_close),
                timestamp: prior_ts,
            }));

            // 2. Catalyst news event
            let news_ts = parse_et_datetime(&opp.date_iso, &opp.news_at_et);
            let news_id = self
                .session
                .news
                .get(opp_idx)
                .map(|n| n.id.clone())
                .unwrap_or_else(|| format!("NEWS-{:03}", opp_idx + 1));
            events.push(MarketEvent::News(NewsEvent {
                id: news_id,
                headline: opp.headline.clone(),
                summary: format!("{}: {}", opp.catalyst, opp.headline),
                author: "Issuer Wire".into(),
                source: "Alpaca News".into(),
                url: format!("https://replay.cream.local/news/{}", opp.id),
                symbols: vec![opp.symbol.clone()],
                created_at: news_ts,
                updated_at: news_ts,
                received_at: news_ts + ChronoDuration::milliseconds(18),
            }));

            // 3. Intraday quote & trade series
            let half_spread_f = 0.01_f64;
            for (pt_idx, pt) in opp.series.iter().enumerate() {
                let pt_ts = parse_et_datetime(&opp.date_iso, &pt.time_et);
                let quote_ts = if pt.is_trigger
                    && opp.status == OpportunityStatus::Blocked
                    && opp.risk.quote_age_ms > 500
                {
                    pt_ts - ChronoDuration::milliseconds(opp.risk.quote_age_ms as i64)
                } else {
                    pt_ts - ChronoDuration::milliseconds(opp.mark_age_ms.min(250) as i64)
                };

                let px_f = pt.price.as_f64();
                let bid = money_from_f64((px_f - half_spread_f).max(0.01));
                let ask = money_from_f64(px_f + half_spread_f);

                events.push(MarketEvent::Quote(QuoteEvent {
                    symbol: opp.symbol.clone(),
                    bid_exchange: "Q".into(),
                    bid_price: bid,
                    bid_size: 50,
                    ask_exchange: "P".into(),
                    ask_price: ask,
                    ask_size: 60,
                    conditions: vec!["R".into()],
                    tape: "C".into(),
                    timestamp: quote_ts,
                }));

                next_trade_id += 1;
                events.push(MarketEvent::Trade(TradeEvent {
                    symbol: opp.symbol.clone(),
                    trade_id: next_trade_id,
                    exchange: "Q".into(),
                    price: pt.price,
                    size: pt.volume.max(100),
                    conditions: vec!["@".into()],
                    tape: "C".into(),
                    timestamp: pt_ts,
                }));

                // Emit OPRA option quote/trade at trigger point for option cases (e.g., KELN)
                if pt.is_trigger
                    && let Instrument::Option(ref contract) = opp.instrument
                {
                    events.push(MarketEvent::OptionQuote(OptionQuoteEvent {
                        occ_symbol: contract.occ_symbol.clone(),
                        underlying: contract.underlying.clone(),
                        contract: Some(contract.clone()),
                        bid_exchange: "C".into(),
                        bid_price: Money::from_cents(70),
                        bid_size: 25,
                        ask_exchange: "C".into(),
                        ask_price: Money::from_cents(95),
                        ask_size: 20,
                        condition: "A".into(),
                        timestamp: quote_ts,
                    }));
                    events.push(MarketEvent::OptionTrade(OptionTradeEvent {
                        occ_symbol: contract.occ_symbol.clone(),
                        underlying: contract.underlying.clone(),
                        contract: Some(contract.clone()),
                        exchange: "C".into(),
                        price: opp.entry_price,
                        size: opp.signed_qty.unsigned_abs().max(1),
                        condition: "a".into(),
                        timestamp: pt_ts,
                    }));
                }

                // Emit running daily bar at the last series point (distinct from prior session close)
                if pt_idx + 1 == opp.series.len() {
                    let first_px = opp.series.first().map(|p| p.price).unwrap_or(pt.price);
                    let high_px = opp
                        .series
                        .iter()
                        .map(|p| p.price)
                        .max()
                        .unwrap_or(pt.price);
                    let low_px = opp
                        .series
                        .iter()
                        .map(|p| p.price)
                        .min()
                        .unwrap_or(pt.price);
                    let total_vol: u64 = opp.series.iter().map(|p| p.volume).sum();
                    events.push(MarketEvent::DailyBar(BarEvent {
                        symbol: opp.symbol.clone(),
                        open: first_px,
                        high: high_px,
                        low: low_px,
                        close: pt.price,
                        volume: total_vol,
                        trade_count: opp.series.len() as u64,
                        vwap: Some(pt.price),
                        timestamp: pt_ts,
                    }));
                }
            }

            // 4. Broker execution & activity postings for filled opportunities
            if self.config.include_broker_postings
                && let Some(opp_postings) = postings_by_opp.get(opp.id.as_str())
            {
                for posting in opp_postings {
                    let ts = parse_et_datetime(&posting.date_iso, &posting.occurred_et);
                    let side_str = if posting.signed_qty >= 0 {
                        "buy"
                    } else {
                        "sell"
                    };
                    let event_name = match posting.kind {
                        PostingKind::OpeningFill | PostingKind::ClosingFill => "fill",
                        PostingKind::Correction => "replace",
                        PostingKind::Bust => "canceled",
                        _ => "fill",
                    };
                    events.push(MarketEvent::OrderTradeUpdate(OrderTradeUpdateEvent {
                        event: event_name.into(),
                        order_id: posting.trade_id.clone(),
                        client_order_id: posting.ref_id.clone(),
                        symbol: posting.symbol.clone(),
                        instrument: posting.instrument.clone(),
                        side: side_str.into(),
                        order_status: "filled".into(),
                        qty: Some(posting.signed_qty.unsigned_abs() as f64),
                        filled_qty: Some(posting.signed_qty.unsigned_abs() as f64),
                        filled_avg_price: Some(posting.price),
                        event_qty: Some(posting.signed_qty.unsigned_abs() as f64),
                        event_price: Some(posting.price),
                        position_qty: Some(posting.signed_qty as f64),
                        execution_id: Some(posting.event_id.clone()),
                        timestamp: ts,
                    }));
                    events.push(MarketEvent::ActivityPosting(ActivityPostingEvent {
                        cursor_id: posting.event_id.clone(),
                        activity_id: posting.ref_id.clone(),
                        activity_type: "FILL".into(),
                        symbol: Some(posting.symbol.clone()),
                        side: Some(side_str.into()),
                        qty: Some(posting.signed_qty.unsigned_abs() as f64),
                        price: Some(posting.price),
                        net_amount: Some(posting.cash_delta),
                        order_id: Some(posting.trade_id.clone()),
                        transaction_time: ts,
                    }));
                }
            }
        }

        events
    }

    /// Streams all normalized replay events through the provided bounded Tokio channel.
    pub async fn stream_into(
        &self,
        tx: mpsc::Sender<MarketEvent>,
    ) -> Result<ReplayStats, FeedError> {
        let events = self.build_events();
        let opps_count = match self.config.max_opportunities {
            Some(limit) => limit.min(self.session.opportunities.len()),
            None => self.session.opportunities.len(),
        };

        let mut stats = ReplayStats {
            opportunities_replayed: opps_count,
            ..ReplayStats::default()
        };

        for event in events {
            match &event {
                MarketEvent::Trade(_) => stats.trades_emitted += 1,
                MarketEvent::Quote(_) => stats.quotes_emitted += 1,
                MarketEvent::News(_) => stats.news_emitted += 1,
                MarketEvent::OptionQuote(_) | MarketEvent::OptionTrade(_) => {
                    stats.option_events_emitted += 1;
                }
                MarketEvent::OrderTradeUpdate(_) | MarketEvent::ActivityPosting(_) => {
                    stats.broker_events_emitted += 1;
                }
                _ => {}
            }
            stats.events_emitted += 1;

            tx.send(event).await.map_err(|_| FeedError::ChannelClosed)?;
            if !self.config.event_delay.is_zero() {
                tokio::time::sleep(self.config.event_delay).await;
            }
        }

        Ok(stats)
    }

    /// Spawns a background Tokio task pumping replay events through a bounded `mpsc` channel.
    pub fn spawn(
        self,
    ) -> (
        mpsc::Receiver<MarketEvent>,
        tokio::task::JoinHandle<Result<ReplayStats, FeedError>>,
    ) {
        let cap = self.config.channel_capacity.max(1);
        let (tx, rx) = mpsc::channel(cap);
        let handle = tokio::spawn(async move { self.stream_into(tx).await });
        (rx, handle)
    }
}

fn compute_prior_session_close(opp: &Opportunity) -> Money {
    let ref_px = if matches!(opp.instrument, Instrument::Option(_)) {
        opp.mark_price.as_f64()
    } else {
        opp.entry_price.as_f64()
    };
    let factor = 1.0 + (opp.session_move_bps.0 as f64) / 10_000.0;
    if factor > 0.05 {
        money_from_f64((ref_px / factor).max(0.01)).round_cents()
    } else {
        opp.entry_price
    }
}

fn parse_et_datetime(date_iso: &str, hms_et: &str) -> DateTime<Utc> {
    let date = NaiveDate::parse_from_str(date_iso, "%Y-%m-%d")
        .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2026, 12, 18).expect("valid"));
    let (hms_part, millis) = match hms_et.split_once('.') {
        Some((t, ms)) => (t, ms.parse::<u32>().unwrap_or(0)),
        None => (hms_et, 0),
    };
    let parts: Vec<u32> = hms_part
        .split(':')
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    let time = if parts.len() == 3 {
        NaiveTime::from_hms_milli_opt(parts[0] % 24, parts[1] % 60, parts[2] % 60, millis.min(999))
            .unwrap_or_else(|| NaiveTime::from_hms_opt(10, 0, 0).expect("valid"))
    } else {
        NaiveTime::from_hms_opt(10, 0, 0).expect("valid")
    };
    eastern_to_utc(date, time).unwrap_or_else(Utc::now)
}
