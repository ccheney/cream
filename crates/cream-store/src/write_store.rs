use crate::error::StoreError;
use crate::types::{
    EngineLease, ExposureReservation, FillCommitResult, JournalRow, OidcPending,
    OrderIntentCommitResult, PolicyCommitResult, PostingRecordResult, SeedReport,
    deterministic_ballot_run_id, journal_payload_kind, opportunity_status_str, order_status_str,
    posting_kind_str, side_str, vote_choice_str,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cream_core::accounting::{FinancialPosting, OrderIntent, PortfolioSummary};
use cream_core::ballot::{ConsensusTally, VoterBallot};
use cream_core::domain::{NewsItem, Opportunity};
use cream_core::fixture::generate_synthetic_session;
use cream_core::money::Money;
use cream_core::policy::PolicyConfig;
use cream_core::protocol::{JournalEventPayload, SessionUser};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::pool::PoolConnection;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, PgPool, Postgres, Row, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// RAII guard holding a PostgreSQL session advisory lock on a checked-out connection.
/// The lock is automatically released when the guard is dropped (connection returned/closed).
pub struct AdvisoryLockGuard {
    conn: Option<PoolConnection<Postgres>>,
    key: i64,
}

impl AdvisoryLockGuard {
    /// Explicitly unlocks the advisory lock and returns the connection to the pool.
    pub async fn unlock(mut self) -> Result<(), StoreError> {
        if let Some(mut conn) = self.conn.take() {
            sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(self.key)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }
}

impl Drop for AdvisoryLockGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // Detach/close on drop so Postgres immediately releases the session advisory lock
            // even if the holder panicked without calling `.unlock().await`.
            drop(conn.detach());
        }
    }
}

/// Privileged single-writer Postgres store (`cream` role).
/// Owns schema migrations, exclusive writer leases, policy commits, order intents,
/// exposure reservations, canonical postings, journal commits, auth sessions, and feed cursors.
#[derive(Debug, Clone)]
pub struct WriteStore {
    pool: PgPool,
}

impl WriteStore {
    /// Connects to PostgreSQL using the writer connection URL.
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(10))
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    /// Wraps an existing writer `PgPool`.
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the underlying writer connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Runs embedded SQL migrations from `migrations/`.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        sqlx::migrate!("../../migrations").run(&self.pool).await?;
        Ok(())
    }

    /// Verifies connectivity to PostgreSQL.
    pub async fn health_check(&self) -> Result<(), StoreError> {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// Acquires a PostgreSQL session advisory lock on a dedicated pooled connection.
    pub async fn acquire_advisory_lock(&self, key: i64) -> Result<AdvisoryLockGuard, StoreError> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(key)
            .execute(&mut *conn)
            .await?;
        Ok(AdvisoryLockGuard {
            conn: Some(conn),
            key,
        })
    }

    /// Truncates all application tables (for isolated Postgres integration tests only).
    #[doc(hidden)]
    pub async fn truncate_all_tables_for_tests(&self) -> Result<(), StoreError> {
        self.pool
            .execute(
                r#"
                TRUNCATE TABLE
                    voter_ballots,
                    ballot_runs,
                    exposure_reservations,
                    order_intents,
                    financial_postings,
                    news_items,
                    opportunities,
                    journal_events,
                    policy_versions,
                    engine_leases,
                    owner_sessions,
                    oidc_pending,
                    feed_cursors
                RESTART IDENTITY CASCADE
                "#,
            )
            .await?;
        Ok(())
    }

    /// Resets trading/market tables for a fresh real-time tape replay session while preserving
    /// active owner login sessions, OIDC state, policy versions, and exclusive writer leases.
    pub async fn reset_trading_session_for_tape(&self) -> Result<(), StoreError> {
        self.pool
            .execute(
                r#"
                TRUNCATE TABLE
                    voter_ballots,
                    ballot_runs,
                    exposure_reservations,
                    order_intents,
                    financial_postings,
                    news_items,
                    opportunities,
                    journal_events,
                    feed_cursors
                RESTART IDENTITY CASCADE
                "#,
            )
            .await?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Exclusive Writer Leases
    // -------------------------------------------------------------------------

    /// Atomically acquires (or re-acquires for the same holder / expired lease) an exclusive
    /// single-writer lease for `account_key`. Rejects a competing active writer with
    /// `StoreError::LeaseConflict`.
    pub async fn acquire_lease(
        &self,
        account_key: &str,
        holder_id: &str,
        ttl: Duration,
    ) -> Result<EngineLease, StoreError> {
        let ttl_ms = ttl.as_millis().max(1) as i64;
        let row = sqlx::query(
            r#"
            INSERT INTO engine_leases (account_key, holder_id, acquired_at, heartbeat_at, expires_at)
            VALUES ($1, $2, now(), now(), now() + ($3 * interval '1 millisecond'))
            ON CONFLICT (account_key) DO UPDATE
            SET holder_id = EXCLUDED.holder_id,
                acquired_at = CASE
                    WHEN engine_leases.holder_id = EXCLUDED.holder_id THEN engine_leases.acquired_at
                    ELSE now()
                END,
                heartbeat_at = now(),
                expires_at = EXCLUDED.expires_at
            WHERE engine_leases.expires_at <= now()
               OR engine_leases.holder_id = EXCLUDED.holder_id
            RETURNING account_key, holder_id, acquired_at, heartbeat_at, expires_at
            "#,
        )
        .bind(account_key)
        .bind(holder_id)
        .bind(ttl_ms)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(r) = row {
            return Ok(EngineLease {
                account_key: r.try_get("account_key")?,
                holder_id: r.try_get("holder_id")?,
                acquired_at: r.try_get("acquired_at")?,
                heartbeat_at: r.try_get("heartbeat_at")?,
                expires_at: r.try_get("expires_at")?,
            });
        }

        // Another active holder owns the lease; fetch its details for the conflict error.
        let existing = sqlx::query(
            "SELECT holder_id, expires_at FROM engine_leases WHERE account_key = $1",
        )
        .bind(account_key)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(e) = existing {
            return Err(StoreError::LeaseConflict {
                account_key: account_key.to_string(),
                holder_id: e.try_get("holder_id")?,
                expires_at: e.try_get("expires_at")?,
            });
        }

        Err(StoreError::LeaseNotHeld {
            account_key: account_key.to_string(),
            holder_id: holder_id.to_string(),
        })
    }

    /// Renews an active lease owned by `holder_id`. Fails with `StoreError::LeaseNotHeld`
    /// if the lease expired or is owned by a different holder.
    pub async fn renew_lease(
        &self,
        account_key: &str,
        holder_id: &str,
        ttl: Duration,
    ) -> Result<EngineLease, StoreError> {
        let ttl_ms = ttl.as_millis().max(1) as i64;
        let row = sqlx::query(
            r#"
            UPDATE engine_leases
            SET heartbeat_at = now(),
                expires_at = now() + ($3 * interval '1 millisecond')
            WHERE account_key = $1
              AND holder_id = $2
              AND expires_at > now()
            RETURNING account_key, holder_id, acquired_at, heartbeat_at, expires_at
            "#,
        )
        .bind(account_key)
        .bind(holder_id)
        .bind(ttl_ms)
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(r) => Ok(EngineLease {
                account_key: r.try_get("account_key")?,
                holder_id: r.try_get("holder_id")?,
                acquired_at: r.try_get("acquired_at")?,
                heartbeat_at: r.try_get("heartbeat_at")?,
                expires_at: r.try_get("expires_at")?,
            }),
            None => Err(StoreError::LeaseNotHeld {
                account_key: account_key.to_string(),
                holder_id: holder_id.to_string(),
            }),
        }
    }

    /// Releases the exclusive lease if currently owned by `holder_id`.
    pub async fn release_lease(
        &self,
        account_key: &str,
        holder_id: &str,
    ) -> Result<bool, StoreError> {
        let res = sqlx::query(
            "DELETE FROM engine_leases WHERE account_key = $1 AND holder_id = $2",
        )
        .bind(account_key)
        .bind(holder_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Returns true if `holder_id` currently holds a non-expired lease for `account_key`.
    pub async fn is_lease_held(
        &self,
        account_key: &str,
        holder_id: &str,
    ) -> Result<bool, StoreError> {
        let held: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM engine_leases
                WHERE account_key = $1
                  AND holder_id = $2
                  AND expires_at > now()
            )
            "#,
        )
        .bind(account_key)
        .bind(holder_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(held)
    }

    // -------------------------------------------------------------------------
    // Versioned Policy Commits
    // -------------------------------------------------------------------------

    /// Fetches the latest committed `PolicyConfig`, if any.
    pub async fn get_latest_policy(&self) -> Result<Option<PolicyConfig>, StoreError> {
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

    /// Fetches a persisted `Opportunity` by ID (writer-side helper for execution recovery).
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

    /// Ensures version 1 default policy exists and returns the latest active `PolicyConfig`.
    pub async fn ensure_default_policy(&self) -> Result<PolicyConfig, StoreError> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT config_json FROM policy_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(val) = existing {
            tx.commit().await?;
            return Ok(serde_json::from_value(val)?);
        }

        let default_policy = PolicyConfig::default();
        let config_json = serde_json::to_value(&default_policy)?;
        sqlx::query(
            r#"
            INSERT INTO policy_versions (version, updated_by, updated_at, config_json, diff_summary)
            VALUES ($1, $2, now(), $3, $4)
            ON CONFLICT (version) DO NOTHING
            "#,
        )
        .bind(default_policy.version as i64)
        .bind(&default_policy.updated_by)
        .bind(&config_json)
        .bind("Initial bootstrap policy")
        .execute(&mut *tx)
        .await?;

        let latest: serde_json::Value = sqlx::query_scalar(
            "SELECT config_json FROM policy_versions ORDER BY version DESC LIMIT 1",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(serde_json::from_value(latest)?)
    }

    /// Atomically commits a new incremented `PolicyConfig` version along with a
    /// `JournalEventPayload::PolicyUpdated` journal record in a single Postgres transaction.
    pub async fn commit_policy(
        &self,
        next_policy: PolicyConfig,
        diff_summary: &str,
        invalidated_proposals: usize,
    ) -> Result<PolicyCommitResult, StoreError> {
        self.commit_policy_inner(None, next_policy, diff_summary, invalidated_proposals)
            .await
    }

    /// Atomically commits a new `PolicyConfig` version only if the current latest version
    /// equals `expected_version` (optimistic CAS).
    pub async fn commit_policy_if_version(
        &self,
        expected_version: u64,
        next_policy: PolicyConfig,
        diff_summary: &str,
        invalidated_proposals: usize,
    ) -> Result<PolicyCommitResult, StoreError> {
        self.commit_policy_inner(
            Some(expected_version),
            next_policy,
            diff_summary,
            invalidated_proposals,
        )
        .await
    }

    async fn commit_policy_inner(
        &self,
        expected_version: Option<u64>,
        mut next_policy: PolicyConfig,
        diff_summary: &str,
        invalidated_proposals: usize,
    ) -> Result<PolicyCommitResult, StoreError> {
        let mut tx = self.pool.begin().await?;
        let latest_opt: Option<i64> = sqlx::query_scalar(
            "SELECT version FROM policy_versions ORDER BY version DESC LIMIT 1 FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?;

        let latest_version = latest_opt.unwrap_or(0) as u64;
        if let Some(expected) = expected_version
            && latest_version != expected
        {
            return Err(StoreError::PolicyVersionConflict {
                expected,
                actual: latest_version,
            });
        }

        let new_version = latest_version + 1;
        next_policy.version = new_version;
        next_policy.updated_utc = Utc::now().to_rfc3339();
        let config_json = serde_json::to_value(&next_policy)?;

        sqlx::query(
            r#"
            INSERT INTO policy_versions (version, updated_by, updated_at, config_json, diff_summary)
            VALUES ($1, $2, now(), $3, $4)
            "#,
        )
        .bind(new_version as i64)
        .bind(&next_policy.updated_by)
        .bind(&config_json)
        .bind(diff_summary)
        .execute(&mut *tx)
        .await?;

        let event = JournalEventPayload::PolicyUpdated {
            version: new_version,
            entries_paused: next_policy.entries_paused,
            invalidated_proposals,
        };
        let journal_seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        tx.commit().await?;

        Ok(PolicyCommitResult {
            policy: next_policy,
            journal_seq,
        })
    }

    // -------------------------------------------------------------------------
    // Idempotent 100-case Synthetic Session Seeding
    // -------------------------------------------------------------------------

    /// Seeds the canonical 100-case synthetic session from `cream-core::fixture` idempotently.
    /// Safe to run repeatedly on startup: existing rows are preserved and no duplicate
    /// ballots, postings, or journal events are created.
    pub async fn seed_synthetic_session(&self) -> Result<SeedReport, StoreError> {
        let session = generate_synthetic_session();
        let mut tx = self.pool.begin().await?;

        // 1. Ensure default policy v1 exists
        let default_policy = PolicyConfig::default();
        let default_policy_json = serde_json::to_value(&default_policy)?;
        sqlx::query(
            r#"
            INSERT INTO policy_versions (version, updated_by, updated_at, config_json, diff_summary)
            VALUES ($1, $2, now(), $3, $4)
            ON CONFLICT (version) DO NOTHING
            "#,
        )
        .bind(default_policy.version as i64)
        .bind(&default_policy.updated_by)
        .bind(&default_policy_json)
        .bind("Initial bootstrap policy")
        .execute(&mut *tx)
        .await?;

        // 2. Opportunities + Ballot Runs + Voter Ballots
        let mut opportunities_inserted = 0usize;
        let mut ballot_runs_inserted = 0usize;

        for opp in &session.opportunities {
            let payload = serde_json::to_value(opp)?;
            let res = sqlx::query(
                r#"
                INSERT INTO opportunities (
                    id, seq_index, symbol, revision, date_iso, detected_et,
                    status, side, catalyst, pnl, payload, updated_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now())
                ON CONFLICT (id) DO NOTHING
                "#,
            )
            .bind(&opp.id)
            .bind(opp.seq_index as i32)
            .bind(&opp.symbol)
            .bind(opp.revision as i32)
            .bind(&opp.date_iso)
            .bind(&opp.detected_et)
            .bind(opportunity_status_str(opp.status))
            .bind(side_str(opp.side))
            .bind(&opp.catalyst)
            .bind(opp.pnl.0)
            .bind(&payload)
            .execute(&mut *tx)
            .await?;

            if res.rows_affected() > 0 {
                opportunities_inserted += 1;
            }

            let run_id = deterministic_ballot_run_id(&opp.id, opp.revision, &opp.packet_digest);
            let tally_json = serde_json::to_value(&opp.tally)?;
            let run_res = sqlx::query(
                r#"
                INSERT INTO ballot_runs (id, opportunity_id, revision, packet_digest, tally_json, created_at)
                VALUES ($1, $2, $3, $4, $5, now())
                ON CONFLICT (id) DO NOTHING
                "#,
            )
            .bind(run_id)
            .bind(&opp.id)
            .bind(opp.revision as i32)
            .bind(&opp.packet_digest)
            .bind(&tally_json)
            .execute(&mut *tx)
            .await?;

            if run_res.rows_affected() > 0 {
                ballot_runs_inserted += 1;
                for ballot in &opp.ballots {
                    insert_voter_ballot_tx(&mut tx, run_id, ballot).await?;
                }
            }
        }

        // 3. News items
        let mut news_inserted = 0usize;
        for item in &session.news {
            let payload = serde_json::to_value(item)?;
            let res = sqlx::query(
                r#"
                INSERT INTO news_items (id, symbol, opportunity_id, published_et, payload)
                VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT (id) DO NOTHING
                "#,
            )
            .bind(&item.id)
            .bind(&item.symbol)
            .bind(&item.opportunity_id)
            .bind(&item.published_et)
            .bind(&payload)
            .execute(&mut *tx)
            .await?;

            if res.rows_affected() > 0 {
                news_inserted += 1;
            }
        }

        // 4. Canonical Financial Postings (idempotent by ref_id)
        let mut postings_inserted = 0usize;
        for posting in &session.postings {
            if insert_posting_tx(&mut tx, posting).await? {
                postings_inserted += 1;
            }
        }

        let already_seeded =
            opportunities_inserted == 0 && news_inserted == 0 && postings_inserted == 0;

        let cursor = if !already_seeded {
            let event = JournalEventPayload::PortfolioUpdated {
                portfolio: Box::new(session.portfolio),
            };
            insert_protocol_journal_tx(&mut tx, &event).await?
        } else {
            sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM journal_events")
                .fetch_one(&mut *tx)
                .await?
        };

        tx.commit().await?;

        Ok(SeedReport {
            opportunities_inserted,
            news_inserted,
            postings_inserted,
            ballot_runs_inserted,
            already_seeded,
            cursor,
        })
    }

    // -------------------------------------------------------------------------
    // Opportunities, News, Ballots & Journal Events
    // -------------------------------------------------------------------------

    /// Atomically upserts an `Opportunity` and appends `JournalEventPayload::OpportunityUpsert`.
    pub async fn upsert_opportunity(&self, opp: &Opportunity) -> Result<i64, StoreError> {
        let mut tx = self.pool.begin().await?;
        upsert_opportunity_tx(&mut tx, opp).await?;
        let event = JournalEventPayload::OpportunityUpsert {
            opportunity: Box::new(opp.clone()),
        };
        let seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// Atomically persists an `Opportunity`, its `ballot_runs` + `voter_ballots`, and a
    /// `JournalEventPayload::OpportunityUpsert` journal entry.
    pub async fn upsert_opportunity_with_ballots(
        &self,
        opp: &Opportunity,
        run_id: Uuid,
    ) -> Result<i64, StoreError> {
        let mut tx = self.pool.begin().await?;
        upsert_opportunity_tx(&mut tx, opp).await?;
        insert_ballot_run_tx(
            &mut tx,
            run_id,
            &opp.id,
            opp.revision,
            &opp.packet_digest,
            &opp.tally,
            &opp.ballots,
        )
        .await?;
        let event = JournalEventPayload::OpportunityUpsert {
            opportunity: Box::new(opp.clone()),
        };
        let seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// Idempotently inserts a `NewsItem`. Appends `JournalEventPayload::NewsPublished` only if
    /// the row was newly inserted.
    pub async fn insert_news_item(&self, item: &NewsItem) -> Result<Option<i64>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let payload = serde_json::to_value(item)?;
        let res = sqlx::query(
            r#"
            INSERT INTO news_items (id, symbol, opportunity_id, published_et, payload)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(&item.id)
        .bind(&item.symbol)
        .bind(&item.opportunity_id)
        .bind(&item.published_et)
        .bind(&payload)
        .execute(&mut *tx)
        .await?;

        let seq = if res.rows_affected() > 0 {
            let event = JournalEventPayload::NewsPublished { item: item.clone() };
            Some(insert_protocol_journal_tx(&mut tx, &event).await?)
        } else {
            None
        };

        tx.commit().await?;
        Ok(seq)
    }

    /// Persists an audited `ballot_runs` row and all its `voter_ballots` in a single transaction.
    pub async fn record_ballot_run(
        &self,
        opportunity_id: &str,
        revision: u32,
        packet_digest: &str,
        tally: &ConsensusTally,
        ballots: &[VoterBallot],
    ) -> Result<Uuid, StoreError> {
        let run_id = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        insert_ballot_run_tx(
            &mut tx,
            run_id,
            opportunity_id,
            revision,
            packet_digest,
            tally,
            ballots,
        )
        .await?;
        tx.commit().await?;
        Ok(run_id)
    }

    /// Appends a wire-protocol `JournalEventPayload` row to `journal_events`.
    pub async fn append_journal_event(
        &self,
        payload: &JournalEventPayload,
    ) -> Result<JournalRow, StoreError> {
        let kind = journal_payload_kind(payload);
        let value = serde_json::to_value(payload)?;
        let row = sqlx::query(
            r#"
            INSERT INTO journal_events (kind, payload)
            VALUES ($1, $2)
            RETURNING seq, committed_at, kind, payload
            "#,
        )
        .bind(kind)
        .bind(&value)
        .fetch_one(&self.pool)
        .await?;

        Ok(JournalRow {
            seq: row.try_get("seq")?,
            committed_at: row.try_get("committed_at")?,
            kind: row.try_get("kind")?,
            payload: row.try_get("payload")?,
        })
    }

    // -------------------------------------------------------------------------
    // Order Intents + Exposure Reservations + Journal (Atomic Transactions)
    // -------------------------------------------------------------------------

    /// Atomically commits `OrderIntent` + `exposure_reservations` + `journal_events` (plus an
    /// optional `Opportunity` upsert) in a SINGLE Postgres transaction BEFORE any broker call.
    ///
    /// If `client_order_id` already exists in `order_intents`, no duplicate row or reservation is
    /// created and `OrderIntentCommitResult::AlreadyExists` is returned with the persisted intent.
    pub async fn commit_order_intent(
        &self,
        intent: &OrderIntent,
        reserved_notional: Money,
        opportunity_update: Option<&Opportunity>,
    ) -> Result<OrderIntentCommitResult, StoreError> {
        let mut tx = self.pool.begin().await?;
        let payload = serde_json::to_value(intent)?;

        let inserted: Option<String> = sqlx::query_scalar(
            r#"
            INSERT INTO order_intents (
                client_order_id, broker_order_id, opportunity_id, revision, policy_version,
                symbol, side, requested_qty, filled_qty, limit_price, stop_price,
                status, payload, created_at, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, now(), now())
            ON CONFLICT (client_order_id) DO NOTHING
            RETURNING client_order_id
            "#,
        )
        .bind(&intent.client_order_id)
        .bind(&intent.broker_order_id)
        .bind(&intent.opportunity_id)
        .bind(intent.revision as i32)
        .bind(intent.policy_version as i64)
        .bind(&intent.symbol)
        .bind(side_str(intent.side))
        .bind(intent.requested_qty)
        .bind(intent.filled_qty)
        .bind(intent.limit_price.0)
        .bind(intent.stop_price.0)
        .bind(order_status_str(intent.status))
        .bind(&payload)
        .fetch_optional(&mut *tx)
        .await?;

        if inserted.is_none() {
            let existing_val: serde_json::Value = sqlx::query_scalar(
                "SELECT payload FROM order_intents WHERE client_order_id = $1",
            )
            .bind(&intent.client_order_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            let existing: OrderIntent = serde_json::from_value(existing_val)?;
            return Ok(OrderIntentCommitResult::AlreadyExists { existing });
        }

        sqlx::query(
            r#"
            INSERT INTO exposure_reservations (
                client_order_id, opportunity_id, symbol, reserved_notional, released_at, created_at
            )
            VALUES ($1, $2, $3, $4, NULL, now())
            "#,
        )
        .bind(&intent.client_order_id)
        .bind(&intent.opportunity_id)
        .bind(&intent.symbol)
        .bind(reserved_notional.round_cents().0)
        .execute(&mut *tx)
        .await?;

        let audit_payload = json!({
            "kind": "order_intent_committed",
            "client_order_id": intent.client_order_id,
            "opportunity_id": intent.opportunity_id,
            "revision": intent.revision,
            "symbol": intent.symbol,
            "reserved_notional": reserved_notional.round_cents(),
            "intent": intent,
        });
        let mut journal_seq =
            insert_raw_journal_tx(&mut tx, "order_intent_committed", &audit_payload).await?;

        if let Some(opp) = opportunity_update {
            upsert_opportunity_tx(&mut tx, opp).await?;
            let event = JournalEventPayload::OpportunityUpsert {
                opportunity: Box::new(opp.clone()),
            };
            journal_seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        }

        tx.commit().await?;

        Ok(OrderIntentCommitResult::Committed {
            intent: intent.clone(),
            reserved_notional: reserved_notional.round_cents(),
            journal_seq,
        })
    }

    /// Atomically updates an existing `OrderIntent`, adjusts or releases its exposure reservation,
    /// and appends an audit record to `journal_events`.
    pub async fn update_order_intent(
        &self,
        intent: &OrderIntent,
        release_reservation: bool,
        remaining_reserved_notional: Option<Money>,
    ) -> Result<i64, StoreError> {
        let mut tx = self.pool.begin().await?;
        update_order_intent_tx(
            &mut tx,
            intent,
            release_reservation,
            remaining_reserved_notional,
        )
        .await?;

        let audit_payload = json!({
            "kind": "order_intent_updated",
            "client_order_id": intent.client_order_id,
            "status": order_status_str(intent.status),
            "filled_qty": intent.filled_qty,
            "release_reservation": release_reservation,
            "intent": intent,
        });
        let seq = insert_raw_journal_tx(&mut tx, "order_intent_updated", &audit_payload).await?;
        tx.commit().await?;
        Ok(seq)
    }

    /// Loads a single `OrderIntent` by `client_order_id`.
    pub async fn get_order_intent(
        &self,
        client_order_id: &str,
    ) -> Result<Option<OrderIntent>, StoreError> {
        let payload: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM order_intents WHERE client_order_id = $1",
        )
        .bind(client_order_id)
        .fetch_optional(&self.pool)
        .await?;

        match payload {
            Some(v) => Ok(Some(serde_json::from_value(v)?)),
            None => Ok(None),
        }
    }

    /// Lists all unresolved `OrderIntent`s (`PendingCommit`, `Submitted`, `Accepted`,
    /// `PartiallyFilled`, `CancelRequested`, `UnknownNeedsReconcile`) for restart reconciliation.
    pub async fn list_unresolved_order_intents(&self) -> Result<Vec<OrderIntent>, StoreError> {
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            r#"
            SELECT payload
            FROM order_intents
            WHERE status IN (
                'pending_commit',
                'submitted',
                'accepted',
                'partially_filled',
                'cancel_requested',
                'unknown_needs_reconcile'
            )
            ORDER BY created_at ASC, client_order_id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Lists all `OrderIntent`s associated with a specific `opportunity_id`.
    pub async fn list_order_intents_for_opportunity(
        &self,
        opportunity_id: &str,
    ) -> Result<Vec<OrderIntent>, StoreError> {
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            r#"
            SELECT payload
            FROM order_intents
            WHERE opportunity_id = $1
            ORDER BY created_at ASC, client_order_id ASC
            "#,
        )
        .bind(opportunity_id)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    /// Lists active (unreleased) exposure reservations.
    pub async fn list_active_reservations(&self) -> Result<Vec<ExposureReservation>, StoreError> {
        let rows = sqlx::query(
            r#"
            SELECT client_order_id, opportunity_id, symbol, reserved_notional, released_at, created_at
            FROM exposure_reservations
            WHERE released_at IS NULL
            ORDER BY created_at ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let dec: Decimal = r.try_get("reserved_notional")?;
            out.push(ExposureReservation {
                client_order_id: r.try_get("client_order_id")?,
                opportunity_id: r.try_get("opportunity_id")?,
                symbol: r.try_get("symbol")?,
                reserved_notional: Money(dec).round_cents(),
                released_at: r.try_get("released_at")?,
                created_at: r.try_get("created_at")?,
            });
        }
        Ok(out)
    }

    /// Returns total currently reserved notional across all unreleased reservations.
    pub async fn total_reserved_exposure(&self) -> Result<Money, StoreError> {
        let total: Decimal = sqlx::query_scalar(
            r#"
            SELECT COALESCE(SUM(reserved_notional), 0)
            FROM exposure_reservations
            WHERE released_at IS NULL
            "#,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Money(total).round_cents())
    }

    // -------------------------------------------------------------------------
    // Canonical Financial Postings (Idempotent by ref_id)
    // -------------------------------------------------------------------------

    /// Records a canonical `FinancialPosting` idempotently by unique `ref_id`.
    pub async fn record_financial_posting(
        &self,
        posting: &FinancialPosting,
    ) -> Result<PostingRecordResult, StoreError> {
        let mut tx = self.pool.begin().await?;
        let inserted = insert_posting_tx(&mut tx, posting).await?;
        let journal_seq = if inserted {
            let audit = json!({
                "kind": "financial_posting_recorded",
                "event_id": posting.event_id,
                "ref_id": posting.ref_id,
                "opportunity_id": posting.opportunity_id,
                "symbol": posting.symbol,
                "posting": posting,
            });
            Some(insert_raw_journal_tx(&mut tx, "financial_posting_recorded", &audit).await?)
        } else {
            None
        };
        tx.commit().await?;
        Ok(PostingRecordResult {
            inserted,
            journal_seq,
        })
    }

    /// Atomically inserts a canonical fill `FinancialPosting` (idempotent by `ref_id`),
    /// updates its `OrderIntent` + `exposure_reservations`, optionally upserts `Opportunity`
    /// and emits `PortfolioUpdated` into `journal_events` in a single Postgres transaction.
    pub async fn record_fill_and_update_order(
        &self,
        intent: &OrderIntent,
        posting: &FinancialPosting,
        remaining_reserved_notional: Money,
        release_reservation: bool,
        opportunity_update: Option<&Opportunity>,
        portfolio_update: Option<&PortfolioSummary>,
    ) -> Result<FillCommitResult, StoreError> {
        let mut tx = self.pool.begin().await?;
        let posting_inserted = insert_posting_tx(&mut tx, posting).await?;

        update_order_intent_tx(
            &mut tx,
            intent,
            release_reservation,
            Some(remaining_reserved_notional),
        )
        .await?;

        let audit = json!({
            "kind": "order_fill_reconciled",
            "client_order_id": intent.client_order_id,
            "ref_id": posting.ref_id,
            "posting_inserted": posting_inserted,
            "filled_qty": intent.filled_qty,
            "status": order_status_str(intent.status),
        });
        let mut journal_seq =
            insert_raw_journal_tx(&mut tx, "order_fill_reconciled", &audit).await?;

        if let Some(opp) = opportunity_update {
            upsert_opportunity_tx(&mut tx, opp).await?;
            let event = JournalEventPayload::OpportunityUpsert {
                opportunity: Box::new(opp.clone()),
            };
            journal_seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        }

        if let Some(portfolio) = portfolio_update {
            let event = JournalEventPayload::PortfolioUpdated {
                portfolio: Box::new(portfolio.clone()),
            };
            journal_seq = insert_protocol_journal_tx(&mut tx, &event).await?;
        }

        tx.commit().await?;

        Ok(FillCommitResult {
            posting_inserted,
            intent: intent.clone(),
            journal_seq,
        })
    }

    /// Atomically locks the `order_intents` row (`FOR UPDATE`), inserts an `OpeningFill`
    /// `FinancialPosting` idempotently by `ref_id`, recomputes authoritative cumulative
    /// `filled_qty` and weighted `avg_fill_price` from canonical postings in the same
    /// transaction, updates `order_intents` + `exposure_reservations`, and appends a
    /// `journal_events` record.
    pub async fn apply_opening_fill(
        &self,
        client_order_id: &str,
        broker_order_id: Option<&str>,
        posting: &FinancialPosting,
        force_full: bool,
        now_utc_iso: &str,
    ) -> Result<(FillCommitResult, i64), StoreError> {
        let mut tx = self.pool.begin().await?;

        let existing_payload: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM order_intents WHERE client_order_id = $1 FOR UPDATE",
        )
        .bind(client_order_id)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(intent_val) = existing_payload else {
            return Err(StoreError::NotFound(format!(
                "order_intent `{client_order_id}`"
            )));
        };
        let mut intent: OrderIntent = serde_json::from_value(intent_val)?;
        if let Some(bid) = broker_order_id {
            intent.broker_order_id = Some(bid.to_string());
        }

        let posting_inserted = insert_posting_tx(&mut tx, posting).await?;

        let trade_rows = sqlx::query(
            r#"
            SELECT kind, signed_qty, price
            FROM financial_postings
            WHERE trade_id = $1
            ORDER BY posting_seq ASC
            "#,
        )
        .bind(&posting.trade_id)
        .fetch_all(&mut *tx)
        .await?;

        let mut open_abs = 0i64;
        let mut open_notional = Decimal::ZERO;
        let mut net_signed = 0i64;

        for r in trade_rows {
            let kind: String = r.try_get("kind")?;
            let sq: i64 = r.try_get("signed_qty")?;
            let px: Decimal = r.try_get("price")?;
            match kind.as_str() {
                "opening_fill" => {
                    let abs_q = sq.abs();
                    open_abs += abs_q;
                    open_notional += px * Decimal::from(abs_q);
                    net_signed += sq;
                }
                "closing_fill" => {
                    net_signed += sq;
                }
                _ => {}
            }
        }

        intent.filled_qty = open_abs;
        intent.avg_fill_price = if open_abs > 0 {
            Some(Money::from_decimal(open_notional / Decimal::from(open_abs)))
        } else {
            None
        };
        intent.updated_utc = now_utc_iso.to_string();

        let fully_filled = force_full || intent.filled_qty >= intent.requested_qty;
        intent.status = if fully_filled {
            cream_core::accounting::OrderStatus::Filled
        } else if intent.filled_qty > 0 {
            cream_core::accounting::OrderStatus::PartiallyFilled
        } else {
            intent.status
        };

        let remainder_qty = (intent.requested_qty - intent.filled_qty).max(0);
        let mult = intent.instrument.multiplier();
        let remaining_reserved = if fully_filled {
            Money::ZERO
        } else {
            (intent.limit_price * remainder_qty * mult).round_cents()
        };

        update_order_intent_tx(
            &mut tx,
            &intent,
            fully_filled,
            Some(remaining_reserved),
        )
        .await?;

        let audit = json!({
            "kind": "order_fill_reconciled",
            "client_order_id": intent.client_order_id,
            "ref_id": posting.ref_id,
            "posting_inserted": posting_inserted,
            "filled_qty": intent.filled_qty,
            "status": order_status_str(intent.status),
        });
        let journal_seq =
            insert_raw_journal_tx(&mut tx, "order_fill_reconciled", &audit).await?;

        tx.commit().await?;
        tracing::info!(
            client_order_id = %intent.client_order_id,
            ref_id = %posting.ref_id,
            posting_inserted,
            filled_qty = intent.filled_qty,
            requested_qty = intent.requested_qty,
            "reconciled opening fill atomically"
        );

        Ok((
            FillCommitResult {
                posting_inserted,
                intent,
                journal_seq,
            },
            net_signed,
        ))
    }

    /// Lists canonical `FinancialPosting`s in exact causal `posting_seq` order (writer-side helper
    /// for reconciliation inside single-writer `ExecutionEngine`).
    pub async fn list_postings(
        &self,
        opportunity_id: Option<&str>,
    ) -> Result<Vec<FinancialPosting>, StoreError> {
        let payloads: Vec<serde_json::Value> = match opportunity_id {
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

        payloads
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(StoreError::from))
            .collect()
    }

    // -------------------------------------------------------------------------
    // Owner Sessions & OIDC Pending State
    // -------------------------------------------------------------------------

    /// Persists an authenticated owner session.
    pub async fn create_session(
        &self,
        session_id: &str,
        user: &SessionUser,
        expires_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            INSERT INTO owner_sessions (
                session_id, subject, issuer, email, display_name, auth_method, expires_at, revoked_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, NULL)
            ON CONFLICT (session_id) DO UPDATE
            SET subject = EXCLUDED.subject,
                issuer = EXCLUDED.issuer,
                email = EXCLUDED.email,
                display_name = EXCLUDED.display_name,
                auth_method = EXCLUDED.auth_method,
                expires_at = EXCLUDED.expires_at,
                revoked_at = NULL
            "#,
        )
        .bind(session_id)
        .bind(&user.subject)
        .bind(&user.issuer)
        .bind(&user.email)
        .bind(&user.display_name)
        .bind(&user.auth_method)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Revokes a single owner session immediately.
    pub async fn revoke_session(&self, session_id: &str) -> Result<bool, StoreError> {
        let res = sqlx::query(
            "UPDATE owner_sessions SET revoked_at = now() WHERE session_id = $1 AND revoked_at IS NULL",
        )
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Revokes all active sessions belonging to `subject`.
    pub async fn revoke_all_sessions_for_subject(&self, subject: &str) -> Result<u64, StoreError> {
        let res = sqlx::query(
            "UPDATE owner_sessions SET revoked_at = now() WHERE subject = $1 AND revoked_at IS NULL",
        )
        .bind(subject)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Removes expired or revoked sessions older than `now()`.
    pub async fn prune_expired_sessions(&self) -> Result<u64, StoreError> {
        let res = sqlx::query(
            "DELETE FROM owner_sessions WHERE expires_at <= now() OR revoked_at IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Persists an ephemeral OIDC PKCE + nonce state entry prior to redirect.
    pub async fn save_oidc_pending(&self, pending: &OidcPending) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            INSERT INTO oidc_pending (state, pkce_verifier, nonce, created_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (state) DO UPDATE
            SET pkce_verifier = EXCLUDED.pkce_verifier,
                nonce = EXCLUDED.nonce,
                created_at = EXCLUDED.created_at
            "#,
        )
        .bind(&pending.state)
        .bind(&pending.pkce_verifier)
        .bind(&pending.nonce)
        .bind(pending.created_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Atomically consumes a one-time OIDC pending state entry. Returns `None` if missing
    /// or older than `max_age_seconds`.
    pub async fn consume_oidc_pending(
        &self,
        state: &str,
        max_age_seconds: i64,
    ) -> Result<Option<OidcPending>, StoreError> {
        let row = sqlx::query(
            r#"
            DELETE FROM oidc_pending
            WHERE state = $1
            RETURNING state, pkce_verifier, nonce, created_at
            "#,
        )
        .bind(state)
        .fetch_optional(&self.pool)
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };

        let created_at: DateTime<Utc> = r.try_get("created_at")?;
        if Utc::now() - created_at > ChronoDuration::seconds(max_age_seconds) {
            return Ok(None);
        }

        Ok(Some(OidcPending {
            state: r.try_get("state")?,
            pkce_verifier: r.try_get("pkce_verifier")?,
            nonce: r.try_get("nonce")?,
            created_at,
        }))
    }

    // -------------------------------------------------------------------------
    // Feed Cursors
    // -------------------------------------------------------------------------

    /// Persists the latest durable checkpoint cursor for a named market/news/broker feed.
    pub async fn save_feed_cursor(
        &self,
        feed_name: &str,
        cursor_value: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            INSERT INTO feed_cursors (feed_name, cursor_value, updated_at)
            VALUES ($1, $2, now())
            ON CONFLICT (feed_name) DO UPDATE
            SET cursor_value = EXCLUDED.cursor_value,
                updated_at = now()
            "#,
        )
        .bind(feed_name)
        .bind(cursor_value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetches the persisted cursor value for `feed_name`.
    pub async fn get_feed_cursor(&self, feed_name: &str) -> Result<Option<String>, StoreError> {
        let cursor = sqlx::query_scalar(
            "SELECT cursor_value FROM feed_cursors WHERE feed_name = $1",
        )
        .bind(feed_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(cursor)
    }
}

// -----------------------------------------------------------------------------
// Internal Transactional Helpers
// -----------------------------------------------------------------------------

async fn upsert_opportunity_tx(
    tx: &mut Transaction<'_, Postgres>,
    opp: &Opportunity,
) -> Result<(), StoreError> {
    let payload = serde_json::to_value(opp)?;
    sqlx::query(
        r#"
        INSERT INTO opportunities (
            id, seq_index, symbol, revision, date_iso, detected_et,
            status, side, catalyst, pnl, payload, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now())
        ON CONFLICT (id) DO UPDATE
        SET seq_index = EXCLUDED.seq_index,
            symbol = EXCLUDED.symbol,
            revision = EXCLUDED.revision,
            date_iso = EXCLUDED.date_iso,
            detected_et = EXCLUDED.detected_et,
            status = EXCLUDED.status,
            side = EXCLUDED.side,
            catalyst = EXCLUDED.catalyst,
            pnl = EXCLUDED.pnl,
            payload = EXCLUDED.payload,
            updated_at = now()
        "#,
    )
    .bind(&opp.id)
    .bind(opp.seq_index as i32)
    .bind(&opp.symbol)
    .bind(opp.revision as i32)
    .bind(&opp.date_iso)
    .bind(&opp.detected_et)
    .bind(opportunity_status_str(opp.status))
    .bind(side_str(opp.side))
    .bind(&opp.catalyst)
    .bind(opp.pnl.0)
    .bind(&payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_ballot_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    opportunity_id: &str,
    revision: u32,
    packet_digest: &str,
    tally: &ConsensusTally,
    ballots: &[VoterBallot],
) -> Result<(), StoreError> {
    let tally_json = serde_json::to_value(tally)?;
    let res = sqlx::query(
        r#"
        INSERT INTO ballot_runs (id, opportunity_id, revision, packet_digest, tally_json, created_at)
        VALUES ($1, $2, $3, $4, $5, now())
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(run_id)
    .bind(opportunity_id)
    .bind(revision as i32)
    .bind(packet_digest)
    .bind(&tally_json)
    .execute(&mut **tx)
    .await?;

    if res.rows_affected() > 0 {
        for ballot in ballots {
            insert_voter_ballot_tx(tx, run_id, ballot).await?;
        }
    }
    Ok(())
}

async fn insert_voter_ballot_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    ballot: &VoterBallot,
) -> Result<(), StoreError> {
    let payload = serde_json::to_value(ballot)?;
    sqlx::query(
        r#"
        INSERT INTO voter_ballots (
            run_id, family, model_id, route, vote, counted_at_lock, arrived_after_lock, payload
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(run_id)
    .bind(&ballot.family)
    .bind(&ballot.model_id)
    .bind(&ballot.route)
    .bind(vote_choice_str(ballot.vote))
    .bind(ballot.counted_at_lock)
    .bind(ballot.arrived_after_lock)
    .bind(&payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_posting_tx(
    tx: &mut Transaction<'_, Postgres>,
    posting: &FinancialPosting,
) -> Result<bool, StoreError> {
    let payload = serde_json::to_value(posting)?;
    let res = sqlx::query(
        r#"
        INSERT INTO financial_postings (
            event_id, ref_id, trade_id, opportunity_id, symbol, kind,
            signed_qty, price, fee, cash_delta, linked_ref_id, payload, created_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, clock_timestamp())
        ON CONFLICT (ref_id) DO NOTHING
        "#,
    )
    .bind(&posting.event_id)
    .bind(&posting.ref_id)
    .bind(&posting.trade_id)
    .bind(&posting.opportunity_id)
    .bind(&posting.symbol)
    .bind(posting_kind_str(posting.kind))
    .bind(posting.signed_qty)
    .bind(posting.price.0)
    .bind(posting.fee.0)
    .bind(posting.cash_delta.0)
    .bind(&posting.linked_ref_id)
    .bind(&payload)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() > 0)
}

async fn update_order_intent_tx(
    tx: &mut Transaction<'_, Postgres>,
    intent: &OrderIntent,
    release_reservation: bool,
    remaining_reserved_notional: Option<Money>,
) -> Result<(), StoreError> {
    let payload = serde_json::to_value(intent)?;
    let res = sqlx::query(
        r#"
        UPDATE order_intents
        SET broker_order_id = $2,
            filled_qty = $3,
            status = $4,
            payload = $5,
            updated_at = now()
        WHERE client_order_id = $1
        "#,
    )
    .bind(&intent.client_order_id)
    .bind(&intent.broker_order_id)
    .bind(intent.filled_qty)
    .bind(order_status_str(intent.status))
    .bind(&payload)
    .execute(&mut **tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(StoreError::NotFound(format!(
            "order_intent `{}`",
            intent.client_order_id
        )));
    }

    if release_reservation {
        sqlx::query(
            r#"
            UPDATE exposure_reservations
            SET reserved_notional = 0,
                released_at = COALESCE(released_at, now())
            WHERE client_order_id = $1
            "#,
        )
        .bind(&intent.client_order_id)
        .execute(&mut **tx)
        .await?;
    } else if let Some(remaining) = remaining_reserved_notional {
        sqlx::query(
            r#"
            UPDATE exposure_reservations
            SET reserved_notional = $2
            WHERE client_order_id = $1
              AND released_at IS NULL
            "#,
        )
        .bind(&intent.client_order_id)
        .bind(remaining.round_cents().0)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

async fn insert_protocol_journal_tx(
    tx: &mut Transaction<'_, Postgres>,
    payload: &JournalEventPayload,
) -> Result<i64, StoreError> {
    let kind = journal_payload_kind(payload);
    let value = serde_json::to_value(payload)?;
    insert_raw_journal_tx(tx, kind, &value).await
}

async fn insert_raw_journal_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    value: &serde_json::Value,
) -> Result<i64, StoreError> {
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO journal_events (kind, payload) VALUES ($1, $2) RETURNING seq",
    )
    .bind(kind)
    .bind(value)
    .fetch_one(&mut **tx)
    .await?;
    Ok(seq)
}
