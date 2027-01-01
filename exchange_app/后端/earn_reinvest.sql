-- A new authorization applies only to a single uninterrupted holding in one offer.
-- The event boundary serializes it with receipts even within the same second.
CREATE TABLE IF NOT EXISTS earn_roll_rules(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE, product TEXT NOT NULL REFERENCES earn_products(id),
 uid TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL, previous TEXT REFERENCES earn_roll_rules(id),
 anchor INTEGER NOT NULL REFERENCES earn_events(seq), latest INTEGER NOT NULL REFERENCES earn_events(seq),
 ceiling INTEGER NOT NULL CHECK(ceiling BETWEEN 0 AND 100000000000000000),
 generation INTEGER NOT NULL CHECK(generation>=0), revision INTEGER NOT NULL CHECK(revision>0),
 created INTEGER NOT NULL, UNIQUE(uid,nonce)
) STRICT;
CREATE INDEX IF NOT EXISTS earn_rule_position ON earn_roll_rules(product,uid,seq DESC);
CREATE INDEX IF NOT EXISTS earn_rule_owner ON earn_roll_rules(uid,seq DESC);
CREATE INDEX IF NOT EXISTS earn_user_product ON earn_events(product,uid,seq DESC);
CREATE INDEX IF NOT EXISTS earn_position_end ON earn_events(product,uid,seq DESC)
 WHERE principal=0 AND op IN ('mature','redeem');
CREATE TABLE IF NOT EXISTS earn_roll_postings(
 event INTEGER PRIMARY KEY REFERENCES earn_events(seq), rule INTEGER REFERENCES earn_roll_rules(seq),
 reason TEXT NOT NULL CHECK(reason IN ('manual','applied','personal','capacity','limit','paused','restricted','device','asset')),
 CHECK((rule IS NULL)=(reason='manual'))
) STRICT;
CREATE INDEX IF NOT EXISTS earn_roll_usage ON earn_roll_postings(rule,event);
CREATE TRIGGER IF NOT EXISTS earn_rule_keep BEFORE UPDATE ON earn_roll_rules BEGIN SELECT RAISE(ABORT,'immutable earn rule'); END;
CREATE TRIGGER IF NOT EXISTS earn_rule_retain BEFORE DELETE ON earn_roll_rules BEGIN SELECT RAISE(ABORT,'immutable earn rule'); END;
CREATE TRIGGER IF NOT EXISTS earn_roll_keep BEFORE UPDATE ON earn_roll_postings BEGIN SELECT RAISE(ABORT,'immutable reinvestment'); END;
CREATE TRIGGER IF NOT EXISTS earn_roll_retain BEFORE DELETE ON earn_roll_postings BEGIN SELECT RAISE(ABORT,'immutable reinvestment'); END;
