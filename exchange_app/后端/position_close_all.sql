CREATE TABLE IF NOT EXISTS close_batches(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('running','done','stopped')),
 created_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL, turn_ms INTEGER NOT NULL,
 finished_ms INTEGER, reason TEXT NOT NULL DEFAULT '', orders INTEGER NOT NULL DEFAULT 0,
 conditions INTEGER NOT NULL DEFAULT 0, released INTEGER NOT NULL DEFAULT 0, UNIQUE(uid,nonce)
);
CREATE UNIQUE INDEX IF NOT EXISTS close_one_running ON close_batches(uid) WHERE state='running';
CREATE INDEX IF NOT EXISTS close_work ON close_batches(turn_ms,seq) WHERE state='running';
CREATE INDEX IF NOT EXISTS close_history ON close_batches(uid,seq DESC);
CREATE TABLE IF NOT EXISTS close_legs(
 seq INTEGER PRIMARY KEY, batch INTEGER NOT NULL REFERENCES close_batches(seq),
 root TEXT NOT NULL REFERENCES contracts(id), contract TEXT NOT NULL REFERENCES contracts(id),
 symbol TEXT NOT NULL, is_long INTEGER NOT NULL, requested INTEGER NOT NULL CHECK(requested>0),
 bound INTEGER NOT NULL CHECK(bound>0), moved INTEGER NOT NULL DEFAULT 0,
 filled INTEGER NOT NULL DEFAULT 0, other_closed INTEGER NOT NULL DEFAULT 0,
 child TEXT UNIQUE REFERENCES orders(id), state TEXT NOT NULL DEFAULT 'waiting'
 CHECK(state IN ('waiting','filled','partial','unfilled','settled','carried','stopped')),
 reason TEXT NOT NULL DEFAULT '', finished_ms INTEGER, CHECK(moved>=0 AND filled>=0 AND other_closed>=0
 AND moved<=requested-filled-other_closed), UNIQUE(batch,contract,is_long)
);
CREATE INDEX IF NOT EXISTS close_pending ON close_legs(batch,seq) WHERE state='waiting';
CREATE UNIQUE INDEX IF NOT EXISTS close_carry ON close_legs(contract,is_long) WHERE state='waiting';
CREATE INDEX IF NOT EXISTS close_legs_history ON close_legs(batch,seq DESC);
CREATE TABLE IF NOT EXISTS close_cancellations(
 seq INTEGER PRIMARY KEY, batch INTEGER NOT NULL REFERENCES close_batches(seq), kind TEXT NOT NULL,
 subject TEXT NOT NULL,symbol TEXT NOT NULL,side TEXT NOT NULL,quantity INTEGER,reserve INTEGER NOT NULL,
 UNIQUE(batch,kind,subject)
);
CREATE INDEX IF NOT EXISTS close_cancel_history ON close_cancellations(batch,kind,seq DESC);
CREATE INDEX IF NOT EXISTS close_open_orders ON orders(uid,seq) WHERE venue='perp' AND state='open';
CREATE INDEX IF NOT EXISTS close_armed_conditions ON exit_plans(uid,seq) WHERE state='armed';
CREATE TRIGGER IF NOT EXISTS close_stop_restricted AFTER UPDATE OF frozen,banned ON users
WHEN (NEW.frozen<>0 OR NEW.banned<>0) AND OLD.frozen=0 AND OLD.banned=0 BEGIN
 UPDATE close_batches SET state='stopped',reason='账户资金操作受限',finished_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE uid=NEW.id AND state='running';
END;
CREATE TRIGGER IF NOT EXISTS close_stop_legs AFTER UPDATE OF state ON close_batches
WHEN OLD.state='running' AND NEW.state='stopped' BEGIN
 UPDATE close_legs SET state='stopped',reason=NEW.reason,finished_ms=NEW.finished_ms
 WHERE batch=NEW.seq AND state='waiting';
END;
CREATE INDEX IF NOT EXISTS close_residual ON close_legs(batch,seq DESC)
 WHERE state<>'waiting' AND requested-moved-filled-other_closed>0;
CREATE INDEX IF NOT EXISTS close_executed ON close_legs(batch,seq DESC) WHERE filled>0;
CREATE INDEX IF NOT EXISTS close_old_plans ON close_cancellations(batch,seq DESC) WHERE kind<>'order';
CREATE TABLE IF NOT EXISTS close_totals(
 batch INTEGER NOT NULL REFERENCES close_batches(seq), symbol TEXT NOT NULL,is_long INTEGER NOT NULL,
 roots INTEGER NOT NULL,waiting INTEGER NOT NULL,original_units INTEGER NOT NULL,original_atoms INTEGER NOT NULL,
 fill_units INTEGER NOT NULL DEFAULT 0,fill_atoms INTEGER NOT NULL DEFAULT 0,
 settled_units INTEGER NOT NULL DEFAULT 0,settled_atoms INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(batch,symbol,is_long)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS close_totals_add AFTER INSERT ON close_legs BEGIN
 INSERT INTO close_totals(batch,symbol,is_long,roots,waiting,original_units,original_atoms)
 VALUES(NEW.batch,NEW.symbol,NEW.is_long,NEW.root=NEW.contract,1,
 (NEW.root=NEW.contract)*(NEW.requested/100000000),(NEW.root=NEW.contract)*(NEW.requested%100000000))
 ON CONFLICT(batch,symbol,is_long) DO UPDATE SET roots=roots+excluded.roots,waiting=waiting+1,
 original_units=original_units+excluded.original_units+(original_atoms+excluded.original_atoms)/100000000,
 original_atoms=(original_atoms+excluded.original_atoms)%100000000;
END;
CREATE TRIGGER IF NOT EXISTS close_totals_finish AFTER UPDATE OF state ON close_legs
WHEN OLD.state='waiting' AND NEW.state<>'waiting' BEGIN
 UPDATE close_totals SET waiting=waiting-1,fill_units=fill_units+NEW.filled/100000000+(fill_atoms+NEW.filled%100000000)/100000000,
 fill_atoms=(fill_atoms+NEW.filled%100000000)%100000000,
 settled_units=settled_units+NEW.other_closed/100000000+(settled_atoms+NEW.other_closed%100000000)/100000000,
 settled_atoms=(settled_atoms+NEW.other_closed%100000000)%100000000 WHERE batch=NEW.batch AND symbol=NEW.symbol AND is_long=NEW.is_long;
END;

CREATE INDEX IF NOT EXISTS close_wallet_journal ON movements(ref,seq) WHERE reason='全部平仓撤单解冻';
