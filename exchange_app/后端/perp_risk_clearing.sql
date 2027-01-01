CREATE TABLE IF NOT EXISTS perp_risk_runs (
 seq INTEGER PRIMARY KEY, symbol TEXT NOT NULL, observed_ms INTEGER NOT NULL, mark INTEGER NOT NULL CHECK(mark>0),
 received_ms INTEGER NOT NULL, stage TEXT NOT NULL CHECK(stage IN('positions','conditions','done')), started_ms INTEGER NOT NULL,
 turn_ms INTEGER NOT NULL DEFAULT 0, finished_ms INTEGER, slices INTEGER NOT NULL DEFAULT 0,
 checked_lots INTEGER NOT NULL DEFAULT 0, book_fills INTEGER NOT NULL DEFAULT 0, track_trades INTEGER NOT NULL,
 UNIQUE(symbol,observed_ms), FOREIGN KEY(symbol,observed_ms) REFERENCES mark_samples(symbol,observed_ms)
);
CREATE UNIQUE INDEX IF NOT EXISTS perp_risk_active ON perp_risk_runs(symbol) WHERE stage!='done';
CREATE INDEX IF NOT EXISTS perp_risk_turn ON perp_risk_runs(turn_ms,seq) WHERE stage!='done';
CREATE INDEX IF NOT EXISTS perp_risk_recent ON perp_risk_runs(symbol,seq DESC);
CREATE TABLE IF NOT EXISTS perp_risk_lots (
 seq INTEGER PRIMARY KEY, run INTEGER NOT NULL REFERENCES perp_risk_runs(seq),
 contract TEXT NOT NULL REFERENCES contracts(id), UNIQUE(run,contract)
);
CREATE INDEX IF NOT EXISTS perp_risk_lot_fifo ON perp_risk_lots(run,seq);
CREATE TABLE IF NOT EXISTS perp_risk_events (
 seq INTEGER PRIMARY KEY, run INTEGER NOT NULL REFERENCES perp_risk_runs(seq),
 price INTEGER NOT NULL, observed_ms INTEGER NOT NULL, fill_seq INTEGER REFERENCES fills(seq), advanced INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS perp_risk_event_fifo ON perp_risk_events(run,seq);
CREATE TABLE IF NOT EXISTS perp_risk_waiting_marks (
 symbol TEXT NOT NULL, observed_ms INTEGER NOT NULL, price INTEGER NOT NULL CHECK(price>0),
 received_ms INTEGER NOT NULL, retry_ms INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(symbol,observed_ms)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_risk_waiting_received ON perp_risk_waiting_marks(received_ms,symbol);
CREATE VIEW IF NOT EXISTS perp_busy_markets AS
 SELECT symbol FROM perp_risk_runs WHERE stage!='done'
 UNION ALL SELECT symbol FROM perp_risk_waiting_marks;
-- A forced execution can carry a leg into a new contract, or change a previously
-- healthy residual. Evaluate the resulting lot behind the already-pinned FIFO.
CREATE TRIGGER IF NOT EXISTS perp_risk_changed_lot AFTER INSERT ON position_risk_bounds
WHEN EXISTS(SELECT 1 FROM perp_risk_runs WHERE symbol=NEW.symbol AND stage='positions') BEGIN
 INSERT INTO perp_risk_lots(run,contract)
 SELECT seq,NEW.id FROM perp_risk_runs WHERE symbol=NEW.symbol AND stage='positions'
 ON CONFLICT(run,contract) DO NOTHING;
END;
CREATE TABLE IF NOT EXISTS perp_risk_receipts (
 contract TEXT PRIMARY KEY REFERENCES perp_liquidations(contract),
 run INTEGER NOT NULL REFERENCES perp_risk_runs(seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_risk_receipt_run ON perp_risk_receipts(run,contract);
CREATE TRIGGER IF NOT EXISTS perp_risk_link_receipt AFTER INSERT ON perp_liquidations
WHEN NEW.sample_ms IS NOT NULL BEGIN
 INSERT INTO perp_risk_receipts(contract,run) SELECT NEW.contract,seq FROM perp_risk_runs
 WHERE symbol=NEW.symbol AND stage='positions' AND observed_ms=NEW.sample_ms;
END;
CREATE TABLE IF NOT EXISTS perp_risk_order_returns (
 order_id TEXT PRIMARY KEY REFERENCES perp_liq_cancellations(order_id), run INTEGER NOT NULL REFERENCES perp_risk_runs(seq),
 quantity INTEGER NOT NULL, entry INTEGER NOT NULL, long_margin INTEGER NOT NULL, short_margin INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS perp_risk_link_refund AFTER INSERT ON perp_liq_cancellations BEGIN
 INSERT INTO perp_risk_order_returns(order_id,run,quantity,entry,long_margin,short_margin)
 SELECT NEW.order_id,r.seq,c.quantity,c.entry,c.long_margin,c.short_margin FROM contracts c JOIN perp_risk_runs r
 ON r.symbol=c.symbol AND r.stage='positions' WHERE c.id=NEW.origin AND c.state='open';
END;
