use crate::error::StoreError;
use crate::types::{JournalRow, PolicyVersionRecord};
use chrono::{DateTime, Utc};
use cream_core::accounting::{FinancialPosting, OrderIntent};
use cream_core::domain::{NewsItem, Opportunity};
use cream_core::fixture::compute_portfolio_summary;
use cream_core::money::Money;
use cream_core::policy::{CoverageLevel, EngineMode, FeedHealth, PolicyConfig};
use cream_core::protocol::{DashboardSnapshot, JournalEventPayload, SessionUser};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::time::Duration;

/// Strictly read-only Postgres store backed by the least-privilege `cream_reader` role.
/// Exposes ONLY read queries and uses `REPEATABLE READ READ ONLY` transactions for
/// consistent snapshot reads.
#[derive(Debug, Clone)]
pub struct ReadStore {
    pool: PgPool,
}

impl ReadStore {
    /// Connects to PostgreSQL using the read-only (`cream_reader`) connection URL.
    pub async fn connect(reader_database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(10))
            .connect(reader_database_url)
            .await?;
        Ok(Self { pool })
    }

    /// Wraps an existing read-only `PgPool`.
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the underlying read-only pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Verifies read-only database connectivity.
    pub async fn health_check(&self) -> Result<(), StoreError> {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// Returns the latest committed durable cursor (`MAX(seq)` from `journal_events`, or `0`).
    pub async fn current_cursor(&self) -> Result<i64, StoreError> {
        let cursor: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM journal_events")
                .fetch_one(&self.pool)
                .await?;
        Ok(cursor)
    }

    /// Loads a transactionally consistent `DashboardSnapshot` inside a
    /// `REPEATABLE READ READ ONLY` transaction so `cursor`, `policy`, `opportunities`,
    /// `news`, `postings`, and `portfolio` reflect the exact same MVCC point-in-time.
    pub async fn load_snapshot(
        &self,
        owner: SessionUser,
        base_health: Option<FeedHealth>,
    ) -> Result<DashboardSnapshot, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;

        let cursor: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM journal_events")
                .fetch_one(&mut *tx)
                .await?;

        let policy_val: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT config_json FROM policy_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let policy: PolicyConfig = match policy_val {
            Some(v) => serde_json::from_value(v)?,
            None => PolicyConfig::default(),
        };

        let opp_vals: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM opportunities ORDER BY seq_index ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let opportunities: Vec<Opportunity> = opp_vals
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect::<Result<_, _>>()?;

        let news_vals: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM news_items ORDER BY news_seq ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let news: Vec<NewsItem> = news_vals
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect::<Result<_, _>>()?;

        let posting_vals: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM financial_postings ORDER BY posting_seq ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let postings: Vec<FinancialPosting> = posting_vals
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect::<Result<_, _>>()?;

        let working_orders_count: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM order_intents
            WHERE status IN (
                'pending_commit',
                'submitted',
                'accepted',
                'partially_filled',
                'cancel_requested',
                'unknown_needs_reconcile'
            )
            "#,
        )
        .fetch_one(&mut *tx)
        .await?;

        let reservation_rows = sqlx::query(
            r#"
            SELECT opportunity_id, COALESCE(SUM(reserved_notional), 0) AS total_reserved
            FROM exposure_reservations
            WHERE released_at IS NULL
            GROUP BY opportunity_id
            "#,
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut reserved_by_opp: BTreeMap<String, Money> = BTreeMap::new();
        for r in reservation_rows {
            let opp_id: String = r.try_get("opportunity_id")?;
            let total: Decimal = r.try_get("total_reserved")?;
            reserved_by_opp.insert(opp_id, Money(total).round_cents());
        }

        let exclusive_lease_held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM engine_leases WHERE expires_at > now())",
        )
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;

        let mut portfolio = compute_portfolio_summary(&opportunities, &postings);
        portfolio.working_orders_count = working_orders_count.max(0) as usize;
        for pos in &mut portfolio.open_positions {
            if let Some(pending) = reserved_by_opp.get(&pos.opportunity_id) {
                pos.pending_exposure = *pending;
            }
        }

        let default_coverage = match policy.mode {
            EngineMode::Replay => CoverageLevel::ReplaySynthetic,
            EngineMode::Observe | EngineMode::Paper | EngineMode::Live => {
                CoverageLevel::LimitedQuotes
            }
        };

        let health = match base_health {
            Some(mut h) => {
                h.mode = policy.mode;
                h.entries_paused = policy.entries_paused;
                h.policy_version = policy.version;
                h.storage_healthy = true;
                h.exclusive_lease_held = exclusive_lease_held;
                h.durable_cursor = cursor;
                h
            }
            None => FeedHealth {
                mode: policy.mode,
                entries_paused: policy.entries_paused,
                policy_version: policy.version,
                overall_coverage: default_coverage,
                storage_healthy: true,
                exclusive_lease_held,
                durable_cursor: cursor,
                active_ws_clients: 0,
                opra_slots_used: 0,
                opra_slots_limit: 0,
                channels: Vec::new(),
            },
        };

        Ok(DashboardSnapshot {
            cursor,
            mode: policy.mode,
            owner,
            health,
            portfolio,
            opportunities,
            news,
        })
    }

    /// Reads committed journal events strictly after `after_cursor`, ordered ascending by `seq`.
    pub async fn events_after_cursor(
        &self,
        after_cursor: i64,
        limit: i64,
    ) -> Result<Vec<JournalRow>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT seq, committed_at, kind, payload
            FROM journal_events
            WHERE seq > $1
            ORDER BY seq ASC
            LIMIT $2
            "#,
        )
        .bind(after_cursor)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(JournalRow {
                seq: r.try_get("seq")?,
                committed_at: r.try_get("committed_at")?,
                kind: r.try_get("kind")?,
                payload: r.try_get("payload")?,
            });
        }
        Ok(out)
    }

    /// Reads committed journal events after `after_cursor` filtered to wire-protocol
    /// `JournalEventPayload` deltas ready for WebSocket streaming.
    pub async fn protocol_events_after_cursor(
        &self,
        after_cursor: i64,
        limit: i64,
    ) -> Result<Vec<(i64, DateTime<Utc>, JournalEventPayload)>, StoreError> {
        let rows = self.events_after_cursor(after_cursor, limit).await?;
        let mut deltas = Vec::new();
        for row in rows {
            if let Some(event) = row.protocol_event() {
                deltas.push((row.seq, row.committed_at, event));
            }
        }
        Ok(deltas)
    }

    /// Lists all persisted opportunities ordered by `seq_index ASC`.
    pub async fn list_opportunities(&self) -> Result<Vec<Opportunity>, StoreError> {
        let vals: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM opportunities ORDER BY seq_index ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        vals.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Fetches a single `Opportunity` by its ID (e.g. `"ALYN-031"`).
    pub async fn get_opportunity(&self, id: &str) -> Result<Option<Opportunity>, StoreError> {
        let val: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT payload FROM opportunities WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;

        match val {
            Some(v) => Ok(Some(serde_json::from_value(v)?)),
            None => Ok(None),
        }
    }

    /// Lists persisted news items ordered chronologically as inserted.
    pub async fn list_news(&self, limit: Option<i64>) -> Result<Vec<NewsItem>, StoreError> {
        let vals: Vec<serde_json::Value> = match limit {
            Some(lim) => {
                sqlx::query_scalar(
                    "SELECT payload FROM news_items ORDER BY news_seq ASC, id ASC LIMIT $1",
                )
                .bind(lim.max(1))
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_scalar("SELECT payload FROM news_items ORDER BY news_seq ASC, id ASC")
                    .fetch_all(&self.pool)
                    .await?
            }
        };

        vals.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Lists canonical `FinancialPosting`s in exact `posting_seq ASC` FIFO order.
    pub async fn list_postings(
        &self,
        opportunity_id: Option<&str>,
    ) -> Result<Vec<FinancialPosting>, StoreError> {
        let vals: Vec<serde_json::Value> = match opportunity_id {
            Some(opp_id) => {
                sqlx::query_scalar(
                    r#"
                    SELECT payload
                    FROM financial_postings
                    WHERE opportunity_id = $1
                    ORDER BY posting_seq ASC
                    "#,
                )
                .bind(opp_id)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT payload FROM financial_postings ORDER BY posting_seq ASC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        vals.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Lists persisted `OrderIntent`s (all or filtered by `opportunity_id`).
    pub async fn list_order_intents(
        &self,
        opportunity_id: Option<&str>,
    ) -> Result<Vec<OrderIntent>, StoreError> {
        let vals: Vec<serde_json::Value> = match opportunity_id {
            Some(opp_id) => {
                sqlx::query_scalar(
                    r#"
                    SELECT payload
                    FROM order_intents
                    WHERE opportunity_id = $1
                    ORDER BY created_at ASC, client_order_id ASC
                    "#,
                )
                .bind(opp_id)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT payload FROM order_intents ORDER BY created_at ASC, client_order_id ASC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };

        vals.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Fetches the latest active `PolicyConfig`.
    pub async fn get_policy(&self) -> Result<Option<PolicyConfig>, StoreError> {
        let val: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT config_json FROM policy_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;

        match val {
            Some(v) => Ok(Some(serde_json::from_value(v)?)),
            None => Ok(None),
        }
    }

    /// Lists policy version audit history from newest to oldest.
    pub async fn list_policy_versions(
        &self,
        limit: i64,
    ) -> Result<Vec<PolicyVersionRecord>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT version, updated_by, updated_at, config_json, diff_summary
            FROM policy_versions
            ORDER BY version DESC
            LIMIT $1
            "#,
        )
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let version: i64 = r.try_get("version")?;
            let config_val: serde_json::Value = r.try_get("config_json")?;
            out.push(PolicyVersionRecord {
                version: version.max(0) as u64,
                updated_by: r.try_get("updated_by")?,
                updated_at: r.try_get("updated_at")?,
                config: serde_json::from_value(config_val)?,
                diff_summary: r.try_get("diff_summary")?,
            });
        }
        Ok(out)
    }

    /// Looks up a valid (non-revoked, non-expired) owner session by `session_id`.
    pub async fn get_session(&self, session_id: &str) -> Result<Option<SessionUser>, StoreError> {
        let row = sqlx::query(
            r#"
            SELECT subject, issuer, email, display_name, auth_method, expires_at
            FROM owner_sessions
            WHERE session_id = $1
              AND revoked_at IS NULL
              AND expires_at > now()
            "#,
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(r) => {
                let expires_at: DateTime<Utc> = r.try_get("expires_at")?;
                Ok(Some(SessionUser {
                    subject: r.try_get("subject")?,
                    issuer: r.try_get("issuer")?,
                    email: r.try_get("email")?,
                    display_name: r.try_get("display_name")?,
                    auth_method: r.try_get("auth_method")?,
                    expires_utc: expires_at.to_rfc3339(),
                }))
            }
            None => Ok(None),
        }
    }

    /// Reads the persisted cursor value for `feed_name`.
    pub async fn get_feed_cursor(&self, feed_name: &str) -> Result<Option<String>, StoreError> {
        let val = sqlx::query_scalar(
            "SELECT cursor_value FROM feed_cursors WHERE feed_name = $1",
        )
        .bind(feed_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(val)
    }

    /// Checks whether any non-expired exclusive writer lease exists for `account_key`.
    pub async fn has_active_lease(&self, account_key: &str) -> Result<bool, StoreError> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM engine_leases WHERE account_key = $1 AND expires_at > now())",
        )
        .bind(account_key)
        .fetch_one(&self.pool)
        .await?;
        Ok(active)
    }
}
