pub mod alpaca_news;
pub mod alpaca_stock;
pub mod alpaca_trading;
pub mod events;
pub mod fred;
pub mod intel;
pub mod logo;
pub mod opra;
pub mod replay;
pub mod sse;

pub use alpaca_news::{
    ALPACA_NEWS_WS_URL, AlpacaNewsStream, DecodedNewsFrame, NewsStreamConfig,
    NewsSubscriptionAck, decode_news_batch,
};
pub use alpaca_stock::{
    ALPACA_STOCK_SIP_URL, ALPACA_STOCK_TEST_URL, AlpacaStockStream, DecodedStockFrame,
    FAKEPACA_SYMBOL, StockFeedTier, StockStreamConfig, StockSubscription, StockSubscriptionAck,
    SubscriptionVerification, decode_stock_batch,
};
pub use alpaca_trading::{
    ALPACA_LIVE_TRADING_WS_URL, ALPACA_PAPER_TRADING_WS_URL, AlpacaTradingStream,
    DecodedTradingFrame, TradingStreamConfig, decode_trading_bytes, decode_trading_ws_message,
};
pub use events::{
    ActivityPostingEvent, AlpacaErrorCode, BarEvent, CorporateActionEvent, CorporateActionKind,
    CoverageChangedEvent, FeedError, FeedGapEvent, ImbalanceEvent, LuldBandEvent, MarketEvent,
    NewsEvent, OptionQuoteEvent, OptionTradeEvent, OrderTradeUpdateEvent, QuoteEvent,
    TradeCancelEvent, TradeCorrectionEvent, TradeEvent, TradingStatusEvent, money_from_f64,
    parse_occ_symbol,
};
pub use fred::{
    AGENCY_SCHEDULE_VERSION, AgencyReleaseSchedule, FRED_API_BASE_URL, FredCalendarClient,
    FredReleaseDateRecord, MacroReleaseEvent, ScheduleValidity, US_EASTERN_TIMEZONE,
    eastern_to_utc, enrich_fred_record, lookup_agency_schedule, merge_verified_macro_calendar,
    official_fomc_decision_dates, us_eastern_offset_seconds, verified_agency_schedules,
};
pub use intel::{
    DEFAULT_FINRA_API_BASE_URL, DEFAULT_FINRA_TOKEN_URL, DEFAULT_KALSHI_BASE_URL,
    DEFAULT_OPENALEX_BASE_URL, DEFAULT_POLYMARKET_BASE_URL, DEFAULT_SEMANTIC_SCHOLAR_BASE_URL,
    DEFAULT_XAI_BASE_URL, DEFAULT_XAI_MODEL, ExternalIntelClient, IntelProgressUpdate,
    IntelRequest, LOW_LIQUIDITY_THRESHOLD_USD, SOURCE_FINRA, SOURCE_FRED_MACRO, SOURCE_KALSHI,
    SOURCE_PAPERS, SOURCE_POLYMARKET, SOURCE_X_GROK, dossier_to_evidence_summary,
    filter_future_x_posts, parse_finra_short_interest_and_ats, parse_fred_latest_observation,
    parse_kalshi_events_payload, parse_openalex_payload, parse_polymarket_search_payload,
    parse_semantic_scholar_payload, parse_xai_responses_payload, sanitize_external_text,
    sanitize_https_url,
};
pub use logo::{
    LOGOKIT_BASE_URL, LogoAsset, LogoContentType, LogoProxy, normalize_symbol,
    render_monogram_svg, synthetic_ticker_set,
};
pub use opra::{
    ALPACA_OPRA_WS_URL, AlpacaOpraStream, DecodedOpraFrame, OPRA_DEFAULT_RESERVED_POSITION_SLOTS,
    OPRA_MAX_QUOTE_SLOTS, OpraPriority, OpraSlotCommands, OpraSlotEntry, OpraSlotManager,
    OpraSlotState, OpraStreamConfig, OpraSubscriptionAck, decode_opra_json, decode_opra_msgpack,
    encode_opra_msgpack,
};
pub use replay::{ReplayConfig, ReplayFeedDriver, ReplayStats};
pub use sse::{
    ALPACA_CORPORATE_ACTIONS_SSE_URL, ALPACA_LIVE_ACTIVITIES_SSE_URL,
    ALPACA_PAPER_ACTIVITIES_SSE_URL, RawSseEvent, SseCursorState, SseCursorStream, SseFeedKind,
    SseParser, SseStreamConfig,
};

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
    use cream_core::domain::{Instrument, OptionRight};
    use cream_core::money::Money;
    use serde_json::json;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message;

    #[test]
    fn alpaca_error_code_taxonomy_covers_documented_codes() {
        assert_eq!(AlpacaErrorCode::from_code(405), AlpacaErrorCode::CapacityExceeded);
        assert_eq!(
            AlpacaErrorCode::from_code(406),
            AlpacaErrorCode::ConnectionOwnershipConflict
        );
        assert_eq!(AlpacaErrorCode::from_code(407), AlpacaErrorCode::SlowConsumer);
        assert_eq!(
            AlpacaErrorCode::from_code(409),
            AlpacaErrorCode::InsufficientEntitlement
        );
        assert_eq!(
            AlpacaErrorCode::from_code(413),
            AlpacaErrorCode::QuoteWildcardForbidden
        );
        assert_eq!(AlpacaErrorCode::from_code(404), AlpacaErrorCode::AuthTimeout);
        assert_eq!(AlpacaErrorCode::AUTH_TIMEOUT_SECS, 10);

        assert!(AlpacaErrorCode::SlowConsumer.triggers_feed_gap());
        assert!(AlpacaErrorCode::ConnectionOwnershipConflict.triggers_feed_gap());
        assert!(AlpacaErrorCode::AuthTimeout.triggers_feed_gap());
        assert!(AlpacaErrorCode::InsufficientEntitlement.is_fatal_entitlement());
        assert!(!AlpacaErrorCode::QuoteWildcardForbidden.is_retryable());
    }

    #[test]
    fn stock_sip_and_fakepaca_batched_frame_decoding_and_sub_ack_verification() {
        let batch = r#"[
            {"T":"success","msg":"authenticated"},
            {"T":"subscription","trades":["FAKEPACA"],"quotes":["FAKEPACA"],"bars":["FAKEPACA"],"updatedBars":["FAKEPACA"],"dailyBars":["FAKEPACA"],"statuses":["FAKEPACA"],"lulds":["FAKEPACA"]},
            {"T":"t","S":"FAKEPACA","i":42,"x":"V","p":126.55,"s":300,"c":["@","F"],"z":"C","t":"2026-12-18T15:14:12.100Z"},
            {"T":"q","S":"FAKEPACA","bx":"Q","bp":126.54,"bs":100,"ax":"P","ap":126.56,"as":200,"c":["R"],"z":"C","t":"2026-12-18T15:14:12.090Z"},
            {"T":"b","S":"ALYN","o":42.0,"h":42.2,"l":41.95,"c":42.14,"v":12500,"n":85,"vw":42.08,"t":"2026-12-18T15:14:00Z"},
            {"T":"u","S":"ALYN","o":42.0,"h":42.25,"l":41.95,"c":42.20,"v":12900,"n":89,"vw":42.09,"t":"2026-12-18T15:14:00Z"},
            {"T":"d","S":"ALYN","o":41.40,"h":42.25,"l":41.30,"c":42.20,"v":450000,"n":3100,"vw":41.88,"t":"2026-12-18T05:00:00Z"},
            {"T":"s","S":"ALYN","sc":"H","sm":"Trading Halt","rc":"T1","rm":"News Pending","z":"C","t":"2026-12-18T15:15:00Z"},
            {"T":"l","S":"ALYN","u":46.35,"d":37.93,"i":"B","z":"C","t":"2026-12-18T15:14:13Z"},
            {"T":"i","S":"ALYN","p":42.15,"z":"C","t":"2026-12-18T15:14:14Z"},
            {"T":"c","S":"ALYN","x":"Q","oi":42,"op":42.06,"os":100,"oc":["@"],"ci":43,"cp":42.08,"cs":120,"cc":["@"],"z":"C","t":"2026-12-18T15:14:15Z"},
            {"T":"x","S":"ALYN","i":43,"x":"Q","p":42.08,"s":120,"a":"C","z":"C","t":"2026-12-18T15:14:16Z"},
            {"T":"error","code":407,"msg":"slow client"}
        ]"#;

        let frames = decode_stock_batch(batch).expect("decode batch");
        assert_eq!(frames.len(), 13);

        assert!(matches!(frames[0], DecodedStockFrame::Success { ref msg } if msg == "authenticated"));
        if let DecodedStockFrame::Subscription(ref ack) = frames[1] {
            let desired = StockSubscription::fakepaca();
            let verified = SubscriptionVerification::verify(&desired, ack);
            assert!(verified.matched);
            assert_eq!(verified.acknowledged_symbol_count, 1);

            // Missing channel should fail verification
            let desired_sip = StockSubscription::full_sip_wildcard();
            let mismatch = SubscriptionVerification::verify(&desired_sip, ack);
            assert!(!mismatch.matched);
            assert!(!mismatch.missing_by_channel.is_empty());
        } else {
            panic!("expected subscription ack frame");
        }

        assert!(matches!(frames[2], DecodedStockFrame::Event(MarketEvent::Trade(ref t)) if t.symbol == "FAKEPACA" && t.price == Money::from_cents(12655)));
        assert!(matches!(frames[3], DecodedStockFrame::Event(MarketEvent::Quote(ref q)) if q.symbol == "FAKEPACA" && q.is_valid_two_sided()));
        assert!(matches!(frames[4], DecodedStockFrame::Event(MarketEvent::Bar(_))));
        assert!(matches!(frames[5], DecodedStockFrame::Event(MarketEvent::UpdatedBar(_))));
        assert!(matches!(frames[6], DecodedStockFrame::Event(MarketEvent::DailyBar(_))));
        assert!(matches!(frames[7], DecodedStockFrame::Event(MarketEvent::TradingStatus(ref s)) if s.is_halted()));
        assert!(matches!(frames[8], DecodedStockFrame::Event(MarketEvent::LuldBand(ref l)) if l.limit_up == Money::from_cents(4635)));
        assert!(matches!(frames[9], DecodedStockFrame::Event(MarketEvent::Imbalance(_))));
        assert!(matches!(frames[10], DecodedStockFrame::Event(MarketEvent::TradeCorrection(ref c)) if c.original_trade_id == 42 && c.corrected_trade_id == 43));
        assert!(matches!(frames[11], DecodedStockFrame::Event(MarketEvent::TradeCancel(ref x)) if x.trade_id == 43));
        assert!(matches!(frames[12], DecodedStockFrame::Error { code: AlpacaErrorCode::SlowConsumer, .. }));
    }

    #[test]
    fn trading_stream_decodes_both_binary_and_text_trade_updates() {
        let payload = json!({
            "stream": "trade_updates",
            "data": {
                "event": "partial_fill",
                "price": "42.06",
                "qty": "4",
                "position_qty": "4",
                "execution_id": "EXEC-001",
                "timestamp": "2026-12-18T15:14:12.604Z",
                "order": {
                    "id": "ord-123",
                    "client_order_id": "ALYN-031-r3",
                    "symbol": "ALYN",
                    "asset_class": "us_equity",
                    "side": "buy",
                    "status": "partially_filled",
                    "qty": "10",
                    "filled_qty": "4",
                    "filled_avg_price": "42.06"
                }
            }
        })
        .to_string();

        // Paper trading sends Binary frames
        let binary_msg = Message::Binary(payload.as_bytes().to_vec().into());
        let from_bin = decode_trading_ws_message(&binary_msg)
            .expect("decode binary")
            .expect("some frame");

        // Live/other may send Text frames
        let text_msg = Message::Text(payload.into());
        let from_text = decode_trading_ws_message(&text_msg)
            .expect("decode text")
            .expect("some frame");

        assert_eq!(from_bin, from_text);
        if let DecodedTradingFrame::TradeUpdate(tu) = from_bin {
            assert_eq!(tu.event, "partial_fill");
            assert_eq!(tu.symbol, "ALYN");
            assert_eq!(tu.event_price, Some(Money::from_cents(4206)));
            assert_eq!(tu.event_qty, Some(4.0));
            assert_eq!(tu.filled_qty, Some(4.0));
            assert_eq!(tu.client_order_id, "ALYN-031-r3");
            assert_eq!(tu.instrument, Instrument::Equity { symbol: "ALYN".into() });
        } else {
            panic!("expected TradeUpdate");
        }
    }

    #[test]
    fn opra_msgpack_decoding_and_slot_budget_dwell_removal_ack_and_413() {
        // 1. MessagePack decode test
        let raw_frames = json!([
            {
                "T": "q",
                "S": "KELN270108C00026000",
                "t": "2026-12-18T15:11:42.000Z",
                "bx": "C",
                "bp": 0.70,
                "bs": 25,
                "ax": "C",
                "ap": 0.95,
                "as": 20,
                "c": "A"
            },
            {
                "T": "t",
                "S": "KELN270108C00026000",
                "t": "2026-12-18T15:11:42.050Z",
                "p": 0.93,
                "s": 300,
                "x": "C",
                "c": "a"
            }
        ]);
        let packed = encode_opra_msgpack(&raw_frames).expect("pack msgpack");
        let decoded = decode_opra_msgpack(&packed).expect("decode msgpack");
        assert_eq!(decoded.len(), 2);
        if let DecodedOpraFrame::Event(ref ev) = decoded[0]
            && let MarketEvent::OptionQuote(q) = ev.as_ref()
        {
            assert_eq!(q.underlying, "KELN");
            assert_eq!(q.bid_price, Money::from_cents(70));
            assert_eq!(q.ask_price, Money::from_cents(95));
            let c = q.contract.as_ref().expect("parsed OCC");
            assert_eq!(c.right, OptionRight::Call);
            assert_eq!(c.strike, Money::from_cents(2600));
            assert_eq!(c.expiry, "2027-01-08");
        } else {
            panic!("expected OptionQuote");
        }

        // 2. Wildcard rejection (413)
        let t0: DateTime<Utc> = "2026-12-18T15:00:00Z".parse().unwrap();
        let mut mgr = OpraSlotManager::new(3, 1, Duration::from_secs(30));
        let wildcard_err = mgr
            .request_quote("*", OpraPriority::RankedUnderlying { rank_score: 100 }, t0)
            .unwrap_err();
        assert!(matches!(
            wildcard_err,
            FeedError::AlpacaProtocol {
                code: AlpacaErrorCode::QuoteWildcardForbidden,
                ..
            }
        ));

        // 3. Reserved slot protection: max=3, reserved_for_held=1 => non-held cap is 2.
        let c1 = mgr
            .request_quote("AAA270108C00010000", OpraPriority::RankedUnderlying { rank_score: 10 }, t0)
            .unwrap();
        assert_eq!(c1.subscribe_quotes, vec!["AAA270108C00010000"]);
        let c2 = mgr
            .request_quote("BBB270108C00010000", OpraPriority::RankedUnderlying { rank_score: 20 }, t0)
            .unwrap();
        assert_eq!(c2.subscribe_quotes, vec!["BBB270108C00010000"]);

        // Server confirms both active at t0 + 1s
        let t1 = t0 + chrono::Duration::seconds(1);
        mgr.apply_subscription_ack(
            &["AAA270108C00010000".into(), "BBB270108C00010000".into()],
            t1,
        );

        // Held contract ALWAYS gets the reserved 3rd slot immediately!
        let c_held = mgr
            .request_quote("HELD270108C00050000", OpraPriority::HeldOrWorking, t1)
            .unwrap();
        assert_eq!(c_held.subscribe_quotes, vec!["HELD270108C00050000"]);
        mgr.apply_subscription_ack(
            &[
                "AAA270108C00010000".into(),
                "BBB270108C00010000".into(),
                "HELD270108C00050000".into(),
            ],
            t1,
        );
        assert_eq!(mgr.used_slots(), 3);

        // 4. Dwell time enforcement: PlanUnderReview arrives at t1 + 10s (< 30s dwell) -> deferred, no eviction yet!
        let t_early = t1 + chrono::Duration::seconds(10);
        let c_plan = mgr
            .request_quote("PLAN270108C00025000", OpraPriority::PlanUnderReview, t_early)
            .unwrap();
        assert!(c_plan.subscribe_quotes.is_empty());
        assert!(c_plan.unsubscribe_quotes.is_empty());
        assert_eq!(mgr.deferred_count(), 1);

        // 5. After dwell time elapses (t1 + 31s), rebalance evicts lowest-ranked (AAA),
        //    emits ONLY unsubscribe (does NOT subscribe PLAN until removal ack arrives!).
        let t_after_dwell = t1 + chrono::Duration::seconds(31);
        let reb = mgr.rebalance(t_after_dwell);
        assert_eq!(reb.unsubscribe_quotes, vec!["AAA270108C00010000"]);
        assert!(reb.subscribe_quotes.is_empty());
        assert_eq!(mgr.pending_removal_count(), 1);
        assert_eq!(mgr.used_slots(), 3); // Slot still occupied until acked removed!

        // 6. Stale ack that STILL includes AAA must NOT free the slot or promote PLAN.
        let stale_ack = mgr.apply_subscription_ack(
            &[
                "AAA270108C00010000".into(),
                "BBB270108C00010000".into(),
                "HELD270108C00050000".into(),
            ],
            t_after_dwell + chrono::Duration::seconds(1),
        );
        assert!(stale_ack.subscribe_quotes.is_empty());
        assert_eq!(mgr.pending_removal_count(), 1);

        // 7. Removal ack omitting AAA frees slot and promotes PLAN!
        let final_ack = mgr.apply_subscription_ack(
            &["BBB270108C00010000".into(), "HELD270108C00050000".into()],
            t_after_dwell + chrono::Duration::seconds(2),
        );
        assert_eq!(final_ack.subscribe_quotes, vec!["PLAN270108C00025000"]);
        assert_eq!(mgr.pending_removal_count(), 0);
        assert_eq!(mgr.deferred_count(), 0);
    }

    #[test]
    fn sse_cursor_inclusive_boundary_deduplication_and_chunked_parsing() {
        let cfg = SseStreamConfig {
            kind: SseFeedKind::CorporateActions,
            base_url: ALPACA_CORPORATE_ACTIONS_SSE_URL.into(),
            api_key: "test".into(),
            api_secret: "secret".into(),
        };
        let mut stream = SseCursorStream::new(cfg, Some("ca-100".into()));
        let url = stream.build_request_url().unwrap();
        assert_eq!(
            url.as_str(),
            "https://data.alpaca.markets/v1beta1/events/corporate-actions?since_id=ca-100"
        );

        let mut parser = SseParser::new();
        let chunk1 = b":keepalive\nid: ca-100\nevent: corporate_action\ndata: {\"id\":\"ca-100\",\"ca_type\":\"forward_split\",";
        let chunk2 = b"\"initiating_symbol\":\"ALYN\",\"old_rate\":1,\"new_rate\":2}\n\nid: ca-101\ndata: {\"id\":\"ca-101\",\"ca_type\":\"symbol_change\",\"initiating_symbol\":\"OLD\",\"target_symbol\":\"NEW\"}\n\n";

        let mut raw_events = parser.feed_chunk(chunk1);
        assert!(raw_events.is_empty());
        raw_events.extend(parser.feed_chunk(chunk2));
        assert_eq!(raw_events.len(), 2);

        // Inclusive boundary event `ca-100` must be deduplicated!
        let first = stream.process_raw_event(&raw_events[0]).unwrap();
        assert!(first.is_none());
        assert_eq!(stream.duplicates_skipped(), 1);

        // Next event `ca-101` is accepted and advances persisted cursor!
        let second = stream.process_raw_event(&raw_events[1]).unwrap().expect("new event");
        assert_eq!(stream.cursor_id(), Some("ca-101"));
        if let MarketEvent::CorporateAction(ca) = second {
            assert_eq!(ca.kind, CorporateActionKind::SymbolChange);
            assert_eq!(ca.symbol, "OLD");
            assert_eq!(ca.new_symbol.as_deref(), Some("NEW"));
        } else {
            panic!("expected CorporateAction");
        }

        // Replaying `ca-101` again after reconnect is also deduplicated
        assert!(stream.process_raw_event(&raw_events[1]).unwrap().is_none());
        assert_eq!(stream.duplicates_skipped(), 2);
    }

    #[test]
    fn fred_agency_schedules_verify_jolts_10_00_et_fomc_14_00_et_and_dst() {
        let fred_json = r#"{
            "release_dates": [
                {"release_id": 10, "release_name": "Consumer Price Index", "date": "2026-12-10"},
                {"release_id": 50, "release_name": "Employment Situation", "date": "2026-12-04"},
                {"release_id": 192, "release_name": "Job Openings and Labor Turnover Survey", "date": "2026-12-08"},
                {"release_id": 53, "release_name": "Gross Domestic Product", "date": "2026-07-30"},
                {"release_id": 54, "release_name": "Personal Income and Outlays", "date": "2026-12-23"},
                {"release_id": 101, "release_name": "FOMC Press Releases", "date": "2026-12-16"},
                {"release_id": 9999, "release_name": "Unknown Regional Survey", "date": "2026-12-19"}
            ]
        }"#;

        let events = FredCalendarClient::parse_and_enrich_json(fred_json).unwrap();
        assert_eq!(events.len(), 7);

        let by_id = |id: u32| events.iter().find(|e| e.fred_release_id == id).unwrap();

        // BLS JOLTS MUST be 10:00:00 America/New_York (NOT 08:30!)
        let jolts = by_id(192);
        assert_eq!(jolts.short_code.as_deref(), Some("JOLTS"));
        assert_eq!(jolts.release_time_et.as_deref(), Some("10:00:00"));
        assert_eq!(jolts.timezone, "America/New_York");
        assert_eq!(jolts.validity, ScheduleValidity::VerifiedAgencyTime);
        assert_eq!(jolts.schedule_version, AGENCY_SCHEDULE_VERSION);
        assert!(jolts.exact_source.contains("Bureau of Labor Statistics"));
        // Dec 8, 2026 is EST (UTC-5) -> 10:00 ET = 15:00 UTC
        assert_eq!(
            jolts.scheduled_utc.unwrap().to_rfc3339(),
            "2026-12-08T15:00:00+00:00"
        );

        // FOMC MUST be 14:00:00 ET -> Dec 16 EST = 19:00 UTC
        let fomc = by_id(101);
        assert_eq!(fomc.release_time_et.as_deref(), Some("14:00:00"));
        assert_eq!(
            fomc.scheduled_utc.unwrap().to_rfc3339(),
            "2026-12-16T19:00:00+00:00"
        );

        // CPI & NFP & PCE MUST be 08:30:00 ET
        assert_eq!(by_id(10).release_time_et.as_deref(), Some("08:30:00"));
        assert_eq!(by_id(50).release_time_et.as_deref(), Some("08:30:00"));
        assert_eq!(by_id(54).release_time_et.as_deref(), Some("08:30:00"));

        // BEA GDP in July (EDT, UTC-4): 08:30 EDT = 12:30 UTC
        let gdp = by_id(53);
        assert_eq!(gdp.release_time_et.as_deref(), Some("08:30:00"));
        assert_eq!(
            gdp.scheduled_utc.unwrap().to_rfc3339(),
            "2026-07-30T12:30:00+00:00"
        );

        // Unknown release stays UnverifiedDateOnly rather than guessing
        let unk = by_id(9999);
        assert_eq!(unk.validity, ScheduleValidity::UnverifiedDateOnly);
        assert!(unk.release_time_et.is_none());
        assert!(unk.scheduled_utc.is_none());

        // Direct EST vs EDT check
        assert_eq!(
            us_eastern_offset_seconds(
                NaiveDate::from_ymd_opt(2026, 1, 15).unwrap(),
                NaiveTime::from_hms_opt(10, 0, 0).unwrap()
            ),
            -5 * 3600
        );
        assert_eq!(
            us_eastern_offset_seconds(
                NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
                NaiveTime::from_hms_opt(10, 0, 0).unwrap()
            ),
            -4 * 3600
        );
    }

    #[tokio::test]
    async fn logo_proxy_generates_monogram_svg_for_synthetic_tickers_and_caches() {
        let proxy = LogoProxy::new(None);
        for sym in ["ALYN", "VYRO", "KELN", "OMBR", "ARQI", "THRN", "EYRN", "MBLN"] {
            assert!(proxy.is_synthetic_symbol(sym));
            let asset = proxy.get_logo(sym).await;
            assert_eq!(asset.content_type, LogoContentType::Svg);
            assert!(asset.is_monogram);
            let svg = String::from_utf8(asset.bytes).expect("utf8 svg");
            assert!(svg.starts_with("<svg"));
            assert!(svg.contains(&format!("<title>{sym}</title>")));
            assert!(svg.contains(&format!(">{sym}</text>")));
            assert!(!svg.contains("LOGOKIT"));
        }
        assert_eq!(proxy.cache_len().await, 8);
    }

    #[tokio::test]
    async fn replay_feed_driver_streams_100_case_synthetic_session() {
        let driver = ReplayFeedDriver::from_default_session(ReplayConfig {
            channel_capacity: 256,
            event_delay: Duration::ZERO,
            max_opportunities: None,
            include_broker_postings: true,
        });
        let (mut rx, handle) = driver.spawn();
        let mut count = 0usize;
        let mut saw_alyn_news = false;
        let mut saw_keln_option = false;
        let mut saw_coverage = false;

        while let Some(ev) = rx.recv().await {
            count += 1;
            match ev {
                MarketEvent::CoverageChanged(c) if c.channel == "replay_synthetic" => {
                    saw_coverage = true;
                }
                MarketEvent::News(n) if n.symbols.iter().any(|s| s == "NVDA") => {
                    saw_alyn_news = true;
                }
                MarketEvent::OptionQuote(oq) if oq.occ_symbol.starts_with("PLTR270115C") => {
                    saw_keln_option = true;
                }
                _ => {}
            }
        }

        let stats = handle.await.unwrap().unwrap();
        assert_eq!(stats.opportunities_replayed, 100);
        assert_eq!(stats.events_emitted, count);
        assert_eq!(stats.news_emitted, 100);
        assert!(stats.trades_emitted >= 6_200);
        assert!(stats.quotes_emitted >= 6_200);
        assert!(stats.option_events_emitted >= 2);
        assert!(stats.broker_events_emitted > 0);
        assert!(saw_coverage);
        assert!(saw_alyn_news);
        assert!(saw_keln_option);
    }

    #[test]
    fn news_stream_wildcard_subscribe_and_batch_decoding() {
        let cfg = NewsStreamConfig {
            url: ALPACA_NEWS_WS_URL.into(),
            api_key: "dummy_key_val_123".into(),
            api_secret: "dummy_secret_val_999".into(),
            symbols: vec!["*".into()],
            auth_timeout: Duration::from_secs(10),
        };
        assert_eq!(
            cfg.subscribe_payload(),
            json!({"action": "subscribe", "news": ["*"]})
        );
        // Debug formatting must never leak credential values
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("dummy_key_val_123"));
        assert!(!dbg.contains("dummy_secret_val_999"));
        assert!(dbg.contains("[REDACTED]"));

        let now: DateTime<Utc> = "2026-12-18T15:14:00Z".parse().unwrap();
        let payload = r#"[
            {"T":"subscription","news":["*"]},
            {"T":"n","id":98765,"headline":"ALYN raises its annual sales outlook","summary":"Strong Q4 demand","author":"Wire","source":"benzinga","url":"https://example.test/1","symbols":["ALYN"],"created_at":"2026-12-18T15:13:58Z"}
        ]"#;
        let frames = decode_news_batch(payload, now).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(matches!(frames[0], DecodedNewsFrame::Subscription(ref a) if a.news == vec!["*"]));
        if let DecodedNewsFrame::Event(ref ev) = frames[1]
            && let MarketEvent::News(n) = ev.as_ref()
        {
            assert_eq!(n.id, "98765");
            assert_eq!(n.symbols, vec!["ALYN"]);
            assert!(n.headline.contains("raises"));
        } else {
            panic!("expected News event");
        }
    }

    #[test]
    fn opra_default_1000_slot_budget_enforces_reserved_tier() {
        let t0: DateTime<Utc> = "2026-12-18T15:00:00Z".parse().unwrap();
        let mut mgr = OpraSlotManager::default_budget();
        assert_eq!(mgr.max_slots(), 1_000);
        assert_eq!(mgr.reserved_position_slots(), 100);

        // Fill all 900 non-held slots with RankedUnderlying
        for i in 0..900 {
            let sym = format!("OPT{:04}270108C00050000", i);
            let cmd = mgr
                .request_quote(&sym, OpraPriority::RankedUnderlying { rank_score: i as i64 }, t0)
                .unwrap();
            assert_eq!(cmd.subscribe_quotes.len(), 1);
        }
        assert_eq!(mgr.used_slots(), 900);

        // 901st non-held contract MUST NOT encroach on the 100 reserved held/working slots!
        let extra = mgr
            .request_quote(
                "EXTRA270108C00050000",
                OpraPriority::PlanUnderReview,
                t0,
            )
            .unwrap();
        assert!(extra.subscribe_quotes.is_empty());
        assert_eq!(mgr.deferred_count(), 1);

        // Meanwhile HeldOrWorking gets immediate access to the 100 reserved slots!
        for i in 0..100 {
            let sym = format!("HLD{:04}270108C00050000", i);
            let cmd = mgr
                .request_quote(&sym, OpraPriority::HeldOrWorking, t0)
                .unwrap();
            assert_eq!(cmd.subscribe_quotes.len(), 1);
        }
        assert_eq!(mgr.used_slots(), 1_000);
    }

    #[test]
    fn sse_account_activities_inclusive_boundary_dedupe() {
        let cfg = SseStreamConfig {
            kind: SseFeedKind::AccountActivities,
            base_url: ALPACA_PAPER_ACTIVITIES_SSE_URL.into(),
            api_key: "k".into(),
            api_secret: "s".into(),
        };
        let mut stream = SseCursorStream::new(cfg, Some("20261218101412000::act1".into()));
        let mut parser = SseParser::new();
        let body = concat!(
            "id: 20261218101412000::act1\n",
            "data: {\"id\":\"20261218101412000::act1\",\"activity_type\":\"FILL\",\"symbol\":\"ALYN\",\"side\":\"buy\",\"qty\":\"4\",\"price\":\"42.06\",\"net_amount\":\"-168.24\",\"transaction_time\":\"2026-12-18T15:14:12.604Z\"}\n\n",
            "id: 20261218101412922::act2\n",
            "data: {\"id\":\"20261218101412922::act2\",\"activity_type\":\"FILL\",\"symbol\":\"ALYN\",\"side\":\"buy\",\"qty\":\"6\",\"price\":\"42.06\",\"net_amount\":\"-252.36\",\"transaction_time\":\"2026-12-18T15:14:12.922Z\"}\n\n"
        );
        let raw = parser.feed_chunk(body.as_bytes());
        assert_eq!(raw.len(), 2);
        assert!(stream.process_raw_event(&raw[0]).unwrap().is_none());
        let second = stream.process_raw_event(&raw[1]).unwrap().expect("act2");
        assert_eq!(stream.cursor_id(), Some("20261218101412922::act2"));
        assert!(matches!(
            second,
            MarketEvent::ActivityPosting(ref a)
                if a.activity_type == "FILL" && a.net_amount == Some(Money::from_cents(-25236))
        ));
    }
}
