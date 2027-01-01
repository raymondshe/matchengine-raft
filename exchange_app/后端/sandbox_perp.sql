-- Existing spot observations remain historical. A dedicated sandbox has one
-- perpetual reference source for its entire paired mark/index history.
CREATE TABLE sandbox_bitget_quotes(
 symbol TEXT NOT NULL CHECK(symbol IN ('BTC','ETH','SOL','BNB')),
 observed_ms INTEGER NOT NULL, received_ms INTEGER NOT NULL,
 mark_text TEXT NOT NULL, index_text TEXT NOT NULL,
 mark_atoms INTEGER NOT NULL CHECK(mark_atoms>0), index_atoms INTEGER NOT NULL CHECK(index_atoms>0),
 CHECK(received_ms>=observed_ms AND received_ms-observed_ms<=90000),
 PRIMARY KEY(symbol,observed_ms),
 FOREIGN KEY(symbol,observed_ms) REFERENCES perp_reference_quotes(symbol,observed_ms) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE TRIGGER sandbox_keep_bitget BEFORE DELETE ON sandbox_bitget_quotes
 BEGIN SELECT RAISE(ABORT,'preserve contract reference'); END;
CREATE TRIGGER sandbox_lock_bitget BEFORE UPDATE ON sandbox_bitget_quotes
 BEGIN SELECT RAISE(ABORT,'immutable contract reference'); END;
CREATE TRIGGER sandbox_require_bitget BEFORE INSERT ON perp_reference_quotes
 WHEN NOT EXISTS(SELECT 1 FROM sandbox_bitget_quotes b WHERE b.symbol=NEW.symbol
 AND b.observed_ms=NEW.observed_ms AND b.received_ms=NEW.received_ms
 AND b.mark_atoms=NEW.mark_price AND b.index_atoms=NEW.index_price)
 BEGIN SELECT RAISE(ABORT,'sandbox perpetual reference provider mismatch'); END;
