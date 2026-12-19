pub mod buckets;
pub mod conditions;
pub mod detector;
pub mod fast_path;
pub mod ranking;
pub mod scanner;

pub use buckets::{
    BaselineInvalidation, RollingTapeState, RollingWindowMetrics, SymbolMetricsSnapshot, WindowKind,
};
pub use conditions::{TradeEligibility, classify_trade_conditions};
pub use detector::{
    ActiveCatalyst, DetectionSignal, EpisodeKey, GUIDANCE_CONTINUATION_SETUP,
    GuidanceContinuationDetector, GuidanceDetectorConfig, GuidanceDirection, ShadowDetector,
    ShadowDetectorConfig, ShadowSignal, ShadowSignalKind, classify_guidance_news,
};
pub use fast_path::{
    FastPathEvent, FastPathLimits, FastPathMonitor, LuldBreachSide, TrackedPosition,
};
pub use ranking::{
    HighlightRankConfig, RankedHighlights, RankedOpportunity, ShockCluster, rank_highlights,
};
pub use scanner::{
    MarketError, MarketScanner, ScannerChannels, ScannerConfig, ScannerOutput, ScannerRuntime,
    SectorTracker, SymbolWorkerState,
};

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
    use cream_core::domain::{OpportunityStatus, Side};
    use cream_core::fixture::generate_synthetic_session;
    use cream_core::money::{Bps, Money};
    use cream_feeds::{
        BarEvent, CorporateActionEvent, CorporateActionKind, FeedGapEvent, LuldBandEvent,
        MarketEvent, NewsEvent, OptionTradeEvent, QuoteEvent, TradeCancelEvent,
        TradeCorrectionEvent, TradeEvent, TradingStatusEvent, parse_occ_symbol,
    };
    use tokio::sync::mpsc;

    fn ts(iso: &str) -> DateTime<Utc> {
        iso.parse::<DateTime<Utc>>().expect("valid timestamp")
    }

    fn mk_trade(sym: &str, id: u64, price_cents: i64, size: u64, conds: &[&str], at: DateTime<Utc>) -> MarketEvent {
        MarketEvent::Trade(TradeEvent {
            symbol: sym.into(),
            trade_id: id,
            exchange: "Q".into(),
            price: Money::from_cents(price_cents),
            size,
            conditions: conds.iter().map(|s| (*s).to_string()).collect(),
            tape: "C".into(),
            timestamp: at,
        })
    }

    fn mk_quote(sym: &str, bid_cents: i64, ask_cents: i64, at: DateTime<Utc>) -> MarketEvent {
        MarketEvent::Quote(QuoteEvent {
            symbol: sym.into(),
            bid_exchange: "Q".into(),
            bid_price: Money::from_cents(bid_cents),
            bid_size: 100,
            ask_exchange: "P".into(),
            ask_price: Money::from_cents(ask_cents),
            ask_size: 100,
            conditions: vec!["R".into()],
            tape: "C".into(),
            timestamp: at,
        })
    }

    #[test]
    fn rolling_1s_10s_60s_5m_buckets_conditions_and_prior_close_separation() {
        let mut scanner = MarketScanner::new(ScannerConfig::default());
        scanner.sectors_mut().assign_sector("ALYN", "industrials");
        scanner
            .sectors_mut()
            .set_sector_return("industrials", WindowKind::SixtySec, Bps(20));

        // Prior session bar (Dec 17) sets prior_session_close = $41.00
        let prior_bar = MarketEvent::DailyBar(BarEvent {
            symbol: "ALYN".into(),
            open: Money::from_cents(4050),
            high: Money::from_cents(4120),
            low: Money::from_cents(4040),
            close: Money::from_cents(4100),
            volume: 300_000,
            trade_count: 1000,
            vwap: Some(Money::from_cents(4090)),
            timestamp: ts("2026-12-17T21:00:00Z"),
        });
        scanner.process_event(&prior_bar);

        let t0 = ts("2026-12-18T15:10:00Z");
        // Running intraday dailyBar on Dec 18 MUST NOT overwrite prior_session_close!
        scanner.process_event(&mk_trade("ALYN", 1, 4150, 200, &["@"], t0));
        scanner.process_event(&MarketEvent::DailyBar(BarEvent {
            symbol: "ALYN".into(),
            open: Money::from_cents(4120),
            high: Money::from_cents(4250),
            low: Money::from_cents(4110),
            close: Money::from_cents(4240),
            volume: 500_000,
            trade_count: 2500,
            vwap: Some(Money::from_cents(4190)),
            timestamp: t0 + ChronoDuration::seconds(1),
        }));

        // Trade at t0 + 240s (inside 5m, outside 60s when queried at t0 + 300s)
        scanner.process_event(&mk_trade(
            "ALYN",
            2,
            4180,
            300,
            &["@"],
            t0 + ChronoDuration::seconds(240),
        ));
        // Odd lot ("I") at extreme price $50.00 MUST be excluded from price formation & VWAP!
        scanner.process_event(&mk_trade(
            "ALYN",
            3,
            5000,
            25,
            &["I"],
            t0 + ChronoDuration::seconds(295),
        ));
        // Average price ("W") MUST be excluded from both volume and VWAP!
        scanner.process_event(&mk_trade(
            "ALYN",
            4,
            4900,
            500,
            &["W"],
            t0 + ChronoDuration::seconds(296),
        ));
        // Eligible trades inside 10s and 1s with ascending higher-lows
        scanner.process_event(&mk_quote(
            "ALYN",
            4199,
            4201,
            t0 + ChronoDuration::seconds(292),
        ));
        scanner.process_event(&mk_trade(
            "ALYN",
            5,
            4200,
            400,
            &["@"],
            t0 + ChronoDuration::seconds(292),
        ));
        scanner.process_event(&mk_trade(
            "ALYN",
            6,
            4220,
            500,
            &["F"],
            t0 + ChronoDuration::seconds(296),
        ));
        scanner.process_event(&mk_quote(
            "ALYN",
            4249,
            4251,
            t0 + ChronoDuration::seconds(300),
        ));
        scanner.process_event(&mk_trade(
            "ALYN",
            7,
            4250,
            600,
            &["@"],
            t0 + ChronoDuration::seconds(300),
        ));

        let as_of = t0 + ChronoDuration::seconds(300);
        let snap = scanner.snapshot("ALYN", as_of).expect("snapshot");

        // Prior session close preserved at $41.00 (NOT overwritten by running dailyBar $42.40!)
        assert_eq!(snap.prior_session_close, Some(Money::from_cents(4100)));
        assert_eq!(snap.last_price, Some(Money::from_cents(4250)));
        // (42.50 - 41.00) / 41.00 = +3.6585% -> +366 bps
        assert_eq!(snap.session_move_bps, Bps(366));

        // 1s window only sees trade 7 (600 * 42.50 = $25,500)
        assert_eq!(snap.w1s.eligible_share_volume, 600);
        assert_eq!(snap.w1s.eligible_dollar_volume, Money::from_cents(2_550_000));
        assert_eq!(snap.w1s.print_count, 1);

        // 10s window sees trades 5, 6, 7 (+ odd-lot volume 25, excludes W=500)
        assert_eq!(snap.w10s.eligible_share_volume, 25 + 400 + 500 + 600);
        assert!(snap.w10s.higher_lows_count >= 2);
        assert!(snap.w10s.realized_volatility_bps > 0.0);

        // 60s window sees trade 2 (at 240s) + 10s trades
        assert_eq!(snap.w60s.eligible_share_volume, 300 + 25 + 400 + 500 + 600);
        // Mid return from $42.00 to $42.50 is +119 bps; minus sector 20 bps = +99 bps
        assert_eq!(snap.w60s.mid_price_return_bps, Bps(119));
        assert_eq!(snap.w60s.sector_relative_return_bps, Bps(99));

        // 5m window includes trade 1 (at t0) as well
        assert_eq!(
            snap.w5m.eligible_share_volume,
            200 + 300 + 25 + 400 + 500 + 600
        );

        // Anchored VWAP excludes odd-lot ("I") and avg-price ("W")!
        // Eligible VWAP prints: 200*41.50 + 300*41.80 + 400*42.00 + 500*42.20 + 600*42.50
        // = 8300 + 12540 + 16800 + 21100 + 25500 = 84240 / 2000 = $42.1200
        assert_eq!(snap.anchored_vwap, Some(Money::from_cents(4212)));
    }

    #[test]
    fn print_cancel_and_correction_reverse_buckets_and_anchored_vwap_exactly() {
        let mut scanner = MarketScanner::new(ScannerConfig::default());
        let t0 = ts("2026-12-18T15:14:00Z");

        scanner.process_event(&mk_trade("ALYN", 101, 4200, 100, &["@"], t0));
        scanner.process_event(&mk_trade(
            "ALYN",
            102,
            4400,
            300,
            &["@"],
            t0 + ChronoDuration::seconds(2),
        ));
        scanner.process_event(&mk_trade(
            "ALYN",
            103,
            4220,
            200,
            &["@"],
            t0 + ChronoDuration::seconds(4),
        ));

        // Cancel trade 102 (300 @ $44.00) -> remaining: 100@$42.00 + 200@$42.20
        scanner.process_event(&MarketEvent::TradeCancel(TradeCancelEvent {
            symbol: "ALYN".into(),
            trade_id: 102,
            exchange: "Q".into(),
            price: Money::from_cents(4400),
            size: 300,
            action: "C".into(),
            tape: "C".into(),
            timestamp: t0 + ChronoDuration::seconds(5),
        }));

        let snap_after_cancel = scanner
            .snapshot("ALYN", t0 + ChronoDuration::seconds(5))
            .unwrap();
        assert_eq!(snap_after_cancel.w60s.eligible_share_volume, 300);
        assert_eq!(snap_after_cancel.w60s.print_count, 2);
        // (100*42.00 + 200*42.20) / 300 = 12640 / 300 = 42.1333
        assert_eq!(
            snap_after_cancel.anchored_vwap,
            Some(Money::parse("42.1333").unwrap())
        );

        // Correct trade 103 (200 @ $42.20) -> trade 104 (300 @ $42.40)
        scanner.process_event(&MarketEvent::TradeCorrection(TradeCorrectionEvent {
            symbol: "ALYN".into(),
            exchange: "Q".into(),
            original_trade_id: 103,
            original_price: Money::from_cents(4220),
            original_size: 200,
            original_conditions: vec!["@".into()],
            corrected_trade_id: 104,
            corrected_price: Money::from_cents(4240),
            corrected_size: 300,
            corrected_conditions: vec!["@".into()],
            tape: "C".into(),
            timestamp: t0 + ChronoDuration::seconds(6),
        }));

        let snap_after_corr = scanner
            .snapshot("ALYN", t0 + ChronoDuration::seconds(6))
            .unwrap();
        assert_eq!(snap_after_corr.w60s.eligible_share_volume, 400);
        assert_eq!(snap_after_corr.w60s.print_count, 2);
        // (100*42.00 + 300*42.40) / 400 = (4200 + 12720) / 400 = 42.3000
        assert_eq!(snap_after_corr.anchored_vwap, Some(Money::from_cents(4230)));
    }

    #[test]
    fn corporate_action_split_and_symbol_change_invalidate_baseline() {
        let mut scanner = MarketScanner::new(ScannerConfig::default());
        let date = NaiveDate::from_ymd_opt(2026, 12, 18).unwrap();
        scanner.set_prior_session_close("ALYN", Money::from_cents(8400), date);

        let t0 = ts("2026-12-18T14:30:00Z");
        scanner.process_event(&mk_trade("ALYN", 1, 8450, 500, &["@"], t0));
        assert_eq!(
            scanner.snapshot("ALYN", t0).unwrap().baseline_version,
            "2026-12-18.r1"
        );

        // 2-for-1 forward split invalidates stale pre-split tape & adjusts prior close $84 -> $42
        let split_out = scanner.process_event(&MarketEvent::CorporateAction(CorporateActionEvent {
            cursor_id: "ca-200".into(),
            action_id: "ca-200".into(),
            kind: CorporateActionKind::ForwardSplit,
            symbol: "ALYN".into(),
            new_symbol: None,
            old_rate: Some(1.0),
            new_rate: Some(2.0),
            cash_amount: None,
            ex_date: Some("2026-12-18".into()),
            process_date: Some("2026-12-18".into()),
            timestamp: t0 + ChronoDuration::seconds(10),
        }));

        assert_eq!(split_out.baseline_invalidations.len(), 1);
        assert_eq!(split_out.baseline_invalidations[0].new_version, "2026-12-18.r2");

        let snap = scanner
            .snapshot("ALYN", t0 + ChronoDuration::seconds(11))
            .unwrap();
        assert!(snap.baseline_invalidated);
        assert_eq!(snap.baseline_version, "2026-12-18.r2");
        assert_eq!(snap.prior_session_close, Some(Money::from_cents(4200)));
        assert_eq!(snap.w60s.eligible_share_volume, 0);
        assert_eq!(snap.anchored_vwap, None);
    }

    #[test]
    fn guidance_continuation_v1_order_independence_hysteresis_and_revision_superseding() {
        let cfg = ScannerConfig {
            default_dollar_volume_baseline_60s: Money::from_cents(10_000_000), // $100k baseline
            ..Default::default()
        };
        cfg.validate().expect("valid config");
        let mut scanner = MarketScanner::new(cfg.clone());
        let date = NaiveDate::from_ymd_opt(2026, 12, 18).unwrap();
        scanner.set_prior_session_close("ALYN", Money::from_cents(4130), date);
        scanner.sectors_mut().assign_sector("ALYN", "tech");
        scanner
            .sectors_mut()
            .set_sector_return("tech", WindowKind::SixtySec, Bps(10));

        let t0 = ts("2026-12-18T15:14:00Z");

        // Order A: TAPE ARRIVES FIRST, NEWS ARRIVES SECOND
        scanner.process_event(&mk_quote("ALYN", 4159, 4161, t0));
        scanner.process_event(&mk_trade("ALYN", 1, 4160, 2000, &["@"], t0));
        scanner.process_event(&mk_quote("ALYN", 4189, 4191, t0 + ChronoDuration::seconds(4)));
        scanner.process_event(&mk_trade(
            "ALYN",
            2,
            4190,
            2500,
            &["@"],
            t0 + ChronoDuration::seconds(4),
        ));
        scanner.process_event(&mk_quote("ALYN", 4219, 4221, t0 + ChronoDuration::seconds(8)));
        let tape_out = scanner.process_event(&mk_trade(
            "ALYN",
            3,
            4220,
            3000,
            &["@"],
            t0 + ChronoDuration::seconds(8),
        ));
        // No news yet -> no guidance signal (not yet!)
        assert!(tape_out.detections.is_empty());

        // Now fresh issuer guidance arrives at t0 + 8.2s -> immediately triggers rev 1!
        let news_out = scanner.process_event(&MarketEvent::News(NewsEvent {
            id: "NEWS-ALYN-1".into(),
            headline: "ALYN raises its annual sales outlook after a strong quarter".into(),
            summary: "Full-year sales guidance raised above consensus.".into(),
            author: "Issuer".into(),
            source: "issuer_release_01".into(),
            url: "https://example.test/alyn".into(),
            symbols: vec!["ALYN".into()],
            created_at: t0 + ChronoDuration::milliseconds(8_100),
            updated_at: t0 + ChronoDuration::milliseconds(8_100),
            received_at: t0 + ChronoDuration::milliseconds(8_120),
        }));
        assert_eq!(news_out.detections.len(), 1);
        let det1 = &news_out.detections[0];
        assert_eq!(det1.revision, 1);
        assert_eq!(det1.supersedes_revision, None);
        assert_eq!(det1.side, Side::LongEquity);
        assert_eq!(det1.playbook, GUIDANCE_CONTINUATION_SETUP);
        assert_eq!(det1.episode_key.underlying, "ALYN");
        assert_eq!(det1.episode_key.setup, GUIDANCE_CONTINUATION_SETUP);

        // Small tick right after (same episode, no escalation, still latched) -> hysteresis suppresses chatter!
        scanner.process_event(&mk_quote(
            "ALYN",
            4220,
            4222,
            t0 + ChronoDuration::milliseconds(8_400),
        ));
        let chatter_out = scanner.process_event(&mk_trade(
            "ALYN",
            4,
            4221,
            100,
            &["@"],
            t0 + ChronoDuration::milliseconds(8_500),
        ));
        assert!(chatter_out.detections.is_empty());

        // Updated guidance headline for the SAME episode supersedes revision 1 -> emits revision 2!
        let rev2_out = scanner.process_event(&MarketEvent::News(NewsEvent {
            id: "NEWS-ALYN-2".into(),
            headline: "ALYN raises full-year revenue and margin guidance on Q4 bookings".into(),
            summary: "Management lifts outlook further on earnings call.".into(),
            author: "Issuer".into(),
            source: "issuer_release_02".into(),
            url: "https://example.test/alyn2".into(),
            symbols: vec!["ALYN".into()],
            created_at: t0 + ChronoDuration::milliseconds(8_600),
            updated_at: t0 + ChronoDuration::milliseconds(8_600),
            received_at: t0 + ChronoDuration::milliseconds(8_620),
        }));
        assert_eq!(rev2_out.detections.len(), 1);
        assert_eq!(rev2_out.detections[0].revision, 2);
        assert_eq!(rev2_out.detections[0].supersedes_revision, Some(1));
        assert_eq!(rev2_out.detections[0].episode_key, det1.episode_key);

        // Order B: NEWS ARRIVES FIRST, TAPE ARRIVES SECOND (fresh scanner on VYRO bearish guidance)
        let mut scanner2 = MarketScanner::new(cfg);
        scanner2.set_prior_session_close("VYRO", Money::from_cents(7000), date);
        scanner2.process_event(&MarketEvent::News(NewsEvent {
            id: "NEWS-VYRO-1".into(),
            headline: "VYRO cuts its margin outlook as freight costs rise".into(),
            summary: "Lowered guidance on freight pressure.".into(),
            author: "Issuer".into(),
            source: "issuer_release_01".into(),
            url: "https://example.test/vyro".into(),
            symbols: vec!["VYRO".into()],
            created_at: t0,
            updated_at: t0,
            received_at: t0,
        }));
        scanner2.process_event(&mk_quote("VYRO", 6999, 7001, t0 + ChronoDuration::seconds(2)));
        scanner2.process_event(&mk_trade(
            "VYRO",
            10,
            7000,
            1500,
            &["@"],
            t0 + ChronoDuration::seconds(2),
        ));
        scanner2.process_event(&mk_quote("VYRO", 6949, 6951, t0 + ChronoDuration::seconds(5)));
        scanner2.process_event(&mk_trade(
            "VYRO",
            11,
            6950,
            1500,
            &["@"],
            t0 + ChronoDuration::seconds(5),
        ));
        scanner2.process_event(&mk_quote("VYRO", 6899, 6901, t0 + ChronoDuration::seconds(8)));
        let vyro_out = scanner2.process_event(&mk_trade(
            "VYRO",
            12,
            6900,
            2000,
            &["@"],
            t0 + ChronoDuration::seconds(8),
        ));
        assert_eq!(vyro_out.detections.len(), 1);
        assert_eq!(vyro_out.detections[0].side, Side::ShortEquity);
    }

    #[test]
    fn shadow_detectors_record_observation_only_without_actionable_detections() {
        let cfg = ScannerConfig {
            default_dollar_volume_baseline_60s: Money::from_cents(5_000_000), // $50k
            ..Default::default()
        };
        let mut scanner = MarketScanner::new(cfg);
        let t0 = ts("2026-12-18T15:20:00Z");

        // Unexplained +250 bps price shock on >3x volume with NO news
        scanner.process_event(&mk_quote("SHCK", 4000, 4002, t0));
        scanner.process_event(&mk_trade("SHCK", 1, 4000, 2000, &["@"], t0));
        scanner.process_event(&mk_quote("SHCK", 4100, 4102, t0 + ChronoDuration::seconds(5)));
        let shock_out = scanner.process_event(&mk_trade(
            "SHCK",
            2,
            4100,
            3000,
            &["@"],
            t0 + ChronoDuration::seconds(5),
        ));
        assert!(shock_out.detections.is_empty());
        assert_eq!(shock_out.shadow_signals.len(), 1);
        assert_eq!(
            shock_out.shadow_signals[0].kind,
            ShadowSignalKind::UnexplainedPriceShock
        );
        assert!(shock_out.shadow_signals[0].observe_only);

        // Unusual OPRA option print: 300 contracts @ $1.20 = $36,000 notional
        let opt_out = scanner.process_event(&MarketEvent::OptionTrade(OptionTradeEvent {
            occ_symbol: "KELN270108C00026000".into(),
            underlying: "KELN".into(),
            contract: parse_occ_symbol("KELN270108C00026000"),
            exchange: "C".into(),
            price: Money::from_cents(120),
            size: 300,
            condition: "a".into(),
            timestamp: t0 + ChronoDuration::seconds(6),
        }));
        assert!(opt_out.detections.is_empty());
        assert_eq!(opt_out.shadow_signals.len(), 1);
        assert_eq!(
            opt_out.shadow_signals[0].kind,
            ShadowSignalKind::UnusualOptionsPrint
        );
        assert!(opt_out.shadow_signals[0].observe_only);
    }

    #[tokio::test]
    async fn fast_path_bypass_emits_halt_luld_gap_and_adverse_move_immediately() {
        let runtime = ScannerRuntime::new(ScannerConfig::default());
        runtime
            .track_open_position(TrackedPosition {
                opportunity_id: "ALYN-031".into(),
                symbol: "ALYN".into(),
                side: Side::LongEquity,
                signed_qty: 100,
                multiplier: 1,
                entry_price: Money::from_cents(4206),
                stop_price: Money::from_cents(4178),
                last_mark: Money::from_cents(4206),
                adverse_alert_bps: 50,
            })
            .await;

        let (tx, rx) = mpsc::channel(64);
        let (mut channels, handle) = runtime.spawn(rx, 16, 32);

        let now = ts("2026-12-18T15:15:00Z");

        // 1. Trading Halt
        tx.send(MarketEvent::TradingStatus(TradingStatusEvent {
            symbol: "ALYN".into(),
            status_code: "H".into(),
            status_message: "Trading Halt".into(),
            reason_code: "T1".into(),
            reason_message: "News Pending".into(),
            tape: "C".into(),
            timestamp: now,
        }))
        .await
        .unwrap();

        // 2. LULD Band + breach trade (also breaches open position stop $41.78!)
        tx.send(MarketEvent::LuldBand(LuldBandEvent {
            symbol: "ALYN".into(),
            limit_up: Money::from_cents(4600),
            limit_down: Money::from_cents(4150),
            indicator: "B".into(),
            tape: "C".into(),
            timestamp: now + ChronoDuration::seconds(1),
        }))
        .await
        .unwrap();

        tx.send(mk_trade(
            "ALYN",
            99,
            4140,
            100,
            &["@"],
            now + ChronoDuration::seconds(2),
        ))
        .await
        .unwrap();

        // 3. Feed Gap
        tx.send(MarketEvent::FeedGap(FeedGapEvent {
            channel: "alpaca_stock_sip".into(),
            reason: "slow consumer".into(),
            error_code: Some(cream_feeds::AlpacaErrorCode::SlowConsumer),
            recovered: false,
            detected_at: now + ChronoDuration::seconds(3),
        }))
        .await
        .unwrap();

        drop(tx);

        let mut received = Vec::new();
        while let Some(fp) = channels.fast_path_rx.recv().await {
            received.push(fp);
        }
        handle.await.unwrap();

        assert!(received.iter().any(|e| matches!(e, FastPathEvent::Halt { symbol, .. } if symbol == "ALYN")));
        assert!(received.iter().any(|e| matches!(
            e,
            FastPathEvent::LuldViolation {
                symbol,
                side_breached: LuldBreachSide::LimitDown,
                ..
            } if symbol == "ALYN"
        )));
        assert!(received.iter().any(|e| matches!(
            e,
            FastPathEvent::AdverseOpenPositionMove {
                symbol,
                stop_breached: true,
                ..
            } if symbol == "ALYN"
        )));
        assert!(received.iter().any(|e| matches!(e, FastPathEvent::FeedGap { .. })));
    }

    #[test]
    fn highlight_ranking_prioritizes_attention_breaks_ties_caps_dupes_and_groups_shocks() {
        let session = generate_synthetic_session();
        let mut opps = session.opportunities[..12].to_vec();

        // Add an exact duplicate symbol for MSFT (not in a shock group) to verify near-duplicate capping
        let mut dup_msft = opps[7].clone();
        dup_msft.id = "MSFT-DUP".into();
        dup_msft.status = OpportunityStatus::Passed;
        opps.push(dup_msft);

        // Add two tied non-open candidates differing ONLY by spread_bps and evidence age_ms
        let mut tie_wide = opps[2].clone();
        tie_wide.id = "TIE-WIDE".into();
        tie_wide.symbol = "TIEW".into();
        tie_wide.status = OpportunityStatus::Passed;
        tie_wide.shock_group = None;
        tie_wide.dollar_volume_multiple = 4.0;
        tie_wide.sector_rel_bps = Bps(180);
        tie_wide.risk.spread_bps = Bps(28);
        tie_wide.mark_age_ms = 200;

        let mut tie_tight = tie_wide.clone();
        tie_tight.id = "TIE-TIGHT".into();
        tie_tight.symbol = "TIET".into();
        tie_tight.risk.spread_bps = Bps(4);
        tie_tight.mark_age_ms = 40;

        opps.push(tie_wide);
        opps.push(tie_tight);

        let ranked = rank_highlights(
            &opps,
            &HighlightRankConfig {
                max_highlights: 15,
                max_per_symbol: 1,
                max_per_shock_group: 1,
                tie_epsilon: 1e-4,
                near_stop_bps: 75,
            },
        );

        // 1. Open positions needing attention (e.g. ARQI with negative unrealized P&L!) come FIRST
        assert!(!ranked.highlights.is_empty());
        assert!(ranked.highlights[0].open_needs_attention);

        // 2. Near-duplicate MSFT-DUP was capped
        assert!(ranked.capped_duplicates.contains(&"MSFT-DUP".to_string()));
        assert_eq!(
            ranked.highlights.iter().filter(|h| h.symbol == "MSFT").count(),
            1
        );

        // 3. Market-wide shock group ("Semiconductor & AI infrastructure momentum", NVDA + AMD) is grouped
        let shock = ranked
            .shock_groups
            .iter()
            .find(|g| g.group_name == "Semiconductor & AI infrastructure momentum")
            .expect("shock cluster");
        assert_eq!(shock.count, 2);
        assert!(shock.symbols.contains(&"NVDA".to_string()));
        assert!(shock.symbols.contains(&"AMD".to_string()));

        // 4. Tie-breaker puts tighter spread / younger evidence (`TIE-TIGHT`) strictly ahead of `TIE-WIDE`
        let pos_tight = ranked
            .highlights
            .iter()
            .position(|h| h.opportunity_id == "TIE-TIGHT")
            .expect("TIE-TIGHT in highlights");
        let pos_wide = ranked
            .highlights
            .iter()
            .position(|h| h.opportunity_id == "TIE-WIDE")
            .expect("TIE-WIDE in highlights");
        assert!(pos_tight < pos_wide);
    }

    #[test]
    fn fast_path_exposure_alert_and_replay_driver_end_to_end() {
        let cfg = ScannerConfig {
            fast_path_limits: FastPathLimits {
                max_gross_exposure: Money::from_cents(100_000), // $1,000
                max_daily_loss: Money::from_cents(5_000),       // $50
            },
            ..Default::default()
        };
        let mut scanner = MarketScanner::new(cfg);
        scanner.track_open_position(TrackedPosition {
            opportunity_id: "ALYN-031".into(),
            symbol: "ALYN".into(),
            side: Side::LongEquity,
            signed_qty: 30,
            multiplier: 1,
            entry_price: Money::from_cents(4200),
            stop_price: Money::from_cents(3900),
            last_mark: Money::from_cents(4200),
            adverse_alert_bps: 200,
        });

        let out = scanner.process_event(&mk_trade(
            "ALYN",
            1,
            4000, // -$60 unrealized loss > $50 daily loss limit, AND $1,200 gross > $1,000 limit!
            100,
            &["@"],
            ts("2026-12-18T15:16:00Z"),
        ));
        assert!(out
            .fast_path_events
            .iter()
            .any(|e| matches!(e, FastPathEvent::ExposureAlert { .. })));

        // End-to-end replay feed -> scanner compatibility across synthetic cases
        let driver = cream_feeds::ReplayFeedDriver::from_default_session(cream_feeds::ReplayConfig {
            max_opportunities: Some(5),
            ..Default::default()
        });
        let events = driver.build_events();
        let mut replay_scanner = MarketScanner::new(ScannerConfig::default());
        for ev in &events {
            replay_scanner.process_event(ev);
        }
        assert!(replay_scanner.symbol_state("NVDA").is_some());
        assert!(replay_scanner.symbol_state("PLTR").is_some());
    }
}
