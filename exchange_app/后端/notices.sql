-- Only read preferences and positions are persisted. The event itself always
-- comes from a committed movement or a side of a trade, even after recovery.
CREATE TABLE notice_epoch (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), funds INTEGER NOT NULL CHECK(funds>=0),
 trades INTEGER NOT NULL CHECK(trades>=0)
) STRICT;
INSERT INTO notice_epoch VALUES(1,COALESCE((SELECT MAX(seq) FROM movements),0),COALESCE((SELECT MAX(seq) FROM fills),0));
CREATE TABLE notice_state(
 uid TEXT NOT NULL REFERENCES users, lane TEXT NOT NULL CHECK(lane IN ('funds','trades')),
 through_seq INTEGER NOT NULL DEFAULT 0 CHECK(through_seq>=0),
 muted INTEGER NOT NULL DEFAULT 0 CHECK(muted IN(0,1)),
 revision INTEGER NOT NULL CHECK(revision>0), PRIMARY KEY(uid,lane)
) WITHOUT ROWID, STRICT;
CREATE TABLE notice_seen(
 uid TEXT NOT NULL,lane TEXT NOT NULL,seq INTEGER NOT NULL CHECK(seq>0),
 side TEXT NOT NULL CHECK((lane='funds' AND side='') OR (lane='trades' AND side IN ('buy','sell'))),
 PRIMARY KEY(uid,lane,seq,side), FOREIGN KEY(uid,lane) REFERENCES notice_state(uid,lane)
) WITHOUT ROWID, STRICT;
CREATE INDEX notice_cash_owner ON movements(uid,seq DESC) WHERE __CASH__;
CREATE VIEW notice_cash AS SELECT * FROM movements WHERE __CASH__;
CREATE TRIGGER notice_epoch_fixed BEFORE UPDATE ON notice_epoch
 BEGIN SELECT RAISE(ABORT,'fixed notification epoch'); END;
CREATE TRIGGER notice_epoch_keep BEFORE DELETE ON notice_epoch
 BEGIN SELECT RAISE(ABORT,'notification epoch retained'); END;
CREATE TRIGGER notice_state_progress BEFORE UPDATE ON notice_state
 WHEN NEW.uid<>OLD.uid OR NEW.lane<>OLD.lane OR NEW.revision<>OLD.revision+1 OR NEW.through_seq<OLD.through_seq
 BEGIN SELECT RAISE(ABORT,'invalid notification position'); END;
CREATE TRIGGER notice_state_keep BEFORE DELETE ON notice_state
 BEGIN SELECT RAISE(ABORT,'notification position retained'); END;
CREATE TRIGGER notice_state_funds BEFORE UPDATE OF through_seq ON notice_state
 WHEN NEW.lane='funds' AND NEW.through_seq>OLD.through_seq AND NOT EXISTS(
   SELECT 1 FROM notice_cash WHERE uid=NEW.uid AND seq=NEW.through_seq)
 BEGIN SELECT RAISE(ABORT,'unknown movement'); END;
CREATE TRIGGER notice_state_trades BEFORE UPDATE OF through_seq ON notice_state
 WHEN NEW.lane='trades' AND NEW.through_seq>OLD.through_seq AND NOT EXISTS(
   SELECT 1 FROM account_ticks WHERE uid=NEW.uid AND seq=NEW.through_seq)
 BEGIN SELECT RAISE(ABORT,'unknown fill'); END;
CREATE TRIGGER notice_seen_guard BEFORE INSERT ON notice_seen
 WHEN NOT EXISTS (SELECT 1 FROM notice_state s CROSS JOIN notice_epoch e WHERE s.uid=NEW.uid AND s.lane=NEW.lane
    AND NEW.seq>MAX(s.through_seq,CASE NEW.lane WHEN 'funds' THEN e.funds ELSE e.trades END))
 OR (NEW.lane='funds' AND NOT EXISTS(SELECT 1 FROM notice_cash WHERE uid=NEW.uid AND seq=NEW.seq))
 OR (NEW.lane='trades' AND NOT EXISTS(SELECT 1 FROM account_ticks WHERE uid=NEW.uid AND seq=NEW.seq AND side=NEW.side))
 BEGIN SELECT RAISE(ABORT,'invalid notification read'); END;
CREATE TRIGGER notice_seen_fixed BEFORE UPDATE ON notice_seen
 BEGIN SELECT RAISE(ABORT,'immutable notification read'); END;
CREATE TRIGGER notice_seen_cleanup BEFORE DELETE ON notice_seen
 WHEN NOT EXISTS(SELECT 1 FROM notice_state s WHERE s.uid=OLD.uid AND s.lane=OLD.lane AND s.through_seq>=OLD.seq)
 BEGIN SELECT RAISE(ABORT,'unacknowledged notification'); END;
