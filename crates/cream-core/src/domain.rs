use crate::ballot::{ConsensusTally, DecisionRequest, ShadowEvaluation, VoterBallot};
use crate::money::{Bps, Money};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionRight {
    Call,
    Put,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OptionContract {
    pub underlying: String,
    pub occ_symbol: String,
    pub expiry: String,
    pub strike: Money,
    pub right: OptionRight,
    pub multiplier: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Instrument {
    Equity { symbol: String },
    Option(OptionContract),
}

impl Instrument {
    pub fn underlying(&self) -> &str {
        match self {
            Instrument::Equity { symbol } => symbol,
            Instrument::Option(c) => &c.underlying,
        }
    }

    pub fn multiplier(&self) -> i64 {
        match self {
            Instrument::Equity { .. } => 1,
            Instrument::Option(c) => i64::from(c.multiplier),
        }
    }

    pub fn is_option(&self) -> bool {
        matches!(self, Instrument::Option(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    LongEquity,
    ShortEquity,
    LongCall,
    LongPut,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::LongEquity => "Long equity",
            Side::ShortEquity => "Short equity",
            Side::LongCall => "Long call",
            Side::LongPut => "Long put",
        }
    }

    pub fn action_code(self) -> &'static str {
        match self {
            Side::LongEquity => "open_long_equity",
            Side::ShortEquity => "open_short_equity",
            Side::LongCall => "open_long_call",
            Side::LongPut => "open_long_put",
        }
    }

    pub fn is_short(self) -> bool {
        matches!(self, Side::ShortEquity)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpportunityStatus {
    Watching,
    Researching,
    Voting,
    Open,
    Closed,
    Blocked,
    Passed,
    Expired,
    Superseded,
}

impl OpportunityStatus {
    pub fn label(self) -> &'static str {
        match self {
            OpportunityStatus::Watching => "Watching",
            OpportunityStatus::Researching => "Researching",
            OpportunityStatus::Voting => "Voting",
            OpportunityStatus::Open => "Open",
            OpportunityStatus::Closed => "Closed",
            OpportunityStatus::Blocked => "Blocked",
            OpportunityStatus::Passed => "Passed",
            OpportunityStatus::Expired => "Expired",
            OpportunityStatus::Superseded => "Superseded",
        }
    }

    pub fn is_filled(self) -> bool {
        matches!(self, OpportunityStatus::Open | OpportunityStatus::Closed)
    }
}

/// Multi-day / multi-week / multi-month holding tier selected by the Tier 1 Researcher LLM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonTier {
    #[default]
    SwingDays,
    PositionWeeks,
    CoreMonths,
    Intraday,
}

impl HorizonTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::SwingDays => "Swing (2–10 days)",
            Self::PositionWeeks => "Position (2–8 weeks)",
            Self::CoreMonths => "Core (2–6 months)",
            Self::Intraday => "Intraday",
        }
    }
}

/// Swing / multi-week trade envelope authored by the Tier 1 Researcher LLM (bounded by Rust RiskGate).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwingPlan {
    pub horizon_tier: HorizonTier,
    pub horizon_days: u32,
    pub take_profit_price: Option<Money>,
    pub trim_fraction_pct: Option<u8>,
    pub trailing_stop_trigger_pct: Option<f64>,
    pub trailing_stop_distance_pct: Option<f64>,
    pub researcher_model: String,
    pub researcher_thesis: String,
    pub conviction_score: f64,
    pub entry_rationale: String,
    pub segment: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XPostSnippet {
    pub author: String,
    pub text: String,
    pub url: Option<String>,
    pub published_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XSentimentSignal {
    pub status: String,
    pub sentiment_score: Option<f64>,
    pub summary: String,
    pub posts: Vec<XPostSnippet>,
    pub latency_ms: u64,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PredictionMarketSignal {
    pub venue: String,
    pub market_id: String,
    pub question: String,
    pub implied_prob_pct: f64,
    pub liquidity_usd: f64,
    pub volume_24h_usd: f64,
    pub spread_cents: Option<f64>,
    pub resolution_date: Option<String>,
    pub low_liquidity: bool,
    pub as_of_utc: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinraFlowSignal {
    pub settlement_date: String,
    pub short_interest_shares: u64,
    pub prev_short_interest_shares: u64,
    pub short_change_pct: f64,
    pub days_to_cover: f64,
    pub ats_weekly_shares: Option<u64>,
    pub ats_week_date: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MacroContextSignal {
    pub treasury_10y_pct: Option<f64>,
    pub treasury_2y_pct: Option<f64>,
    pub yield_curve_2s10s_bps: Option<i64>,
    pub hy_spread_pct: Option<f64>,
    #[serde(default)]
    pub vix_level: Option<f64>,
    #[serde(default)]
    pub fed_funds_pct: Option<f64>,
    pub next_macro_event: Option<String>,
    #[serde(default)]
    pub upcoming_macro_events: Vec<String>,
    #[serde(default)]
    pub regime_summary: Option<String>,
    pub as_of_date: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcademicPaperSignal {
    pub source: String,
    pub title: String,
    pub year: Option<u32>,
    pub citations: u32,
    pub url: Option<String>,
}

/// Aggregated read-only external intelligence dossier gathered before Tier 1 LLM envelope synthesis.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalIntelDossier {
    pub x_sentiment: Option<XSentimentSignal>,
    #[serde(default)]
    pub prediction_markets: Vec<PredictionMarketSignal>,
    pub finra_flow: Option<FinraFlowSignal>,
    pub macro_context: Option<MacroContextSignal>,
    #[serde(default)]
    pub papers: Vec<AcademicPaperSignal>,
    #[serde(default)]
    pub sources_completed: Vec<String>,
    #[serde(default)]
    pub sources_pending: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub id: String,
    pub observed_et: String,
    pub source: String,
    pub summary: String,
    pub age_ms: u64,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: String,
    pub action: String,
    pub symbol: String,
    pub instrument: Instrument,
    pub side: Side,
    pub requested_qty: i64,
    pub max_qty: i64,
    pub limit_price: Money,
    pub stop_price: Money,
    pub cancel_unfilled_after_s: u32,
    pub horizon_seconds: u32,
    pub horizon_anchor: String,
    pub exit_by_horizon: bool,
    pub invalidate_if: Vec<String>,
    pub question: String,
    pub playbook: String,
    pub as_of_utc: String,
    pub expires_utc: String,
    #[serde(default)]
    pub swing_plan: Option<SwingPlan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineActor {
    Scanner,
    Context,
    Researcher,
    Proposal,
    Voter,
    VoteLocked,
    FinalTally,
    TradingAgent,
    Risk,
    Broker,
    PartialFill,
    Filled,
    Exit,
    Position,
    Watch,
    System,
}

impl TimelineActor {
    pub fn label(self) -> &'static str {
        match self {
            TimelineActor::Scanner => "Scanner",
            TimelineActor::Context => "External intel",
            TimelineActor::Researcher => "Researcher LLM",
            TimelineActor::Proposal => "Proposal",
            TimelineActor::Voter => "Voter",
            TimelineActor::VoteLocked => "Vote locked",
            TimelineActor::FinalTally => "Final tally",
            TimelineActor::TradingAgent => "Trading agent",
            TimelineActor::Risk => "Risk",
            TimelineActor::Broker => "Broker",
            TimelineActor::PartialFill => "Partial fill",
            TimelineActor::Filled => "Filled",
            TimelineActor::Exit => "Exit",
            TimelineActor::Position => "Position",
            TimelineActor::Watch => "Watch",
            TimelineActor::System => "System",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub time_et: String,
    pub actor: TimelineActor,
    pub label: String,
    pub detail: String,
    /// Optional index into the opportunity's chart series so replay can spotlight the chart moment.
    pub chart_index: Option<usize>,
    /// Optional evidence IDs highlighted during this step.
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricePoint {
    pub time_et: String,
    pub price: Money,
    pub volume: u64,
    pub is_trigger: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskAssessment {
    pub passed: bool,
    pub quote_age_ms: u64,
    pub spread_bps: Bps,
    pub borrow_confirmed: Option<bool>,
    pub veto_reason: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewsItem {
    pub id: String,
    pub symbol: String,
    pub opportunity_id: String,
    pub day_label: String,
    pub published_et: String,
    pub received_et: String,
    pub source: String,
    pub headline: String,
    pub is_market_wide: bool,
    pub catalyst: String,
}

/// Complete, immutable point-in-time Opportunity record + current execution/mark overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Opportunity {
    pub seq_index: usize,
    pub id: String,
    pub symbol: String,
    pub revision: u32,
    pub date_iso: String,
    pub day_label: String,
    pub detected_et: String,
    pub news_at_et: String,
    pub status: OpportunityStatus,
    pub side: Side,
    pub instrument: Instrument,
    pub catalyst: String,
    pub headline: String,
    pub shock_group: Option<String>,
    pub playbook: String,
    pub baseline_version: String,

    // Market measurements
    pub mark_price: Money,
    pub mark_age_ms: u64,
    pub mark_stale: bool,
    pub entry_price: Money,
    pub exit_price: Option<Money>,
    pub signed_qty: i64,
    pub fee: Money,
    pub pnl: Money,
    pub session_move_bps: Bps,
    pub sector_rel_bps: Bps,
    pub dollar_volume_multiple: f64,
    pub rank_score: f64,
    pub is_highlight: bool,
    pub is_newer_burst: bool,

    // Decision & execution
    pub proposal: Proposal,
    pub packet_digest: String,
    pub sample_ballot_request: DecisionRequest,
    pub evidence: Vec<EvidenceItem>,
    pub ballots: Vec<VoterBallot>,
    pub tally: ConsensusTally,
    pub shadow_five: Option<ShadowEvaluation>,
    pub risk: RiskAssessment,
    pub timeline: Vec<TimelineEvent>,

    // Intraday or multi-day price/volume chart series
    pub series: Vec<PricePoint>,
    pub trigger_index: usize,
    /// Multi-source external intelligence dossier (X.com Grok, Kalshi, Polymarket, FINRA, FRED, Papers)
    #[serde(default)]
    pub intel: Option<ExternalIntelDossier>,
}
