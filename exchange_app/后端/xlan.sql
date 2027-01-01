-- XLAN is a closed-loop fee credit. No transfer, external asset or pair is registered.
CREATE TABLE IF NOT EXISTS xlan_preferences(
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users(id),
 mode TEXT NOT NULL CHECK(mode IN ('off','earn','auto')),
 after_fill INTEGER NOT NULL CHECK(after_fill>=0), at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS xlan_preferences_account ON xlan_preferences(uid,seq DESC);
CREATE INDEX IF NOT EXISTS xlan_preferences_fill ON xlan_preferences(uid,after_fill DESC,seq DESC);
CREATE INDEX IF NOT EXISTS xlan_preference_audit ON audit(actor,target) WHERE action='set_xlan_mode';
CREATE TABLE IF NOT EXISTS xlan_settlements(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 order_id TEXT NOT NULL, fill_seq INTEGER NOT NULL, preference INTEGER NOT NULL REFERENCES xlan_preferences(seq),
 asset TEXT NOT NULL, paid INTEGER NOT NULL CHECK(paid>0), rate INTEGER NOT NULL CHECK(rate>=0),
 observed_ms INTEGER NOT NULL, at_ms INTEGER NOT NULL,
 before_amount INTEGER NOT NULL CHECK(before_amount>=0 AND before_amount<=10000000000000000),
 delta INTEGER NOT NULL CHECK(delta BETWEEN -before_amount AND 10000000000000000),
 refund INTEGER NOT NULL CHECK(refund BETWEEN 0 AND paid/5),
 status TEXT NOT NULL, issued_after INTEGER NOT NULL CHECK(issued_after BETWEEN 0 AND 10000000000000000),
 burned_after INTEGER NOT NULL CHECK(burned_after BETWEEN 0 AND issued_after),
 token_move INTEGER UNIQUE REFERENCES movements(seq), payout_move INTEGER UNIQUE REFERENCES movements(seq),
 reserve_move INTEGER UNIQUE REFERENCES movements(seq),
 CHECK((status='earned' AND delta>0 AND refund=0) OR (status='spent' AND delta<0 AND refund>0)
  OR (status IN ('bnb','price','dust','cap') AND delta=0 AND refund=0)),
 CHECK((token_move IS NULL)=(delta=0) AND (payout_move IS NULL)=(refund=0) AND (reserve_move IS NULL)=(refund=0)),
 UNIQUE(fill_seq,order_id),
 FOREIGN KEY(fill_seq,order_id) REFERENCES trade_fill_fees(fill_seq,order_id) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX IF NOT EXISTS xlan_by_owner ON xlan_settlements(uid,seq DESC);
CREATE INDEX IF NOT EXISTS xlan_by_order ON xlan_settlements(order_id,seq DESC);
CREATE TRIGGER IF NOT EXISTS xlan_keep_preferences BEFORE DELETE ON xlan_preferences
 BEGIN SELECT RAISE(ABORT,'retain XLAN preference'); END;
CREATE TRIGGER IF NOT EXISTS xlan_lock_preferences BEFORE UPDATE ON xlan_preferences
 BEGIN SELECT RAISE(ABORT,'immutable XLAN preference'); END;
CREATE TRIGGER IF NOT EXISTS xlan_keep_settlements BEFORE DELETE ON xlan_settlements
 BEGIN SELECT RAISE(ABORT,'retain XLAN receipt'); END;
CREATE TRIGGER IF NOT EXISTS xlan_lock_settlements BEFORE UPDATE ON xlan_settlements
 BEGIN SELECT RAISE(ABORT,'immutable XLAN receipt'); END;
