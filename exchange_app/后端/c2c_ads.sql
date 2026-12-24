CREATE TABLE IF NOT EXISTS c2c_ad_editions(
 seq INTEGER PRIMARY KEY, ad TEXT NOT NULL UNIQUE REFERENCES ads(id), listing TEXT NOT NULL REFERENCES ads(id),
 owner TEXT NOT NULL REFERENCES users(id), edition INTEGER NOT NULL CHECK(edition>=1), revision INTEGER NOT NULL CHECK(revision>=edition),
 state TEXT NOT NULL CHECK(state IN ('online','paused','closed','retired')),
 planned INTEGER NOT NULL DEFAULT 0 CHECK(planned>=0 AND (state='paused' OR planned=0)),
 minutes INTEGER NOT NULL DEFAULT 15 CHECK(minutes IN (15,30,45,60)), UNIQUE(listing,edition)
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_ad_current ON c2c_ad_editions(listing) WHERE state<>'retired';
CREATE INDEX IF NOT EXISTS c2c_ad_owner_heads ON c2c_ad_editions(owner,seq DESC) WHERE state<>'retired';
CREATE INDEX IF NOT EXISTS c2c_ad_owner_state ON c2c_ad_editions(owner,state,seq DESC);
CREATE TRIGGER IF NOT EXISTS c2c_ad_enroll AFTER INSERT ON ads BEGIN
 INSERT INTO c2c_ad_editions(ad,listing,owner,edition,revision,state)
 VALUES(NEW.id,NEW.id,NEW.owner,1,1,CASE NEW.active WHEN 1 THEN 'online' ELSE 'closed' END);
END;
CREATE TABLE IF NOT EXISTS c2c_ad_changes(
 listing TEXT NOT NULL REFERENCES ads(id), revision INTEGER NOT NULL CHECK(revision>0),
 ad TEXT NOT NULL REFERENCES c2c_ad_editions(ad), action TEXT NOT NULL CHECK(action IN ('legacy','publish','edit','pause','resume','close','restriction','exit')),
 actor TEXT REFERENCES users(id), previous_state TEXT NOT NULL, state TEXT NOT NULL,
 before_qty INTEGER NOT NULL CHECK(before_qty>=0), quantity INTEGER NOT NULL CHECK(quantity>=0),
 price INTEGER NOT NULL, minimum INTEGER NOT NULL, maximum INTEGER NOT NULL, minutes INTEGER NOT NULL,
 hold_delta INTEGER NOT NULL, ref TEXT NOT NULL UNIQUE, batch TEXT, at_ms INTEGER NOT NULL, PRIMARY KEY(listing,revision)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS c2c_ad_change_batch ON c2c_ad_changes(batch,ad) WHERE batch IS NOT NULL;
CREATE INDEX IF NOT EXISTS c2c_open_buyer_ad ON p2p_orders(buyer,ad) WHERE state IN ('pending','paid','disputed');
CREATE INDEX IF NOT EXISTS c2c_open_seller_ad ON p2p_orders(seller,ad) WHERE state IN ('pending','paid','disputed');

CREATE INDEX IF NOT EXISTS c2c_tradable_by_owner ON ads(owner,side) WHERE active=1 AND remaining>=minimum;
CREATE INDEX IF NOT EXISTS c2c_closed_buyer_time ON p2p_orders(buyer,created,ad,state) WHERE state IN ('filled','cancelled','expired','refunded');
CREATE INDEX IF NOT EXISTS c2c_closed_seller_time ON p2p_orders(seller,created,ad,state) WHERE state IN ('filled','cancelled','expired','refunded');

CREATE TABLE IF NOT EXISTS c2c_ad_cleanup(
 owner TEXT PRIMARY KEY REFERENCES users(id), actor TEXT REFERENCES users(id), touched_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_ad_cleanup_turn ON c2c_ad_cleanup(touched_ms,owner);
CREATE INDEX IF NOT EXISTS c2c_ad_pending_close ON c2c_ad_editions(owner,seq) WHERE state IN ('online','paused');
CREATE VIEW IF NOT EXISTS c2c_available_merchants AS
 SELECT b.* FROM bonded_merchants b WHERE NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=b.id);
