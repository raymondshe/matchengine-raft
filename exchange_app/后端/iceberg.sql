-- The customer still owns one order and one reservation. Only the visible
-- remainder contributes to depth. A refill gets a tail position at its price.
CREATE TABLE IF NOT EXISTS iceberg_receipts(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL, fingerprint TEXT NOT NULL, symbol TEXT NOT NULL, wallet TEXT NOT NULL,
 side TEXT NOT NULL, price INTEGER NOT NULL, quantity INTEGER NOT NULL, peak INTEGER NOT NULL,
 policy TEXT NOT NULL, created INTEGER NOT NULL, UNIQUE(uid,nonce),
 CHECK(peak>0 AND quantity>peak AND (quantity-1)/peak<10)
);
CREATE INDEX IF NOT EXISTS iceberg_owner ON iceberg_receipts(uid,created);
CREATE TABLE IF NOT EXISTS iceberg_refills(
 seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL REFERENCES orders(id),
 part INTEGER NOT NULL CHECK(part BETWEEN 2 AND 10),
 anchor INTEGER NOT NULL REFERENCES orders(seq), at_ms INTEGER NOT NULL,
 before_qty INTEGER NOT NULL, remaining INTEGER NOT NULL CHECK(remaining>0 AND remaining<before_qty),
 visible INTEGER NOT NULL CHECK(visible BETWEEN 1 AND remaining),
 prevented INTEGER NOT NULL CHECK(prevented>=0),
 fill_seq INTEGER REFERENCES fills(seq), stp_seq INTEGER REFERENCES prevented_matches(seq),
 UNIQUE(order_id,part), UNIQUE(order_id,fill_seq), UNIQUE(order_id,stp_seq),
 CHECK((fill_seq IS NULL)<>(stp_seq IS NULL))
);
CREATE INDEX IF NOT EXISTS iceberg_active ON orders(symbol,side,price) WHERE state='open' AND iceberg_qty>0;
CREATE INDEX IF NOT EXISTS iceberg_all ON orders(seq) WHERE iceberg_qty>0;
CREATE INDEX IF NOT EXISTS iceberg_by_uid ON orders(uid,seq) WHERE iceberg_qty>0;
CREATE TRIGGER IF NOT EXISTS iceberg_qty_fixed BEFORE UPDATE OF iceberg_qty ON orders
 WHEN OLD.iceberg_qty<>NEW.iceberg_qty BEGIN SELECT RAISE(ABORT,'immutable iceberg peak'); END;
CREATE TRIGGER IF NOT EXISTS iceberg_order_fixed BEFORE UPDATE OF price,quantity,uid,symbol,wallet,venue,side ON orders
 WHEN OLD.iceberg_qty>0 BEGIN SELECT RAISE(ABORT,'cancel iceberg before replacing'); END;
CREATE TRIGGER IF NOT EXISTS iceberg_proof_fixed BEFORE UPDATE ON iceberg_receipts
 BEGIN SELECT RAISE(ABORT,'immutable iceberg terms'); END;
CREATE TRIGGER IF NOT EXISTS iceberg_proof_keep BEFORE DELETE ON iceberg_receipts
 BEGIN SELECT RAISE(ABORT,'retain iceberg terms'); END;
CREATE TRIGGER IF NOT EXISTS iceberg_refill_fixed BEFORE UPDATE ON iceberg_refills
 BEGIN SELECT RAISE(ABORT,'immutable iceberg refill'); END;
CREATE TRIGGER IF NOT EXISTS iceberg_refill_keep BEFORE DELETE ON iceberg_refills
 BEGIN SELECT RAISE(ABORT,'retain iceberg refills'); END;
