CREATE TABLE IF NOT EXISTS c2c_shop_events(
 seq INTEGER PRIMARY KEY, owner TEXT NOT NULL REFERENCES users(id), previous INTEGER REFERENCES c2c_shop_events(seq),
 action TEXT NOT NULL CHECK(action IN ('break','resume','close','open','schedule','break_end','hours_end')),
 mode TEXT NOT NULL CHECK(mode IN ('open','break','closed')), effective_ms INTEGER NOT NULL, recorded_ms INTEGER NOT NULL,
 due_ms INTEGER, schedule TEXT, nonce TEXT, CHECK(recorded_ms>=effective_ms), CHECK(due_ms>effective_ms),
 CHECK(mode<>'closed' OR due_ms IS NULL), CHECK(mode<>'break' OR due_ms IS NOT NULL),
 CHECK((nonce IS NULL)=(action IN ('break_end','hours_end'))), CHECK(schedule IS NULL OR json_valid(schedule)),
 UNIQUE(owner,nonce),FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX IF NOT EXISTS c2c_shop_owner_events ON c2c_shop_events(owner,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_shop_status(
 owner TEXT PRIMARY KEY REFERENCES users(id), event INTEGER NOT NULL UNIQUE REFERENCES c2c_shop_events(seq),
 mode TEXT NOT NULL, due_ms INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_shop_due ON c2c_shop_status(due_ms,owner) WHERE due_ms IS NOT NULL;
CREATE TABLE IF NOT EXISTS c2c_shop_jobs(
 owner TEXT PRIMARY KEY REFERENCES users(id), event INTEGER NOT NULL UNIQUE REFERENCES c2c_shop_events(seq), turn_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_shop_job_turn ON c2c_shop_jobs(turn_ms,owner);
CREATE TABLE IF NOT EXISTS c2c_shop_pauses(
 listing TEXT NOT NULL, revision INTEGER NOT NULL, event INTEGER NOT NULL REFERENCES c2c_shop_events(seq),
 PRIMARY KEY(listing,revision), FOREIGN KEY(listing,revision) REFERENCES c2c_ad_changes(listing,revision)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_shop_pause_event ON c2c_shop_pauses(event);
CREATE TABLE IF NOT EXISTS c2c_shop_bookings(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) DEFERRABLE INITIALLY DEFERRED,
 event INTEGER NOT NULL REFERENCES c2c_shop_events(seq), accepted_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_shop_booking_event ON c2c_shop_bookings(event);
CREATE INDEX IF NOT EXISTS c2c_shop_receipts ON commands(uid,nonce) WHERE json_type(result,'$.businessEvent')='object';
CREATE TRIGGER IF NOT EXISTS c2c_shop_previous BEFORE INSERT ON c2c_shop_events
 WHEN NEW.previous IS NOT (SELECT event FROM c2c_shop_status WHERE owner=NEW.owner)
 BEGIN SELECT RAISE(ABORT,'shop hours changed'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_apply AFTER INSERT ON c2c_shop_events BEGIN
 INSERT INTO c2c_shop_status(owner,event,mode,due_ms) VALUES(NEW.owner,NEW.seq,NEW.mode,NEW.due_ms)
 ON CONFLICT(owner) DO UPDATE SET event=excluded.event,mode=excluded.mode,due_ms=excluded.due_ms;
 INSERT INTO c2c_shop_jobs(owner,event,turn_ms) SELECT NEW.owner,NEW.seq,NEW.recorded_ms
 WHERE NEW.mode='closed' AND COALESCE((SELECT mode FROM c2c_shop_events WHERE seq=NEW.previous),'open')<>'closed'
 AND EXISTS(SELECT 1 FROM c2c_ad_editions WHERE owner=NEW.owner AND state='online');
END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_event_fixed BEFORE UPDATE ON c2c_shop_events BEGIN SELECT RAISE(ABORT,'immutable shop hours event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_event_retained BEFORE DELETE ON c2c_shop_events BEGIN SELECT RAISE(ABORT,'retain shop hours event'); END;
CREATE VIEW IF NOT EXISTS c2c_shop_unavailable AS SELECT owner FROM c2c_shop_status
 WHERE mode<>'open' OR due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER);
DROP VIEW IF EXISTS c2c_available_merchants;
CREATE VIEW c2c_available_merchants AS SELECT b.* FROM bonded_merchants b
 WHERE NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=b.id)
 AND NOT EXISTS(SELECT 1 FROM c2c_shop_unavailable s WHERE s.owner=b.id);
CREATE TRIGGER IF NOT EXISTS c2c_shop_post_guard BEFORE INSERT ON ads
 WHEN NEW.active=1 AND EXISTS(SELECT 1 FROM c2c_shop_unavailable WHERE owner=NEW.owner)
 BEGIN SELECT RAISE(ABORT,'shop is unavailable for new offers'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_online_guard BEFORE UPDATE OF active ON ads
 WHEN NEW.active=1 AND OLD.active=0 AND EXISTS(SELECT 1 FROM c2c_shop_unavailable WHERE owner=NEW.owner)
 BEGIN SELECT RAISE(ABORT,'shop is unavailable for new offers'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_order_guard BEFORE INSERT ON p2p_orders
 WHEN EXISTS(SELECT 1 FROM ads a JOIN c2c_shop_status s ON s.owner=a.owner WHERE a.id=NEW.ad AND
 (s.mode<>'open' OR NOT EXISTS(
  SELECT 1 FROM c2c_shop_bookings b WHERE b.order_id=NEW.id AND b.event=s.event AND (s.due_ms IS NULL OR b.accepted_ms<s.due_ms))))
 BEGIN SELECT RAISE(ABORT,'new order requires a current open shop authorization'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_booking_fixed BEFORE UPDATE ON c2c_shop_bookings BEGIN SELECT RAISE(ABORT,'immutable shop order authorization'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_booking_retained BEFORE DELETE ON c2c_shop_bookings BEGIN SELECT RAISE(ABORT,'retain shop order authorization'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_pause_fixed BEFORE UPDATE ON c2c_shop_pauses BEGIN SELECT RAISE(ABORT,'immutable shop pause receipt'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shop_pause_retained BEFORE DELETE ON c2c_shop_pauses BEGIN SELECT RAISE(ABORT,'retain shop pause receipt'); END;
