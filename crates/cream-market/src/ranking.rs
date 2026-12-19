use cream_core::domain::{Opportunity, OpportunityStatus};
use cream_core::money::Bps;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightRankConfig {
    /// Maximum number of highlights returned after deduplication and grouping.
    pub max_highlights: usize,
    /// Maximum entries allowed for the same underlying symbol (near-duplicate cap).
    pub max_per_symbol: usize,
    /// Maximum entries allowed for the same market-wide shock group before grouping collapses extras.
    pub max_per_shock_group: usize,
    /// Score difference within which two candidates are treated as tied and broken by spread/age.
    pub tie_epsilon: f64,
    /// Stop proximity threshold (in bps) below which an open position is flagged as needing attention.
    pub near_stop_bps: i64,
}

impl Default for HighlightRankConfig {
    fn default() -> Self {
        Self {
            max_highlights: 12,
            max_per_symbol: 1,
            max_per_shock_group: 1,
            tie_epsilon: 1e-4,
            near_stop_bps: 75,
        }
    }
}

/// Ranked opportunity card with decomposed percentile scores and attention/tie-break metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedOpportunity {
    pub opportunity_id: String,
    pub symbol: String,
    pub rank: usize,
    pub composite_score: f64,
    pub turnover_percentile: f64,
    pub residual_move_percentile: f64,
    pub persistence_percentile: f64,
    pub open_needs_attention: bool,
    pub attention_reason: Option<String>,
    pub spread_bps: i64,
    pub evidence_age_ms: u64,
    pub shock_group: Option<String>,
}

/// Grouped market-wide shock summary aggregating correlated opportunities sharing `shock_group`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShockCluster {
    pub group_name: String,
    pub representative_id: String,
    pub member_ids: Vec<String>,
    pub symbols: Vec<String>,
    pub count: usize,
    pub avg_sector_rel_bps: Bps,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedHighlights {
    pub highlights: Vec<RankedOpportunity>,
    pub shock_groups: Vec<ShockCluster>,
    pub capped_duplicates: Vec<String>,
}

/// Ranks opportunities into highlights:
/// - Computes composite score as mean of empirical percentiles of turnover, residual move, and persistence
/// - Prioritizes open positions needing attention (negative P&L, stale mark, or near stop)
/// - Breaks ties by tighter spreads (`spread_bps` asc), then younger evidence (`age_ms` asc)
/// - Caps near-duplicates per symbol and per shock group
/// - Groups market-wide shocks (`shock_group`) into `ShockCluster` summaries
pub fn rank_highlights(
    opportunities: &[Opportunity],
    config: &HighlightRankConfig,
) -> RankedHighlights {
    if opportunities.is_empty() {
        return RankedHighlights {
            highlights: Vec::new(),
            shock_groups: Vec::new(),
            capped_duplicates: Vec::new(),
        };
    }

    let turnovers: Vec<f64> = opportunities
        .iter()
        .map(|o| o.dollar_volume_multiple)
        .collect();
    let residuals: Vec<f64> = opportunities
        .iter()
        .map(|o| o.sector_rel_bps.0.unsigned_abs() as f64)
        .collect();
    let persistences: Vec<f64> = opportunities.iter().map(extract_persistence_metric).collect();

    let p_turn = empirical_percentiles(&turnovers);
    let p_res = empirical_percentiles(&residuals);
    let p_pers = empirical_percentiles(&persistences);

    struct Candidate<'a> {
        opp: &'a Opportunity,
        composite: f64,
        p_turn: f64,
        p_res: f64,
        p_pers: f64,
        attention_tier: u8,
        attention_reason: Option<String>,
        spread_bps: i64,
        evidence_age_ms: u64,
    }

    let mut candidates: Vec<Candidate<'_>> = opportunities
        .iter()
        .enumerate()
        .map(|(idx, opp)| {
            let (attention_tier, attention_reason) = classify_open_attention(opp, config.near_stop_bps);
            let composite = (p_turn[idx] + p_res[idx] + p_pers[idx]) / 3.0;
            let evidence_age_ms = freshest_evidence_age_ms(opp);
            Candidate {
                opp,
                composite,
                p_turn: p_turn[idx],
                p_res: p_res[idx],
                p_pers: p_pers[idx],
                attention_tier,
                attention_reason,
                spread_bps: opp.risk.spread_bps.0,
                evidence_age_ms,
            }
        })
        .collect();

    candidates.sort_by(|a, b| {
        // 1. Open positions needing attention first (higher tier wins)
        b.attention_tier
            .cmp(&a.attention_tier)
            // 2. Composite percentile score (descending), treating diffs <= tie_epsilon as tied
            .then_with(|| {
                let diff = a.composite - b.composite;
                if diff.abs() <= config.tie_epsilon {
                    std::cmp::Ordering::Equal
                } else if diff > 0.0 {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            })
            // 3. Tighter spread wins (ascending)
            .then_with(|| a.spread_bps.cmp(&b.spread_bps))
            // 4. Younger evidence wins (ascending)
            .then_with(|| a.evidence_age_ms.cmp(&b.evidence_age_ms))
            // 5. Deterministic tie-break by ID
            .then_with(|| a.opp.id.cmp(&b.opp.id))
    });

    // Build market-wide shock groups across all candidates in ranked order
    let mut group_members: BTreeMap<String, Vec<&Opportunity>> = BTreeMap::new();
    for c in &candidates {
        if let Some(ref grp) = c.opp.shock_group {
            group_members.entry(grp.clone()).or_default().push(c.opp);
        }
    }
    let shock_groups: Vec<ShockCluster> = group_members
        .into_iter()
        .map(|(group_name, members)| {
            let count = members.len();
            let sum_bps: i64 = members.iter().map(|m| m.sector_rel_bps.0).sum();
            let avg_bps = if count > 0 { sum_bps / (count as i64) } else { 0 };
            ShockCluster {
                group_name,
                representative_id: members[0].id.clone(),
                member_ids: members.iter().map(|m| m.id.clone()).collect(),
                symbols: members.iter().map(|m| m.symbol.clone()).collect(),
                count,
                avg_sector_rel_bps: Bps(avg_bps),
            }
        })
        .collect();

    // Select highlights while capping near-duplicates per symbol & per market-wide shock group
    let mut symbol_counts: HashMap<&str, usize> = HashMap::new();
    let mut shock_counts: HashMap<&str, usize> = HashMap::new();
    let mut highlights = Vec::new();
    let mut capped_duplicates = Vec::new();

    for c in candidates {
        let sym_entry = symbol_counts.entry(c.opp.symbol.as_str()).or_insert(0);
        if *sym_entry >= config.max_per_symbol {
            capped_duplicates.push(c.opp.id.clone());
            continue;
        }

        if let Some(ref grp) = c.opp.shock_group {
            let grp_entry = shock_counts.entry(grp.as_str()).or_insert(0);
            if *grp_entry >= config.max_per_shock_group && c.attention_tier < 2 {
                capped_duplicates.push(c.opp.id.clone());
                continue;
            }
            *grp_entry += 1;
        }

        *sym_entry += 1;
        if highlights.len() < config.max_highlights {
            let rank = highlights.len() + 1;
            highlights.push(RankedOpportunity {
                opportunity_id: c.opp.id.clone(),
                symbol: c.opp.symbol.clone(),
                rank,
                composite_score: c.composite,
                turnover_percentile: c.p_turn,
                residual_move_percentile: c.p_res,
                persistence_percentile: c.p_pers,
                open_needs_attention: c.attention_tier >= 2,
                attention_reason: c.attention_reason,
                spread_bps: c.spread_bps,
                evidence_age_ms: c.evidence_age_ms,
                shock_group: c.opp.shock_group.clone(),
            });
        }
    }

    RankedHighlights {
        highlights,
        shock_groups,
        capped_duplicates,
    }
}

/// Computes empirical percentiles in `[0.0, 1.0]` using average rank for tied values.
fn empirical_percentiles(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    if n <= 1 {
        return vec![1.0; n];
    }

    let mut indexed: Vec<(usize, f64)> = values.iter().copied().enumerate().collect();
    indexed.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut out = vec![0.0; n];
    let denom = (n - 1) as f64;
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && (indexed[j + 1].1 - indexed[i].1).abs() <= 1e-12 {
            j += 1;
        }
        let avg_rank = (i + j) as f64 * 0.5;
        let pct = avg_rank / denom;
        for &(orig_idx, _) in &indexed[i..=j] {
            out[orig_idx] = pct;
        }
        i = j + 1;
    }
    out
}

fn extract_persistence_metric(opp: &Opportunity) -> f64 {
    // Prefer explicit `E3` higher_lows / persistence measurement if present
    let mut base = 0.0_f64;
    if let Some(e3) = opp.evidence.iter().find(|e| e.id == "E3") {
        let hl = e3.data.get("higher_lows").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let lh = e3.data.get("lower_highs").and_then(|v| v.as_f64()).unwrap_or(0.0);
        base += hl.max(lh);
    }

    // Supplement with post-trigger price continuation from intraday series when available
    if opp.series.len() >= 2 && opp.trigger_index < opp.series.len() - 1 {
        let trig_px = opp.series[opp.trigger_index].price.as_f64();
        let last_px = opp.series[opp.series.len() - 1].price.as_f64();
        if trig_px > 0.0 {
            let dir = if opp.side.is_short() { -1.0 } else { 1.0 };
            let cont_bps = dir * ((last_px - trig_px) / trig_px) * 10_000.0;
            base += (cont_bps / 100.0).clamp(-1.0, 2.0);
        }
    }
    base
}

fn freshest_evidence_age_ms(opp: &Opportunity) -> u64 {
    let min_ev = opp
        .evidence
        .iter()
        .filter(|e| e.id == "E2" || e.id == "E3" || e.id == "E4")
        .map(|e| e.age_ms)
        .min()
        .unwrap_or(opp.mark_age_ms);
    min_ev.min(opp.mark_age_ms)
}

/// Returns `(attention_tier, reason)`:
/// - `2`: Open position actively needing attention (negative P&L, stale mark, or near stop)
/// - `1`: Healthy open position (monitored)
/// - `0`: Non-open candidate
fn classify_open_attention(opp: &Opportunity, near_stop_bps: i64) -> (u8, Option<String>) {
    if opp.status != OpportunityStatus::Open {
        return (0, None);
    }

    let mut reasons = Vec::new();
    if opp.mark_stale || opp.mark_age_ms > 500 {
        reasons.push(format!("stale mark ({}ms)", opp.mark_age_ms));
    }
    if opp.pnl.is_negative() {
        reasons.push(format!("adverse P&L {}", opp.pnl.format_signed_usd()));
    }
    if opp.mark_price.is_positive() && opp.proposal.stop_price.is_positive() {
        let dist_bps = if opp.side.is_short() {
            ((opp.proposal.stop_price.as_f64() - opp.mark_price.as_f64())
                / opp.mark_price.as_f64()
                * 10_000.0)
                .round() as i64
        } else {
            ((opp.mark_price.as_f64() - opp.proposal.stop_price.as_f64())
                / opp.mark_price.as_f64()
                * 10_000.0)
                .round() as i64
        };
        if dist_bps <= near_stop_bps {
            reasons.push(format!("within {dist_bps} bps of stop"));
        }
    }

    if !reasons.is_empty() {
        (2, Some(reasons.join("; ")))
    } else {
        (1, Some("open position".into()))
    }
}
