-- Both orders and every resulting lot commit together with the customer command.
CREATE TABLE IF NOT EXISTS position_reversals(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL CHECK(symbol IN('BTC','ETH','BNB','SOL')),
 origin TEXT NOT NULL UNIQUE REFERENCES contracts(id), direction TEXT NOT NULL CHECK(direction IN('long','short')),
 quantity INTEGER NOT NULL CHECK(quantity>0), created_ms INTEGER NOT NULL, nonce TEXT NOT NULL,
 close_order TEXT NOT NULL UNIQUE REFERENCES orders(id), open_order TEXT NOT NULL UNIQUE REFERENCES orders(id),
 request TEXT NOT NULL CHECK(json_valid(request)), receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 UNIQUE(uid,nonce), CHECK(close_order<>open_order)
) STRICT;
CREATE TABLE IF NOT EXISTS position_reverse_lots(
 reversal TEXT NOT NULL REFERENCES position_reversals(id), fill_seq INTEGER PRIMARY KEY REFERENCES fills(seq),
 contract TEXT NOT NULL UNIQUE REFERENCES contracts(id), margin INTEGER NOT NULL CHECK(margin>0)
) STRICT;
CREATE INDEX IF NOT EXISTS reversal_lot_parent ON position_reverse_lots(reversal,fill_seq);
CREATE INDEX IF NOT EXISTS reversal_owner ON position_reversals(uid,seq DESC);
CREATE INDEX IF NOT EXISTS reversal_pair ON position_reversals(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS reversal_market ON position_reversals(symbol,seq DESC);
CREATE INDEX IF NOT EXISTS reversal_audit ON audit(target,actor) WHERE action='position_reverse';
CREATE TRIGGER IF NOT EXISTS reversal_keep BEFORE DELETE ON position_reversals BEGIN SELECT RAISE(ABORT,'retain reversal'); END;
CREATE TRIGGER IF NOT EXISTS reversal_fixed BEFORE UPDATE ON position_reversals BEGIN SELECT RAISE(ABORT,'immutable reversal'); END;
CREATE TRIGGER IF NOT EXISTS reversal_lot_keep BEFORE DELETE ON position_reverse_lots BEGIN SELECT RAISE(ABORT,'retain reversal lot'); END;
CREATE TRIGGER IF NOT EXISTS reversal_lot_fixed BEFORE UPDATE ON position_reverse_lots BEGIN SELECT RAISE(ABORT,'immutable reversal lot'); END;
