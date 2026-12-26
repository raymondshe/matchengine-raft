-- Reward inventory is distinct from fees, savings, circulating XLAN and customer funds.
CREATE TABLE IF NOT EXISTS xlan_drops(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
 sponsor TEXT NOT NULL REFERENCES users(id), asset TEXT NOT NULL CHECK(asset IN('USDT','BTC','ETH','BNB','SOL')),
 terms TEXT NOT NULL CHECK(json_valid(terms)), stamp TEXT NOT NULL UNIQUE,
 nonce TEXT NOT NULL, created_ms INTEGER NOT NULL, budget INTEGER NOT NULL CHECK(budget BETWEEN 1 AND 100000000000000000),
 debit INTEGER UNIQUE NOT NULL REFERENCES movements(seq), reserve INTEGER UNIQUE NOT NULL REFERENCES movements(seq),
 done INTEGER NOT NULL DEFAULT 0 CHECK(done>=0), paid INTEGER NOT NULL DEFAULT 0 CHECK(paid BETWEEN 0 AND budget),
 completed_ms INTEGER, giveback INTEGER UNIQUE REFERENCES movements(seq), returned INTEGER UNIQUE REFERENCES movements(seq),
 CHECK((giveback IS NULL)=(returned IS NULL)), CHECK(completed_ms IS NOT NULL OR giveback IS NULL),
 CHECK(completed_ms IS NULL OR (completed_ms>=created_ms AND (paid<budget)=(giveback IS NOT NULL))),
 UNIQUE(sponsor,nonce)
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS xlan_drop_live_asset ON xlan_drops(asset) WHERE completed_ms IS NULL;
CREATE INDEX IF NOT EXISTS xlan_drop_asset ON xlan_drops(asset,seq DESC);
CREATE TABLE IF NOT EXISTS xlan_drop_receipts(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
 campaign TEXT NOT NULL REFERENCES xlan_drops(id), uid TEXT NOT NULL REFERENCES users(id),
 ordinal INTEGER NOT NULL CHECK(ordinal>0), weight TEXT NOT NULL CHECK(length(weight) BETWEEN 1 AND 32 AND weight NOT GLOB '*[^0-9]*' AND weight<>'0'),
 opening INTEGER NOT NULL CHECK(opening>=0), closing INTEGER NOT NULL CHECK(closing>=0), changes INTEGER NOT NULL CHECK(changes>=0),
 amount INTEGER NOT NULL CHECK(amount>=0), created_ms INTEGER NOT NULL,
 debit INTEGER UNIQUE REFERENCES movements(seq),credit INTEGER UNIQUE REFERENCES movements(seq),
 UNIQUE(campaign,uid), UNIQUE(campaign,ordinal), CHECK((amount=0)=(debit IS NULL) AND (amount=0)=(credit IS NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS xlan_drop_customer ON xlan_drop_receipts(uid,seq DESC);
CREATE INDEX IF NOT EXISTS xlan_drop_campaign ON xlan_drop_receipts(campaign,seq DESC);
CREATE TRIGGER IF NOT EXISTS xlan_drop_immutable BEFORE UPDATE OF seq,id,sponsor,asset,terms,stamp,nonce,created_ms,budget,debit,reserve ON xlan_drops
 BEGIN SELECT RAISE(ABORT,'sealed XLAN distribution'); END;
CREATE TRIGGER IF NOT EXISTS xlan_drop_monotone BEFORE UPDATE ON xlan_drops WHEN
 OLD.completed_ms IS NOT NULL OR NEW.done<OLD.done OR NEW.paid<OLD.paid OR NEW.done>json_extract(OLD.terms,'$.holders')
 OR (NEW.completed_ms IS NOT NULL AND NEW.done<>json_extract(OLD.terms,'$.holders'))
 BEGIN SELECT RAISE(ABORT,'invalid XLAN distribution progress'); END;
CREATE TRIGGER IF NOT EXISTS xlan_drop_retain BEFORE DELETE ON xlan_drops BEGIN SELECT RAISE(ABORT,'retain XLAN distribution'); END;
CREATE TRIGGER IF NOT EXISTS xlan_drop_receipt_lock BEFORE UPDATE ON xlan_drop_receipts BEGIN SELECT RAISE(ABORT,'immutable XLAN credit'); END;
CREATE TRIGGER IF NOT EXISTS xlan_drop_receipt_retain BEFORE DELETE ON xlan_drop_receipts BEGIN SELECT RAISE(ABORT,'retain XLAN credit'); END;
CREATE INDEX IF NOT EXISTS xlan_drop_audit_lookup ON audit(target,action) WHERE action GLOB 'xlan_drop_*';
