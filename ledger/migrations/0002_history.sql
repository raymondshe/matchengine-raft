-- Durable BFF order/trade history projection for the spot ledger.
--
-- The current-state tables from 0001 are bounded by the ledger's retention
-- windows. These tables are append-only/upsert history: a retention tombstone
-- deletes the current `ledger_orders` row but never deletes the historical
-- row. Snapshot resync leaves both tables intact and merges the retained
-- snapshot rows into `spot_order_history`.

CREATE TABLE IF NOT EXISTS spot_order_history (
    stream text NOT NULL,
    order_id numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    client_key numeric(39, 0) NOT NULL,
    side smallint NOT NULL CHECK (side IN (0, 1)),
    base_asset bigint NOT NULL,
    quote_asset bigint NOT NULL,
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
    created_seq bigint NOT NULL,
    updated_seq bigint NOT NULL,
    last_seq bigint NOT NULL CHECK (last_seq > 0),
    PRIMARY KEY (stream, order_id)
);

CREATE INDEX spot_order_history_user_created_idx
    ON spot_order_history (stream, target_id, user_id, created_seq DESC, order_id DESC);

CREATE INDEX spot_order_history_user_sequence_idx
    ON spot_order_history (stream, target_id, user_id, engine_sequence);

CREATE TABLE IF NOT EXISTS spot_fills (
    stream text NOT NULL,
    target_id numeric(39, 0) NOT NULL,
    engine_id numeric(39, 0) NOT NULL,
    log_index numeric(39, 0) NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    order_id numeric(39, 0) NOT NULL,
    order_sequence numeric(39, 0) NOT NULL,
    user_id numeric(39, 0) NOT NULL,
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

CREATE INDEX spot_fills_user_time_idx
    ON spot_fills (stream, target_id, user_id, time_ms DESC, trade_id DESC, order_sequence DESC);

CREATE INDEX spot_fills_order_idx
    ON spot_fills (stream, target_id, order_id);
