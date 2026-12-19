use chrono::{DateTime, Utc};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error(
        "exclusive lease already held for account `{account_key}` by `{holder_id}` until {expires_at}"
    )]
    LeaseConflict {
        account_key: String,
        holder_id: String,
        expires_at: DateTime<Utc>,
    },

    #[error("lease not held for account `{account_key}` by `{holder_id}`")]
    LeaseNotHeld {
        account_key: String,
        holder_id: String,
    },

    #[error("policy version conflict: expected {expected}, found {actual}")]
    PolicyVersionConflict { expected: u64, actual: u64 },

    #[error("duplicate order intent for client_order_id `{0}`")]
    DuplicateOrderIntent(String),

    #[error("record not found: {0}")]
    NotFound(String),

    #[error("invalid store state: {0}")]
    InvalidState(String),
}
