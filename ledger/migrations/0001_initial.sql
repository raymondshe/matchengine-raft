-- PostgreSQL projection schema for the spot ledger (#38a).
--
-- The ledger's Raft log/state is authoritative. This database is an
-- asynchronous, append-only read model. Every money value is exact
-- NUMERIC(39,18) with decimal strings on the wire; no floating point is used.
-- u128 identifiers use NUMERIC(39,0), which covers the full u128 range.
--
-- The projector writes each committed ledger batch, its journal rows and the
-- `projector_checkpoint` row in one transaction. `(stream, ledger_seq,
-- entry_no)` is the idempotency key, and `projector_checkpoint` is the resume
-- point after a crash or leader change.

CREATE TABLE IF NOT EXISTS schema_migrations (
    version text PRIMARY KEY,
    applied_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE ledger_journal (
    stream text NOT NULL,
    ledger_seq bigint NOT NULL CHECK (ledger_seq > 0),
    entry_no integer NOT NULL DEFAULT 0 CHECK (entry_no >= 0),
    payload_hash bytea NOT NULL CHECK (octet_length(payload_hash) = 32),
    committed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (stream, ledger_seq, entry_no)
);

CREATE TABLE ledger_entries (
    stream text NOT NULL,
    ledger_seq bigint NOT NULL,
    entry_no integer NOT NULL DEFAULT 0,
    ok boolean NOT NULL,
    command_payload bytea NOT NULL,
    response_payload bytea NOT NULL,
    PRIMARY KEY (stream, ledger_seq, entry_no),
    CONSTRAINT ledger_entries_journal_fk
        FOREIGN KEY (stream, ledger_seq, entry_no)
        REFERENCES ledger_journal (stream, ledger_seq, entry_no)
        ON DELETE RESTRICT
);

CREATE TABLE account_balances (
    stream text NOT NULL,
    owner_kind smallint NOT NULL,
    owner_user numeric(39, 0) NOT NULL DEFAULT 0,
    strategy_id numeric(39, 0) NOT NULL DEFAULT 0,
    asset_id bigint NOT NULL,
    bucket smallint NOT NULL CHECK (bucket IN (0, 1)),
    balance numeric(39, 18) NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, owner_kind, owner_user, strategy_id, asset_id, bucket)
);

CREATE INDEX account_balances_stream_owner_idx
    ON account_balances (stream, owner_kind, owner_user);

CREATE TABLE holds (
    stream text NOT NULL,
    hold_id numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    asset_id bigint NOT NULL,
    remaining numeric(39, 18) NOT NULL,
    order_id numeric(39, 0),
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, hold_id)
);

CREATE TABLE ledger_orders (
    stream text NOT NULL,
    order_id numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    side smallint NOT NULL CHECK (side IN (0, 1)),
    base_asset bigint NOT NULL,
    quote_asset bigint NOT NULL,
    price numeric(39, 18) NOT NULL,
    volume numeric(39, 18) NOT NULL,
    filled_volume numeric(39, 18) NOT NULL,
    state text NOT NULL,
    cancel_pending boolean NOT NULL,
    engine_id numeric(39, 0),
    engine_sequence numeric(39, 0),
    hold_id numeric(39, 0) NOT NULL,
    hold_asset bigint NOT NULL,
    hold_amount numeric(39, 18) NOT NULL,
    client_order_id text,
    created_seq bigint NOT NULL,
    updated_seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, order_id)
);

CREATE INDEX ledger_orders_stream_target_state_idx
    ON ledger_orders (stream, target_id, state);

CREATE TABLE order_intents (
    stream text NOT NULL,
    order_id numeric(39, 0) NOT NULL,
    client_key numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    side smallint NOT NULL CHECK (side IN (0, 1)),
    base_asset bigint NOT NULL,
    quote_asset bigint NOT NULL,
    placement_price numeric(39, 18) NOT NULL,
    placement_volume numeric(39, 18) NOT NULL,
    placement_hold_amount numeric(39, 18) NOT NULL,
    hold_id numeric(39, 0) NOT NULL,
    hold_asset bigint NOT NULL,
    client_order_id text,
    created_seq bigint NOT NULL,
    updated_seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, order_id)
);

CREATE INDEX order_intents_stream_client_key_idx
    ON order_intents (stream, user_id, target_id, client_key);

CREATE TABLE dispatch_outbox (
    stream text NOT NULL,
    order_id numeric(39, 0) NOT NULL,
    kind smallint NOT NULL CHECK (kind IN (0, 1, 2)),
    state text NOT NULL,
    attempts integer NOT NULL,
    seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, order_id, kind)
);

CREATE INDEX dispatch_outbox_stream_pending_idx
    ON dispatch_outbox (stream, state, seq);

CREATE TABLE projector_checkpoint (
    stream text PRIMARY KEY,
    projected_seq bigint NOT NULL DEFAULT 0 CHECK (projected_seq >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Downstream outbox for asynchronous consumers of the projection. #38a
-- creates the table and checkpoint contract; producers arrive with later
-- slices.
CREATE TABLE outbox (
    id bigserial PRIMARY KEY,
    stream text NOT NULL,
    topic text NOT NULL,
    key text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz
);

CREATE INDEX outbox_pending_idx
    ON outbox (stream, created_at)
    WHERE delivered_at IS NULL;

CREATE TABLE reconciliation_breaks (
    id bigserial PRIMARY KEY,
    stream text NOT NULL,
    detected_seq bigint NOT NULL,
    kind text NOT NULL,
    details jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    resolved_at timestamptz
);

CREATE INDEX reconciliation_breaks_open_idx
    ON reconciliation_breaks (stream, created_at)
    WHERE resolved_at IS NULL;
