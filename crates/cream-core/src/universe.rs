use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Curated market segments monitored by Cream's swing & position scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketSegment {
    AiSemisCloud,
    CyberEnterprise,
    BiotechHealthcare,
    DefenseAeroRobotics,
    EnergyNuclearPower,
    FintechCryptoConsumer,
}

impl MarketSegment {
    pub const ALL: [MarketSegment; 6] = [
        Self::AiSemisCloud,
        Self::CyberEnterprise,
        Self::BiotechHealthcare,
        Self::DefenseAeroRobotics,
        Self::EnergyNuclearPower,
        Self::FintechCryptoConsumer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AiSemisCloud => "AI, Semis & Cloud",
            Self::CyberEnterprise => "Cyber & Enterprise",
            Self::BiotechHealthcare => "Biotech & Healthcare",
            Self::DefenseAeroRobotics => "Defense & Robotics",
            Self::EnergyNuclearPower => "Energy, Nuclear & Grid",
            Self::FintechCryptoConsumer => "Fintech & Consumer",
        }
    }

    /// Domain keywords used to match relevant Kalshi / Polymarket prediction markets and research papers.
    pub fn intel_keywords(self) -> &'static [&'static str] {
        match self {
            Self::AiSemisCloud => &[
                "ai",
                "semiconductor",
                "chip",
                "nvidia",
                "openai",
                "data center",
                "export control",
                "tariff",
            ],
            Self::CyberEnterprise => &[
                "cybersecurity",
                "cyber",
                "software",
                "cloud",
                "enterprise",
                "saas",
                "fed",
            ],
            Self::BiotechHealthcare => &[
                "fda",
                "clinical",
                "pharma",
                "biotech",
                "glp-1",
                "medicare",
                "drug approval",
            ],
            Self::DefenseAeroRobotics => &[
                "defense",
                "pentagon",
                "nato",
                "aerospace",
                "drone",
                "missile",
                "military",
                "satellite",
            ],
            Self::EnergyNuclearPower => &[
                "nuclear",
                "nuclear reactor",
                "reactor",
                "uranium",
                "oil",
                "energy",
                "electricity",
                "grid",
                "opec",
                "natural gas",
            ],
            Self::FintechCryptoConsumer => &[
                "bitcoin",
                "ethereum",
                "crypto",
                "stablecoin",
                "fed",
                "rate cut",
                "inflation",
                "recession",
                "fintech",
            ],
        }
    }

    pub fn benefits_from_academic_papers(self) -> bool {
        matches!(self, Self::BiotechHealthcare | Self::AiSemisCloud | Self::EnergyNuclearPower)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentTicker {
    pub symbol: &'static str,
    pub company: &'static str,
    pub segment: MarketSegment,
}

/// Curated 6-segment US equity universe (180 liquid leaders + emerging high-conviction names).
/// Alpaca SIP supports unlimited US equities; additional tickers can be appended via policy config.
pub const CURATED_UNIVERSE: &[SegmentTicker] = &[
    // 1. AI, Semiconductors & Cloud Infrastructure (35)
    SegmentTicker { symbol: "NVDA", company: "NVIDIA", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "AVGO", company: "Broadcom", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "AMD", company: "Advanced Micro Devices", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "TSM", company: "TSMC", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "MRVL", company: "Marvell Technology", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "MU", company: "Micron Technology", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "ARM", company: "Arm Holdings", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "ANET", company: "Arista Networks", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "VRT", company: "Vertiv Holdings", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "SMCI", company: "Super Micro Computer", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "KLAC", company: "KLA Corporation", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "LRCX", company: "Lam Research", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "ASML", company: "ASML Holding", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "AMAT", company: "Applied Materials", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "CRDO", company: "Credo Technology", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "ALAB", company: "Astera Labs", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "NBIS", company: "Nebius Group", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "PLTR", company: "Palantir Technologies", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "SNOW", company: "Snowflake", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "MDB", company: "MongoDB", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "DDOG", company: "Datadog", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "ORCL", company: "Oracle", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "MSFT", company: "Microsoft", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "GOOGL", company: "Alphabet", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "META", company: "Meta Platforms", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "AMZN", company: "Amazon", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "JBL", company: "Jabil", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "CLS", company: "Celestica", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "FLEX", company: "Flex", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "COHR", company: "Coherent", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "LITE", company: "Lumentum", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "TEM", company: "Tempus AI", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "IONQ", company: "IonQ", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "SOUN", company: "SoundHound AI", segment: MarketSegment::AiSemisCloud },
    SegmentTicker { symbol: "QCOM", company: "Qualcomm", segment: MarketSegment::AiSemisCloud },

    // 2. Cybersecurity & Enterprise Software (28)
    SegmentTicker { symbol: "CRWD", company: "CrowdStrike", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "PANW", company: "Palo Alto Networks", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "ZS", company: "Zscaler", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "S", company: "SentinelOne", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "FTNT", company: "Fortinet", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "NET", company: "Cloudflare", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "OKTA", company: "Okta", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "CYBR", company: "CyberArk", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "RBRK", company: "Rubrik", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "NTSK", company: "Netskope", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "TENB", company: "Tenable", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "VRNS", company: "Varonis Systems", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "NOW", company: "ServiceNow", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "CRM", company: "Salesforce", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "ADBE", company: "Adobe", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "INTU", company: "Intuit", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "WDAY", company: "Workday", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "HUBS", company: "HubSpot", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "TEAM", company: "Atlassian", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "GTLB", company: "GitLab", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "ESTC", company: "Elastic", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "CFLT", company: "Confluent", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "IOT", company: "Samsara", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "APP", company: "AppLovin", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "DUOL", company: "Duolingo", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "PATH", company: "UiPath", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "TTD", company: "The Trade Desk", segment: MarketSegment::CyberEnterprise },
    SegmentTicker { symbol: "TOST", company: "Toast", segment: MarketSegment::CyberEnterprise },

    // 3. Biotech, Pharma & MedTech (28)
    SegmentTicker { symbol: "LLY", company: "Eli Lilly", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "NVO", company: "Novo Nordisk", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "VRTX", company: "Vertex Pharmaceuticals", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "REGN", company: "Regeneron", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "AMGN", company: "Amgen", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "GILD", company: "Gilead Sciences", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "ABBV", company: "AbbVie", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "MRK", company: "Merck", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "ISRG", company: "Intuitive Surgical", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "BSX", company: "Boston Scientific", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "SYK", company: "Stryker", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "DXCM", company: "DexCom", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "TMO", company: "Thermo Fisher Scientific", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "DHR", company: "Danaher", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "CRSP", company: "CRISPR Therapeutics", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "NTLA", company: "Intellia Therapeutics", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "BEAM", company: "Beam Therapeutics", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "ALNY", company: "Alnylam Pharmaceuticals", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "ARGX", company: "argenx", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "SMMT", company: "Summit Therapeutics", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "VKTX", company: "Viking Therapeutics", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "HIMS", company: "Hims & Hers Health", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "EXAS", company: "Exact Sciences", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "GH", company: "Guardant Health", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "NTRA", company: "Natera", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "RXRX", company: "Recursion Pharmaceuticals", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "INSM", company: "Insmed", segment: MarketSegment::BiotechHealthcare },
    SegmentTicker { symbol: "SRPT", company: "Sarepta Therapeutics", segment: MarketSegment::BiotechHealthcare },

    // 4. Defense, Aerospace & Robotics (25)
    SegmentTicker { symbol: "LMT", company: "Lockheed Martin", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "RTX", company: "RTX Corporation", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "NOC", company: "Northrop Grumman", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "GD", company: "General Dynamics", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "LHX", company: "L3Harris Technologies", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "BA", company: "Boeing", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "GE", company: "GE Aerospace", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "HWM", company: "Howmet Aerospace", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "TDG", company: "TransDigm Group", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "AXON", company: "Axon Enterprise", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "KTOS", company: "Kratos Defense", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "AVAV", company: "AeroVironment", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "RKLB", company: "Rocket Lab", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "ASTS", company: "AST SpaceMobile", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "LUNR", company: "Intuitive Machines", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "PL", company: "Planet Labs", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "JOBY", company: "Joby Aviation", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "ACHR", company: "Archer Aviation", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "SYM", company: "Symbotic", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "DE", company: "Deere & Company", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "CAT", company: "Caterpillar", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "HEI", company: "HEICO", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "LDOS", company: "Leidos", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "SAIC", company: "SAIC", segment: MarketSegment::DefenseAeroRobotics },
    SegmentTicker { symbol: "BWXT", company: "BWX Technologies", segment: MarketSegment::DefenseAeroRobotics },

    // 5. Energy, Nuclear & Grid Power (25)
    SegmentTicker { symbol: "CEG", company: "Constellation Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "VST", company: "Vistra", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "TLN", company: "Talen Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "NRG", company: "NRG Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "GEV", company: "GE Vernova", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "NEE", company: "NextEra Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "ETN", company: "Eaton", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "PWR", company: "Quanta Services", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "FIX", company: "Comfort Systems USA", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "EME", company: "EMCOR Group", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "CCJ", company: "Cameco", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "UEC", company: "Uranium Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "LEU", company: "Centrus Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "OKLO", company: "Oklo", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "SMR", company: "NuScale Power", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "NNE", company: "Nano Nuclear Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "FSLR", company: "First Solar", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "ENPH", company: "Enphase Energy", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "XOM", company: "Exxon Mobil", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "CVX", company: "Chevron", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "COP", company: "ConocoPhillips", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "SLB", company: "SLB", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "EOG", company: "EOG Resources", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "OXY", company: "Occidental Petroleum", segment: MarketSegment::EnergyNuclearPower },
    SegmentTicker { symbol: "KMI", company: "Kinder Morgan", segment: MarketSegment::EnergyNuclearPower },

    // 6. Fintech, Crypto-Adjacent & Consumer Growth (30)
    SegmentTicker { symbol: "COIN", company: "Coinbase", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "HOOD", company: "Robinhood Markets", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "MSTR", company: "Strategy", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "SOFI", company: "SoFi Technologies", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "AFRM", company: "Affirm Holdings", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "NU", company: "Nu Holdings", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "XYZ", company: "Block", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "PYPL", company: "PayPal", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "V", company: "Visa", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "MA", company: "Mastercard", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "FISV", company: "Fiserv", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "FOUR", company: "Shift4 Payments", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "IBKR", company: "Interactive Brokers", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "JPM", company: "JPMorgan Chase", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "GS", company: "Goldman Sachs", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "PGR", company: "Progressive", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "MELI", company: "MercadoLibre", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "SE", company: "Sea Limited", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "SHOP", company: "Shopify", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "UBER", company: "Uber Technologies", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "DASH", company: "DoorDash", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "ABNB", company: "Airbnb", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "RDDT", company: "Reddit", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "SPOT", company: "Spotify", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "NFLX", company: "Netflix", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "CAVA", company: "CAVA Group", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "CMG", company: "Chipotle Mexican Grill", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "DECK", company: "Deckers Outdoor", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "CELH", company: "Celsius Holdings", segment: MarketSegment::FintechCryptoConsumer },
    SegmentTicker { symbol: "TSLA", company: "Tesla", segment: MarketSegment::FintechCryptoConsumer },
];

pub fn lookup_ticker(symbol: &str) -> Option<&'static SegmentTicker> {
    let upper = symbol.trim().to_ascii_uppercase();
    CURATED_UNIVERSE.iter().find(|t| t.symbol == upper)
}

pub fn segment_for_symbol(symbol: &str) -> Option<MarketSegment> {
    lookup_ticker(symbol).map(|t| t.segment)
}

pub fn symbols_for_segments(segments: &[MarketSegment]) -> Vec<&'static SegmentTicker> {
    CURATED_UNIVERSE
        .iter()
        .filter(|t| segments.contains(&t.segment))
        .collect()
}

pub fn segment_counts() -> BTreeMap<MarketSegment, usize> {
    let mut map = BTreeMap::new();
    for t in CURATED_UNIVERSE {
        *map.entry(t.segment).or_insert(0) += 1;
    }
    map
}

/// Curated public-company executive leadership entry for matching corporate-governance
/// prediction markets (CEO departures, succession, board changes, regulatory actions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompanyExecutives {
    pub symbol: &'static str,
    pub executives: &'static [&'static str],
}

/// Static lookup of CEOs, founders, and executive chairs across Cream's 6-segment universe.
pub const CURATED_EXECUTIVES: &[CompanyExecutives] = &[
    // 1. AI, Semiconductors & Cloud Infrastructure
    CompanyExecutives { symbol: "NVDA", executives: &["Jensen Huang"] },
    CompanyExecutives { symbol: "AMD", executives: &["Lisa Su"] },
    CompanyExecutives { symbol: "AVGO", executives: &["Hock Tan"] },
    CompanyExecutives { symbol: "TSM", executives: &["C.C. Wei"] },
    CompanyExecutives { symbol: "ARM", executives: &["Rene Haas"] },
    CompanyExecutives { symbol: "PLTR", executives: &["Alex Karp"] },
    CompanyExecutives { symbol: "MSFT", executives: &["Satya Nadella"] },
    CompanyExecutives { symbol: "GOOGL", executives: &["Sundar Pichai"] },
    CompanyExecutives { symbol: "META", executives: &["Mark Zuckerberg"] },
    CompanyExecutives { symbol: "AMZN", executives: &["Andy Jassy"] },
    CompanyExecutives { symbol: "ORCL", executives: &["Larry Ellison", "Safra Catz"] },
    CompanyExecutives { symbol: "QCOM", executives: &["Cristiano Amon"] },
    CompanyExecutives { symbol: "MU", executives: &["Sanjay Mehrotra"] },
    CompanyExecutives { symbol: "MRVL", executives: &["Matt Murphy"] },
    CompanyExecutives { symbol: "SMCI", executives: &["Charles Liang"] },
    CompanyExecutives { symbol: "ANET", executives: &["Jayshree Ullal"] },
    CompanyExecutives { symbol: "ASML", executives: &["Christophe Fouquet"] },
    CompanyExecutives { symbol: "SNOW", executives: &["Sridhar Ramaswamy"] },
    CompanyExecutives { symbol: "DDOG", executives: &["Olivier Pomel"] },

    // 2. Cybersecurity & Enterprise Software
    CompanyExecutives { symbol: "CRWD", executives: &["George Kurtz"] },
    CompanyExecutives { symbol: "PANW", executives: &["Nikesh Arora"] },
    CompanyExecutives { symbol: "NET", executives: &["Matthew Prince"] },
    CompanyExecutives { symbol: "ZS", executives: &["Jay Chaudhry"] },
    CompanyExecutives { symbol: "CRM", executives: &["Marc Benioff"] },
    CompanyExecutives { symbol: "NOW", executives: &["Bill McDermott"] },
    CompanyExecutives { symbol: "ADBE", executives: &["Shantanu Narayen"] },
    CompanyExecutives { symbol: "INTU", executives: &["Sasan Goodarzi"] },
    CompanyExecutives { symbol: "FTNT", executives: &["Ken Xie"] },
    CompanyExecutives { symbol: "OKTA", executives: &["Todd McKinnon"] },
    CompanyExecutives { symbol: "TTD", executives: &["Jeff Green"] },
    CompanyExecutives { symbol: "APP", executives: &["Adam Foroughi"] },
    CompanyExecutives { symbol: "DUOL", executives: &["Luis von Ahn"] },

    // 3. Biotech, Pharma & MedTech
    CompanyExecutives { symbol: "LLY", executives: &["David Ricks"] },
    CompanyExecutives { symbol: "NVO", executives: &["Lars Fruergaard Jorgensen"] },
    CompanyExecutives { symbol: "ISRG", executives: &["Gary Guthart"] },
    CompanyExecutives { symbol: "VRTX", executives: &["Reshma Kewalramani"] },
    CompanyExecutives { symbol: "REGN", executives: &["Leonard Schleifer"] },
    CompanyExecutives { symbol: "AMGN", executives: &["Robert Bradway"] },
    CompanyExecutives { symbol: "GILD", executives: &["Daniel O'Day"] },
    CompanyExecutives { symbol: "HIMS", executives: &["Andrew Dudum"] },

    // 4. Defense, Aerospace & Robotics
    CompanyExecutives { symbol: "BA", executives: &["Kelly Ortberg"] },
    CompanyExecutives { symbol: "GE", executives: &["Larry Culp"] },
    CompanyExecutives { symbol: "LMT", executives: &["Jim Taiclet"] },
    CompanyExecutives { symbol: "RTX", executives: &["Chris Calio"] },
    CompanyExecutives { symbol: "AXON", executives: &["Rick Smith"] },
    CompanyExecutives { symbol: "RKLB", executives: &["Peter Beck"] },
    CompanyExecutives { symbol: "CAT", executives: &["Jim Umpleby"] },
    CompanyExecutives { symbol: "NOC", executives: &["Kathy Warden"] },
    CompanyExecutives { symbol: "GD", executives: &["Phebe Novakovic"] },

    // 5. Energy, Nuclear & Grid Power
    CompanyExecutives { symbol: "CEG", executives: &["Joe Dominguez"] },
    CompanyExecutives { symbol: "VST", executives: &["Jim Burke"] },
    CompanyExecutives { symbol: "OKLO", executives: &["Jacob DeWitte"] },
    CompanyExecutives { symbol: "XOM", executives: &["Darren Woods"] },
    CompanyExecutives { symbol: "CVX", executives: &["Mike Wirth"] },
    CompanyExecutives { symbol: "GEV", executives: &["Scott Strazik"] },
    CompanyExecutives { symbol: "NEE", executives: &["John Ketchum"] },
    CompanyExecutives { symbol: "CCJ", executives: &["Tim Gitzel"] },
    CompanyExecutives { symbol: "OXY", executives: &["Vicki Hollub"] },

    // 6. Fintech, Crypto-Adjacent & Consumer Growth
    CompanyExecutives { symbol: "COIN", executives: &["Brian Armstrong"] },
    CompanyExecutives { symbol: "HOOD", executives: &["Vlad Tenev"] },
    CompanyExecutives { symbol: "MSTR", executives: &["Michael Saylor"] },
    CompanyExecutives { symbol: "SOFI", executives: &["Anthony Noto"] },
    CompanyExecutives { symbol: "XYZ", executives: &["Jack Dorsey"] },
    CompanyExecutives { symbol: "JPM", executives: &["Jamie Dimon"] },
    CompanyExecutives { symbol: "GS", executives: &["David Solomon"] },
    CompanyExecutives { symbol: "TSLA", executives: &["Elon Musk"] },
    CompanyExecutives { symbol: "UBER", executives: &["Dara Khosrowshahi"] },
    CompanyExecutives { symbol: "SHOP", executives: &["Tobi Lutke"] },
    CompanyExecutives { symbol: "NFLX", executives: &["Ted Sarandos"] },
    CompanyExecutives { symbol: "SPOT", executives: &["Daniel Ek"] },
    CompanyExecutives { symbol: "RDDT", executives: &["Steve Huffman"] },
    CompanyExecutives { symbol: "ABNB", executives: &["Brian Chesky"] },
    CompanyExecutives { symbol: "DASH", executives: &["Tony Xu"] },
    CompanyExecutives { symbol: "CMG", executives: &["Scott Boatwright"] },
    CompanyExecutives { symbol: "AFRM", executives: &["Max Levchin"] },
    CompanyExecutives { symbol: "PYPL", executives: &["Alex Chriss"] },
    CompanyExecutives { symbol: "V", executives: &["Ryan McInerney"] },
    CompanyExecutives { symbol: "MA", executives: &["Michael Miebach"] },
    CompanyExecutives { symbol: "IBKR", executives: &["Thomas Peterffy"] },
];

/// Returns curated public-company CEOs / founders / executive leadership for a ticker symbol.
pub fn executives_for_symbol(symbol: &str) -> &'static [&'static str] {
    let upper = symbol.trim().to_ascii_uppercase();
    CURATED_EXECUTIVES
        .iter()
        .find(|entry| entry.symbol == upper)
        .map(|entry| entry.executives)
        .unwrap_or(&[])
}

/// Notable market-moving economic policymakers, central bankers, and bellwether tech/finance CEOs.
pub const MARKET_POLICY_LEADERS: &[&str] = &[
    "Jerome Powell",
    "Kevin Warsh",
    "Scott Bessent",
    "Howard Lutnick",
    "Sam Altman",
    "Dario Amodei",
    "Tim Cook",
    "Larry Fink",
    "Michael Dell",
    "Jamie Dimon",
    "David Solomon",
    "Elon Musk",
    "Jensen Huang",
    "Hock Tan",
    "Marc Benioff",
    "Satya Nadella",
    "Sundar Pichai",
    "Mark Zuckerberg",
    "Andy Jassy",
    "Lisa Su",
    "Alex Karp",
    "Brian Armstrong",
    "Michael Saylor",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executives_lookup_covers_major_universe_leaders_case_insensitively() {
        assert_eq!(executives_for_symbol("NVDA"), &["Jensen Huang"]);
        assert_eq!(executives_for_symbol(" avgo "), &["Hock Tan"]);
        assert_eq!(executives_for_symbol("orcl"), &["Larry Ellison", "Safra Catz"]);
        assert_eq!(executives_for_symbol("OKLO"), &["Jacob DeWitte"]);
        assert_eq!(executives_for_symbol("JPM"), &["Jamie Dimon"]);
        assert_eq!(executives_for_symbol("CMG"), &["Scott Boatwright"]);
        assert!(executives_for_symbol("UNKNOWN_TICKER").is_empty());

        for entry in CURATED_EXECUTIVES {
            assert!(
                lookup_ticker(entry.symbol).is_some(),
                "executive entry {} must exist in CURATED_UNIVERSE",
                entry.symbol
            );
            assert!(!entry.executives.is_empty());
        }
    }

    #[test]
    fn market_policy_leaders_and_refined_keywords_exclude_ambiguous_noise() {
        assert!(MARKET_POLICY_LEADERS.contains(&"Jerome Powell"));
        assert!(MARKET_POLICY_LEADERS.contains(&"Kevin Warsh"));
        assert!(MARKET_POLICY_LEADERS.contains(&"Jensen Huang"));
        assert!(MARKET_POLICY_LEADERS.contains(&"Hock Tan"));
        assert!(
            !MarketSegment::EnergyNuclearPower
                .intel_keywords()
                .contains(&"power"),
            "ambiguous 'power' keyword must not be used"
        );
    }
}
