-- Cream initial PostgreSQL 19.0 schema
-- Enforces single active writer lease, immutable policy history, idempotent postings,
-- transactional order intents + exposure reservations + journal cursor, and strict read-only reader grants.

CREATE TABLE IF NOT EXISTS engine_leases (
    account_key TEXT PRIMARY KEY,
    holder_id TEXT NOT NULL,
    acquired_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    heartbeat_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS policy_versions (
    version BIGINT PRIMARY KEY,
    updated_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    config_json JSONB NOT NULL,
    diff_summary TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS opportunities (
    id TEXT PRIMARY KEY,
    seq_index INT NOT NULL,
    symbol TEXT NOT NULL,
    revision INT NOT NULL,
    date_iso TEXT NOT NULL,
    detected_et TEXT NOT NULL,
    status TEXT NOT NULL,
    side TEXT NOT NULL,
    catalyst TEXT NOT NULL,
    pnl NUMERIC NOT NULL DEFAULT 0,
    payload JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_opportunities_seq_index ON opportunities (seq_index);
CREATE INDEX IF NOT EXISTS idx_opportunities_symbol ON opportunities (symbol);
CREATE INDEX IF NOT EXISTS idx_opportunities_status ON opportunities (status);
CREATE INDEX IF NOT EXISTS idx_opportunities_date_iso ON opportunities (date_iso);

CREATE TABLE IF NOT EXISTS news_items (
    id TEXT PRIMARY KEY,
    news_seq BIGSERIAL NOT NULL,
    symbol TEXT NOT NULL,
    opportunity_id TEXT NOT NULL,
    published_et TEXT NOT NULL,
    payload JSONB NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_news_items_symbol ON news_items (symbol);
CREATE INDEX IF NOT EXISTS idx_news_items_opportunity_id ON news_items (opportunity_id);
CREATE INDEX IF NOT EXISTS idx_news_items_seq ON news_items (news_seq);

CREATE TABLE IF NOT EXISTS ballot_runs (
    id UUID PRIMARY KEY,
    opportunity_id TEXT NOT NULL,
    revision INT NOT NULL,
    packet_digest TEXT NOT NULL,
    tally_json JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_ballot_runs_opp_rev ON ballot_runs (opportunity_id, revision);
CREATE INDEX IF NOT EXISTS idx_ballot_runs_digest ON ballot_runs (packet_digest);

CREATE TABLE IF NOT EXISTS voter_ballots (
    id BIGSERIAL PRIMARY KEY,
    run_id UUID NOT NULL REFERENCES ballot_runs(id) ON DELETE CASCADE,
    family TEXT NOT NULL,
    model_id TEXT NOT NULL,
    route TEXT NOT NULL,
    vote TEXT NOT NULL,
    counted_at_lock BOOLEAN NOT NULL DEFAULT FALSE,
    arrived_after_lock BOOLEAN NOT NULL DEFAULT FALSE,
    payload JSONB NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_voter_ballots_run_id ON voter_ballots (run_id);

CREATE TABLE IF NOT EXISTS order_intents (
    client_order_id TEXT PRIMARY KEY,
    broker_order_id TEXT,
    opportunity_id TEXT NOT NULL,
    revision INT NOT NULL,
    policy_version BIGINT NOT NULL,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    requested_qty BIGINT NOT NULL,
    filled_qty BIGINT NOT NULL DEFAULT 0,
    limit_price NUMERIC NOT NULL,
    stop_price NUMERIC NOT NULL,
    status TEXT NOT NULL,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_order_intents_opportunity_id ON order_intents (opportunity_id);
CREATE INDEX IF NOT EXISTS idx_order_intents_status ON order_intents (status);
CREATE INDEX IF NOT EXISTS idx_order_intents_broker_order_id
    ON order_intents (broker_order_id)
    WHERE broker_order_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS exposure_reservations (
    client_order_id TEXT PRIMARY KEY REFERENCES order_intents(client_order_id) ON DELETE CASCADE,
    opportunity_id TEXT NOT NULL,
    symbol TEXT NOT NULL,
    reserved_notional NUMERIC NOT NULL,
    released_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_exposure_reservations_active
    ON exposure_reservations (opportunity_id)
    WHERE released_at IS NULL;

CREATE TABLE IF NOT EXISTS financial_postings (
    event_id TEXT PRIMARY KEY,
    posting_seq BIGSERIAL NOT NULL,
    ref_id TEXT NOT NULL UNIQUE,
    trade_id TEXT NOT NULL,
    opportunity_id TEXT NOT NULL,
    symbol TEXT NOT NULL,
    kind TEXT NOT NULL,
    signed_qty BIGINT NOT NULL,
    price NUMERIC NOT NULL,
    fee NUMERIC NOT NULL DEFAULT 0,
    cash_delta NUMERIC NOT NULL,
    linked_ref_id TEXT,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX IF NOT EXISTS idx_financial_postings_opportunity_id ON financial_postings (opportunity_id);
CREATE INDEX IF NOT EXISTS idx_financial_postings_trade_id ON financial_postings (trade_id);
CREATE INDEX IF NOT EXISTS idx_financial_postings_symbol ON financial_postings (symbol);
CREATE INDEX IF NOT EXISTS idx_financial_postings_seq ON financial_postings (posting_seq);

CREATE TABLE IF NOT EXISTS journal_events (
    seq BIGSERIAL PRIMARY KEY,
    committed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    kind TEXT NOT NULL,
    payload JSONB NOT NULL
);

CREATE TABLE IF NOT EXISTS owner_sessions (
    session_id TEXT PRIMARY KEY,
    subject TEXT NOT NULL,
    issuer TEXT NOT NULL,
    email TEXT NOT NULL,
    display_name TEXT NOT NULL,
    auth_method TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_owner_sessions_expires_at ON owner_sessions (expires_at);

CREATE TABLE IF NOT EXISTS oidc_pending (
    state TEXT PRIMARY KEY,
    pkce_verifier TEXT NOT NULL,
    nonce TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS feed_cursors (
    feed_name TEXT PRIMARY KEY,
    cursor_value TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Strictly grant SELECT-only privileges to cream_reader when the role exists.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'cream_reader') THEN
        GRANT SELECT ON
            engine_leases,
            policy_versions,
            opportunities,
            news_items,
            ballot_runs,
            voter_ballots,
            order_intents,
            exposure_reservations,
            financial_postings,
            journal_events,
            owner_sessions,
            oidc_pending,
            feed_cursors
        TO cream_reader;
        ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO cream_reader;
    END IF;
END $$;
