-- Quantities are split into whole units and 1e-8 atoms so a price level can exceed i64 atoms.
CREATE TABLE IF NOT EXISTS depth_levels (
 venue TEXT NOT NULL, symbol TEXT NOT NULL, side TEXT NOT NULL, price INTEGER NOT NULL,
 units INTEGER NOT NULL CHECK(typeof(units)='integer' AND units>=0),
 atoms INTEGER NOT NULL CHECK(atoms>=0 AND atoms<100000000),
 PRIMARY KEY (venue,symbol,side,price)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS depth_books (
 venue TEXT NOT NULL, symbol TEXT NOT NULL, revision INTEGER NOT NULL, changed_ms INTEGER NOT NULL,
 PRIMARY KEY (venue,symbol)
) WITHOUT ROWID;

-- Apply a signed change in atoms to the last committed price level.
CREATE VIEW IF NOT EXISTS depth_change(venue,symbol,side,price,delta) AS
 SELECT NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS depth_apply INSTEAD OF INSERT ON depth_change WHEN NEW.delta<>0 BEGIN
 INSERT INTO depth_levels(venue,symbol,side,price,units,atoms)
 SELECT NEW.venue,NEW.symbol,NEW.side,NEW.price,NEW.delta/100000000,NEW.delta%100000000 WHERE NEW.delta>0
 ON CONFLICT(venue,symbol,side,price) DO UPDATE SET
   units=units+excluded.units+(atoms+excluded.atoms)/100000000,
   atoms=(atoms+excluded.atoms)%100000000;
 UPDATE depth_levels SET units=units-(-NEW.delta)/100000000-(atoms<(-NEW.delta)%100000000),
   atoms=(atoms+100000000-(-NEW.delta)%100000000)%100000000
 WHERE NEW.delta<0 AND venue=NEW.venue AND symbol=NEW.symbol AND side=NEW.side AND price=NEW.price;
 DELETE FROM depth_levels WHERE NEW.delta<0 AND venue=NEW.venue AND symbol=NEW.symbol
   AND side=NEW.side AND price=NEW.price AND units=0 AND atoms=0;
 INSERT INTO depth_books VALUES(NEW.venue,NEW.symbol,1,CAST(strftime('%s','now') AS INTEGER)*1000+CAST(substr(strftime('%f','now'),4,3) AS INTEGER))
 ON CONFLICT(venue,symbol) DO UPDATE SET revision=revision+1,changed_ms=excluded.changed_ms;
END;
CREATE TRIGGER IF NOT EXISTS depth_new AFTER INSERT ON orders
 WHEN NEW.state='open' AND NEW.remaining>0 AND EXISTS(SELECT 1 FROM users WHERE id=NEW.uid AND frozen=0 AND banned=0)
 BEGIN INSERT INTO depth_change VALUES(NEW.venue,NEW.symbol,NEW.side,NEW.price,NEW.book_left); END;
CREATE TRIGGER IF NOT EXISTS depth_remove AFTER DELETE ON orders
 WHEN OLD.state='open' AND OLD.remaining>0 AND EXISTS(SELECT 1 FROM users WHERE id=OLD.uid AND frozen=0 AND banned=0)
 BEGIN INSERT INTO depth_change VALUES(OLD.venue,OLD.symbol,OLD.side,OLD.price,-OLD.book_left); END;
CREATE TRIGGER IF NOT EXISTS depth_edit AFTER UPDATE OF state,remaining,uid,venue,symbol,side,price ON orders
 WHEN OLD.state='open' OR NEW.state='open' BEGIN
 INSERT INTO depth_change
 SELECT venue,symbol,side,price,SUM(delta) FROM (
   SELECT OLD.venue venue,OLD.symbol symbol,OLD.side side,OLD.price price,-OLD.book_left delta FROM users
    WHERE id=OLD.uid AND frozen=0 AND banned=0 AND OLD.state='open' AND OLD.remaining>0
   UNION ALL
   SELECT NEW.venue,NEW.symbol,NEW.side,NEW.price,NEW.book_left FROM users
    WHERE id=NEW.uid AND frozen=0 AND banned=0 AND NEW.state='open' AND NEW.remaining>0
 ) GROUP BY venue,symbol,side,price HAVING SUM(delta)<>0;
END;
CREATE TRIGGER IF NOT EXISTS depth_access AFTER UPDATE OF frozen,banned ON users
 WHEN (OLD.frozen=0 AND OLD.banned=0)<>(NEW.frozen=0 AND NEW.banned=0) BEGIN
 INSERT INTO depth_change SELECT venue,symbol,side,price,
   CASE WHEN NEW.frozen=0 AND NEW.banned=0 THEN book_left ELSE -book_left END
 FROM orders WHERE uid=NEW.id AND state='open' AND remaining>0;
END;
