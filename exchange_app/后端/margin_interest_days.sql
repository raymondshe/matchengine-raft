-- Existing loans retain the only exact point available before this upgrade.
-- Never infer a sub-day accrual boundary from a movement's insertion time.
CREATE TABLE IF NOT EXISTS margin_clock_origin(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), through_event INTEGER NOT NULL CHECK(through_event>=0)
);
CREATE TABLE IF NOT EXISTS margin_interest_clocks(
 event INTEGER PRIMARY KEY REFERENCES margin_loan_events(seq),
 uid TEXT NOT NULL, symbol TEXT NOT NULL, asset TEXT NOT NULL,
 effective INTEGER NOT NULL CHECK(effective>0),
 carry INTEGER NOT NULL CHECK(carry BETWEEN 0 AND 3153599999),
 anchor INTEGER NOT NULL CHECK(anchor IN (0,1))
);
CREATE INDEX IF NOT EXISTS margin_clock_time ON margin_interest_clocks(uid,symbol,asset,effective,event);
CREATE UNIQUE INDEX IF NOT EXISTS margin_clock_anchor ON margin_interest_clocks(uid,symbol,asset) WHERE anchor=1;
INSERT INTO margin_interest_clocks(event,uid,symbol,asset,effective,carry,anchor)
 SELECT e.seq,l.uid,l.symbol,l.asset,l.updated,l.carry,1
 FROM loans l JOIN margin_loan_events e ON e.seq=(SELECT seq FROM margin_loan_events
    WHERE uid=l.uid AND symbol=l.symbol AND asset=l.asset AND seq>0 ORDER BY seq DESC LIMIT 1)
 WHERE NOT EXISTS(SELECT 1 FROM margin_clock_origin);
INSERT OR IGNORE INTO margin_clock_origin VALUES(1,(SELECT coalesce(max(seq),0) FROM margin_loan_events));
CREATE TRIGGER IF NOT EXISTS margin_clock_capture AFTER INSERT ON margin_loan_events BEGIN
 INSERT INTO margin_interest_clocks(event,uid,symbol,asset,effective,carry,anchor)
 SELECT NEW.seq,NEW.uid,NEW.symbol,NEW.asset,updated,carry,0 FROM loans
 WHERE uid=NEW.uid AND symbol=NEW.symbol AND asset=NEW.asset
  AND principal=NEW.principal_after AND interest=NEW.interest_after;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing loan accrual clock') END;
END;
CREATE TRIGGER IF NOT EXISTS margin_clock_keep BEFORE UPDATE ON margin_interest_clocks BEGIN
 SELECT RAISE(ABORT,'immutable loan accrual clock');
END;
CREATE TRIGGER IF NOT EXISTS margin_clock_retain BEFORE DELETE ON margin_interest_clocks BEGIN
 SELECT RAISE(ABORT,'immutable loan accrual clock');
END;
CREATE TRIGGER IF NOT EXISTS margin_clock_origin_keep BEFORE UPDATE ON margin_clock_origin BEGIN
 SELECT RAISE(ABORT,'immutable loan accrual origin');
END;
CREATE TRIGGER IF NOT EXISTS margin_clock_origin_retain BEFORE DELETE ON margin_clock_origin BEGIN
 SELECT RAISE(ABORT,'immutable loan accrual origin');
END;
