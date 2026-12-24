-- Local borrowing ceilings use half steps. 6 half steps is the historical 3x.
CREATE TABLE margin_limits(
 seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, uid TEXT NOT NULL REFERENCES users,
 symbol TEXT NOT NULL CHECK(symbol IN('BTC','ETH','SOL','BNB')), revision INTEGER NOT NULL CHECK(revision>0),
 factor INTEGER NOT NULL CHECK(factor BETWEEN 2 AND 6), previous INTEGER NOT NULL CHECK(previous BETWEEN 2 AND 6 AND previous<>factor),
 after_move INTEGER NOT NULL CHECK(after_move>=0), changed_ms INTEGER NOT NULL CHECK(changed_ms>0),
 nonce TEXT NOT NULL, UNIQUE(uid,symbol,revision), UNIQUE(uid,nonce),
 FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX margin_limit_timeline ON margin_limits(uid,symbol,after_move DESC,seq DESC);
CREATE TABLE margin_limit_checks(
 seq INTEGER PRIMARY KEY, rule INTEGER NOT NULL REFERENCES margin_limits(seq),
 movement INTEGER UNIQUE NOT NULL REFERENCES movements(seq) DEFERRABLE INITIALLY DEFERRED,
 ref TEXT UNIQUE NOT NULL, asset TEXT NOT NULL, delta INTEGER NOT NULL CHECK(delta<>0),
 mark INTEGER NOT NULL CHECK(mark BETWEEN 0 AND 100000000000000000),
 observed INTEGER NOT NULL, checked_ms INTEGER NOT NULL,
 CHECK((mark=0 AND observed=0 AND delta<0) OR (mark>0 AND observed>0 AND checked_ms-observed BETWEEN 0 AND 90000))
) STRICT;
CREATE INDEX margin_limit_evidence ON margin_limit_checks(rule,seq);
CREATE TABLE margin_limit_debts(
 event INTEGER NOT NULL REFERENCES margin_limit_checks(seq), asset TEXT NOT NULL,
 through_event INTEGER NOT NULL CHECK(through_event>=0), loan_event INTEGER REFERENCES margin_loan_events(seq),
 evaluated INTEGER NOT NULL CHECK(evaluated>0), updated INTEGER NOT NULL CHECK(updated>=0),
 principal INTEGER NOT NULL CHECK(principal>=0), interest INTEGER NOT NULL CHECK(interest>=0),
 carry INTEGER NOT NULL CHECK(carry BETWEEN 0 AND 3153599999), PRIMARY KEY(event,asset)
) STRICT;
CREATE INDEX margin_limit_journal ON movements(uid,wallet,seq)
 WHERE wallet GLOB 'margin:*' AND reason IN('逐仓借款','账户划出');
CREATE TRIGGER ml_new BEFORE INSERT ON margin_limits
 WHEN NEW.after_move<>COALESCE((SELECT max(seq) FROM movements),0)
 OR NEW.revision<>1+COALESCE((SELECT max(revision) FROM margin_limits WHERE uid=NEW.uid AND symbol=NEW.symbol),0)
 OR NEW.previous<>COALESCE((SELECT factor FROM margin_limits WHERE uid=NEW.uid AND symbol=NEW.symbol ORDER BY revision DESC LIMIT 1),6)
 BEGIN SELECT RAISE(ABORT,'stale margin limit'); END;
-- A process predating this feature cannot post a draw or withdrawal under a
-- restricted policy. Check the actual inserted movement, including its rowid.
CREATE TRIGGER ml_enforce AFTER INSERT ON movements
 WHEN NEW.wallet GLOB 'margin:*' AND NEW.reason IN ('逐仓借款','账户划出')
 AND EXISTS (SELECT 1 FROM margin_limits r WHERE r.seq=(SELECT seq FROM margin_limits
     WHERE uid=NEW.uid AND symbol=substr(NEW.wallet,8) ORDER BY revision DESC LIMIT 1)
   AND r.factor<6 AND NOT EXISTS (SELECT 1 FROM margin_limit_checks x
     WHERE x.rule=r.seq AND x.movement=NEW.seq AND x.ref=NEW.ref AND x.delta=NEW.free_delta
     AND NEW.held_delta=0 AND x.asset=NEW.asset AND (x.delta>0)=(NEW.reason='逐仓借款')
     AND (SELECT count(*) FROM margin_limit_debts d WHERE d.event=x.seq)=2))
 BEGIN SELECT RAISE(ABORT,'missing margin leverage check'); END;
CREATE TRIGGER ml_update_0 BEFORE UPDATE ON margin_limits
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
CREATE TRIGGER ml_delete_0 BEFORE DELETE ON margin_limits
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
CREATE TRIGGER ml_update_1 BEFORE UPDATE ON margin_limit_checks
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
CREATE TRIGGER ml_delete_1 BEFORE DELETE ON margin_limit_checks
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
CREATE TRIGGER ml_update_2 BEFORE UPDATE ON margin_limit_debts
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
CREATE TRIGGER ml_delete_2 BEFORE DELETE ON margin_limit_debts
 BEGIN SELECT RAISE(ABORT,'immutable margin leverage record'); END;
