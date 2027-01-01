-- A strategy is a scheduling authorization, not a second balance or order book.
CREATE TABLE IF NOT EXISTS twap_plans(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL, created_ms INTEGER NOT NULL, request TEXT NOT NULL CHECK(json_valid(request)),
 wallet TEXT NOT NULL, symbol TEXT NOT NULL, side TEXT NOT NULL CHECK(side IN('buy','sell')),
 intent TEXT NOT NULL CHECK(intent IN('open','close')), quantity INTEGER NOT NULL CHECK(quantity>0),
 progress TEXT NOT NULL CHECK(json_valid(progress)),
 state TEXT GENERATED ALWAYS AS (json_extract(progress,'$.state')) VIRTUAL NOT NULL,
 next_ms INTEGER GENERATED ALWAYS AS (json_extract(progress,'$.nextMs')) VIRTUAL NOT NULL,
 UNIQUE(uid,nonce),CHECK(state IN('running','paused','filled','partial','expired','cancelled','stopped')),
 CHECK(json_extract(request,'$.terms.id') IS id AND json_extract(request,'$.terms.owner') IS uid)
);
CREATE INDEX IF NOT EXISTS twap_due ON twap_plans(next_ms,seq) WHERE state IN('running','paused');
CREATE INDEX IF NOT EXISTS twap_person ON twap_plans(uid,seq DESC);
CREATE INDEX IF NOT EXISTS twap_active ON twap_plans(uid,wallet,symbol) WHERE state IN('running','paused');
CREATE TABLE IF NOT EXISTS twap_events(
 seq INTEGER PRIMARY KEY,plan TEXT NOT NULL REFERENCES twap_plans(id),revision INTEGER NOT NULL,
 child TEXT UNIQUE REFERENCES orders(id),data TEXT NOT NULL CHECK(json_valid(data)),
 nonce TEXT,request TEXT CHECK(request IS NULL OR json_valid(request)),
 UNIQUE(plan,revision),CHECK((nonce IS NULL)=(request IS NULL))
);
CREATE INDEX IF NOT EXISTS twap_history ON twap_events(plan,seq DESC);
CREATE INDEX IF NOT EXISTS twap_audit ON audit(target) WHERE action='twap';
CREATE TRIGGER IF NOT EXISTS twap_bound BEFORE INSERT ON twap_plans WHEN
 (SELECT COUNT(*) FROM twap_plans WHERE uid=NEW.uid AND state IN('running','paused'))>=12
 OR EXISTS(SELECT 1 FROM users WHERE id=NEW.uid AND (role!='customer' OR frozen OR banned))
 OR (NEW.wallet='futures' AND NEW.intent='open' AND EXISTS(
  SELECT 1 FROM trade_cooling WHERE uid=NEW.uid AND market='futures' AND until_ms>NEW.created_ms))
 BEGIN SELECT RAISE(ABORT,'twap unavailable'); END;
CREATE TRIGGER IF NOT EXISTS twap_fixed BEFORE UPDATE OF seq,id,uid,nonce,created_ms,request,wallet,symbol,side,intent,quantity ON twap_plans
 BEGIN SELECT RAISE(ABORT,'immutable twap request'); END;
CREATE TRIGGER IF NOT EXISTS twap_final BEFORE UPDATE OF progress ON twap_plans
 WHEN OLD.state NOT IN('running','paused') OR json_extract(NEW.progress,'$.revision') IS NOT json_extract(OLD.progress,'$.revision')+1
 OR NOT EXISTS(SELECT 1 FROM twap_events WHERE plan=OLD.id AND revision=json_extract(NEW.progress,'$.revision'))
 BEGIN SELECT RAISE(ABORT,'missing twap evidence'); END;
CREATE TRIGGER IF NOT EXISTS twap_keep BEFORE DELETE ON twap_plans BEGIN SELECT RAISE(ABORT,'retain twap'); END;
CREATE TRIGGER IF NOT EXISTS twap_evidence_fixed BEFORE UPDATE ON twap_events BEGIN SELECT RAISE(ABORT,'immutable twap event'); END;
CREATE TRIGGER IF NOT EXISTS twap_evidence_keep BEFORE DELETE ON twap_events BEGIN SELECT RAISE(ABORT,'retain twap event'); END;
