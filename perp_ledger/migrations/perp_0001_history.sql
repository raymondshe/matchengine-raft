-- PostgreSQL history projection for the perp ledger.
--
-- Separate schema/release train from the spot ledger: every table is prefixed
-- `perp_` and uses its own migration table. The ledger's Raft log/state is
-- authoritative; these rows are append-only/upsert history for the BFF
-- order/trade/income endpoints.

CREATE TABLE IF NOT EXISTS perp_schema_migrations (
    version text PRIMARY KEY,
    applied_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS perp_ledger_journal (
    stream text NOT NULL,
    ledger_seq bigint NOT NULL CHECK (ledger_seq > 0),
    entry_no integer NOT NULL DEFAULT 0 CHECK (entry_no >= 0),
    payload_hash bytea NOT NULL CHECK (octet_length(payload_hash) = 32),
    committed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (stream, ledger_seq, entry_no)
);

CREATE TABLE IF NOT EXISTS perp_ledger_entries (
    stream text NOT NULL,
    ledger_seq bigint NOT NULL,
    entry_no integer NOT NULL DEFAULT 0,
    ok boolean NOT NULL,
    command_payload bytea NOT NULL,
    response_payload bytea NOT NULL,
    PRIMARY KEY (stream, ledger_seq, entry_no),
    CONSTRAINT perp_ledger_entries_journal_fk
        FOREIGN KEY (stream, ledger_seq, entry_no)
        REFERENCES perp_ledger_journal (stream, ledger_seq, entry_no)
        ON DELETE RESTRICT
);

CREATE TABLE IF NOT EXISTS perp_projector_checkpoint (
    stream text PRIMARY KEY,
    projected_seq bigint NOT NULL DEFAULT 0 CHECK (projected_seq >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS perp_order_history (
    stream text NOT NULL,
    order_id numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    instrument_id numeric(39, 0) NOT NULL,
    client_key numeric(39, 0) NOT NULL,
    side smallint NOT NULL CHECK (side IN (0, 1)),
    price numeric(39, 18) NOT NULL,
    volume numeric(39, 18) NOT NULL,
    filled_volume numeric(39, 18) NOT NULL,
    state text NOT NULL,
    cancel_pending boolean NOT NULL,
    pending_amend boolean NOT NULL,
    engine_id numeric(39, 0),
    engine_sequence numeric(39, 0),
    client_order_id text,
    engine_timestamp bigint NOT NULL,
    order_kind smallint NOT NULL CHECK (order_kind IN (0, 1)),
    post_only boolean NOT NULL,
    time_in_force text NOT NULL,
    stop_price numeric(39, 18) NOT NULL,
    display_volume numeric(39, 18) NOT NULL,
    volume_unit smallint NOT NULL CHECK (volume_unit IN (0, 1)),
    requested_volume numeric(39, 18) NOT NULL,
    leverage integer NOT NULL,
    reduce_only boolean NOT NULL,
    created_seq bigint NOT NULL,
    updated_seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, order_id)
);

CREATE INDEX perp_order_history_user_created_idx
    ON perp_order_history (stream, instrument_id, user_id, created_seq DESC, order_id DESC);

CREATE INDEX perp_order_history_user_sequence_idx
    ON perp_order_history (stream, instrument_id, user_id, engine_sequence);

CREATE TABLE IF NOT EXISTS perp_fills (
    stream text NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    engine_id numeric(39, 0) NOT NULL,
    log_index numeric(39, 0) NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    order_id numeric(39, 0) NOT NULL,
    order_sequence numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    instrument_id numeric(39, 0) NOT NULL,
    client_order_id text,
    side smallint NOT NULL CHECK (side IN (0, 1)),
    is_maker boolean NOT NULL,
    price numeric(39, 18) NOT NULL,
    volume numeric(39, 18) NOT NULL,
    notional numeric(39, 18) NOT NULL,
    fee numeric(39, 18) NOT NULL,
    fee_asset bigint NOT NULL,
    realized_pnl numeric(39, 18) NOT NULL,
    time_ms bigint NOT NULL,
    trade_id numeric(39, 0) NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, target_id, engine_id, log_index, ordinal, order_id)
);

CREATE INDEX perp_fills_user_time_idx
    ON perp_fills (stream, instrument_id, user_id, time_ms DESC, trade_id DESC, order_sequence DESC);

CREATE INDEX perp_fills_user_event_idx
    ON perp_fills (stream, instrument_id, user_id, target_id, engine_id, log_index, ordinal);

CREATE INDEX perp_fills_order_idx
    ON perp_fills (stream, target_id, order_id);

CREATE TABLE IF NOT EXISTS perp_transfers (
    stream text NOT NULL,
    transfer_id numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    asset_id bigint NOT NULL,
    amount numeric(39, 18) NOT NULL,
    direction text NOT NULL,
    state text NOT NULL,
    reason text NOT NULL,
    created_ms bigint NOT NULL,
    updated_ms bigint NOT NULL,
    updated_seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, transfer_id)
);

CREATE INDEX perp_transfers_user_created_idx
    ON perp_transfers (stream, user_id, created_ms DESC, transfer_id DESC);
