-- One live offer per coin. Quota is reusable after redemption. Reward cash is
-- segregated from every subscriber's principal before the offer is visible.
CREATE TABLE IF NOT EXISTS earn_products(
 id TEXT PRIMARY KEY NOT NULL, asset TEXT NOT NULL CHECK(asset IN ('USDT','BTC','ETH','BNB','SOL')),
 admin TEXT NOT NULL REFERENCES users(id), cap INTEGER NOT NULL CHECK(cap BETWEEN 1 AND 100000000000000000),
 personal INTEGER NOT NULL CHECK(personal BETWEEN 1 AND cap), bps INTEGER NOT NULL CHECK(bps BETWEEN 1 AND 2000),
 start INTEGER NOT NULL, ends INTEGER NOT NULL CHECK(ends-start BETWEEN 60 AND 31536000 AND (ends-start)%60=0),
 budget INTEGER NOT NULL CHECK(budget>0), enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),
 revision INTEGER NOT NULL CHECK(revision>0), principal INTEGER NOT NULL CHECK(principal BETWEEN 0 AND cap),
 paid INTEGER NOT NULL CHECK(paid BETWEEN 0 AND budget), updated INTEGER NOT NULL CHECK(updated>=start),
 closed INTEGER CHECK(closed IS NULL OR (closed>=ends AND principal=0 AND enabled=0))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS earn_open_coin ON earn_products(asset) WHERE closed IS NULL;
CREATE TABLE IF NOT EXISTS earn_positions(
 product TEXT NOT NULL REFERENCES earn_products(id), uid TEXT NOT NULL REFERENCES users(id),
 principal INTEGER NOT NULL CHECK(principal>=0), paid INTEGER NOT NULL CHECK(paid>=0),
 carry INTEGER NOT NULL CHECK(carry>=0 AND carry<315360000000), updated INTEGER NOT NULL, due INTEGER,
 PRIMARY KEY(product,uid), CHECK((due IS NULL AND principal=0) OR (due IS NOT NULL AND due>updated AND principal>0))
) STRICT;
CREATE INDEX IF NOT EXISTS earn_due ON earn_positions(due,product,uid) WHERE due IS NOT NULL;
CREATE TABLE IF NOT EXISTS earn_events(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, product TEXT NOT NULL REFERENCES earn_products(id),
 uid TEXT NOT NULL REFERENCES users(id), op TEXT NOT NULL CHECK(op IN ('publish','pause','resume','subscribe','redeem','collect','reward','mature','close')),
 nonce TEXT, account TEXT NOT NULL CHECK(account IN ('spot','funding')),
 amount INTEGER NOT NULL CHECK(amount>=0), reward INTEGER NOT NULL CHECK(reward>=0),
 principal INTEGER NOT NULL CHECK(principal>=0), paid INTEGER NOT NULL CHECK(paid>=0),
 carry INTEGER NOT NULL CHECK(carry>=0 AND carry<315360000000), through INTEGER NOT NULL, created INTEGER NOT NULL,
 debit INTEGER UNIQUE REFERENCES movements(seq), credit INTEGER UNIQUE REFERENCES movements(seq),
 reward_debit INTEGER UNIQUE REFERENCES movements(seq), reward_credit INTEGER UNIQUE REFERENCES movements(seq),
 CHECK((amount>0)=(debit IS NOT NULL) AND (amount>0)=(credit IS NOT NULL)),
 CHECK((reward>0)=(reward_debit IS NOT NULL) AND (reward>0)=(reward_credit IS NOT NULL)),
 CHECK((nonce IS NULL)=(op IN ('reward','mature','close'))), UNIQUE(uid,nonce)
) STRICT;
CREATE INDEX IF NOT EXISTS earn_event_user ON earn_events(uid,seq);
CREATE INDEX IF NOT EXISTS earn_event_plan ON earn_events(product,seq);
