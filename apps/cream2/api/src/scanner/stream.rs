use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::Request;

use crate::proto::cream::v1::{
    StreamScannerAlertsRequest, scanner_service_client::ScannerServiceClient,
};
use crate::websocket::server::WebSocketHub;
use crate::websocket::types::ServerMessage;

use super::mapper::map_alert;
use super::store::ScannerStore;

const BASE_RECONNECT_DELAY: Duration = Duration::from_secs(1);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(30);

#[must_use]
pub fn start_alert_stream(
    stream_proxy_url: String,
    store: ScannerStore,
    hub: WebSocketHub,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        run_alert_stream_loop(stream_proxy_url, store, hub, shutdown).await;
    })
}

async fn run_alert_stream_loop(
    stream_proxy_url: String,
    store: ScannerStore,
    hub: WebSocketHub,
    shutdown: CancellationToken,
) {
    let mut reconnect_attempt = 0_u32;

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        match consume_alert_stream(&stream_proxy_url, &store, &hub, &shutdown).await {
            Ok(()) if shutdown.is_cancelled() => break,
            Ok(()) => {
                store.set_stream_connected(false).await;
                let delay = reconnect_delay(reconnect_attempt);
                reconnect_attempt = reconnect_attempt.saturating_add(1);
                tracing::warn!(
                    attempt = reconnect_attempt,
                    delay_ms = delay.as_millis(),
                    "Scanner alert stream ended, reconnecting"
                );
                sleep_or_shutdown(delay, &shutdown).await;
            }
            Err(error) => {
                store.set_stream_connected(false).await;
                let delay = reconnect_delay(reconnect_attempt);
                reconnect_attempt = reconnect_attempt.saturating_add(1);
                tracing::warn!(
                    attempt = reconnect_attempt,
                    delay_ms = delay.as_millis(),
                    error = %error,
                    "Scanner alert stream failed, reconnecting"
                );
                sleep_or_shutdown(delay, &shutdown).await;
            }
        }
    }
}

async fn consume_alert_stream(
    stream_proxy_url: &str,
    store: &ScannerStore,
    hub: &WebSocketHub,
    shutdown: &CancellationToken,
) -> Result<(), tonic::Status> {
    let mut client = ScannerServiceClient::connect(stream_proxy_url.to_string())
        .await
        .map_err(|error| tonic::Status::unavailable(error.to_string()))?;
    let mut stream = client
        .stream_scanner_alerts(Request::new(StreamScannerAlertsRequest {}))
        .await?
        .into_inner();

    store.set_stream_connected(true).await;
    tracing::info!(stream_proxy_url, "Scanner alert stream connected");

    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            message = stream.message() => {
                let Some(response) = message? else {
                    return Ok(());
                };

                if let Some(alert) = response.alert {
                    let data = map_alert(&alert);
                    store.add_alert(data.clone()).await;
                    hub.broadcast_scanner(ServerMessage::ScannerAlert { data }).await;
                }
            }
        }
    }
}

fn reconnect_delay(attempt: u32) -> Duration {
    let exponent = attempt.min(5);
    let base_ms = u64::try_from(BASE_RECONNECT_DELAY.as_millis()).unwrap_or(1_000);
    let max_ms = u64::try_from(MAX_RECONNECT_DELAY.as_millis()).unwrap_or(30_000);
    let capped_ms = base_ms
        .saturating_mul(2_u64.saturating_pow(exponent))
        .min(max_ms);
    let jitter_ms = rand::random::<u64>() % capped_ms.max(1);

    Duration::from_millis((capped_ms / 2).saturating_add(jitter_ms / 2).max(base_ms))
}

async fn sleep_or_shutdown(delay: Duration, shutdown: &CancellationToken) {
    tokio::select! {
        () = shutdown.cancelled() => {}
        () = tokio::time::sleep(delay) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_RECONNECT_DELAY, reconnect_delay};

    #[test]
    fn reconnect_delay_is_capped() {
        for attempt in 0..20 {
            assert!(reconnect_delay(attempt) <= MAX_RECONNECT_DELAY);
        }
    }
}
