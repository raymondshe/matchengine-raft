-- One explicit authorization for an exact set of USD-M lots. Frozen history
-- is separate from the disposable, replayable feed cursor.
CREATE TABLE IF NOT EXISTS pnl_targets(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL,request TEXT NOT NULL CHECK(json_valid(request)),created_ms INTEGER NOT NULL,
 source TEXT NOT NULL CHECK(source IN('mark','contract')),profit INTEGER CHECK(profit>0),loss INTEGER CHECK(loss>0),
 expires_ms INTEGER NOT NULL CHECK(expires_ms>created_ms),
 previous TEXT UNIQUE REFERENCES pnl_targets(id),
 initial TEXT NOT NULL CHECK(json_valid(initial)),
 state TEXT NOT NULL DEFAULT 'armed' CHECK(state IN('armed','profit','loss','cancelled','changed','expired','replaced','restricted','manual','fees')),
 finished_ms INTEGER,reason TEXT NOT NULL DEFAULT '',batch TEXT UNIQUE REFERENCES close_batches(id),
 decision TEXT CHECK(decision IS NULL OR json_valid(decision)),cancel_nonce TEXT,
 CHECK(profit IS NOT NULL OR loss IS NOT NULL),CHECK((state='armed')=(finished_ms IS NULL)),
 CHECK((state IN('profit','loss'))=(batch IS NOT NULL)),CHECK((batch IS NULL)=(decision IS NULL)),
 CHECK((state='cancelled')=(cancel_nonce IS NOT NULL)),UNIQUE(uid,nonce),UNIQUE(uid,cancel_nonce)
);
CREATE UNIQUE INDEX IF NOT EXISTS pnl_one_watch ON pnl_targets(uid) WHERE state='armed';
CREATE INDEX IF NOT EXISTS pnl_person ON pnl_targets(uid,seq DESC);
CREATE INDEX IF NOT EXISTS pnl_deadline ON pnl_targets(expires_ms,seq) WHERE state='armed';
CREATE TABLE IF NOT EXISTS pnl_scopes(
 plan TEXT NOT NULL REFERENCES pnl_targets(id),symbol TEXT NOT NULL,revision INTEGER NOT NULL,
 PRIMARY KEY(plan,symbol)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pnl_symbol ON pnl_scopes(symbol,plan);
CREATE TABLE IF NOT EXISTS pnl_watch(
 plan TEXT PRIMARY KEY REFERENCES pnl_targets(id),uid TEXT NOT NULL UNIQUE,
 source TEXT NOT NULL,cursor INTEGER NOT NULL CHECK(cursor>=0),
 samples TEXT NOT NULL CHECK(json_valid(samples)),dirty INTEGER NOT NULL DEFAULT 0,turn_ms INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pnl_watch_due ON pnl_watch(turn_ms,cursor);
CREATE INDEX IF NOT EXISTS pnl_watch_cursor ON pnl_watch(cursor);
CREATE INDEX IF NOT EXISTS pnl_watch_source ON pnl_watch(source);
-- Prices are queued once per book update, never once per account. A watched
-- intermediate price survives another print and a restart until processed.
CREATE TABLE IF NOT EXISTS pnl_ticks(
 seq INTEGER PRIMARY KEY AUTOINCREMENT,symbol TEXT NOT NULL,price INTEGER NOT NULL CHECK(price>0),
 observed INTEGER NOT NULL,fill INTEGER REFERENCES fills(seq),recorded INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS pnl_tick_mark AFTER INSERT ON mark_samples
 WHEN EXISTS(SELECT 1 FROM pnl_watch) BEGIN
 INSERT INTO pnl_ticks(symbol,price,observed,recorded) VALUES(NEW.symbol,NEW.price,NEW.observed_ms,CAST(unixepoch('subsec')*1000 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS pnl_tick_trade AFTER INSERT ON fills
 WHEN NEW.venue='perp' AND EXISTS(SELECT 1 FROM pnl_watch WHERE source='contract') BEGIN
 INSERT INTO pnl_ticks(symbol,price,observed,fill,recorded)
 VALUES(NEW.symbol,NEW.price,NEW.created*1000+COALESCE(NEW.subsecond_ms,0),NEW.seq,CAST(unixepoch('subsec')*1000 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS pnl_finish AFTER UPDATE OF state ON pnl_targets
 WHEN OLD.state='armed' AND NEW.state!='armed' BEGIN
 DELETE FROM pnl_watch WHERE plan=OLD.id;
 INSERT INTO audit(actor,action,target,reason,created) VALUES(NEW.uid,'pnl_target_end',NEW.id,NEW.state,NEW.finished_ms/1000);
END;
CREATE TRIGGER IF NOT EXISTS pnl_immutable BEFORE UPDATE ON pnl_targets
 WHEN OLD.state!='armed' OR NEW.state='armed' OR
 (NEW.seq,NEW.id,NEW.uid,NEW.nonce,NEW.request,NEW.created_ms,NEW.source,NEW.profit,NEW.loss,NEW.expires_ms,NEW.previous,NEW.initial)
 IS NOT (OLD.seq,OLD.id,OLD.uid,OLD.nonce,OLD.request,OLD.created_ms,OLD.source,OLD.profit,OLD.loss,OLD.expires_ms,OLD.previous,OLD.initial)
 BEGIN SELECT RAISE(ABORT,'immutable pnl target'); END;
CREATE TRIGGER IF NOT EXISTS pnl_keep BEFORE DELETE ON pnl_targets BEGIN SELECT RAISE(ABORT,'pnl receipt retained'); END;
CREATE TRIGGER IF NOT EXISTS pnl_scope_fixed BEFORE UPDATE ON pnl_scopes BEGIN SELECT RAISE(ABORT,'immutable pnl scope'); END;
CREATE TRIGGER IF NOT EXISTS pnl_scope_keep BEFORE DELETE ON pnl_scopes BEGIN SELECT RAISE(ABORT,'pnl scope retained'); END;
CREATE TRIGGER IF NOT EXISTS pnl_restrict AFTER UPDATE OF frozen,banned ON users
 WHEN NEW.frozen OR NEW.banned BEGIN
 UPDATE pnl_targets SET state='restricted',reason='账户受限，原计划已停止',finished_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE uid=NEW.id AND state='armed';
END;
CREATE TRIGGER IF NOT EXISTS pnl_open AFTER INSERT ON contracts WHEN NEW.state='open' BEGIN
 UPDATE pnl_targets SET state='changed',reason='新增或换手产生新仓位，请重新核对',finished_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE uid IN(NEW.buyer,NEW.seller) AND state='armed';
END;
CREATE TRIGGER IF NOT EXISTS pnl_change AFTER UPDATE OF buyer,seller,entry,state,quantity,symbol ON contracts
 WHEN OLD.state='open' AND (OLD.buyer,OLD.seller,OLD.entry,OLD.state,OLD.quantity,OLD.symbol)
 IS NOT (NEW.buyer,NEW.seller,NEW.entry,NEW.state,NEW.quantity,NEW.symbol) BEGIN
 UPDATE pnl_targets SET state='changed',reason='仓位已平仓、减量或换手，请重新核对',finished_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE uid IN(OLD.buyer,OLD.seller,NEW.buyer,NEW.seller) AND state='armed';
END;
-- A collateral change affects the settlement cap. Start with a fresh frame
-- instead of applying a price observed against the previous collateral.
CREATE TRIGGER IF NOT EXISTS pnl_collateral AFTER UPDATE OF long_margin,short_margin ON contracts
 WHEN NEW.state='open' AND (OLD.long_margin,OLD.short_margin) IS NOT (NEW.long_margin,NEW.short_margin) BEGIN
 UPDATE pnl_watch SET dirty=1 WHERE uid IN(NEW.buyer,NEW.seller);
END;
CREATE TRIGGER IF NOT EXISTS pnl_fee_change AFTER INSERT ON trade_fee_schedules WHEN NEW.venue='perp' BEGIN
 UPDATE pnl_targets SET state='fees',reason='合约费率已调整，请确认最新费率',finished_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE state='armed' AND id IN (SELECT plan FROM pnl_scopes WHERE symbol=NEW.symbol);
END;
