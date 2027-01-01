-- Each interval starts when an order enters paid and ends when it leaves paid.
CREATE TABLE IF NOT EXISTS c2c_release_epoch(singleton INTEGER PRIMARY KEY CHECK(singleton=1), after_event INTEGER NOT NULL CHECK(after_event>=0));
CREATE TABLE IF NOT EXISTS c2c_release_periods(
 seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL REFERENCES p2p_orders(id), buyer TEXT NOT NULL REFERENCES users(id),
 seller TEXT NOT NULL REFERENCES users(id), opened INTEGER UNIQUE REFERENCES c2c_order_events(seq),
 ended INTEGER UNIQUE REFERENCES c2c_order_events(seq), migrated INTEGER NOT NULL CHECK(migrated IN (0,1)),
 CHECK(buyer<>seller), CHECK(migrated=1 OR opened IS NOT NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_release_active_order ON c2c_release_periods(order_id) WHERE ended IS NULL;
CREATE INDEX IF NOT EXISTS c2c_release_seller_queue ON c2c_release_periods(seller,seq) WHERE ended IS NULL;
CREATE INDEX IF NOT EXISTS c2c_release_platform_queue ON c2c_release_periods(seq) WHERE ended IS NULL;
CREATE INDEX IF NOT EXISTS c2c_release_order_period ON c2c_release_periods(order_id,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_release_notices(
 seq INTEGER PRIMARY KEY, period INTEGER NOT NULL REFERENCES c2c_release_periods(seq), order_id TEXT NOT NULL REFERENCES p2p_orders(id),
 recipient TEXT NOT NULL REFERENCES users(id), event TEXT NOT NULL CHECK(event IN('paid','resumed','remind')),
 actor TEXT REFERENCES users(id), nonce TEXT, previous INTEGER REFERENCES c2c_release_notices(seq),
 at_ms INTEGER NOT NULL, mail_id TEXT NOT NULL UNIQUE DEFAULT(lower(hex(randomblob(16)))),
 state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN('queued','sending','sent','obsolete','unbound')),
 ready_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,lease TEXT,delivered_ms INTEGER,transport TEXT,
 CHECK((event='remind')=(actor IS NOT NULL) AND (event='remind')=(nonce IS NOT NULL)),
 CHECK(event='remind' OR previous IS NULL), UNIQUE(actor,nonce),
 FOREIGN KEY(actor,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_release_entry_notice ON c2c_release_notices(period) WHERE event<>'remind';
CREATE UNIQUE INDEX IF NOT EXISTS c2c_release_reminder_version ON c2c_release_notices(period,COALESCE(previous,0)) WHERE event='remind';
CREATE INDEX IF NOT EXISTS c2c_release_recent_reminder ON c2c_release_notices(period,seq DESC) WHERE event='remind';
CREATE INDEX IF NOT EXISTS c2c_release_notice_order ON c2c_release_notices(order_id,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_release_mail_due ON c2c_release_notices(ready_ms,seq) WHERE state IN('queued','sending');
CREATE INDEX IF NOT EXISTS c2c_release_mail_closable ON c2c_release_notices(period) WHERE state IN('queued','sending');
CREATE INDEX IF NOT EXISTS c2c_paid_event_order ON c2c_order_events(order_id,seq) WHERE state='paid';
CREATE INDEX IF NOT EXISTS c2c_seller_release_events ON c2c_order_events(seq) WHERE action='release';
CREATE INDEX IF NOT EXISTS c2c_remind_operations ON c2c_operations(uid,nonce) WHERE action='release_remind' AND status='posted';
CREATE TRIGGER IF NOT EXISTS c2c_release_enter AFTER INSERT ON c2c_order_events
 WHEN NEW.state='paid' BEGIN
 INSERT INTO c2c_release_periods(order_id,buyer,seller,opened,migrated)
 SELECT NEW.order_id,buyer,seller,NEW.seq,0 FROM p2p_orders WHERE id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_release_notify AFTER INSERT ON c2c_release_periods WHEN NEW.migrated=0 BEGIN
 INSERT INTO c2c_release_notices(period,order_id,recipient,event,at_ms,ready_ms)
 SELECT NEW.seq,NEW.order_id,NEW.seller,CASE e.previous WHEN 'disputed' THEN 'resumed' ELSE 'paid' END,e.at_ms,e.at_ms
 FROM c2c_order_events e WHERE e.seq=NEW.opened;
END;
CREATE TRIGGER IF NOT EXISTS c2c_release_leave AFTER INSERT ON c2c_order_events
 WHEN NEW.previous='paid' AND NEW.state<>'paid' BEGIN
 UPDATE c2c_release_periods SET ended=NEW.seq WHERE order_id=NEW.order_id AND ended IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS c2c_release_retire_mail AFTER UPDATE OF ended ON c2c_release_periods
 WHEN OLD.ended IS NULL AND NEW.ended IS NOT NULL BEGIN
 UPDATE c2c_release_notices SET state='obsolete' WHERE period=NEW.seq AND state IN('queued','sending');
END;
CREATE TRIGGER IF NOT EXISTS c2c_release_keep_period BEFORE DELETE ON c2c_release_periods BEGIN SELECT RAISE(ABORT,'retained release interval'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_fixed_period BEFORE UPDATE OF seq,order_id,buyer,seller,opened,migrated ON c2c_release_periods BEGIN SELECT RAISE(ABORT,'immutable release interval'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_end_once BEFORE UPDATE OF ended ON c2c_release_periods
 WHEN OLD.ended IS NOT NULL OR NOT EXISTS(SELECT 1 FROM c2c_order_events e WHERE e.seq=NEW.ended AND e.order_id=OLD.order_id AND e.previous='paid' AND e.state<>'paid')
 BEGIN SELECT RAISE(ABORT,'invalid close of release interval'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_fixed_notice BEFORE UPDATE OF seq,period,order_id,recipient,event,actor,nonce,previous,at_ms,mail_id ON c2c_release_notices BEGIN SELECT RAISE(ABORT,'immutable C2C notification'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_keep_notice BEFORE DELETE ON c2c_release_notices BEGIN SELECT RAISE(ABORT,'retained C2C notification'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_boundary_fixed BEFORE UPDATE ON c2c_release_epoch BEGIN SELECT RAISE(ABORT,'immutable release boundary'); END;
CREATE TRIGGER IF NOT EXISTS c2c_release_boundary_keep BEFORE DELETE ON c2c_release_epoch BEGIN SELECT RAISE(ABORT,'retained release boundary'); END;

-- Public timings contain no payment references or party contact information.
CREATE TABLE IF NOT EXISTS c2c_merchant_timings(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id), event INTEGER NOT NULL UNIQUE REFERENCES c2c_order_events(seq),
 merchant TEXT NOT NULL REFERENCES users(id), kind TEXT NOT NULL CHECK(kind IN('pay','release')),
 finished_ms INTEGER NOT NULL, elapsed_ms INTEGER NOT NULL CHECK(elapsed_ms>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_timing_window ON c2c_merchant_timings(merchant,finished_ms,kind,elapsed_ms);
CREATE TABLE IF NOT EXISTS c2c_timing_days(
 merchant TEXT NOT NULL REFERENCES users(id), day INTEGER NOT NULL, kind TEXT NOT NULL,
 samples INTEGER NOT NULL CHECK(samples>0), total_ms INTEGER NOT NULL CHECK(total_ms>=0 AND typeof(total_ms)='integer'),
 PRIMARY KEY(merchant,day,kind)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_timing_day AFTER INSERT ON c2c_merchant_timings BEGIN
 INSERT INTO c2c_timing_days(merchant,day,kind,samples,total_ms) VALUES(NEW.merchant,NEW.finished_ms/86400000,NEW.kind,1,NEW.elapsed_ms)
 ON CONFLICT(merchant,day,kind) DO UPDATE SET samples=samples+1,total_ms=total_ms+excluded.total_ms;
END;
CREATE TRIGGER IF NOT EXISTS c2c_timing_fixed BEFORE UPDATE ON c2c_merchant_timings BEGIN SELECT RAISE(ABORT,'immutable trade timing'); END;
CREATE TRIGGER IF NOT EXISTS c2c_timing_keep BEFORE DELETE ON c2c_merchant_timings BEGIN SELECT RAISE(ABORT,'retained trade timing'); END;
