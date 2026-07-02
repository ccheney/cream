use chrono::{SecondsFormat, Utc};
use tokio::{task::JoinHandle, time::MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tonic::Request;

use crate::proto::cream::v1::{
    GetScannerStatusRequest, ReloadScannerConfigRequest,
    scanner_service_client::ScannerServiceClient,
};
use crate::websocket::server::WebSocketHub;
use crate::websocket::types::ServerMessage;

use super::mapper::{map_reload_response, map_status};
use super::store::ScannerStore;
use super::types::ScannerReloadResponseData;

#[must_use]
pub fn start_status_poller(
    stream_proxy_url: String,
    poll_interval: std::time::Duration,
    store: ScannerStore,
    hub: WebSocketHub,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(poll_interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    poll_scanner_status(&stream_proxy_url, &store, &hub).await;
                }
            }
        }
    })
}

pub async fn poll_scanner_status(stream_proxy_url: &str, store: &ScannerStore, hub: &WebSocketHub) {
    match fetch_scanner_status(stream_proxy_url, store.stream_connected().await).await {
        Ok(status) => {
            store.set_status(status.clone()).await;
            hub.broadcast_scanner(ServerMessage::ScannerStatus { data: status })
                .await;
        }
        Err(error) => {
            tracing::warn!(error = %error, "Failed to fetch scanner status");
        }
    }
}

pub async fn fetch_scanner_status(
    stream_proxy_url: &str,
    stream_connected: bool,
) -> Result<super::types::ScannerRuntimeStatus, tonic::Status> {
    let mut client = ScannerServiceClient::connect(stream_proxy_url.to_string())
        .await
        .map_err(|error| tonic::Status::unavailable(error.to_string()))?;
    let response = client
        .get_scanner_status(Request::new(GetScannerStatusRequest {}))
        .await?
        .into_inner();
    let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);

    Ok(map_status(&response, stream_connected, timestamp))
}

pub async fn reload_scanner_config(
    stream_proxy_url: &str,
) -> Result<ScannerReloadResponseData, tonic::Status> {
    let mut client = ScannerServiceClient::connect(stream_proxy_url.to_string())
        .await
        .map_err(|error| tonic::Status::unavailable(error.to_string()))?;
    let response = client
        .reload_scanner_config(Request::new(ReloadScannerConfigRequest {}))
        .await?
        .into_inner();

    Ok(map_reload_response(&response))
}
