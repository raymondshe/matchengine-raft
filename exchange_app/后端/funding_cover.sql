-- One opt-in per owner, symbol and funding cutoff. No funds are reserved.
CREATE TABLE IF NOT EXISTS funding_covers(
 seq INTEGER PRIMARY KEY CHECK(seq>0), id TEXT NOT NULL UNIQUE,
 uid TEXT NOT NULL REFERENCES users(id), symbol TEXT NOT NULL CHECK(symbol IN ('ETH','BTC','SOL','BNB')),
 ends_ms INTEGER NOT NULL CHECK(ends_ms>0 AND ends_ms%28800000=0),
 source TEXT NOT NULL CHECK(source IN('spot','funding')),
 cap INTEGER NOT NULL CHECK(cap BETWEEN 1 AND 100000000000000000),
 keep_free INTEGER NOT NULL CHECK(keep_free BETWEEN 0 AND 100000000000000000),
 generation INTEGER NOT NULL, armed_ms INTEGER NOT NULL CHECK(armed_ms>=ends_ms-28800000 AND armed_ms<ends_ms),
 nonce TEXT NOT NULL, intent TEXT NOT NULL CHECK(json_valid(intent)), UNIQUE(uid,nonce),
 FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX IF NOT EXISTS fc_owner ON funding_covers(uid,seq);
CREATE INDEX IF NOT EXISTS fc_market ON funding_covers(symbol,ends_ms,seq);
CREATE INDEX IF NOT EXISTS fc_owner_market ON funding_covers(uid,symbol,seq);
CREATE TABLE IF NOT EXISTS funding_cover_results(
 cover TEXT PRIMARY KEY REFERENCES funding_covers(id), closed_ms INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('stopped','waived','blocked','device','no_charge','sufficient','empty','partial','covered')),
 period INTEGER REFERENCES perp_funding_periods(seq),
 stop_nonce TEXT, through_seq INTEGER, source_before INTEGER, futures_before INTEGER,
 expected TEXT, restricted INTEGER, generation INTEGER,
 amount INTEGER NOT NULL CHECK(amount>=0), debit INTEGER UNIQUE REFERENCES movements(seq), credit INTEGER UNIQUE REFERENCES movements(seq),
 CHECK((amount=0 AND debit IS NULL AND credit IS NULL) OR
       (amount>0 AND state IN('partial','covered') AND debit IS NOT NULL AND credit IS NOT NULL AND credit=debit+1)),
 CHECK((state='stopped' AND period IS NULL AND stop_nonce IS NOT NULL AND through_seq IS NULL AND source_before IS NULL AND futures_before IS NULL AND expected IS NULL AND restricted IS NULL AND generation IS NULL)
    OR (state!='stopped' AND period IS NOT NULL AND stop_nonce IS NULL AND through_seq IS NOT NULL AND through_seq>=0
       AND source_before IS NOT NULL AND source_before>=0 AND futures_before IS NOT NULL AND futures_before>=0
       AND expected IS NOT NULL AND restricted IS NOT NULL AND restricted IN(0,1) AND generation IS NOT NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS fc_period ON funding_cover_results(period);
CREATE INDEX IF NOT EXISTS fc_audit ON audit(target,actor,action) WHERE action IN ('funding_cover','stop_funding_cover');
CREATE INDEX IF NOT EXISTS fc_posting ON movements(ref,seq) WHERE reason IN('资金费补足划出','资金费补足划入');
CREATE TRIGGER IF NOT EXISTS fc_grant_fixed BEFORE UPDATE ON funding_covers BEGIN SELECT RAISE(ABORT,'fixed funding cover'); END;
CREATE TRIGGER IF NOT EXISTS fc_grant_retain BEFORE DELETE ON funding_covers BEGIN SELECT RAISE(ABORT,'retain funding cover'); END;
CREATE TRIGGER IF NOT EXISTS fc_result_fixed BEFORE UPDATE ON funding_cover_results BEGIN SELECT RAISE(ABORT,'fixed funding decision'); END;
CREATE TRIGGER IF NOT EXISTS fc_result_retain BEFORE DELETE ON funding_cover_results BEGIN SELECT RAISE(ABORT,'retain funding decision'); END;
CREATE TRIGGER IF NOT EXISTS fc_single BEFORE INSERT ON funding_covers WHEN EXISTS(
 SELECT 1 FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id
 WHERE g.uid=NEW.uid AND g.symbol=NEW.symbol AND g.ends_ms=NEW.ends_ms AND r.cover IS NULL
) BEGIN SELECT RAISE(ABORT,'already armed'); END;
CREATE TRIGGER IF NOT EXISTS fc_validate BEFORE INSERT ON funding_cover_results WHEN NOT EXISTS(
 SELECT 1 FROM funding_covers g LEFT JOIN perp_funding_periods p ON p.seq=NEW.period
 WHERE g.id=NEW.cover AND NEW.amount<=g.cap AND NEW.closed_ms>=g.armed_ms AND
 ((NEW.state='stopped' AND NEW.closed_ms<g.ends_ms) OR
  (NEW.closed_ms>=g.ends_ms AND p.symbol=g.symbol AND p.ends_ms=g.ends_ms AND
    (p.state='settled')=(NEW.state<>'waived') AND
    NEW.amount<=MAX(0,NEW.source_before-g.keep_free) AND
    (NEW.amount=0 OR (NEW.generation=g.generation AND NEW.restricted=0 AND NEW.debit=NEW.through_seq+1)))))
 BEGIN SELECT RAISE(ABORT,'funding decision mismatch'); END;
