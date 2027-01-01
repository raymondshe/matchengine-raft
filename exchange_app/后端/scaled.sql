-- A signed batch owns ordinary limit orders. The matching engine remains
-- authoritative for fill, cancellation, STP and settlement state.
CREATE TABLE IF NOT EXISTS scaled_orders(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL,wallet TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('buy','sell')),
 quantity INTEGER NOT NULL CHECK(quantity>0),parts INTEGER NOT NULL CHECK(parts BETWEEN 2 AND 20),
 nonce TEXT NOT NULL,request TEXT NOT NULL CHECK(json_valid(request)),created_ms INTEGER NOT NULL,
 UNIQUE(uid,nonce)
);
CREATE INDEX IF NOT EXISTS scaled_owner ON scaled_orders(uid,seq DESC);
CREATE INDEX IF NOT EXISTS scaled_symbol ON scaled_orders(uid,symbol,seq DESC);
CREATE TABLE IF NOT EXISTS scaled_legs(
 batch TEXT NOT NULL REFERENCES scaled_orders(id),level INTEGER NOT NULL CHECK(level BETWEEN 1 AND 20),
 child TEXT NOT NULL UNIQUE REFERENCES orders(id),borrowed INTEGER NOT NULL CHECK(borrowed>=0),
 capacity TEXT NOT NULL CHECK(json_valid(capacity)),PRIMARY KEY(batch,level)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scaled_cancellations(
 batch TEXT PRIMARY KEY REFERENCES scaled_orders(id),uid TEXT NOT NULL REFERENCES users(id),nonce TEXT NOT NULL,
 count INTEGER NOT NULL CHECK(count BETWEEN 1 AND 20),quantity INTEGER NOT NULL CHECK(quantity>0),
 children TEXT NOT NULL CHECK(json_valid(children) AND json_array_length(children)=count),
 created_ms INTEGER NOT NULL,UNIQUE(uid,nonce)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS scaled_status AS
 SELECT b.*,(SELECT COUNT(*) FROM scaled_legs l JOIN orders o ON o.id=l.child WHERE l.batch=b.id AND o.state='open') active,
 (SELECT SUM(o.quantity-o.remaining-o.stp_prevented) FROM scaled_legs l JOIN orders o ON o.id=l.child WHERE l.batch=b.id) filled,
 (SELECT SUM(CASE WHEN o.state='open' THEN o.remaining ELSE 0 END) FROM scaled_legs l JOIN orders o ON o.id=l.child WHERE l.batch=b.id) resting
 FROM scaled_orders b;
CREATE VIEW IF NOT EXISTS scaled_summary AS
 SELECT s.*,CASE WHEN active>0 THEN 'active' WHEN filled=quantity THEN 'filled'
 WHEN filled>0 THEN 'partial' ELSE 'closed' END state FROM scaled_status s;
CREATE TRIGGER IF NOT EXISTS scaled_order_fixed BEFORE UPDATE ON scaled_orders BEGIN SELECT RAISE(ABORT,'scaled order immutable'); END;
CREATE TRIGGER IF NOT EXISTS scaled_order_keep BEFORE DELETE ON scaled_orders BEGIN SELECT RAISE(ABORT,'scaled order retained'); END;
CREATE TRIGGER IF NOT EXISTS scaled_leg_fixed BEFORE UPDATE ON scaled_legs BEGIN SELECT RAISE(ABORT,'scaled leg immutable'); END;
CREATE TRIGGER IF NOT EXISTS scaled_leg_keep BEFORE DELETE ON scaled_legs BEGIN SELECT RAISE(ABORT,'scaled leg retained'); END;
CREATE TRIGGER IF NOT EXISTS scaled_cancel_fixed BEFORE UPDATE ON scaled_cancellations BEGIN SELECT RAISE(ABORT,'scaled cancellation immutable'); END;
CREATE TRIGGER IF NOT EXISTS scaled_cancel_keep BEFORE DELETE ON scaled_cancellations BEGIN SELECT RAISE(ABORT,'scaled cancellation retained'); END;
CREATE TRIGGER IF NOT EXISTS scaled_bind BEFORE INSERT ON scaled_legs
 WHEN NOT EXISTS(SELECT 1 FROM scaled_orders b JOIN orders o ON o.id=NEW.child
   WHERE b.id=NEW.batch AND b.uid=o.uid AND b.symbol=o.symbol AND b.wallet=o.wallet AND b.side=o.side
   AND o.kind='limit' AND NEW.level<=b.parts AND o.amend_count=0
   AND NEW.borrowed=COALESCE((SELECT SUM(amount) FROM margin_loan_events WHERE order_id=NEW.child AND action='borrow'),0))
 BEGIN SELECT RAISE(ABORT,'scaled child mismatch'); END;
CREATE TRIGGER IF NOT EXISTS scaled_no_amend BEFORE UPDATE OF price,quantity,lev,intent,contract_id,wallet,side,uid,amend_count ON orders
 WHEN EXISTS(SELECT 1 FROM scaled_legs WHERE child=OLD.id)
 BEGIN SELECT RAISE(ABORT,'amendment not supported on scaled orders'); END;
CREATE TRIGGER IF NOT EXISTS scaled_cancel_bind BEFORE INSERT ON scaled_cancellations
 WHEN NOT EXISTS(SELECT 1 FROM scaled_status s WHERE s.id=NEW.batch AND s.uid=NEW.uid AND s.active=0 AND s.parts>=NEW.count AND s.created_ms<=NEW.created_ms)
 BEGIN SELECT RAISE(ABORT,'scaled cancellation incomplete'); END;
