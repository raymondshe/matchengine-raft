-- mark_samples retains the exact mark that each generation of the risk engine accepted.
CREATE TABLE IF NOT EXISTS reference_cutovers(
 symbol TEXT PRIMARY KEY, legacy_ms INTEGER NOT NULL, switched_ms INTEGER NOT NULL
) WITHOUT ROWID;
INSERT OR IGNORE INTO reference_cutovers(symbol,legacy_ms,switched_ms)
 SELECT name,MAX(COALESCE((SELECT MAX(observed_ms) FROM mark_samples WHERE symbol=name),0),
                 COALESCE((SELECT MAX(observed_ms) FROM perp_risk_waiting_marks WHERE symbol=name),0)),
        CAST(unixepoch('subsec')*1000 AS INTEGER)
 FROM (SELECT 'BTC' name UNION ALL SELECT 'ETH' UNION ALL SELECT 'BNB' UNION ALL SELECT 'SOL');

CREATE TABLE IF NOT EXISTS spot_reference_samples(
 symbol TEXT NOT NULL, observed_ms INTEGER NOT NULL, price INTEGER NOT NULL CHECK(price>0),
 PRIMARY KEY(symbol,observed_ms)
) WITHOUT ROWID;
-- Carry the latest genuine spot observation into the spot reader without
-- extending its timestamp or copying the historical series.
INSERT OR IGNORE INTO spot_reference_samples(symbol,observed_ms,price)
 SELECT m.symbol,m.observed_ms,m.price FROM reference_cutovers l JOIN mark_samples m
 ON m.symbol=l.symbol AND m.observed_ms=(SELECT MAX(s.observed_ms) FROM mark_samples s WHERE s.symbol=l.symbol);
CREATE TABLE IF NOT EXISTS perp_reference_quotes(
 symbol TEXT NOT NULL, observed_ms INTEGER NOT NULL, mark_price INTEGER NOT NULL CHECK(mark_price>0),
 index_price INTEGER NOT NULL CHECK(index_price>0), received_ms INTEGER NOT NULL,
 PRIMARY KEY(symbol,observed_ms)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS accepted_perp_quotes AS
 SELECT m.symbol,m.observed_ms,m.price,q.index_price,q.received_ms FROM mark_samples m
 JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms AND q.mark_price=m.price;
CREATE VIEW IF NOT EXISTS perp_index_samples AS
 SELECT q.symbol,q.observed_ms,q.index_price AS price FROM perp_reference_quotes q CROSS JOIN mark_samples m
 WHERE m.symbol=q.symbol AND m.observed_ms=q.observed_ms AND m.price=q.mark_price;
CREATE VIEW IF NOT EXISTS spot_reference_history AS
 SELECT symbol,observed_ms,price FROM spot_reference_samples
 UNION ALL
 SELECT m.symbol,m.observed_ms,m.price FROM reference_cutovers l JOIN mark_samples m
 ON m.symbol=l.symbol AND m.observed_ms<=l.legacy_ms
 WHERE NOT EXISTS(SELECT 1 FROM spot_reference_samples s WHERE s.symbol=m.symbol AND s.observed_ms=m.observed_ms)
 AND NOT EXISTS(SELECT 1 FROM perp_reference_quotes q WHERE q.symbol=m.symbol AND q.observed_ms=m.observed_ms);

CREATE TRIGGER IF NOT EXISTS reference_perp_accept BEFORE INSERT ON mark_samples
WHEN NOT EXISTS(SELECT 1 FROM perp_reference_quotes WHERE symbol=NEW.symbol AND observed_ms=NEW.observed_ms AND mark_price=NEW.price)
 AND NOT EXISTS(SELECT 1 FROM perp_risk_waiting_marks w JOIN reference_cutovers l ON l.symbol=w.symbol
    WHERE w.symbol=NEW.symbol AND w.observed_ms=NEW.observed_ms AND w.price=NEW.price AND w.observed_ms<=l.legacy_ms)
BEGIN SELECT RAISE(ABORT,'perpetual mark requires its paired index observation'); END;
CREATE TRIGGER IF NOT EXISTS reference_perp_enqueue BEFORE INSERT ON perp_risk_waiting_marks
WHEN NOT EXISTS(SELECT 1 FROM perp_reference_quotes WHERE symbol=NEW.symbol AND observed_ms=NEW.observed_ms AND mark_price=NEW.price)
BEGIN SELECT RAISE(ABORT,'queued perpetual mark requires its paired index observation'); END;
CREATE TRIGGER IF NOT EXISTS reference_perp_fixed BEFORE UPDATE ON perp_reference_quotes
BEGIN SELECT RAISE(ABORT,'immutable perpetual reference observation'); END;
CREATE TRIGGER IF NOT EXISTS reference_perp_kept BEFORE DELETE ON perp_reference_quotes
BEGIN SELECT RAISE(ABORT,'immutable perpetual reference observation'); END;
