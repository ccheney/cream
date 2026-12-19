use crate::events::FeedError;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};
use serde::{Deserialize, Serialize};
use url::Url;

pub const FRED_API_BASE_URL: &str = "https://api.stlouisfed.org/fred";
pub const AGENCY_SCHEDULE_VERSION: &str = "us-macro-agency-v2026.1";
pub const US_EASTERN_TIMEZONE: &str = "America/New_York";

/// Indicates the provenance and precision of an enriched macro release timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleValidity {
    /// Exact official agency release clock time verified from agency publication rules.
    VerifiedAgencyTime,
    /// Only the release date is known from FRED; exact clock time is intentionally withheld.
    UnverifiedDateOnly,
}

/// Verified agency schedule metadata for a specific U.S. macroeconomic release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgencyReleaseSchedule {
    pub fred_release_id: u32,
    pub short_code: &'static str,
    pub canonical_name: &'static str,
    pub release_time_et: NaiveTime,
    pub timezone: &'static str,
    pub schedule_version: &'static str,
    pub validity: ScheduleValidity,
    pub exact_source: &'static str,
}

/// Enriched macroeconomic calendar event combining a FRED release date with verified agency timing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroReleaseEvent {
    pub fred_release_id: u32,
    pub short_code: Option<String>,
    pub release_name: String,
    pub release_date: NaiveDate,
    /// Official local release time in `America/New_York` (e.g. `"10:00:00"` for BLS JOLTS, `"14:00:00"` for FOMC).
    pub release_time_et: Option<String>,
    /// Exact UTC instant computed using US Eastern EST/EDT DST rules, when `release_time_et` is verified.
    pub scheduled_utc: Option<DateTime<Utc>>,
    pub timezone: String,
    pub schedule_version: String,
    pub validity: ScheduleValidity,
    pub exact_source: String,
}

/// Raw FRED `/fred/releases/dates` response entry.
#[derive(Debug, Clone, Deserialize)]
pub struct FredReleaseDateRecord {
    pub release_id: u32,
    pub release_name: String,
    pub date: String,
}

#[derive(Debug, Deserialize)]
struct FredReleaseDatesResponse {
    #[serde(default)]
    release_dates: Vec<FredReleaseDateRecord>,
}

/// Verified official U.S. agency release schedule table (replaces naive two-time assumptions).
pub fn verified_agency_schedules() -> Vec<AgencyReleaseSchedule> {
    vec![
        AgencyReleaseSchedule {
            fred_release_id: 101,
            short_code: "FOMC",
            canonical_name: "FOMC Press Releases / Policy Statement",
            release_time_et: NaiveTime::from_hms_opt(14, 0, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "Board of Governors of the Federal Reserve System (FOMC Statement, 14:00 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 10,
            short_code: "CPI",
            canonical_name: "Consumer Price Index",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Labor Statistics (CPI News Release, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 50,
            short_code: "NFP",
            canonical_name: "Employment Situation",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Labor Statistics (Employment Situation / NFP, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 192,
            short_code: "JOLTS",
            canonical_name: "Job Openings and Labor Turnover Survey",
            release_time_et: NaiveTime::from_hms_opt(10, 0, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Labor Statistics (JOLTS News Release, 10:00 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 53,
            short_code: "GDP",
            canonical_name: "Gross Domestic Product",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Economic Analysis (GDP Release, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 54,
            short_code: "PCE",
            canonical_name: "Personal Income and Outlays",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Economic Analysis (Personal Income and Outlays / PCE, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 46,
            short_code: "PPI",
            canonical_name: "Producer Price Index",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Bureau of Labor Statistics (PPI News Release, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 9,
            short_code: "RETAIL",
            canonical_name: "Advance Monthly Sales for Retail and Food Services",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Census Bureau (Advance Monthly Retail Sales, 08:30 ET)",
        },
        AgencyReleaseSchedule {
            fred_release_id: 180,
            short_code: "CLAIMS",
            canonical_name: "Unemployment Insurance Weekly Claims Report",
            release_time_et: NaiveTime::from_hms_opt(8, 30, 0).expect("valid time"),
            timezone: US_EASTERN_TIMEZONE,
            schedule_version: AGENCY_SCHEDULE_VERSION,
            validity: ScheduleValidity::VerifiedAgencyTime,
            exact_source: "U.S. Department of Labor (ETA Weekly Claims, 08:30 ET)",
        },
    ]
}

/// Looks up a verified agency schedule by FRED `release_id` or canonical name heuristic.
pub fn lookup_agency_schedule(
    release_id: u32,
    release_name: &str,
) -> Option<AgencyReleaseSchedule> {
    let table = verified_agency_schedules();
    if let Some(found) = table.iter().find(|s| s.fred_release_id == release_id) {
        return Some(found.clone());
    }
    let lower = release_name.to_ascii_lowercase();
    if lower.contains("fomc") || lower.contains("federal open market committee") {
        return table.into_iter().find(|s| s.short_code == "FOMC");
    }
    if lower.contains("jolts") || lower.contains("job openings and labor turnover") {
        return table.into_iter().find(|s| s.short_code == "JOLTS");
    }
    if lower.contains("consumer price index") {
        return table.into_iter().find(|s| s.short_code == "CPI");
    }
    if lower.contains("employment situation") {
        return table.into_iter().find(|s| s.short_code == "NFP");
    }
    if lower.contains("gross domestic product") {
        return table.into_iter().find(|s| s.short_code == "GDP");
    }
    if lower.contains("personal income and outlays") {
        return table.into_iter().find(|s| s.short_code == "PCE");
    }
    None
}

/// Computes the exact US Eastern (`America/New_York`) UTC offset in seconds (-18000 EST / -14400 EDT)
/// following U.S. federal DST law (2nd Sunday in March 02:00 -> 1st Sunday in November 02:00).
pub fn us_eastern_offset_seconds(date: NaiveDate, local_time: NaiveTime) -> i32 {
    let year = date.year();
    let dst_start_day = nth_weekday_of_month(year, 3, Weekday::Sun, 2);
    let dst_end_day = nth_weekday_of_month(year, 11, Weekday::Sun, 1);

    let local_dt = NaiveDateTime::new(date, local_time);
    let dst_start = NaiveDateTime::new(
        dst_start_day,
        NaiveTime::from_hms_opt(2, 0, 0).expect("valid"),
    );
    let dst_end = NaiveDateTime::new(
        dst_end_day,
        NaiveTime::from_hms_opt(2, 0, 0).expect("valid"),
    );

    if local_dt >= dst_start && local_dt < dst_end {
        -4 * 3600 // EDT
    } else {
        -5 * 3600 // EST
    }
}

fn nth_weekday_of_month(year: i32, month: u32, weekday: Weekday, nth: u32) -> NaiveDate {
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid first of month");
    let offset = (weekday.num_days_from_sunday() as i32
        - first.weekday().num_days_from_sunday() as i32)
        .rem_euclid(7) as u32;
    let day = 1 + offset + (nth - 1) * 7;
    NaiveDate::from_ymd_opt(year, month, day).expect("valid nth weekday")
}

/// Converts a local `America/New_York` date + time into UTC `DateTime<Utc>`.
pub fn eastern_to_utc(date: NaiveDate, local_time: NaiveTime) -> Option<DateTime<Utc>> {
    let offset_secs = us_eastern_offset_seconds(date, local_time);
    let offset = FixedOffset::east_opt(offset_secs)?;
    let naive = NaiveDateTime::new(date, local_time);
    offset
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Official Federal Reserve scheduled FOMC policy-decision dates (announcement day, 14:00 ET).
/// Used instead of FRED's `release_id=101` daily feed dates (which FRED stamps on every calendar
/// day including weekends because `DFEDTARU`/`DFEDTARL` update daily).
pub fn official_fomc_decision_dates() -> &'static [&'static str] {
    &[
        "2026-01-28",
        "2026-03-18",
        "2026-04-29",
        "2026-06-17",
        "2026-07-29",
        "2026-09-16",
        "2026-10-28",
        "2026-12-09",
        "2027-01-27",
        "2027-03-17",
        "2027-04-28",
        "2027-06-09",
        "2027-07-28",
        "2027-09-15",
        "2027-10-27",
        "2027-11-17",
    ]
}

/// Filters FRED's daily-updated phantom `release_id=101` (FOMC Press Release) entries and weekend
/// artifacts, then merges in the verified scheduled FOMC decision dates within `[from_date, to_date]`.
pub fn merge_verified_macro_calendar(
    fred_events: Vec<MacroReleaseEvent>,
    from_date: NaiveDate,
    to_date: NaiveDate,
) -> Vec<MacroReleaseEvent> {
    let mut out: Vec<MacroReleaseEvent> = fred_events
        .into_iter()
        .filter(|e| {
            // Drop FRED release_id=101 (daily DFEDTARU/L updates every day including Sat/Sun)
            if e.fred_release_id == 101 || e.short_code.as_deref() == Some("FOMC") {
                return false;
            }
            // Drop weekend dates (major US macro releases never occur on Saturday/Sunday)
            if matches!(e.release_date.weekday(), Weekday::Sat | Weekday::Sun) {
                return false;
            }
            e.release_date >= from_date && e.release_date <= to_date
        })
        .collect();

    for &date_str in official_fomc_decision_dates() {
        if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
            && d >= from_date
            && d <= to_date
            && let Ok(ev) = enrich_fred_record(&FredReleaseDateRecord {
                release_id: 101,
                release_name: "FOMC Policy Decision".to_string(),
                date: date_str.to_string(),
            })
        {
            out.push(ev);
        }
    }

    out.sort_by(|a, b| {
        a.release_date
            .cmp(&b.release_date)
            .then_with(|| a.scheduled_utc.cmp(&b.scheduled_utc))
            .then_with(|| a.fred_release_id.cmp(&b.fred_release_id))
    });
    out.dedup_by(|a, b| a.release_date == b.release_date && a.fred_release_id == b.fred_release_id);
    out
}

/// Enriches a FRED release-date record with verified agency release timestamps and provenance.
pub fn enrich_fred_record(record: &FredReleaseDateRecord) -> Result<MacroReleaseEvent, FeedError> {
    let release_date = NaiveDate::parse_from_str(&record.date, "%Y-%m-%d")
        .map_err(|e| FeedError::Decode(format!("invalid FRED date '{}': {e}", record.date)))?;

    if let Some(schedule) = lookup_agency_schedule(record.release_id, &record.release_name) {
        let scheduled_utc = eastern_to_utc(release_date, schedule.release_time_et);
        Ok(MacroReleaseEvent {
            fred_release_id: record.release_id,
            short_code: Some(schedule.short_code.to_string()),
            release_name: record.release_name.clone(),
            release_date,
            release_time_et: Some(schedule.release_time_et.format("%H:%M:%S").to_string()),
            scheduled_utc,
            timezone: schedule.timezone.to_string(),
            schedule_version: schedule.schedule_version.to_string(),
            validity: schedule.validity,
            exact_source: schedule.exact_source.to_string(),
        })
    } else {
        Ok(MacroReleaseEvent {
            fred_release_id: record.release_id,
            short_code: None,
            release_name: record.release_name.clone(),
            release_date,
            release_time_et: None,
            scheduled_utc: None,
            timezone: US_EASTERN_TIMEZONE.to_string(),
            schedule_version: AGENCY_SCHEDULE_VERSION.to_string(),
            validity: ScheduleValidity::UnverifiedDateOnly,
            exact_source: format!(
                "FRED Release Calendar (release_id={}, date-only; no verified agency clock schedule)",
                record.release_id
            ),
        })
    }
}

/// Client for fetching upcoming macro release dates from the FRED API and enriching them
/// with verified official U.S. agency release schedules.
pub struct FredCalendarClient {
    api_key: Option<String>,
    base_url: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for FredCalendarClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FredCalendarClient")
            .field("configured", &self.api_key.is_some())
            .field("base_url", &self.base_url)
            .finish()
    }
}

impl FredCalendarClient {
    /// Constructs a client by loading `FRED_API_KEY` from the environment if present.
    pub fn from_env() -> Self {
        let api_key = std::env::var("FRED_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self::new(api_key)
    }

    pub fn new(api_key: Option<String>) -> Self {
        Self {
            api_key,
            base_url: FRED_API_BASE_URL.to_string(),
            http: reqwest::Client::new(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    /// Parses and enriches a FRED `/fred/releases/dates` JSON payload directly.
    pub fn parse_and_enrich_json(payload: &str) -> Result<Vec<MacroReleaseEvent>, FeedError> {
        let parsed: FredReleaseDatesResponse =
            serde_json::from_str(payload).map_err(|e| FeedError::Decode(e.to_string()))?;
        let mut out = Vec::with_capacity(parsed.release_dates.len());
        for rec in &parsed.release_dates {
            out.push(enrich_fred_record(rec)?);
        }
        out.sort_by(|a, b| {
            a.release_date
                .cmp(&b.release_date)
                .then_with(|| a.scheduled_utc.cmp(&b.scheduled_utc))
                .then_with(|| a.fred_release_id.cmp(&b.fred_release_id))
        });
        Ok(out)
    }

    /// Fetches upcoming release dates in `[from_date, to_date]` from FRED API and enriches each
    /// with verified agency timestamps. Returns `Ok(vec![])` gracefully if `FRED_API_KEY` is unset.
    pub async fn fetch_upcoming_releases(
        &self,
        from_date: NaiveDate,
        to_date: NaiveDate,
    ) -> Result<Vec<MacroReleaseEvent>, FeedError> {
        let Some(ref api_key) = self.api_key else {
            return Ok(Vec::new());
        };

        let endpoint = format!("{}/releases/dates", self.base_url.trim_end_matches('/'));
        let mut url = Url::parse(&endpoint).map_err(|e| FeedError::Url(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("api_key", api_key)
            .append_pair("file_type", "json")
            .append_pair("include_release_dates_with_no_data", "true")
            .append_pair("realtime_start", &from_date.format("%Y-%m-%d").to_string())
            .append_pair("realtime_end", &to_date.format("%Y-%m-%d").to_string())
            .append_pair("sort_order", "asc")
            .append_pair("limit", "1000");

        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| FeedError::Http(sanitize_reqwest_error(&e)))?;

        if !resp.status().is_success() {
            return Err(FeedError::Http(format!(
                "FRED releases/dates returned HTTP {}",
                resp.status()
            )));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| FeedError::Http(sanitize_reqwest_error(&e)))?;
        Self::parse_and_enrich_json(&body)
    }
}

/// Ensures API keys inside query parameters are never leaked in error strings.
fn sanitize_reqwest_error(err: &reqwest::Error) -> String {
    let raw = err.to_string();
    if let Some(idx) = raw.find("api_key=") {
        let prefix = &raw[..idx];
        format!("{prefix}api_key=[REDACTED]")
    } else {
        raw
    }
}
