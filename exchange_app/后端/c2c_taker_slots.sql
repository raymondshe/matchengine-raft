CREATE TABLE IF NOT EXISTS c2c_taker_epoch(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), after_event INTEGER NOT NULL CHECK(after_event>=0)
);
INSERT INTO c2c_taker_epoch(singleton,after_event)
SELECT 1,COALESCE(MAX(seq),0) FROM c2c_order_events WHERE NOT EXISTS(SELECT 1 FROM c2c_taker_epoch)
ON CONFLICT(singleton) DO NOTHING;
CREATE TABLE IF NOT EXISTS c2c_taker_admissions(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) DEFERRABLE INITIALLY DEFERRED,
 taker TEXT NOT NULL REFERENCES users(id),
 occupied_before INTEGER NOT NULL CHECK(occupied_before IN (0,1))
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_taker_reserve BEFORE INSERT ON p2p_orders
WHEN NEW.state IN ('pending','paid','disputed') BEGIN
 INSERT INTO c2c_taker_admissions(order_id,taker,occupied_before)
 SELECT NEW.id,t.uid,(SELECT count(*) FROM (SELECT 1 FROM c2c_open_takers s WHERE s.uid=t.uid LIMIT 2))
 FROM (SELECT CASE side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END uid FROM ads WHERE id=NEW.ad) t;
END;
CREATE TRIGGER IF NOT EXISTS c2c_taker_reopen BEFORE UPDATE OF state ON p2p_orders
WHEN OLD.state NOT IN ('pending','paid','disputed') AND NEW.state IN ('pending','paid','disputed')
 AND EXISTS(SELECT 1 FROM c2c_open_takers WHERE uid=(SELECT CASE side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END FROM ads WHERE id=NEW.ad) LIMIT 1 OFFSET 1)
BEGIN SELECT RAISE(ABORT,'C2C taker has two ongoing orders'); END;
CREATE TRIGGER IF NOT EXISTS c2c_taker_epoch_fixed BEFORE UPDATE ON c2c_taker_epoch BEGIN SELECT RAISE(ABORT,'retain admission epoch'); END;
CREATE TRIGGER IF NOT EXISTS c2c_taker_epoch_retained BEFORE DELETE ON c2c_taker_epoch BEGIN SELECT RAISE(ABORT,'retain admission epoch'); END;
CREATE TRIGGER IF NOT EXISTS c2c_taker_admission_fixed BEFORE UPDATE ON c2c_taker_admissions BEGIN SELECT RAISE(ABORT,'retain admission receipt'); END;
CREATE TRIGGER IF NOT EXISTS c2c_taker_admission_retained BEFORE DELETE ON c2c_taker_admissions BEGIN SELECT RAISE(ABORT,'retain admission receipt'); END;
