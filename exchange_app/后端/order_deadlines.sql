CREATE TABLE IF NOT EXISTS order_deadlines(
 order_id TEXT PRIMARY KEY REFERENCES orders(id),
 owner TEXT NOT NULL REFERENCES users(id),
 good_till_ms INTEGER NOT NULL CHECK(typeof(good_till_ms)='integer' AND good_till_ms BETWEEN 1000 AND 253402300798000 AND good_till_ms%1000=0),
 active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
 expired_ms INTEGER, expired_quantity INTEGER, released INTEGER,
 CHECK((expired_ms IS NULL AND expired_quantity IS NULL AND released IS NULL) OR
       (expired_ms IS NOT NULL AND expired_ms>=good_till_ms AND active=0 AND
        expired_quantity IS NOT NULL AND expired_quantity>0 AND released IS NOT NULL AND released>=0))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS order_deadlines_due ON order_deadlines(good_till_ms,order_id) WHERE active=1;
CREATE INDEX IF NOT EXISTS order_deadlines_owner_due ON order_deadlines(owner,good_till_ms,order_id) WHERE active=1;
CREATE INDEX IF NOT EXISTS order_deadline_journal ON movements(ref) WHERE reason='合约限价委托按时到期';
CREATE TRIGGER IF NOT EXISTS order_deadline_closed AFTER UPDATE OF state ON orders
WHEN NEW.venue='perp' AND OLD.state='open' AND NEW.state<>'open' BEGIN
 UPDATE order_deadlines SET active=0 WHERE order_id=NEW.id AND active=1;
END;
CREATE UNIQUE INDEX IF NOT EXISTS spot_deadline_repay ON margin_loan_events(order_id) WHERE source='gtd';
CREATE TABLE IF NOT EXISTS spot_deadline_releases(
 order_id TEXT PRIMARY KEY REFERENCES order_deadlines(order_id),
 movement INTEGER NOT NULL UNIQUE REFERENCES movements(seq),
 borrowed INTEGER NOT NULL CHECK(borrowed>=0),
 repayment TEXT UNIQUE REFERENCES margin_loan_events(reference)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_deadline_journal ON movements(ref) WHERE reason='现货限价委托按时到期';
CREATE TRIGGER IF NOT EXISTS spot_deadline_closed AFTER UPDATE OF state ON orders
WHEN NEW.venue='spot' AND OLD.state='open' AND NEW.state<>'open' BEGIN
 UPDATE order_deadlines SET active=0 WHERE order_id=NEW.id AND active=1;
END;
-- Date-limited orders use the existing resting execution policy. A single immutable
-- deadline follows a perpetual order or spot amendment, including replacement IDs.
CREATE VIEW IF NOT EXISTS deadline_orders AS
 SELECT o.*,d.good_till_ms,d.expired_ms,d.expired_quantity,d.released AS expiry_release
 FROM orders o LEFT JOIN order_deadlines d ON d.order_id=o.id;
