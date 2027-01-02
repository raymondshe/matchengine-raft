-- Deterministic ledger apply paths can record an order/fill without a wall
-- clock, leaving timestamp 0 in history rows. The perp projector stamps future
-- zero timestamps at projection time; this migration backfills existing rows
-- from the journal commit time that recorded them.
UPDATE perp_fills AS f
SET time_ms = COALESCE(
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM perp_ledger_journal AS j
        WHERE j.stream = f.stream
          AND j.ledger_seq = f.last_seq
          AND j.entry_no = 0
    ),
    (EXTRACT(EPOCH FROM now()) * 1000)::bigint
)
WHERE f.time_ms = 0;

UPDATE perp_order_history AS o
SET engine_timestamp = COALESCE(
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM perp_ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.created_seq
          AND j.entry_no = 0
    ),
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM perp_ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.updated_seq
          AND j.entry_no = 0
    ),
    (
        SELECT (EXTRACT(EPOCH FROM j.committed_at) * 1000)::bigint
        FROM perp_ledger_journal AS j
        WHERE j.stream = o.stream
          AND j.ledger_seq = o.last_seq
          AND j.entry_no = 0
    ),
    (EXTRACT(EPOCH FROM now()) * 1000)::bigint
)
WHERE o.engine_timestamp = 0;
