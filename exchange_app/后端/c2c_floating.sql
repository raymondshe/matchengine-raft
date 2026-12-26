CREATE TABLE IF NOT EXISTS c2c_price_samples (
 asof INTEGER PRIMARY KEY CHECK(asof>0), rate INTEGER NOT NULL CHECK(rate BETWEEN 1 AND 10000000000000),
 source TEXT NOT NULL CHECK(source IN ('coingecko','configured')),
 received INTEGER NOT NULL CHECK(received>=asof AND received<asof+180)
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_price_minute ON c2c_price_samples(asof/60);
CREATE TRIGGER IF NOT EXISTS c2c_price_append BEFORE INSERT ON c2c_price_samples
 WHEN NEW.asof<=COALESCE((SELECT max(asof) FROM c2c_price_samples),0)
 BEGIN SELECT RAISE(ABORT,'reference samples must advance'); END;
CREATE TRIGGER IF NOT EXISTS c2c_price_fixed BEFORE UPDATE ON c2c_price_samples BEGIN SELECT RAISE(ABORT,'immutable reference'); END;
CREATE TRIGGER IF NOT EXISTS c2c_price_retained BEFORE DELETE ON c2c_price_samples BEGIN SELECT RAISE(ABORT,'retained reference'); END;
CREATE TABLE IF NOT EXISTS c2c_float_ads (
 seq INTEGER PRIMARY KEY, ad TEXT NOT NULL UNIQUE REFERENCES ads(id),
 bps INTEGER NOT NULL CHECK(bps BETWEEN 1 AND 100000), opened INTEGER NOT NULL REFERENCES c2c_price_samples(asof),
 applied INTEGER NOT NULL REFERENCES c2c_price_samples(asof) CHECK(applied>=opened),
 online INTEGER NOT NULL CHECK(online IN (0,1))
);
CREATE INDEX IF NOT EXISTS c2c_float_online ON c2c_float_ads(seq) WHERE online=1;
CREATE TRIGGER IF NOT EXISTS c2c_float_rules_fixed BEFORE UPDATE OF seq,ad,bps,opened ON c2c_float_ads
 BEGIN SELECT RAISE(ABORT,'immutable floating ad terms'); END;
CREATE TRIGGER IF NOT EXISTS c2c_float_rules_retained BEFORE DELETE ON c2c_float_ads BEGIN SELECT RAISE(ABORT,'retained floating terms'); END;
CREATE TRIGGER IF NOT EXISTS c2c_float_visibility AFTER UPDATE OF active ON ads WHEN OLD.active<>NEW.active
 BEGIN UPDATE c2c_float_ads SET online=NEW.active WHERE ad=NEW.id; END;
CREATE TABLE IF NOT EXISTS c2c_float_dispatch (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), sample INTEGER NOT NULL REFERENCES c2c_price_samples(asof),
 after_seq INTEGER NOT NULL CHECK(after_seq>=0)
);
CREATE TRIGGER IF NOT EXISTS c2c_price_dispatch AFTER INSERT ON c2c_price_samples
 WHEN EXISTS(SELECT 1 FROM c2c_float_ads WHERE online=1) BEGIN
 INSERT INTO c2c_float_dispatch VALUES(1,NEW.asof,0) ON CONFLICT(singleton) DO UPDATE SET sample=excluded.sample,after_seq=0;
END;
CREATE VIEW IF NOT EXISTS c2c_latest_reference AS SELECT * FROM c2c_price_samples ORDER BY asof DESC LIMIT 1;
CREATE VIEW IF NOT EXISTS c2c_float_live AS
 SELECT f.ad,f.bps,s.rate,s.asof,s.source,(s.rate*f.bps+5000000000)/10000000000*1000000 AS price
 FROM c2c_float_ads f CROSS JOIN c2c_latest_reference s
 WHERE unixepoch()>=s.asof AND unixepoch()<s.asof+180;
CREATE VIEW IF NOT EXISTS c2c_executable_ads AS SELECT a.rowid AS rowid,a.* FROM ads a
 WHERE NOT EXISTS(SELECT 1 FROM c2c_float_ads f WHERE f.ad=a.id AND NOT EXISTS(
 SELECT 1 FROM c2c_float_live l WHERE l.ad=f.ad AND l.price=a.price AND l.price>=1000000));
CREATE TABLE IF NOT EXISTS c2c_float_orders (
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) DEFERRABLE INITIALLY DEFERRED,
 ad TEXT NOT NULL REFERENCES c2c_float_ads(ad), quoted INTEGER NOT NULL REFERENCES c2c_price_samples(asof),
 accepted INTEGER NOT NULL REFERENCES c2c_price_samples(asof), at INTEGER NOT NULL CHECK(at>=accepted AND at<accepted+180)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_float_order_fixed BEFORE UPDATE ON c2c_float_orders BEGIN SELECT RAISE(ABORT,'immutable floating order'); END;
CREATE TRIGGER IF NOT EXISTS c2c_float_order_retained BEFORE DELETE ON c2c_float_orders BEGIN SELECT RAISE(ABORT,'retained floating order'); END;
CREATE TRIGGER IF NOT EXISTS c2c_float_order_required BEFORE INSERT ON p2p_orders WHEN EXISTS(SELECT 1 FROM c2c_float_ads WHERE ad=NEW.ad)
 AND NOT EXISTS(SELECT 1 FROM c2c_float_orders o JOIN c2c_float_live l ON l.ad=o.ad AND l.asof=o.accepted
 JOIN c2c_price_samples q ON q.asof=o.quoted JOIN ads a ON a.id=l.ad
 WHERE o.order_id=NEW.id AND o.ad=NEW.ad AND q.source=l.source AND o.at BETWEEN q.asof AND q.asof+179 AND o.at=NEW.created AND l.price=a.price AND (q.rate*l.bps+5000000000)/10000000000*1000000=l.price)
 BEGIN SELECT RAISE(ABORT,'floating ad requires an accepted reference'); END;
CREATE TABLE IF NOT EXISTS c2c_float_change_rates (
 listing TEXT NOT NULL, revision INTEGER NOT NULL, sample INTEGER NOT NULL REFERENCES c2c_price_samples(asof),
 PRIMARY KEY(listing,revision),FOREIGN KEY(listing,revision) REFERENCES c2c_ad_changes(listing,revision)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_float_change_reference AFTER INSERT ON c2c_ad_changes BEGIN
 INSERT INTO c2c_float_change_rates SELECT NEW.listing,NEW.revision,applied FROM c2c_float_ads WHERE ad=NEW.ad;
END;
CREATE TRIGGER IF NOT EXISTS c2c_float_change_fixed BEFORE UPDATE ON c2c_float_change_rates BEGIN SELECT RAISE(ABORT,'immutable price history'); END;
CREATE TRIGGER IF NOT EXISTS c2c_float_change_retained BEFORE DELETE ON c2c_float_change_rates BEGIN SELECT RAISE(ABORT,'retained price history'); END;
CREATE TABLE IF NOT EXISTS c2c_float_fixed_editions(ad TEXT PRIMARY KEY REFERENCES ads(id)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_float_edition_required BEFORE INSERT ON c2c_ad_changes
 WHEN NEW.action IN ('edit','resume') AND EXISTS(SELECT 1 FROM c2c_ad_changes h JOIN c2c_float_ads f ON f.ad=h.ad
 WHERE h.listing=NEW.listing AND h.revision=NEW.revision-1)
 AND NOT EXISTS(SELECT 1 FROM c2c_float_ads WHERE ad=NEW.ad)
 AND NOT EXISTS(SELECT 1 FROM c2c_float_fixed_editions WHERE ad=NEW.ad)
 BEGIN SELECT RAISE(ABORT,'floating ad requires an explicit pricing decision'); END;
CREATE INDEX IF NOT EXISTS c2c_floating_ad_command ON commands(uid,nonce) WHERE json_type(result,'$.floatingPrice')='object';
-- One set update advances a bounded set of floating ads. Existing marketplace
-- indexes follow the executable price in this same writer transaction.
CREATE TRIGGER IF NOT EXISTS c2c_float_apply_rate AFTER UPDATE OF applied ON c2c_float_ads
 WHEN NEW.applied<>OLD.applied BEGIN
 UPDATE ads SET price=(SELECT (rate*NEW.bps+5000000000)/10000000000*1000000 FROM c2c_price_samples WHERE asof=NEW.applied) WHERE id=NEW.ad;
END;
