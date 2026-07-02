use chrono::{SecondsFormat, Utc};
use prost_types::Timestamp;

use crate::proto::cream::v1::{
    GetScannerStatusResponse, ReloadScannerConfigResponse, ScannerAlert, ScannerConfig,
    ScannerSignalType,
};

use super::types::{
    ScannerAlertData, ScannerConfigData, ScannerReloadResponseData, ScannerRuntimeStatus,
    ScannerSignal,
};

const JS_MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[must_use]
pub fn map_signal_type(signal: ScannerSignalType) -> Option<ScannerSignal> {
    match signal {
        ScannerSignalType::VolumeSpike => Some(ScannerSignal::VolumeSpike),
        ScannerSignalType::PriceMove => Some(ScannerSignal::PriceMove),
        ScannerSignalType::Gap => Some(ScannerSignal::Gap),
        ScannerSignalType::Unspecified => None,
    }
}

#[must_use]
pub fn timestamp_to_iso(timestamp: Option<&Timestamp>) -> String {
    let Some(timestamp) = timestamp else {
        return Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    };

    let nanos = u32::try_from(timestamp.nanos).unwrap_or(0);
    chrono::DateTime::<Utc>::from_timestamp(timestamp.seconds, nanos)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[must_use]
pub fn proto_i64_to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0).min(JS_MAX_SAFE_INTEGER)
}

#[must_use]
pub fn proto_i32_to_u32(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

#[must_use]
pub fn map_alert(alert: &ScannerAlert) -> ScannerAlertData {
    let mut signals = alert
        .signals
        .iter()
        .filter_map(|signal| {
            ScannerSignalType::try_from(*signal)
                .ok()
                .and_then(map_signal_type)
        })
        .collect::<Vec<_>>();

    if signals.is_empty() {
        signals.push(ScannerSignal::PriceMove);
    }

    ScannerAlertData {
        symbol: alert.symbol.clone(),
        signals,
        price: alert.price,
        volume: proto_i64_to_u64(alert.volume),
        avg_volume: proto_i64_to_u64(alert.avg_volume),
        volume_ratio: alert.volume_ratio,
        price_change_pct: alert.price_change_pct,
        gap_pct: alert.gap_pct,
        approx_atr: alert.approx_atr,
        timestamp: timestamp_to_iso(alert.timestamp.as_ref()),
    }
}

#[must_use]
pub fn map_status(
    status: &GetScannerStatusResponse,
    stream_connected: bool,
    timestamp: String,
) -> ScannerRuntimeStatus {
    ScannerRuntimeStatus {
        active: status.active,
        symbols_tracked: proto_i32_to_u32(status.symbols_tracked),
        total_alerts: proto_i64_to_u64(status.total_alerts),
        alerts_last_hour: proto_i64_to_u64(status.alerts_last_hour),
        stream_connected,
        last_status_at: Some(timestamp.clone()),
        timestamp,
        message: None,
    }
}

#[must_use]
pub fn map_reload_response(response: &ReloadScannerConfigResponse) -> ScannerReloadResponseData {
    ScannerReloadResponseData {
        success: response.success,
        message: response.message.clone(),
        config: response.config.as_ref().map(map_config),
    }
}

#[must_use]
pub fn map_config(config: &ScannerConfig) -> ScannerConfigData {
    ScannerConfigData {
        min_price: config.min_price,
        min_avg_volume: proto_i64_to_u64(config.min_avg_volume),
        volume_spike_threshold: config.volume_spike_threshold,
        price_move_threshold: config.price_move_threshold,
        gap_threshold: config.gap_threshold,
        max_candidates: proto_i32_to_u32(config.max_candidates),
        cooldown_seconds: proto_i64_to_u64(config.cooldown_seconds),
        enabled: config.enabled,
    }
}

#[must_use]
pub fn degraded_status(
    latest_status: Option<ScannerRuntimeStatus>,
    stream_connected: bool,
    message: impl Into<String>,
) -> ScannerRuntimeStatus {
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let message = message.into();

    match latest_status {
        Some(mut status) => {
            status.stream_connected = stream_connected;
            status.timestamp = timestamp;
            status.message = Some(message);
            status
        }
        None => ScannerRuntimeStatus {
            active: false,
            symbols_tracked: 0,
            total_alerts: 0,
            alerts_last_hour: 0,
            stream_connected,
            last_status_at: None,
            timestamp,
            message: Some(message),
        },
    }
}

#[cfg(test)]
mod tests {
    use prost_types::Timestamp;

    use crate::proto::cream::v1::{ScannerAlert, ScannerSignalType};

    use super::{ScannerSignal, map_alert, map_signal_type, proto_i64_to_u64, timestamp_to_iso};

    #[test]
    fn maps_scanner_signal_types() {
        assert_eq!(
            map_signal_type(ScannerSignalType::VolumeSpike),
            Some(ScannerSignal::VolumeSpike),
        );
        assert_eq!(
            map_signal_type(ScannerSignalType::PriceMove),
            Some(ScannerSignal::PriceMove),
        );
        assert_eq!(
            map_signal_type(ScannerSignalType::Gap),
            Some(ScannerSignal::Gap)
        );
        assert_eq!(map_signal_type(ScannerSignalType::Unspecified), None);
    }

    #[test]
    fn converts_timestamp_to_iso() {
        let timestamp = Timestamp {
            seconds: 1_725_747_330,
            nanos: 123_000_000,
        };

        assert_eq!(
            timestamp_to_iso(Some(&timestamp)),
            "2024-09-07T22:15:30.123Z"
        );
    }

    #[test]
    fn caps_int64_for_json_number_safety() {
        assert_eq!(proto_i64_to_u64(-1), 0);
        assert_eq!(proto_i64_to_u64(42), 42);
        assert_eq!(proto_i64_to_u64(i64::MAX), 9_007_199_254_740_991);
    }

    #[test]
    fn maps_proto_alert_to_dashboard_shape() {
        let alert = ScannerAlert {
            symbol: "NVDA".to_string(),
            timestamp: Some(Timestamp {
                seconds: 1_725_747_330,
                nanos: 0,
            }),
            signals: vec![
                ScannerSignalType::VolumeSpike.into(),
                ScannerSignalType::Gap.into(),
            ],
            price: 182.42,
            volume: 1_200_000,
            avg_volume: 400_000,
            volume_ratio: 3.0,
            price_change_pct: 2.14,
            gap_pct: -1.25,
            approx_atr: 5.2,
        };

        let mapped = map_alert(&alert);

        assert_eq!(mapped.symbol, "NVDA");
        assert_eq!(
            mapped.signals,
            vec![ScannerSignal::VolumeSpike, ScannerSignal::Gap],
        );
        assert_eq!(mapped.volume, 1_200_000);
        assert_eq!(mapped.avg_volume, 400_000);
        assert_eq!(mapped.timestamp, "2024-09-07T22:15:30.000Z");
    }
}
