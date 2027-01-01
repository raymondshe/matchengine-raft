-- A ledger with this policy accepts only the matching paired observation.
CREATE TABLE dual_policy(
 id INTEGER PRIMARY KEY CHECK(id=1),
 source TEXT NOT NULL CHECK(source='bitget-mexc-usdt-v1'),
 environment TEXT NOT NULL CHECK(environment IN ('platform','c2c-sandbox')),
 bound_ms INTEGER NOT NULL CHECK(bound_ms>0)
) STRICT;
CREATE TABLE dual_quotes(
 symbol TEXT NOT NULL CHECK(symbol IN ('BTC','ETH','SOL','BNB')),
 observed_ms INTEGER NOT NULL, received_ms INTEGER NOT NULL,
 bg_ms INTEGER NOT NULL, bg_mark TEXT NOT NULL, bg_index TEXT NOT NULL,
 mx_ms INTEGER NOT NULL, mx_mark TEXT NOT NULL, mx_index TEXT NOT NULL,
 mark_atoms INTEGER NOT NULL CHECK(mark_atoms>0),index_atoms INTEGER NOT NULL CHECK(index_atoms>0),
 CHECK(observed_ms=MAX(bg_ms,mx_ms) AND ABS(bg_ms-mx_ms)<=5000
 AND received_ms>=observed_ms AND received_ms-MIN(bg_ms,mx_ms)<=15000),
 PRIMARY KEY(symbol,observed_ms),
 FOREIGN KEY(symbol,observed_ms) REFERENCES perp_reference_quotes(symbol,observed_ms) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID, STRICT;
CREATE TRIGGER dual_keep_policy BEFORE DELETE ON dual_policy BEGIN SELECT RAISE(ABORT,'fixed pricing policy'); END;
CREATE TRIGGER dual_lock_policy BEFORE UPDATE ON dual_policy BEGIN SELECT RAISE(ABORT,'fixed pricing policy'); END;
CREATE TRIGGER dual_bind_once BEFORE INSERT ON dual_policy WHEN EXISTS(SELECT 1 FROM dual_policy)
 BEGIN SELECT RAISE(ABORT,'fixed pricing policy'); END;
CREATE TRIGGER dual_keep_quote BEFORE DELETE ON dual_quotes BEGIN SELECT RAISE(ABORT,'fixed price inputs'); END;
CREATE TRIGGER dual_lock_quote BEFORE UPDATE ON dual_quotes BEGIN SELECT RAISE(ABORT,'fixed price inputs'); END;
CREATE TRIGGER dual_chronology BEFORE INSERT ON dual_quotes
 WHEN NOT EXISTS(SELECT 1 FROM dual_policy WHERE id=1 AND bound_ms<=NEW.received_ms)
 OR EXISTS(SELECT 1 FROM (SELECT bg_ms,mx_ms FROM dual_quotes WHERE symbol=NEW.symbol ORDER BY observed_ms DESC LIMIT 1)
    WHERE bg_ms>=NEW.bg_ms OR mx_ms>=NEW.mx_ms)
 BEGIN SELECT RAISE(ABORT,'a reference cannot be reused'); END;
CREATE TRIGGER dual_require BEFORE INSERT ON perp_reference_quotes
 WHEN NOT EXISTS(SELECT 1 FROM dual_quotes q WHERE q.symbol=NEW.symbol AND q.observed_ms=NEW.observed_ms
 AND q.received_ms=NEW.received_ms AND q.mark_atoms=NEW.mark_price AND q.index_atoms=NEW.index_price)
 BEGIN SELECT RAISE(ABORT,'expected a dual price receipt'); END;
CREATE TRIGGER dual_lock_mark BEFORE UPDATE ON mark_samples
 WHEN EXISTS(SELECT 1 FROM dual_quotes WHERE symbol=OLD.symbol AND observed_ms=OLD.observed_ms)
 BEGIN SELECT RAISE(ABORT,'fixed accepted dual mark'); END;
CREATE TRIGGER dual_keep_mark BEFORE DELETE ON mark_samples
 WHEN EXISTS(SELECT 1 FROM dual_quotes WHERE symbol=OLD.symbol AND observed_ms=OLD.observed_ms)
 BEGIN SELECT RAISE(ABORT,'preserve accepted dual mark'); END;
