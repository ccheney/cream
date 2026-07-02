use std::{collections::VecDeque, sync::Arc};

use tokio::sync::RwLock;

use super::mapper::degraded_status;
use super::types::{ScannerAlertData, ScannerRuntimeStatus};

#[derive(Clone)]
pub struct ScannerStore {
    inner: Arc<RwLock<ScannerStoreState>>,
    alert_buffer_size: usize,
}

#[derive(Default)]
struct ScannerStoreState {
    alerts: VecDeque<ScannerAlertData>,
    latest_status: Option<ScannerRuntimeStatus>,
    stream_connected: bool,
}

impl ScannerStore {
    #[must_use]
    pub fn new(alert_buffer_size: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ScannerStoreState::default())),
            alert_buffer_size,
        }
    }

    pub async fn add_alert(&self, alert: ScannerAlertData) {
        let mut state = self.inner.write().await;
        state.alerts.push_front(alert);

        while state.alerts.len() > self.alert_buffer_size {
            state.alerts.pop_back();
        }
    }

    pub async fn alerts(&self) -> Vec<ScannerAlertData> {
        self.inner.read().await.alerts.iter().cloned().collect()
    }

    pub async fn set_status(&self, status: ScannerRuntimeStatus) {
        self.inner.write().await.latest_status = Some(status);
    }

    pub async fn latest_status(&self) -> Option<ScannerRuntimeStatus> {
        self.inner.read().await.latest_status.clone()
    }

    pub async fn current_status(&self) -> ScannerRuntimeStatus {
        let state = self.inner.read().await;

        state.latest_status.clone().unwrap_or_else(|| {
            degraded_status(None, state.stream_connected, "scanner status unavailable")
        })
    }

    pub async fn status_or_degraded(&self, message: impl Into<String>) -> ScannerRuntimeStatus {
        let state = self.inner.read().await;
        degraded_status(
            state.latest_status.clone(),
            state.stream_connected,
            message.into(),
        )
    }

    pub async fn set_stream_connected(&self, stream_connected: bool) {
        let mut state = self.inner.write().await;
        state.stream_connected = stream_connected;

        if let Some(status) = state.latest_status.as_mut() {
            status.stream_connected = stream_connected;
        }
    }

    pub async fn stream_connected(&self) -> bool {
        self.inner.read().await.stream_connected
    }
}
