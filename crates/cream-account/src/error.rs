use crate::broker::BrokerError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AccountError {
    #[error("store error: {0}")]
    Store(#[from] cream_store::StoreError),

    #[error("broker error: {0}")]
    Broker(#[from] BrokerError),

    #[error("exclusive writer lease not held for account `{account_key}` by `{holder_id}`")]
    LeaseNotHeld {
        account_key: String,
        holder_id: String,
    },

    #[error("order intent not found: `{0}`")]
    OrderNotFound(String),

    #[error("exit supervision not found for opportunity `{0}`")]
    SupervisionNotFound(String),

    #[error("invalid execution state: {0}")]
    InvalidState(String),
}
