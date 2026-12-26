-- A settlement row connects an actual book fill to one closing side's cash journal.
-- The immutable boundary distinguishes historical executions whose journal ID was never recorded.
CREATE TABLE IF NOT EXISTS perp_close_epoch(singleton INTEGER PRIMARY KEY CHECK(singleton=1),after_fill INTEGER NOT NULL CHECK(after_fill>=0));
CREATE TABLE IF NOT EXISTS perp_close_receipts(
 seq INTEGER PRIMARY KEY, fill_seq INTEGER NOT NULL REFERENCES fills(seq), order_id TEXT NOT NULL REFERENCES orders(id),
 uid TEXT NOT NULL REFERENCES users(id), symbol TEXT NOT NULL, origin TEXT NOT NULL REFERENCES contracts(id),
 settled TEXT NOT NULL REFERENCES contracts(id), journal TEXT NOT NULL, pnl_move INTEGER UNIQUE REFERENCES movements(seq),
 return_move INTEGER UNIQUE REFERENCES movements(seq), UNIQUE(fill_seq,order_id)
);
CREATE INDEX IF NOT EXISTS perp_close_orders ON orders(side,id) WHERE venue='perp' AND intent='close';
CREATE INDEX IF NOT EXISTS perp_close_by_order ON perp_close_receipts(order_id,fill_seq DESC);
CREATE INDEX IF NOT EXISTS perp_close_owner ON perp_close_receipts(uid,seq DESC);
CREATE INDEX IF NOT EXISTS perp_close_owner_symbol ON perp_close_receipts(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS perp_close_lot ON perp_close_receipts(uid,origin,seq DESC);
CREATE INDEX IF NOT EXISTS perp_close_closed ON perp_close_receipts(uid,settled,seq DESC);
CREATE INDEX IF NOT EXISTS perp_close_market ON perp_close_receipts(symbol,seq DESC);
CREATE TRIGGER IF NOT EXISTS perp_close_fixed BEFORE UPDATE ON perp_close_receipts BEGIN SELECT RAISE(ABORT,'immutable close settlement'); END;
CREATE TRIGGER IF NOT EXISTS perp_close_keep BEFORE DELETE ON perp_close_receipts BEGIN SELECT RAISE(ABORT,'retained close settlement'); END;
CREATE TRIGGER IF NOT EXISTS perp_close_epoch_fixed BEFORE UPDATE ON perp_close_epoch BEGIN SELECT RAISE(ABORT,'immutable close boundary'); END;
CREATE TRIGGER IF NOT EXISTS perp_close_epoch_keep BEFORE DELETE ON perp_close_epoch BEGIN SELECT RAISE(ABORT,'retained close boundary'); END;
