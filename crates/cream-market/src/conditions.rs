use serde::{Deserialize, Serialize};

/// SIP / CTA / UTP trade-condition eligibility classification for a single print.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeEligibility {
    /// True if this print is eligible to set last-sale / rolling mid-price returns / highs & lows.
    pub price_eligible: bool,
    /// True if this print is eligible for consolidated eligible volume & dollar turnover.
    pub volume_eligible: bool,
    /// True if this print contributes to anchored VWAP.
    pub vwap_eligible: bool,
    /// Condition codes that caused partial or full exclusion.
    pub rejected_conditions: Vec<String>,
}

impl TradeEligibility {
    pub fn is_fully_eligible(&self) -> bool {
        self.price_eligible && self.volume_eligible && self.vwap_eligible
    }
}

/// Classifies SIP/CTA/UTP stock trade condition codes according to consolidated tape rules.
///
/// Key exclusions:
/// - `"I"` (Odd Lot): excluded from price formation & VWAP (non-price-forming on SIP).
/// - `"T"`, `"U"` (Form T / Extended Hours), `"Z"` (Out of Sequence), `"L"` (Sold Last),
///   `"G"` (Bunched Sold), `"P"` (Prior Reference Price), `"H"` (Stopped / Price Variation):
///   delayed / non-contemporaneous — excluded from rolling price & VWAP.
/// - `"W"` (Average Price), `"B"` (Average Price Trade), `"4"` (Derivatively Priced),
///   `"V"` (Stock-Option / Contingent), `"7"` (Qualified Contingent), `"C"` (Cash Sale),
///   `"N"` (Next Day), `"R"` (Seller): excluded from price & VWAP.
/// - `"M"`, `"Q"` (Market Center Official Close / Open): excluded from volume & VWAP
///   (avoids double-counting auction prints).
pub fn classify_trade_conditions(conditions: &[String], size: u64) -> TradeEligibility {
    if size == 0 {
        return TradeEligibility {
            price_eligible: false,
            volume_eligible: false,
            vwap_eligible: false,
            rejected_conditions: vec!["ZERO_SIZE".into()],
        };
    }

    let mut price_eligible = true;
    let mut volume_eligible = true;
    let mut vwap_eligible = true;
    let mut rejected = Vec::new();

    for raw in conditions {
        let code = raw.trim();
        if code.is_empty() {
            continue;
        }
        match code {
            // Regular-way / eligible intraday prints:
            // "@" Regular Sale, "F" Intermarket Sweep, "E" Automatic Execution,
            // "O" Opening Prints, "X" Cross Trade, "6" Closing Prints, " " blank
            "@" | "F" | "E" | "O" | "X" | "6" | "S" => {}

            // Odd lot: never price-forming on consolidated SIP; excluded from VWAP/returns
            "I" => {
                price_eligible = false;
                vwap_eligible = false;
                rejected.push(code.to_string());
            }

            // Market Center Official Open/Close summary messages: do NOT double-count volume or VWAP
            "M" | "Q" | "9" => {
                price_eligible = false;
                volume_eligible = false;
                vwap_eligible = false;
                rejected.push(code.to_string());
            }

            // Delayed / out-of-sequence / prior-reference / extended-hours prints
            "T" | "U" | "Z" | "L" | "P" | "G" | "H" | "K" => {
                price_eligible = false;
                vwap_eligible = false;
                rejected.push(code.to_string());
            }

            // Non-price-forming & non-volume-eligible special settlement / average / contingent prints
            "W" | "B" | "4" | "V" | "7" | "C" | "N" | "R" => {
                price_eligible = false;
                volume_eligible = false;
                vwap_eligible = false;
                rejected.push(code.to_string());
            }

            // Unknown conservative fallback: allow regular ASCII codes if unrecognized,
            // but explicitly reject descriptive strings indicating odd-lot/delayed/canceled.
            other => {
                let lower = other.to_ascii_lowercase();
                if lower.contains("odd")
                    || lower.contains("delay")
                    || lower.contains("cancel")
                    || lower.contains("avg")
                    || lower.contains("contingent")
                {
                    price_eligible = false;
                    volume_eligible = false;
                    vwap_eligible = false;
                    rejected.push(other.to_string());
                }
            }
        }
    }

    TradeEligibility {
        price_eligible,
        volume_eligible,
        vwap_eligible,
        rejected_conditions: rejected,
    }
}
