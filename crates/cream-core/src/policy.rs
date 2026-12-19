use crate::money::Money;
use crate::universe::MarketSegment;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineMode {
    Replay,
    Observe,
    Paper,
    Live,
}

impl EngineMode {
    pub fn badge(self) -> &'static str {
        match self {
            EngineMode::Replay => "OWNER SIMULATION",
            EngineMode::Observe => "OBSERVE ONLY",
            EngineMode::Paper => "PAPER ENGINE",
            EngineMode::Live => "LIVE ENGINE",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            EngineMode::Replay => "Private · Read-only · Replay",
            EngineMode::Observe => "Private · Read-only · No orders",
            EngineMode::Paper => "Private · Read-only · Paper",
            EngineMode::Live => "Private · Read-only · Live",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoterSlot {
    pub family: String,
    pub display_name: String,
    pub model_id: String,
    pub provider_only: String,
    pub input_cost_per_million_usd: f64,
    pub role: String,
    pub is_shadow: bool,
    pub live_eligible: bool,
}

fn default_max_new_trades_per_day() -> usize {
    5
}
fn default_symbol_cooldown_days() -> u32 {
    5
}
fn default_min_stop_pct() -> f64 {
    2.0
}
fn default_max_stop_pct() -> f64 {
    15.0
}
fn default_max_horizon_days() -> u32 {
    180
}
fn default_min_conviction_score() -> f64 {
    0.65
}
fn default_researcher_model() -> String {
    "anthropic/claude-sonnet-5.5".to_string()
}
fn default_enabled_segments() -> Vec<MarketSegment> {
    MarketSegment::ALL.to_vec()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskLimits {
    pub max_quote_age_ms: u64,
    pub max_spread_bps: i64,
    pub max_notional_per_trade: Money,
    pub max_gross_exposure: Money,
    pub max_daily_loss: Money,
    pub max_open_positions: usize,
    pub allow_short_equities: bool,
    pub allow_long_options: bool,
    pub require_two_sided_quote: bool,
    pub proposal_expiry_seconds: u32,
    pub cancel_unfilled_after_s: u32,
    pub default_horizon_seconds: u32,
    /// Hard daily cap on newly opened positions (0–5 trades/day by default).
    #[serde(default = "default_max_new_trades_per_day")]
    pub max_new_trades_per_day: usize,
    /// Minimum trading days before pitching the same symbol again.
    #[serde(default = "default_symbol_cooldown_days")]
    pub symbol_cooldown_days: u32,
    /// Minimum structural stop distance (%) enforced on Researcher LLM swing envelopes.
    #[serde(default = "default_min_stop_pct")]
    pub min_stop_pct: f64,
    /// Maximum structural stop distance (%) enforced on Researcher LLM swing envelopes.
    #[serde(default = "default_max_stop_pct")]
    pub max_stop_pct: f64,
    /// Maximum allowed holding horizon in trading days (up to ~9 months).
    #[serde(default = "default_max_horizon_days")]
    pub max_horizon_days: u32,
    /// Minimum Tier 1 Researcher conviction score required to proceed to committee voting.
    #[serde(default = "default_min_conviction_score")]
    pub min_conviction_score: f64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_quote_age_ms: 500,
            max_spread_bps: 35,
            max_notional_per_trade: Money::from_cents(250_000),
            max_gross_exposure: Money::from_cents(800_000),
            max_daily_loss: Money::from_cents(25_000),
            max_open_positions: 8,
            allow_short_equities: false,
            allow_long_options: false,
            require_two_sided_quote: true,
            proposal_expiry_seconds: 15,
            cancel_unfilled_after_s: 15,
            default_horizon_seconds: 300,
            max_new_trades_per_day: default_max_new_trades_per_day(),
            symbol_cooldown_days: default_symbol_cooldown_days(),
            min_stop_pct: default_min_stop_pct(),
            max_stop_pct: default_max_stop_pct(),
            max_horizon_days: default_max_horizon_days(),
            min_conviction_score: default_min_conviction_score(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub version: u64,
    pub updated_utc: String,
    pub updated_by: String,
    pub mode: EngineMode,
    pub entries_paused: bool,
    pub strategy_version: String,
    pub panel_required_yes: usize,
    pub core_voters: Vec<VoterSlot>,
    pub shadow_voters: Vec<VoterSlot>,
    pub risk: RiskLimits,
    pub daily_inference_budget_usd: f64,
    /// Frontier OpenRouter model authoring the Tier 1 investment thesis & trade envelope.
    #[serde(default = "default_researcher_model")]
    pub researcher_model: String,
    /// Enabled market segments monitored by Cream's screener.
    #[serde(default = "default_enabled_segments")]
    pub enabled_segments: Vec<MarketSegment>,
}

impl PolicyConfig {
    /// Policy preset for Cream's 0–5 trades/day multi-day / multi-week / multi-month swing strategy.
    pub fn swing_banger_default() -> Self {
        Self {
            strategy_version: "swing_catalyst_banger_v1".to_string(),
            risk: RiskLimits {
                max_new_trades_per_day: 5,
                symbol_cooldown_days: 5,
                max_open_positions: 6,
                max_notional_per_trade: Money::from_cents(180_000),
                max_gross_exposure: Money::from_cents(900_000),
                max_quote_age_ms: 5_000,
                max_spread_bps: 65,
                proposal_expiry_seconds: 90,
                cancel_unfilled_after_s: 60,
                default_horizon_seconds: 14 * 86_400,
                min_stop_pct: 2.0,
                max_stop_pct: 15.0,
                max_horizon_days: 180,
                min_conviction_score: 0.65,
                ..RiskLimits::default()
            },
            researcher_model: default_researcher_model(),
            enabled_segments: default_enabled_segments(),
            ..Self::default()
        }
    }
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            version: 1,
            updated_utc: "2026-12-18T15:00:00Z".to_string(),
            updated_by: "bootstrap".to_string(),
            mode: EngineMode::Replay,
            entries_paused: false,
            strategy_version: "guidance_continuation_v1".to_string(),
            panel_required_yes: 2,
            core_voters: vec![
                VoterSlot {
                    family: "TypeSafe".into(),
                    display_name: "Jev".into(),
                    model_id: "typesafe/jev-1.16".into(),
                    provider_only: "typesafe/zdr".into(),
                    input_cost_per_million_usd: 0.021,
                    role: "Core voter".into(),
                    is_shadow: false,
                    live_eligible: false,
                },
                VoterSlot {
                    family: "OpenAI".into(),
                    display_name: "GPT Decisions".into(),
                    model_id: "openai/gpt-6-luna-decisions".into(),
                    provider_only: "openai".into(),
                    input_cost_per_million_usd: 0.100,
                    role: "Core voter".into(),
                    is_shadow: false,
                    live_eligible: false,
                },
                VoterSlot {
                    family: "Google".into(),
                    display_name: "Gemini Decision".into(),
                    model_id: "google/gemini-decision-2".into(),
                    provider_only: "google-vertex/global".into(),
                    input_cost_per_million_usd: 0.100,
                    role: "Core voter".into(),
                    is_shadow: false,
                    live_eligible: false,
                },
            ],
            shadow_voters: vec![
                VoterSlot {
                    family: "Microsoft".into(),
                    display_name: "Microsoft Decision".into(),
                    model_id: "microsoft/microsoft-decision-1.1".into(),
                    provider_only: "azure".into(),
                    input_cost_per_million_usd: 0.042,
                    role: "Shadow 5-vote comparison (4th)".into(),
                    is_shadow: true,
                    live_eligible: false,
                },
                VoterSlot {
                    family: "Liquid".into(),
                    display_name: "Liquid d1.3".into(),
                    model_id: "liquid/d1.3".into(),
                    provider_only: "liquid".into(),
                    input_cost_per_million_usd: 0.020,
                    role: "Shadow 5-vote comparison (5th)".into(),
                    is_shadow: true,
                    live_eligible: false,
                },
            ],
            risk: RiskLimits::default(),
            daily_inference_budget_usd: 5.0,
            researcher_model: default_researcher_model(),
            enabled_segments: default_enabled_segments(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageLevel {
    FullSip,
    LimitedQuotes,
    ReplaySynthetic,
    TestFakepaca,
    DegradedGap,
    Disconnected,
}

impl CoverageLevel {
    pub fn label(self) -> &'static str {
        match self {
            CoverageLevel::FullSip => "SIP full coverage",
            CoverageLevel::LimitedQuotes => "Limited quote coverage",
            CoverageLevel::ReplaySynthetic => "Synthetic replay",
            CoverageLevel::TestFakepaca => "FAKEPACA test socket",
            CoverageLevel::DegradedGap => "Feed gap · entries inhibited",
            CoverageLevel::Disconnected => "Feed disconnected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedChannelHealth {
    pub name: String,
    pub endpoint: String,
    pub connected: bool,
    pub coverage: CoverageLevel,
    pub subscribed_count: usize,
    pub queue_lag_ms: u64,
    pub events_processed: u64,
    pub gaps_detected: u64,
    pub last_event_utc: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedHealth {
    pub mode: EngineMode,
    pub entries_paused: bool,
    pub policy_version: u64,
    pub overall_coverage: CoverageLevel,
    pub storage_healthy: bool,
    pub exclusive_lease_held: bool,
    pub durable_cursor: i64,
    pub active_ws_clients: usize,
    pub opra_slots_used: usize,
    pub opra_slots_limit: usize,
    pub channels: Vec<FeedChannelHealth>,
}

/// Commands accepted exclusively over the owner-only local Unix domain socket (`cream admin`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AdminCommand {
    Status,
    PauseEntries {
        actor: String,
        reason: String,
    },
    ResumeEntries {
        actor: String,
    },
    UpdateRiskLimits {
        actor: String,
        max_quote_age_ms: Option<u64>,
        max_spread_bps: Option<i64>,
        max_open_positions: Option<usize>,
    },
    CancelWorkingEntries {
        actor: String,
    },
    EmergencyFlatten {
        actor: String,
        confirmation_token: String,
    },
    InjectSyntheticTick {
        symbol: String,
        delta_cents: i64,
    },
    SimulateFeedGap {
        active: bool,
    },
    TestRoutes,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteCheckResult {
    pub name: String,
    pub target: String,
    pub configured: bool,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum AdminResponse {
    Ok {
        message: String,
        health: Option<FeedHealth>,
        policy: Option<PolicyConfig>,
        routes: Option<Vec<RouteCheckResult>>,
    },
    Error {
        code: String,
        message: String,
    },
}
