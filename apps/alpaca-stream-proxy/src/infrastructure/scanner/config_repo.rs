//! Scanner Config Repository
//!
//! Loads active scanner config from `PostgreSQL`.

use async_trait::async_trait;
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};

use crate::Environment;
use crate::application::ports::scanner::ScannerConfigPort;
use crate::domain::scanner::ScannerParams;

/// Errors for scanner config repository operations.
#[derive(Debug, thiserror::Error)]
pub enum ScannerConfigRepositoryError {
    /// Missing database URL environment variable for the selected environment.
    #[error("database URL environment variable is required for selected environment")]
    MissingDatabaseUrl,

    /// Database operation failed.
    #[error("database operation failed: {0}")]
    Sqlx(#[from] sqlx::Error),

    /// No active config exists for the current environment.
    #[error("no active scanner config found for environment {0}")]
    NotFound(String),
}

#[derive(Debug, FromRow)]
struct ScannerConfigRow {
    min_price: f64,
    min_avg_volume: i64,
    volume_spike_threshold: f64,
    price_move_threshold: f64,
    gap_threshold: f64,
    max_candidates: i32,
    cooldown_seconds: i64,
    enabled: bool,
}

/// PostgreSQL-backed scanner configuration repository.
#[derive(Debug, Clone)]
pub struct ScannerConfigRepository {
    pool: PgPool,
    environment: String,
}

impl ScannerConfigRepository {
    /// Create repository from environment-specific database URL.
    ///
    /// # Errors
    ///
    /// Returns an error when environment variables are missing or DB connect fails.
    pub async fn from_env(environment: Environment) -> Result<Self, ScannerConfigRepositoryError> {
        let database_url = database_url_from_env(environment)?;
        Self::new(&database_url, environment).await
    }

    /// Create repository with explicit database URL.
    ///
    /// # Errors
    ///
    /// Returns an error when connection setup fails.
    pub async fn new(
        database_url: &str,
        environment: Environment,
    ) -> Result<Self, ScannerConfigRepositoryError> {
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(database_url)
            .await?;

        let environment = match environment {
            Environment::Paper => "PAPER",
            Environment::Live => "LIVE",
        }
        .to_string();

        Ok(Self { pool, environment })
    }

    async fn load_config_internal(&self) -> Result<ScannerParams, ScannerConfigRepositoryError> {
        let query = r"
            SELECT
                min_price::float8 AS min_price,
                min_avg_volume::bigint AS min_avg_volume,
                volume_spike_threshold::float8 AS volume_spike_threshold,
                price_move_threshold::float8 AS price_move_threshold,
                gap_threshold::float8 AS gap_threshold,
                max_candidates,
                cooldown_seconds::bigint AS cooldown_seconds,
                enabled
            FROM scanner_configs
            WHERE environment = $1::environment
              AND status = 'active'::config_status
            ORDER BY updated_at DESC
            LIMIT 1
        ";

        let row = sqlx::query_as::<_, ScannerConfigRow>(query)
            .bind(&self.environment)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| ScannerConfigRepositoryError::NotFound(self.environment.clone()))?;

        let max_candidates = usize::try_from(row.max_candidates)
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(1);

        Ok(ScannerParams {
            min_price: row.min_price,
            min_avg_volume: row.min_avg_volume,
            volume_spike_threshold: row.volume_spike_threshold,
            price_move_threshold: row.price_move_threshold,
            gap_threshold: row.gap_threshold,
            max_candidates,
            cooldown_seconds: row.cooldown_seconds,
            enabled: row.enabled,
        })
    }
}

fn database_url_from_env(environment: Environment) -> Result<String, ScannerConfigRepositoryError> {
    resolve_database_url(environment, |key| std::env::var(key).ok())
}

fn resolve_database_url(
    environment: Environment,
    mut get_var: impl FnMut(&str) -> Option<String>,
) -> Result<String, ScannerConfigRepositoryError> {
    for key in database_url_keys(environment) {
        if let Some(value) = get_var(key).filter(|value| !value.is_empty()) {
            return Ok(value);
        }
    }

    Err(ScannerConfigRepositoryError::MissingDatabaseUrl)
}

const fn database_url_keys(environment: Environment) -> &'static [&'static str] {
    match environment {
        Environment::Paper => &["DATABASE_URL_PAPER", "DATABASE_URL"],
        Environment::Live => &["DATABASE_URL_LIVE", "DATABASE_URL"],
    }
}

#[async_trait]
impl ScannerConfigPort for ScannerConfigRepository {
    async fn load_config(&self) -> Result<ScannerParams, Box<dyn std::error::Error + Send + Sync>> {
        self.load_config_internal()
            .await
            .map_err(|error| Box::new(error) as _)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn paper_prefers_paper_database_url() {
        let vars = HashMap::from([
            ("DATABASE_URL", "postgresql://localhost/cream"),
            ("DATABASE_URL_PAPER", "postgresql://localhost/cream_paper"),
        ]);

        let database_url = resolve_database_url(Environment::Paper, |key| {
            vars.get(key).map(ToString::to_string)
        })
        .expect("database URL should resolve");

        assert_eq!(database_url, "postgresql://localhost/cream_paper");
    }

    #[test]
    fn paper_falls_back_to_database_url() {
        let vars = HashMap::from([("DATABASE_URL", "postgresql://localhost/cream")]);

        let database_url = resolve_database_url(Environment::Paper, |key| {
            vars.get(key).map(ToString::to_string)
        })
        .expect("database URL should resolve");

        assert_eq!(database_url, "postgresql://localhost/cream");
    }

    #[test]
    fn live_prefers_live_database_url() {
        let vars = HashMap::from([
            ("DATABASE_URL", "postgresql://localhost/cream"),
            ("DATABASE_URL_LIVE", "postgresql://localhost/cream_live"),
        ]);

        let database_url = resolve_database_url(Environment::Live, |key| {
            vars.get(key).map(ToString::to_string)
        })
        .expect("database URL should resolve");

        assert_eq!(database_url, "postgresql://localhost/cream_live");
    }
}
