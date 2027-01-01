-- Ring of touched raw prices for readers in any process. The orders, levels,
-- revision and this hint commit together. A reader that misses the ring rebuilds.
CREATE TABLE IF NOT EXISTS depth_level_changes (
 venue TEXT NOT NULL, symbol TEXT NOT NULL, slot INTEGER NOT NULL,
 revision INTEGER NOT NULL, side TEXT NOT NULL, price INTEGER NOT NULL,
 PRIMARY KEY (venue,symbol,slot), UNIQUE (venue,symbol,revision)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS depth_touch(venue,symbol,side,price) AS SELECT NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS depth_note_touch INSTEAD OF INSERT ON depth_touch BEGIN
 INSERT INTO depth_level_changes(venue,symbol,slot,revision,side,price)
 SELECT NEW.venue,NEW.symbol,r%4096,r,NEW.side,NEW.price FROM
 (SELECT 1+COALESCE((SELECT revision FROM depth_books WHERE venue=NEW.venue AND symbol=NEW.symbol),0) r) WHERE 1
 ON CONFLICT(venue,symbol,slot) DO UPDATE SET revision=excluded.revision,side=excluded.side,price=excluded.price;
END;
CREATE TRIGGER IF NOT EXISTS depth_touch_insert AFTER INSERT ON depth_levels BEGIN
 INSERT INTO depth_touch VALUES(NEW.venue,NEW.symbol,NEW.side,NEW.price);
END;
CREATE TRIGGER IF NOT EXISTS depth_touch_update AFTER UPDATE OF units,atoms ON depth_levels
 WHEN NEW.units<>0 OR NEW.atoms<>0 BEGIN
 INSERT INTO depth_touch VALUES(NEW.venue,NEW.symbol,NEW.side,NEW.price);
END;
CREATE TRIGGER IF NOT EXISTS depth_touch_delete AFTER DELETE ON depth_levels BEGIN
 INSERT INTO depth_touch VALUES(OLD.venue,OLD.symbol,OLD.side,OLD.price);
END;
