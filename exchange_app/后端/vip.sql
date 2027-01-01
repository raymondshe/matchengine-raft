-- Policy boundaries and eligibility are fixed to match order, never to worker order.
CREATE TABLE IF NOT EXISTS vip_policies(
 seq INTEGER PRIMARY KEY, actor TEXT NOT NULL REFERENCES users, nonce TEXT NOT NULL,
 active INTEGER NOT NULL CHECK(active IN (0,1)), version INTEGER NOT NULL CHECK(version=1),
 after_fill INTEGER NOT NULL CHECK(after_fill>=0), at_ms INTEGER NOT NULL, UNIQUE(actor,nonce)
);
CREATE INDEX IF NOT EXISTS vip_policy_boundary ON vip_policies(after_fill DESC,seq DESC);
CREATE TABLE IF NOT EXISTS vip_entries(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users, policy INTEGER NOT NULL REFERENCES vip_policies,
 fill_seq INTEGER NOT NULL, order_id TEXT NOT NULL REFERENCES orders(id), at_ms INTEGER NOT NULL, volume INTEGER NOT NULL CHECK(volume>0),
 spot_total TEXT NOT NULL, perp_total TEXT NOT NULL, spot_window TEXT NOT NULL, perp_window TEXT NOT NULL,
 xlan INTEGER NOT NULL CHECK(xlan>=0), tier INTEGER NOT NULL CHECK(tier BETWEEN 0 AND 5),
 UNIQUE(fill_seq,order_id), UNIQUE(uid,fill_seq),
 FOREIGN KEY(fill_seq,order_id) REFERENCES trade_fill_fees(fill_seq,order_id) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX IF NOT EXISTS vip_window ON vip_entries(uid,at_ms DESC,fill_seq DESC);
CREATE INDEX IF NOT EXISTS vip_by_user ON vip_entries(uid,seq DESC);
CREATE INDEX IF NOT EXISTS vip_by_order ON vip_entries(order_id,seq DESC);
CREATE TABLE IF NOT EXISTS vip_rebates(
 id TEXT PRIMARY KEY REFERENCES vip_entries(id), asset TEXT NOT NULL CHECK(asset IN('BTC','BNB','SOL','ETH','USDT')),
 basis INTEGER NOT NULL CHECK(basis>0), refund INTEGER NOT NULL CHECK(refund>=0 AND refund<=basis/5),
 at_ms INTEGER NOT NULL, payout INTEGER UNIQUE REFERENCES movements, debit INTEGER UNIQUE REFERENCES movements,
 CHECK((refund=0)=(payout IS NULL) AND (refund=0)=(debit IS NULL))
);
CREATE INDEX IF NOT EXISTS vip_audit ON audit(target,actor) WHERE action='set_vip_program';
CREATE INDEX IF NOT EXISTS vip_xlan_prior ON xlan_settlements(uid,fill_seq DESC);
CREATE TRIGGER IF NOT EXISTS vip_keep_policy BEFORE DELETE ON vip_policies BEGIN SELECT RAISE(ABORT,'retain VIP program'); END;
CREATE TRIGGER IF NOT EXISTS vip_policy_lock BEFORE UPDATE ON vip_policies BEGIN SELECT RAISE(ABORT,'immutable VIP program'); END;
CREATE TRIGGER IF NOT EXISTS vip_keep_entry BEFORE DELETE ON vip_entries BEGIN SELECT RAISE(ABORT,'retain VIP snapshot'); END;
CREATE TRIGGER IF NOT EXISTS vip_entry_lock BEFORE UPDATE ON vip_entries BEGIN SELECT RAISE(ABORT,'immutable VIP snapshot'); END;
CREATE TRIGGER IF NOT EXISTS vip_keep_rebate BEFORE DELETE ON vip_rebates BEGIN SELECT RAISE(ABORT,'retain VIP payment'); END;
CREATE TRIGGER IF NOT EXISTS vip_rebate_lock BEFORE UPDATE ON vip_rebates BEGIN SELECT RAISE(ABORT,'immutable VIP payment'); END;
-- Older matchers cannot omit an enabled benefit, even for BNB-only charges.
CREATE TRIGGER IF NOT EXISTS vip_require_paid BEFORE INSERT ON trade_fill_fees WHEN NEW.paid>0
 AND (SELECT active FROM vip_policies ORDER BY seq DESC LIMIT 1)=1
 AND NOT EXISTS(SELECT 1 FROM vip_entries WHERE fill_seq=NEW.fill_seq AND order_id=NEW.order_id)
 BEGIN SELECT RAISE(ABORT,'missing VIP volume'); END;
CREATE TRIGGER IF NOT EXISTS vip_require_bnb BEFORE INSERT ON bnb_fee_fills WHEN NEW.state='applied'
 AND (SELECT active FROM vip_policies ORDER BY seq DESC LIMIT 1)=1
 AND NOT EXISTS(SELECT 1 FROM vip_entries WHERE fill_seq=NEW.fill_seq AND order_id=NEW.order_id)
 BEGIN SELECT RAISE(ABORT,'missing VIP BNB volume'); END;
CREATE TRIGGER IF NOT EXISTS vip_require_result BEFORE UPDATE OF state ON bnb_fee_fills
 WHEN OLD.state='pending' AND NEW.state<>'pending'
 AND EXISTS(SELECT 1 FROM vip_entries v WHERE v.fill_seq=NEW.fill_seq AND v.order_id=NEW.order_id
 AND NOT EXISTS(SELECT 1 FROM vip_rebates r WHERE r.id=v.id))
 BEGIN SELECT RAISE(ABORT,'missing deferred VIP payment'); END;
