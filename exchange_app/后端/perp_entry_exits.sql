-- The original order fixes the authorized side, maximum size and fee revision.
CREATE TABLE IF NOT EXISTS perp_entry_exits(
 seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL UNIQUE REFERENCES orders(id),
 uid TEXT NOT NULL REFERENCES users(id), symbol TEXT NOT NULL, is_long INTEGER NOT NULL CHECK(is_long IN (0,1)),
 quantity INTEGER NOT NULL CHECK(quantity>0), working TEXT NOT NULL CHECK(working IN ('mark','contract')),
 reference INTEGER NOT NULL CHECK(reference>0), take_price INTEGER, stop_price INTEGER,
 take_live INTEGER NOT NULL CHECK(take_live IN (0,1)), stop_live INTEGER NOT NULL CHECK(stop_live IN (0,1)),
 fee_revision INTEGER NOT NULL, stp TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'waiting'
 CHECK(state IN ('waiting','armed','triggered','expired','cancelled')),
 first_fill INTEGER REFERENCES fills(seq), reason TEXT NOT NULL DEFAULT '', created_ms INTEGER NOT NULL,
 CHECK(take_price IS NOT NULL OR stop_price IS NOT NULL),
 CHECK(take_live=0 OR take_price IS NOT NULL), CHECK(stop_live=0 OR stop_price IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS entry_exit_owner ON perp_entry_exits(uid,seq DESC);
CREATE INDEX IF NOT EXISTS entry_exit_active ON perp_entry_exits(uid,symbol,is_long) WHERE state='armed';
CREATE INDEX IF NOT EXISTS entry_exit_source ON perp_entry_exits(symbol,working,is_long,take_price) WHERE state='armed' AND take_live=1;
CREATE INDEX IF NOT EXISTS entry_exit_stop ON perp_entry_exits(symbol,working,is_long,stop_price) WHERE state='armed' AND stop_live=1;
CREATE TABLE IF NOT EXISTS perp_entry_attempts(
 seq INTEGER PRIMARY KEY, parent INTEGER NOT NULL REFERENCES perp_entry_exits(seq),
 leg TEXT NOT NULL CHECK(leg IN ('takeProfit','stopLoss')), price INTEGER NOT NULL CHECK(price>0),
 observed_ms INTEGER NOT NULL, fill_seq INTEGER REFERENCES fills(seq), bound INTEGER,
 state TEXT NOT NULL CHECK(state IN ('queued','executing','filled','partial','expired','cancelled')),
 filled INTEGER NOT NULL DEFAULT 0 CHECK(filled>=0), reason TEXT NOT NULL DEFAULT '', UNIQUE(parent,leg)
);
CREATE INDEX IF NOT EXISTS entry_exit_queue ON perp_entry_attempts(seq,parent) WHERE state='queued';
CREATE TABLE IF NOT EXISTS perp_entry_lots(
 seq INTEGER PRIMARY KEY, attempt INTEGER NOT NULL REFERENCES perp_entry_attempts(seq), contract TEXT NOT NULL REFERENCES contracts(id),
 quantity INTEGER NOT NULL CHECK(quantity>=0), child TEXT UNIQUE REFERENCES orders(id), reason TEXT NOT NULL DEFAULT '',
 UNIQUE(attempt,contract)
);
CREATE INDEX IF NOT EXISTS entry_exit_lot ON perp_entry_lots(contract,attempt) WHERE child IS NULL AND quantity>0;
CREATE TABLE IF NOT EXISTS perp_entry_rechecks(
 uid TEXT NOT NULL, symbol TEXT NOT NULL, is_long INTEGER NOT NULL, PRIMARY KEY(uid,symbol,is_long)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS entry_exit_terms BEFORE UPDATE OF order_id,uid,symbol,is_long,quantity,working,reference,take_price,stop_price,stp,fee_revision,created_ms ON perp_entry_exits
BEGIN SELECT RAISE(ABORT,'immutable entry protection'); END;
CREATE TRIGGER IF NOT EXISTS entry_exit_no_fill AFTER UPDATE OF state ON orders
WHEN OLD.state='open' AND NEW.state IN ('cancelled','expired','expired_in_match') AND NEW.venue='perp'
BEGIN
 UPDATE perp_entry_exits SET state='expired',take_live=0,stop_live=0,reason='主单未成交即结束'
 WHERE order_id=NEW.id AND state='waiting';
END;
CREATE TRIGGER IF NOT EXISTS entry_exit_restrict AFTER UPDATE OF frozen,banned ON users
WHEN NEW.frozen<>0 OR NEW.banned<>0 BEGIN
 UPDATE perp_entry_exits SET state='cancelled',take_live=0,stop_live=0,reason='账户资金操作受限' WHERE uid=NEW.id AND state IN ('waiting','armed');
END;
CREATE TRIGGER IF NOT EXISTS entry_exit_retire AFTER UPDATE OF state ON perp_entry_exits
WHEN NEW.state IN ('cancelled','expired','triggered') BEGIN
 UPDATE perp_entry_attempts SET state='cancelled',reason='主单保护已结束' WHERE parent=NEW.seq AND state='queued';
END;
CREATE TRIGGER IF NOT EXISTS entry_exit_check_lot AFTER UPDATE OF state ON contracts
WHEN OLD.state='open' AND NEW.state<>'open' BEGIN
 INSERT OR IGNORE INTO perp_entry_rechecks SELECT OLD.buyer,OLD.symbol,1 WHERE EXISTS(SELECT 1 FROM perp_entry_exits WHERE uid=OLD.buyer AND symbol=OLD.symbol AND is_long=1 AND state='armed');
 INSERT OR IGNORE INTO perp_entry_rechecks SELECT OLD.seller,OLD.symbol,0 WHERE EXISTS(SELECT 1 FROM perp_entry_exits WHERE uid=OLD.seller AND symbol=OLD.symbol AND is_long=0 AND state='armed');
END;
CREATE TRIGGER IF NOT EXISTS entry_exit_activate AFTER INSERT ON fills WHEN NEW.venue='perp' BEGIN
 UPDATE perp_entry_exits SET first_fill=NEW.seq,state='armed' WHERE order_id IN (NEW.buy,NEW.sell) AND state='waiting';
 INSERT OR IGNORE INTO perp_entry_rechecks SELECT uid,symbol,is_long FROM perp_entry_exits WHERE order_id IN (NEW.buy,NEW.sell) AND first_fill=NEW.seq;
END;
CREATE INDEX IF NOT EXISTS entry_exit_first ON perp_entry_exits(first_fill) WHERE first_fill IS NOT NULL;
CREATE INDEX IF NOT EXISTS entry_exit_market ON perp_entry_exits(symbol,seq) WHERE state='armed';
CREATE TRIGGER IF NOT EXISTS position_entry_exit_changed AFTER UPDATE OF state,take_live,stop_live ON perp_entry_exits
WHEN (NEW.state,NEW.take_live,NEW.stop_live)<>(OLD.state,OLD.take_live,OLD.stop_live)
BEGIN INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol); END;
CREATE INDEX IF NOT EXISTS entry_exit_receipt ON commands(uid,json_extract(result,'$.entryExit.id')) WHERE json_type(result,'$.entryExit')='object';
