use chrono::{Duration as ChronoDuration, Utc};
use cream_core::accounting::{FinancialPosting, OrderIntent, OrderStatus, PostingKind};
use cream_core::domain::{Instrument, Side};
use cream_core::money::Money;
use cream_core::policy::PolicyConfig;
use cream_core::protocol::{JournalEventPayload, SessionUser};
use cream_store::{
    AdvisoryLockGuard, OidcPending, OrderIntentCommitResult, ReadStore, StoreError, WriteStore,
};
use std::time::Duration;

const WRITER_URL: &str = "postgres://cream:cream_local@127.0.0.1:5432/cream_test";
const READER_URL: &str = "postgres://cream_reader:cream_reader_local@127.0.0.1:5432/cream_test";
const TEST_DB_ADVISORY_LOCK_KEY: i64 = 774_123_456;

/// Holds a PostgreSQL session advisory lock for the lifetime of an integration test so
/// parallel test runners across `cream-store` and `cream-account` never race on shared tables.
struct DbTestGuard {
    _lock: AdvisoryLockGuard,
    writer: WriteStore,
    reader: ReadStore,
}

impl DbTestGuard {
    async fn setup_clean() -> Self {
        let writer = WriteStore::connect(WRITER_URL)
            .await
            .expect("connect WriteStore");
        let lock = writer
            .acquire_advisory_lock(TEST_DB_ADVISORY_LOCK_KEY)
            .await
            .expect("acquire test advisory lock");
        writer.migrate().await.expect("run migrations");
        writer
            .truncate_all_tables_for_tests()
            .await
            .expect("truncate test tables");

        let reader = ReadStore::connect(READER_URL)
            .await
            .expect("connect ReadStore as cream_reader");

        Self {
            _lock: lock,
            writer,
            reader,
        }
    }
}

fn test_owner() -> SessionUser {
    SessionUser {
        subject: "owner-sub-001".into(),
        issuer: "https://accounts.google.com".into(),
        email: "owner@cream.local".into(),
        display_name: "Cream Owner".into(),
        auth_method: "oidc_pkce".into(),
        expires_utc: (Utc::now() + ChronoDuration::hours(8)).to_rfc3339(),
    }
}

#[tokio::test]
async fn migration_and_read_write_separation_enforces_readonly_reader() {
    let g = DbTestGuard::setup_clean().await;

    g.writer.health_check().await.expect("writer healthy");
    g.reader.health_check().await.expect("reader healthy");

    // Ensure writer can seed policy and reader can read it
    let policy = g
        .writer
        .ensure_default_policy()
        .await
        .expect("seed default policy");
    assert_eq!(policy.version, 1);

    let read_policy = g
        .reader
        .get_policy()
        .await
        .expect("reader get_policy")
        .expect("policy exists");
    assert_eq!(read_policy.version, 1);

    // Strictly verify cream_reader CANNOT write to ANY core table
    let write_attempts = [
        "INSERT INTO journal_events (kind, payload) VALUES ('illegal', '{}'::jsonb)",
        "INSERT INTO engine_leases (account_key, holder_id, expires_at) VALUES ('acct', 'rogue', now() + interval '1 minute')",
        "INSERT INTO policy_versions (version, updated_by, config_json, diff_summary) VALUES (99, 'rogue', '{}'::jsonb, 'bad')",
        "INSERT INTO feed_cursors (feed_name, cursor_value) VALUES ('sip', '999')",
        "DELETE FROM policy_versions",
        "UPDATE policy_versions SET diff_summary = 'tampered'",
    ];

    for sql in write_attempts {
        let err = sqlx::query(sql)
            .execute(g.reader.pool())
            .await
            .expect_err(&format!("cream_reader MUST NOT be permitted to run: {sql}"));

        let db_err = err
            .as_database_error()
            .expect("expected Postgres database error");
        assert_eq!(
            db_err.code().as_deref(),
            Some("42501"),
            "expected insufficient_privilege (42501) for `{sql}`, got {:?}",
            db_err
        );
    }
}

#[tokio::test]
async fn exclusive_lease_rejects_second_writer_and_recovers_after_release_or_expiry() {
    let g = DbTestGuard::setup_clean().await;

    // Writer 1 acquires exclusive lease
    let lease1 = g
        .writer
        .acquire_lease("paper-primary", "writer-1", Duration::from_secs(30))
        .await
        .expect("writer-1 acquires lease");
    assert_eq!(lease1.holder_id, "writer-1");
    assert!(
        g.writer
            .is_lease_held("paper-primary", "writer-1")
            .await
            .expect("check lease")
    );
    assert!(
        g.reader
            .has_active_lease("paper-primary")
            .await
            .expect("reader checks active lease")
    );

    // Competing Writer 2 MUST be rejected
    let conflict = g
        .writer
        .acquire_lease("paper-primary", "writer-2", Duration::from_secs(30))
        .await
        .expect_err("writer-2 must be rejected while writer-1 holds active lease");
    match conflict {
        StoreError::LeaseConflict {
            account_key,
            holder_id,
            ..
        } => {
            assert_eq!(account_key, "paper-primary");
            assert_eq!(holder_id, "writer-1");
        }
        other => panic!("expected LeaseConflict, got {other:?}"),
    }

    // Writer 2 cannot renew Writer 1's lease
    let renew_err = g
        .writer
        .renew_lease("paper-primary", "writer-2", Duration::from_secs(30))
        .await
        .expect_err("writer-2 must not renew writer-1 lease");
    assert!(matches!(renew_err, StoreError::LeaseNotHeld { .. }));

    // Writer 1 renews cleanly
    let renewed = g
        .writer
        .renew_lease("paper-primary", "writer-1", Duration::from_secs(60))
        .await
        .expect("writer-1 renews lease");
    assert!(renewed.expires_at >= lease1.expires_at);

    // Writer 2 cannot release Writer 1's lease
    assert!(
        !g.writer
            .release_lease("paper-primary", "writer-2")
            .await
            .expect("release attempt by non-holder")
    );

    // Writer 1 releases -> Writer 2 can acquire
    assert!(
        g.writer
            .release_lease("paper-primary", "writer-1")
            .await
            .expect("writer-1 releases lease")
    );
    let lease2 = g
        .writer
        .acquire_lease("paper-primary", "writer-2", Duration::from_millis(60))
        .await
        .expect("writer-2 acquires after release");
    assert_eq!(lease2.holder_id, "writer-2");

    // After short TTL expires, Writer 3 can safely take over
    tokio::time::sleep(Duration::from_millis(90)).await;
    let lease3 = g
        .writer
        .acquire_lease("paper-primary", "writer-3", Duration::from_secs(30))
        .await
        .expect("writer-3 takes over expired lease");
    assert_eq!(lease3.holder_id, "writer-3");
}

#[tokio::test]
async fn idempotent_seed_consistent_snapshot_and_transactional_journal_cursor() {
    let g = DbTestGuard::setup_clean().await;

    // First seed inserts all 100 opportunities, 100 news items, 100 ballot runs, and postings
    let seed1 = g
        .writer
        .seed_synthetic_session()
        .await
        .expect("first seed");
    assert!(!seed1.already_seeded);
    assert_eq!(seed1.opportunities_inserted, 100);
    assert_eq!(seed1.news_inserted, 100);
    assert_eq!(seed1.ballot_runs_inserted, 100);
    assert!(seed1.postings_inserted > 100);
    assert!(seed1.cursor >= 1);

    // Second seed is a 100% idempotent no-op
    let seed2 = g
        .writer
        .seed_synthetic_session()
        .await
        .expect("second seed");
    assert!(seed2.already_seeded);
    assert_eq!(seed2.opportunities_inserted, 0);
    assert_eq!(seed2.news_inserted, 0);
    assert_eq!(seed2.postings_inserted, 0);
    assert_eq!(seed2.ballot_runs_inserted, 0);
    assert_eq!(seed2.cursor, seed1.cursor);

    // Load transactionally consistent snapshot via ReadStore (cream_reader)
    let snapshot = g
        .reader
        .load_snapshot(test_owner(), None)
        .await
        .expect("load_snapshot");
    assert_eq!(snapshot.cursor, seed1.cursor);
    assert_eq!(snapshot.opportunities.len(), 100);
    assert_eq!(snapshot.news.len(), 100);

    // Verify exact FIFO reconciliation against the real Alpaca 100-company dataset
    let expected = cream_core::fixture::generate_synthetic_session();
    assert_eq!(
        snapshot.portfolio.starting_equity,
        Money::from_cents(1_000_000)
    );
    assert_eq!(snapshot.portfolio.realized_pnl, expected.portfolio.realized_pnl);
    assert_eq!(snapshot.portfolio.unrealized_pnl, expected.portfolio.unrealized_pnl);
    assert_eq!(snapshot.portfolio.net_pnl, expected.portfolio.net_pnl);
    assert_eq!(snapshot.portfolio.equity, expected.portfolio.equity);
    assert!(snapshot.portfolio.reconciled);

    // Verify NVDA-031 lookup & partial-fill postings ordering
    let nvda = g
        .reader
        .get_opportunity("NVDA-031")
        .await
        .expect("get NVDA-031")
        .expect("NVDA-031 present");
    assert_eq!(nvda.revision, 3);
    assert_eq!(nvda.symbol, "NVDA");
    let nvda_postings = g
        .reader
        .list_postings(Some("NVDA-031"))
        .await
        .expect("NVDA postings");
    assert_eq!(nvda_postings.len(), 2);
    assert_eq!(
        nvda_postings[0].signed_qty + nvda_postings[1].signed_qty,
        nvda.signed_qty
    );

    // Commit atomic policy update + opportunity update and stream deltas after snapshot cursor
    let updated_policy = PolicyConfig {
        entries_paused: true,
        updated_by: "owner-cli".into(),
        ..Default::default()
    };
    let policy_commit = g
        .writer
        .commit_policy(updated_policy, "Paused entries via CLI", 2)
        .await
        .expect("commit policy v2");
    assert_eq!(policy_commit.policy.version, 2);
    assert!(policy_commit.journal_seq > snapshot.cursor);

    let mut updated_alyn = nvda.clone();
    updated_alyn.mark_price = Money::from_cents(4220);
    let opp_seq = g
        .writer
        .upsert_opportunity(&updated_alyn)
        .await
        .expect("upsert opportunity");
    assert!(opp_seq > policy_commit.journal_seq);

    let deltas = g
        .reader
        .protocol_events_after_cursor(snapshot.cursor, 50)
        .await
        .expect("events after cursor");
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].0, policy_commit.journal_seq);
    assert!(matches!(
        deltas[0].2,
        JournalEventPayload::PolicyUpdated {
            version: 2,
            entries_paused: true,
            invalidated_proposals: 2
        }
    ));
    assert_eq!(deltas[1].0, opp_seq);
    assert!(matches!(
        deltas[1].2,
        JournalEventPayload::OpportunityUpsert { .. }
    ));
    assert_eq!(
        g.reader.current_cursor().await.expect("current cursor"),
        opp_seq
    );
}

#[tokio::test]
async fn atomic_order_intent_reservation_idempotent_postings_sessions_and_cursors() {
    let g = DbTestGuard::setup_clean().await;

    let now = Utc::now().to_rfc3339();
    let intent = OrderIntent {
        client_order_id: "cream-TEST-001-v1".into(),
        broker_order_id: None,
        opportunity_id: "TEST-001".into(),
        revision: 1,
        policy_version: 1,
        symbol: "ALYN".into(),
        instrument: Instrument::Equity {
            symbol: "ALYN".into(),
        },
        side: Side::LongEquity,
        limit_price: Money::from_cents(4208),
        stop_price: Money::from_cents(4178),
        requested_qty: 10,
        filled_qty: 0,
        avg_fill_price: None,
        status: OrderStatus::PendingCommit,
        created_utc: now.clone(),
        updated_utc: now,
    };

    // First commit succeeds and reserves exposure atomically with journal entry
    let commit1 = g
        .writer
        .commit_order_intent(&intent, Money::from_cents(42080), None)
        .await
        .expect("commit order intent");
    let seq1 = match commit1 {
        OrderIntentCommitResult::Committed {
            reserved_notional,
            journal_seq,
            ..
        } => {
            assert_eq!(reserved_notional, Money::from_cents(42080));
            journal_seq
        }
        OrderIntentCommitResult::AlreadyExists { .. } => panic!("expected fresh commit"),
    };
    assert_eq!(
        g.writer
            .total_reserved_exposure()
            .await
            .expect("reserved exposure"),
        Money::from_cents(42080)
    );

    // Duplicate client_order_id is safely prevented with zero extra reservation
    let commit2 = g
        .writer
        .commit_order_intent(&intent, Money::from_cents(42080), None)
        .await
        .expect("duplicate order intent check");
    assert!(matches!(
        commit2,
        OrderIntentCommitResult::AlreadyExists { .. }
    ));
    assert_eq!(
        g.writer
            .total_reserved_exposure()
            .await
            .expect("reserved exposure unchanged"),
        Money::from_cents(42080)
    );
    assert_eq!(
        g.reader.current_cursor().await.expect("cursor unchanged"),
        seq1
    );

    // Canonical financial posting is strictly idempotent by ref_id
    let posting = FinancialPosting {
        event_id: "EVT-TEST-001-1".into(),
        ref_id: "FILL-TEST-001-1".into(),
        trade_id: "TRD-TEST-001".into(),
        opportunity_id: "TEST-001".into(),
        symbol: "ALYN".into(),
        instrument: Instrument::Equity {
            symbol: "ALYN".into(),
        },
        side: Side::LongEquity,
        kind: PostingKind::OpeningFill,
        signed_qty: 4,
        price: Money::from_cents(4206),
        fee: Money::ZERO,
        cash_delta: Money::from_cents(-16824),
        occurred_et: "10:14:12.604".into(),
        date_iso: "2026-12-18".into(),
        linked_ref_id: Some("cream-TEST-001-v1".into()),
    };
    let rec1 = g
        .writer
        .record_financial_posting(&posting)
        .await
        .expect("record posting first time");
    assert!(rec1.inserted);
    let rec2 = g
        .writer
        .record_financial_posting(&posting)
        .await
        .expect("record posting second time");
    assert!(!rec2.inserted);
    assert_eq!(
        g.reader
            .list_postings(Some("TEST-001"))
            .await
            .expect("list postings")
            .len(),
        1
    );

    // Owner session create -> read -> revoke -> read None
    let user = test_owner();
    g.writer
        .create_session("sess-001", &user, Utc::now() + ChronoDuration::hours(2))
        .await
        .expect("create session");
    let loaded_user = g
        .reader
        .get_session("sess-001")
        .await
        .expect("get session")
        .expect("session active");
    assert_eq!(loaded_user.email, "owner@cream.local");

    assert!(
        g.writer
            .revoke_session("sess-001")
            .await
            .expect("revoke session")
    );
    assert!(
        g.reader
            .get_session("sess-001")
            .await
            .expect("get revoked session")
            .is_none()
    );

    // OIDC pending is single-use
    let pending = OidcPending {
        state: "state-xyz".into(),
        pkce_verifier: "verifier-123".into(),
        nonce: "nonce-456".into(),
        created_at: Utc::now(),
    };
    g.writer
        .save_oidc_pending(&pending)
        .await
        .expect("save oidc_pending");
    let consumed = g
        .writer
        .consume_oidc_pending("state-xyz", 300)
        .await
        .expect("consume oidc_pending")
        .expect("pending found");
    assert_eq!(consumed.nonce, "nonce-456");
    assert!(
        g.writer
            .consume_oidc_pending("state-xyz", 300)
            .await
            .expect("replay consume oidc_pending")
            .is_none()
    );

    // Feed cursors persist and are readable via ReadStore
    g.writer
        .save_feed_cursor("alpaca_sip", "2026-12-18T15:14:12Z#42")
        .await
        .expect("save feed cursor");
    assert_eq!(
        g.reader
            .get_feed_cursor("alpaca_sip")
            .await
            .expect("read feed cursor")
            .as_deref(),
        Some("2026-12-18T15:14:12Z#42")
    );

    // Policy optimistic CAS rejects stale expected version
    let p1 = g.writer.ensure_default_policy().await.expect("ensure v1");
    assert_eq!(p1.version, 1);
    let mut p_next = p1.clone();
    p_next.entries_paused = true;
    let cas_ok = g
        .writer
        .commit_policy_if_version(1, p_next.clone(), "Pause v2", 0)
        .await
        .expect("CAS v1 -> v2");
    assert_eq!(cas_ok.policy.version, 2);

    let cas_err = g
        .writer
        .commit_policy_if_version(1, p_next, "Stale CAS", 0)
        .await
        .expect_err("stale CAS must fail");
    assert!(matches!(
        cas_err,
        StoreError::PolicyVersionConflict {
            expected: 1,
            actual: 2
        }
    ));
}
