use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScannerSignal {
    VolumeSpike,
    PriceMove,
    Gap,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannerAlertData {
    pub symbol: String,
    pub signals: Vec<ScannerSignal>,
    pub price: f64,
    pub volume: u64,
    pub avg_volume: u64,
    pub volume_ratio: f64,
    pub price_change_pct: f64,
    pub gap_pct: f64,
    pub approx_atr: f64,
    pub timestamp: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannerRuntimeStatus {
    pub active: bool,
    pub symbols_tracked: u32,
    pub total_alerts: u64,
    pub alerts_last_hour: u64,
    pub stream_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_status_at: Option<String>,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannerConfigData {
    pub min_price: f64,
    pub min_avg_volume: u64,
    pub volume_spike_threshold: f64,
    pub price_move_threshold: f64,
    pub gap_threshold: f64,
    pub max_candidates: u32,
    pub cooldown_seconds: u64,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannerReloadResponseData {
    pub success: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<ScannerConfigData>,
}
