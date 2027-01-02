-- Grid child orders are created inside the ledger's deterministic apply path
-- without reading a wall clock, so their order/fill history timestamps start at
-- 0. The projector stamps future zero timestamps at projection time; this
-- migration backfills existing rows from the journal commit time that first
-- recorded them.
UPDATE spot_fills AS f
SET time_ms = COALESCE(
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM ledger_journal AS j
        WHERE j.stream = f.stream
          AND j.ledger_seq = f.last_seq
          AND j.entry_no = 0
    ),
    (EXTRACT(EPOCH FROM now()) * 1000)::bigint
)
WHERE f.time_ms = 0;

UPDATE spot_order_history AS o
SET engine_timestamp = COALESCE(
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.created_seq
          AND j.entry_no = 0
    ),
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.updated_seq
          AND j.entry_no = 0
    ),
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.last_seq
          AND j.entry_no = 0
    ),
    (EXTRACT(EPOCH FROM now()) * 1000)::bigint
)
WHERE o.engine_timestamp = 0;
