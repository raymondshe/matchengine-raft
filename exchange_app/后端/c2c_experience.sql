CREATE TABLE IF NOT EXISTS c2c_experience_epoch (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), through_event INTEGER NOT NULL CHECK(through_event>=0)
);
CREATE TABLE IF NOT EXISTS c2c_experience (
 uid TEXT NOT NULL REFERENCES users(id), event INTEGER NOT NULL CHECK(event>=0), completed INTEGER NOT NULL CHECK(completed>0),
 PRIMARY KEY(uid,event)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_experience_event ON c2c_experience(event,uid);
CREATE INDEX IF NOT EXISTS c2c_experience_releases ON c2c_order_events(order_id,seq) WHERE state='filled' AND previous IS NOT 'filled';
CREATE VIEW IF NOT EXISTS c2c_experience_now AS
 SELECT u.id AS uid,COALESCE(x.completed,0) AS completed,COALESCE(x.event,0) AS witness FROM users u
 LEFT JOIN c2c_experience x ON x.uid=u.id AND x.event=(SELECT MAX(y.event) FROM c2c_experience y WHERE y.uid=u.id);
CREATE TABLE IF NOT EXISTS c2c_ad_limits (
 ad TEXT PRIMARY KEY REFERENCES c2c_ad_editions(ad), min_completed INTEGER NOT NULL CHECK(min_completed BETWEEN 0 AND 4294967295),
 max_completed INTEGER CHECK(max_completed BETWEEN min_completed AND 4294967295)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_first_time_ads ON c2c_ad_limits(ad) WHERE max_completed=0;
CREATE INDEX IF NOT EXISTS c2c_experience_ad_receipts ON commands(uid,nonce) WHERE json_type(result,'$.orderLimits')='object';
CREATE TABLE IF NOT EXISTS c2c_order_eligibility (
 event INTEGER PRIMARY KEY REFERENCES c2c_order_events(seq), order_id TEXT NOT NULL UNIQUE REFERENCES p2p_orders(id),
 taker TEXT NOT NULL REFERENCES users(id), ad TEXT NOT NULL REFERENCES c2c_ad_limits(ad),
 witness INTEGER NOT NULL CHECK(witness>=0 AND witness<event), completed INTEGER NOT NULL CHECK(completed>=0),
 min_completed INTEGER NOT NULL, max_completed INTEGER, CHECK(completed>=min_completed AND (max_completed IS NULL OR completed<=max_completed))
);
CREATE TRIGGER IF NOT EXISTS c2c_experience_fill AFTER INSERT ON c2c_order_events
 WHEN NEW.state='filled' AND NEW.previous IS NOT 'filled' BEGIN
 INSERT INTO c2c_experience(uid,event,completed)
 SELECT x.uid,NEW.seq,x.completed+1 FROM p2p_orders o JOIN c2c_experience_now x ON x.uid IN(o.buyer,o.seller) WHERE o.id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_keep_epoch BEFORE UPDATE ON c2c_experience_epoch BEGIN SELECT RAISE(ABORT,'C2C experience baseline is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_retain_epoch BEFORE DELETE ON c2c_experience_epoch BEGIN SELECT RAISE(ABORT,'C2C experience baseline is retained'); END;
-- An older writer can edit or resume an ad without understanding the new option.
-- Carry its previous edition's limits forward unless the new writer supplied explicit terms.
CREATE TRIGGER IF NOT EXISTS c2c_ad_limits_inherit AFTER UPDATE OF listing,edition ON c2c_ad_editions
 WHEN NEW.ad<>NEW.listing AND NOT EXISTS(SELECT 1 FROM c2c_ad_limits WHERE ad=NEW.ad) BEGIN
 INSERT INTO c2c_ad_limits(ad,min_completed,max_completed)
 SELECT NEW.ad,l.min_completed,l.max_completed FROM c2c_ad_editions e JOIN c2c_ad_limits l ON l.ad=e.ad
 WHERE e.ad=(SELECT p.ad FROM c2c_ad_editions p WHERE p.listing=NEW.listing AND p.edition<NEW.edition ORDER BY p.edition DESC LIMIT 1);
END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_accept BEFORE INSERT ON p2p_orders
 WHEN EXISTS(SELECT 1 FROM c2c_ad_limits l JOIN ads a ON a.id=l.ad
 JOIN c2c_experience_now x ON x.uid=CASE a.side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END
 WHERE l.ad=NEW.ad AND (x.completed<l.min_completed OR x.completed>l.max_completed))
 BEGIN SELECT RAISE(ABORT,'C2C completed order requirement'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_receipt AFTER INSERT ON c2c_order_events
 WHEN NEW.action='create' BEGIN
 INSERT INTO c2c_order_eligibility(event,order_id,taker,ad,witness,completed,min_completed,max_completed)
 SELECT NEW.seq,o.id,x.uid,l.ad,x.witness,x.completed,l.min_completed,l.max_completed FROM p2p_orders o
 JOIN c2c_ad_limits l ON l.ad=o.ad AND (l.min_completed>0 OR l.max_completed IS NOT NULL)
 JOIN ads a ON a.id=o.ad JOIN c2c_experience_now x ON x.uid=CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END WHERE o.id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_keep_count BEFORE UPDATE ON c2c_experience BEGIN SELECT RAISE(ABORT,'C2C experience is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_keep_history BEFORE DELETE ON c2c_experience BEGIN SELECT RAISE(ABORT,'C2C experience is retained'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_keep_limits BEFORE UPDATE ON c2c_ad_limits BEGIN SELECT RAISE(ABORT,'C2C edition limits are immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_retain_limits BEFORE DELETE ON c2c_ad_limits BEGIN SELECT RAISE(ABORT,'C2C edition limits are retained'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_keep_receipt BEFORE UPDATE ON c2c_order_eligibility BEGIN SELECT RAISE(ABORT,'C2C admission receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_experience_retain_receipt BEFORE DELETE ON c2c_order_eligibility BEGIN SELECT RAISE(ABORT,'C2C admission receipt is retained'); END;
