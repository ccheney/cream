use crate::buckets::SymbolMetricsSnapshot;
use chrono::{DateTime, Utc};
use cream_core::domain::{EvidenceItem, Side};
use cream_core::money::{Bps, Money};
use cream_feeds::{NewsEvent, OptionTradeEvent};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;

pub const GUIDANCE_CONTINUATION_SETUP: &str = "guidance_continuation_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceDirection {
    Bullish,
    Bearish,
}

impl GuidanceDirection {
    pub fn as_side(self) -> Side {
        match self {
            Self::Bullish => Side::LongEquity,
            Self::Bearish => Side::ShortEquity,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Bullish => "raised",
            Self::Bearish => "lowered",
        }
    }
}

/// Deterministic episode key `(underlying, setup, catalyst_episode)` used to version and
/// supersede stale revisions without duplicate parallel workflows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EpisodeKey {
    pub underlying: String,
    pub setup: String,
    pub catalyst_episode: String,
}

impl EpisodeKey {
    pub fn new(
        underlying: impl Into<String>,
        setup: impl Into<String>,
        catalyst_episode: impl Into<String>,
    ) -> Self {
        Self {
            underlying: underlying.into(),
            setup: setup.into(),
            catalyst_episode: catalyst_episode.into(),
        }
    }
}

/// Cached issuer guidance catalyst parsed from an incoming `NewsEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveCatalyst {
    pub news_id: String,
    pub catalyst_episode: String,
    pub direction: GuidanceDirection,
    pub headline: String,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub retracted: bool,
}

/// Actionable detection output from `guidance_continuation_v1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectionSignal {
    pub episode_key: EpisodeKey,
    pub revision: u32,
    pub supersedes_revision: Option<u32>,
    pub symbol: String,
    pub side: Side,
    pub playbook: String,
    pub detected_at: DateTime<Utc>,
    pub catalyst: ActiveCatalyst,
    pub metrics: SymbolMetricsSnapshot,
    pub evidence: Vec<EvidenceItem>,
    pub trigger_reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuidanceDetectorConfig {
    /// Minimum 60s dollar-volume multiple vs baseline required to trigger.
    pub turnover_trigger_multiple: f64,
    /// Hysteresis reset multiple: turnover must drop below this to re-arm without escalation.
    pub turnover_reset_multiple: f64,
    /// Minimum signed sector-relative return (in bps, aligned with guidance direction) to trigger.
    pub min_sector_rel_bps: i64,
    /// Hysteresis reset sector-relative bps.
    pub reset_sector_rel_bps: i64,
    /// Minimum higher-lows (bullish) or lower-highs (bearish) steps in the 10s rolling window.
    pub min_persistence_steps: u32,
    /// Maximum allowed quote age in milliseconds at detection time.
    pub max_quote_age_ms: u64,
    /// Maximum allowed two-sided quote spread in bps.
    pub max_spread_bps: i64,
    /// Maximum age of issuer guidance news in seconds.
    pub max_news_age_secs: i64,
    /// Minimum incremental turnover multiple jump needed to supersede an already-latched revision.
    pub escalation_turnover_delta: f64,
    /// Minimum incremental sector-relative bps jump needed to supersede an already-latched revision.
    pub escalation_sector_bps_delta: i64,
}

impl Default for GuidanceDetectorConfig {
    fn default() -> Self {
        Self {
            turnover_trigger_multiple: 2.5,
            turnover_reset_multiple: 1.75,
            min_sector_rel_bps: 75,
            reset_sector_rel_bps: 40,
            min_persistence_steps: 1,
            max_quote_age_ms: 500,
            max_spread_bps: 35,
            max_news_age_secs: 600,
            escalation_turnover_delta: 1.0,
            escalation_sector_bps_delta: 50,
        }
    }
}

#[derive(Debug, Clone)]
struct EpisodeLatch {
    revision: u32,
    latched: bool,
    last_news_id: String,
    last_turnover_multiple: f64,
    last_signed_sector_bps: i64,
}

/// Stateful per-symbol `guidance_continuation_v1` detector with hysteresis and revision tracking.
#[derive(Debug, Clone)]
pub struct GuidanceContinuationDetector {
    config: GuidanceDetectorConfig,
    episodes: HashMap<EpisodeKey, EpisodeLatch>,
}

impl GuidanceContinuationDetector {
    pub fn new(config: GuidanceDetectorConfig) -> Self {
        Self {
            config,
            episodes: HashMap::new(),
        }
    }

    pub fn config(&self) -> &GuidanceDetectorConfig {
        &self.config
    }

    pub fn current_revision(&self, key: &EpisodeKey) -> Option<u32> {
        self.episodes.get(key).map(|e| e.revision)
    }

    pub fn is_latched(&self, key: &EpisodeKey) -> bool {
        self.episodes.get(key).is_some_and(|e| e.latched)
    }

    /// Evaluates whether fresh issuer guidance + unusual 60s turnover + sector-relative move +
    /// 10s persistence + valid fresh two-sided quote align at `metrics.as_of`.
    /// Works identically regardless of whether news arrived before tape or tape arrived before news.
    pub fn evaluate(
        &mut self,
        catalyst: Option<&ActiveCatalyst>,
        metrics: &SymbolMetricsSnapshot,
    ) -> Option<DetectionSignal> {
        // Never emit actionable detections when baseline was invalidated by split/symbol change.
        if metrics.baseline_invalidated {
            return None;
        }

        let cat = catalyst?;
        if cat.retracted {
            return None;
        }

        let news_age_s = (metrics.as_of - cat.created_at).num_seconds();
        if news_age_s < -5 || news_age_s > self.config.max_news_age_secs {
            return None;
        }

        let episode_key = EpisodeKey::new(
            metrics.symbol.clone(),
            GUIDANCE_CONTINUATION_SETUP,
            cat.catalyst_episode.clone(),
        );

        let turnover = metrics.dollar_volume_60s_multiple;
        let signed_sector_bps = match cat.direction {
            GuidanceDirection::Bullish => metrics.w60s.sector_relative_return_bps.0,
            GuidanceDirection::Bearish => -metrics.w60s.sector_relative_return_bps.0,
        };

        // Update hysteresis latch if conditions fell below reset thresholds
        if let Some(latch) = self.episodes.get_mut(&episode_key)
            && latch.latched
            && (turnover < self.config.turnover_reset_multiple
                || signed_sector_bps < self.config.reset_sector_rel_bps)
        {
            latch.latched = false;
        }

        // Check all 5 alignment gates:
        // 1. Fresh issuer guidance (already checked above)
        // 2. Unusual 60s turnover
        if turnover < self.config.turnover_trigger_multiple {
            return None;
        }
        // 3. Sector-relative move aligned with guidance direction
        if signed_sector_bps < self.config.min_sector_rel_bps {
            return None;
        }
        // 4. 10s persistence (higher-lows for bullish, lower-highs for bearish)
        let persistence_steps = match cat.direction {
            GuidanceDirection::Bullish => metrics.w10s.higher_lows_count,
            GuidanceDirection::Bearish => metrics.w10s.lower_highs_count,
        };
        if persistence_steps < self.config.min_persistence_steps {
            return None;
        }
        // 5. Valid fresh two-sided quote within spread & age bounds
        let quote_age_ms = metrics.quote_age_ms?;
        if !metrics.quote_two_sided
            || quote_age_ms > self.config.max_quote_age_ms
            || metrics.spread_bps.0 > self.config.max_spread_bps
        {
            return None;
        }

        // Check hysteresis & revision superseding semantics
        let (revision, supersedes_revision, trigger_reason) =
            if let Some(latch) = self.episodes.get_mut(&episode_key) {
                let new_news = latch.last_news_id != cat.news_id;
                let escalated = turnover
                    >= latch.last_turnover_multiple + self.config.escalation_turnover_delta
                    || signed_sector_bps
                        >= latch.last_signed_sector_bps + self.config.escalation_sector_bps_delta;

                if latch.latched && !new_news && !escalated {
                    // Hysteresis suppresses boundary chatter!
                    return None;
                }

                let prev = latch.revision;
                let next = prev + 1;
                latch.revision = next;
                latch.latched = true;
                latch.last_news_id = cat.news_id.clone();
                latch.last_turnover_multiple = turnover;
                latch.last_signed_sector_bps = signed_sector_bps;

                let reason = if new_news {
                    format!("updated catalyst news {} supersedes rev {}", cat.news_id, prev)
                } else if escalated {
                    format!("material tape escalation supersedes rev {}", prev)
                } else {
                    format!("re-armed after hysteresis reset; supersedes rev {}", prev)
                };
                (next, Some(prev), reason)
            } else {
                self.episodes.insert(
                    episode_key.clone(),
                    EpisodeLatch {
                        revision: 1,
                        latched: true,
                        last_news_id: cat.news_id.clone(),
                        last_turnover_multiple: turnover,
                        last_signed_sector_bps: signed_sector_bps,
                    },
                );
                (
                    1,
                    None,
                    "initial alignment of fresh guidance, 60s turnover, sector-rel move, 10s persistence, and fresh two-sided quote".into(),
                )
            };

        let evidence = build_detection_evidence(cat, metrics, persistence_steps, quote_age_ms);

        Some(DetectionSignal {
            episode_key,
            revision,
            supersedes_revision,
            symbol: metrics.symbol.clone(),
            side: cat.direction.as_side(),
            playbook: GUIDANCE_CONTINUATION_SETUP.to_string(),
            detected_at: metrics.as_of,
            catalyst: cat.clone(),
            metrics: metrics.clone(),
            evidence,
            trigger_reason,
        })
    }
}

/// Parses an incoming `NewsEvent` into an `ActiveCatalyst` if it contains issuer guidance or
/// corporate outlook revision language.
pub fn classify_guidance_news(news: &NewsEvent) -> Option<ActiveCatalyst> {
    let text = format!("{} {}", news.headline, news.summary).to_ascii_lowercase();

    let retracted = text.contains("retract")
        || text.contains("withdraws guidance")
        || text.contains("false report")
        || text.contains("clarifies did not");

    let bullish_terms = [
        "raises",
        "raised guidance",
        "lifts outlook",
        "hikes guidance",
        "boosts outlook",
        "increases guidance",
        "stronger sales",
        "ups guidance",
        "beats and raises",
        "raises its annual",
        "raises full-year",
        "new manufacturing contract",
        "distribution agreement",
    ];
    let bearish_terms = [
        "cuts",
        "lowers",
        "lowered guidance",
        "guidance cut",
        "slashes outlook",
        "margin warning",
        "sales miss",
        "pushes its first shipment",
        "closes its largest factory",
        "weaker holiday sales",
        "warns on",
        "reduces outlook",
    ];

    let has_bullish = bullish_terms.iter().any(|kw| text.contains(kw));
    let has_bearish = bearish_terms.iter().any(|kw| text.contains(kw));

    let direction = match (has_bullish, has_bearish) {
        (true, false) => GuidanceDirection::Bullish,
        (false, true) => GuidanceDirection::Bearish,
        _ => return None,
    };

    let date_tag = news.created_at.format("%Y-%m-%d");
    let catalyst_episode = format!("{date_tag}:guidance_{}", direction.tag());

    Some(ActiveCatalyst {
        news_id: news.id.clone(),
        catalyst_episode,
        direction,
        headline: news.headline.clone(),
        source: news.source.clone(),
        created_at: news.created_at,
        received_at: news.received_at,
        retracted,
    })
}

fn build_detection_evidence(
    cat: &ActiveCatalyst,
    metrics: &SymbolMetricsSnapshot,
    persistence_steps: u32,
    quote_age_ms: u64,
) -> Vec<EvidenceItem> {
    let observed_et = metrics.as_of.format("%H:%M:%S").to_string();
    let news_age_ms = (metrics.as_of - cat.created_at).num_milliseconds().max(0) as u64;
    vec![
        EvidenceItem {
            id: "E1".into(),
            observed_et: cat.created_at.format("%H:%M:%S").to_string(),
            source: cat.source.clone(),
            summary: cat.headline.clone(),
            age_ms: news_age_ms,
            data: json!({
                "kind": "issuer_release",
                "news_id": cat.news_id,
                "guidance": cat.direction.tag(),
                "retracted": cat.retracted,
                "age_ms": news_age_ms,
                "summary": cat.headline,
            }),
        },
        EvidenceItem {
            id: "E2".into(),
            observed_et: observed_et.clone(),
            source: "alpaca_sip_60s".into(),
            summary: format!(
                "Dollar volume {:.1}× baseline; sector-relative return {}.",
                metrics.dollar_volume_60s_multiple,
                metrics.w60s.sector_relative_return_bps.format_pct_1dp()
            ),
            age_ms: 0,
            data: json!({
                "window_s": 60,
                "dollar_volume_multiple": metrics.dollar_volume_60s_multiple,
                "relative_return_vs_sector_bps": metrics.w60s.sector_relative_return_bps.0,
            }),
        },
        EvidenceItem {
            id: "E3".into(),
            observed_et: observed_et.clone(),
            source: "alpaca_sip_10s".into(),
            summary: format!(
                "Session move {}; 10s directional persistence steps: {persistence_steps}.",
                metrics.session_move_bps.format_pct_1dp()
            ),
            age_ms: 0,
            data: json!({
                "price_change_session_bps": metrics.session_move_bps.0,
                "persistence_window_s": 10,
                "higher_lows": metrics.w10s.higher_lows_count,
                "lower_highs": metrics.w10s.lower_highs_count,
            }),
        },
        EvidenceItem {
            id: "E4".into(),
            observed_et,
            source: "alpaca_sip_quote".into(),
            summary: format!(
                "Two-sided quote spread {} bps, age {} ms.",
                metrics.spread_bps.0, quote_age_ms
            ),
            age_ms: quote_age_ms,
            data: json!({
                "bid_usd": metrics.bid_price.map(|m| m.format_plain_2dp()),
                "ask_usd": metrics.ask_price.map(|m| m.format_plain_2dp()),
                "quote_age_ms": quote_age_ms,
                "spread_bps": metrics.spread_bps.0,
            }),
        },
    ]
}

/// Shadow-only detector categories strictly recorded in observation mode (never enter trades).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowSignalKind {
    UnexplainedPriceShock,
    UnusualOptionsPrint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowSignal {
    pub kind: ShadowSignalKind,
    pub symbol: String,
    pub underlying: String,
    pub observed_at: DateTime<Utc>,
    /// Always `true`; shadow detectors are strictly observation-only and never submit orders.
    pub observe_only: bool,
    pub summary: String,
    pub move_bps: Option<Bps>,
    pub notional_usd: Option<Money>,
    pub contract_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowDetectorConfig {
    pub price_shock_min_abs_bps: i64,
    pub price_shock_min_turnover_multiple: f64,
    pub unusual_option_min_notional: Money,
    pub unusual_option_min_contracts: u64,
}

impl Default for ShadowDetectorConfig {
    fn default() -> Self {
        Self {
            price_shock_min_abs_bps: 200,
            price_shock_min_turnover_multiple: 3.0,
            unusual_option_min_notional: Money::from_cents(2_500_000), // $25,000
            unusual_option_min_contracts: 250,
        }
    }
}

/// Evaluates observation-only shadow detectors for unexplained price shocks and unusual option prints.
#[derive(Debug, Clone, Default)]
pub struct ShadowDetector {
    config: ShadowDetectorConfig,
    last_shock_by_symbol: HashMap<String, DateTime<Utc>>,
}

impl ShadowDetector {
    pub fn new(config: ShadowDetectorConfig) -> Self {
        Self {
            config,
            last_shock_by_symbol: HashMap::new(),
        }
    }

    /// Detects an unexplained 60s price shock when NO fresh issuer catalyst is present.
    pub fn check_unexplained_price_shock(
        &mut self,
        has_fresh_catalyst: bool,
        metrics: &SymbolMetricsSnapshot,
    ) -> Option<ShadowSignal> {
        if has_fresh_catalyst || metrics.baseline_invalidated {
            return None;
        }
        let abs_move = metrics.w60s.mid_price_return_bps.0.abs();
        if abs_move < self.config.price_shock_min_abs_bps
            || metrics.dollar_volume_60s_multiple < self.config.price_shock_min_turnover_multiple
        {
            return None;
        }
        // Cooldown of 60s per symbol so shadow logs stay concise
        if let Some(&last_ts) = self.last_shock_by_symbol.get(&metrics.symbol)
            && (metrics.as_of - last_ts).num_seconds() < 60
        {
            return None;
        }
        self.last_shock_by_symbol
            .insert(metrics.symbol.clone(), metrics.as_of);

        Some(ShadowSignal {
            kind: ShadowSignalKind::UnexplainedPriceShock,
            symbol: metrics.symbol.clone(),
            underlying: metrics.symbol.clone(),
            observed_at: metrics.as_of,
            observe_only: true,
            summary: format!(
                "Unexplained 60s price shock {} on {:.1}× turnover without fresh catalyst (observe only)",
                metrics.w60s.mid_price_return_bps.format_pct_1dp(),
                metrics.dollar_volume_60s_multiple
            ),
            move_bps: Some(metrics.w60s.mid_price_return_bps),
            notional_usd: Some(metrics.w60s.eligible_dollar_volume),
            contract_size: None,
        })
    }

    /// Detects unusually large OPRA options prints in observation mode.
    pub fn check_unusual_option_print(&self, trade: &OptionTradeEvent) -> Option<ShadowSignal> {
        let notional = (trade.price * (trade.size as i64 * 100)).round_cents();
        if notional < self.config.unusual_option_min_notional
            && trade.size < self.config.unusual_option_min_contracts
        {
            return None;
        }
        Some(ShadowSignal {
            kind: ShadowSignalKind::UnusualOptionsPrint,
            symbol: trade.occ_symbol.clone(),
            underlying: trade.underlying.clone(),
            observed_at: trade.timestamp,
            observe_only: true,
            summary: format!(
                "Unusual OPRA print {} ({} contracts @ {}, notional {}; observe only)",
                trade.occ_symbol,
                trade.size,
                trade.price.format_usd(),
                notional.format_usd()
            ),
            move_bps: None,
            notional_usd: Some(notional),
            contract_size: Some(trade.size),
        })
    }
}
