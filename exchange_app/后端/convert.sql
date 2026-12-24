CREATE TABLE IF NOT EXISTS convert_plans(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, owner TEXT NOT NULL REFERENCES users(id),
 mode TEXT NOT NULL CHECK(mode IN('limit','recurring')), source TEXT NOT NULL, target TEXT NOT NULL,
 pay_wallet TEXT NOT NULL CHECK(pay_wallet IN('funding','spot')), receive_wallet TEXT NOT NULL CHECK(receive_wallet IN('funding','spot')),
 quantity INTEGER NOT NULL CHECK(quantity>0), minimum INTEGER NOT NULL DEFAULT 0, cadence TEXT NOT NULL DEFAULT '',
 created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL DEFAULT 0, first_cycle INTEGER NOT NULL DEFAULT 0 CHECK(first_cycle IN(0,1)), cycle INTEGER NOT NULL DEFAULT 0,
 due_ms INTEGER NOT NULL, wake_ms INTEGER NOT NULL, revision INTEGER NOT NULL DEFAULT 1,
 state TEXT NOT NULL CHECK(state IN('active','filled','cancelled','expired','paused','restricted')), reason TEXT NOT NULL DEFAULT '',
 CHECK(source<>target AND source IN('USDT','ETH','BTC','SOL','BNB') AND target IN('USDT','ETH','BTC','SOL','BNB')),
 CHECK((mode='limit' AND minimum>0 AND cadence='' AND expires_ms>created_ms AND cycle=0)
    OR (mode='recurring' AND minimum=0 AND cadence IN('day','week','month') AND expires_ms=0 AND cycle>=first_cycle))
);
CREATE TRIGGER IF NOT EXISTS convert_plan_terms BEFORE UPDATE OF id,owner,mode,source,target,pay_wallet,receive_wallet,quantity,minimum,cadence,created_ms,expires_ms,first_cycle ON convert_plans BEGIN SELECT RAISE(ABORT,'immutable convert authorization'); END;
CREATE TRIGGER IF NOT EXISTS convert_plan_keep BEFORE DELETE ON convert_plans BEGIN SELECT RAISE(ABORT,'immutable convert authorization'); END;
CREATE INDEX IF NOT EXISTS convert_owner_plans ON convert_plans(owner,seq);
CREATE INDEX IF NOT EXISTS convert_owner_active ON convert_plans(owner,seq) WHERE state IN('active','paused');
CREATE INDEX IF NOT EXISTS convert_plan_due ON convert_plans(wake_ms,seq) WHERE state='active';
CREATE INDEX IF NOT EXISTS convert_dealer_stock ON wallets(asset,free DESC,uid) WHERE wallet='convert_inventory' AND free>0;

CREATE TABLE IF NOT EXISTS convert_fills(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, quote_id TEXT UNIQUE, plan TEXT REFERENCES convert_plans(id),
 owner TEXT NOT NULL REFERENCES users(id), dealer TEXT NOT NULL REFERENCES users(id), mode TEXT NOT NULL CHECK(mode IN('instant','limit','recurring')),
 source TEXT NOT NULL, target TEXT NOT NULL, pay_wallet TEXT NOT NULL, receive_wallet TEXT NOT NULL, pay INTEGER NOT NULL CHECK(pay>0),
 receive INTEGER NOT NULL CHECK(receive>0), unit TEXT NOT NULL CHECK(unit IN('from','to')), requested INTEGER NOT NULL CHECK(requested>0),
 from_price INTEGER NOT NULL CHECK(from_price>0), to_price INTEGER NOT NULL CHECK(to_price>0), spread_bps INTEGER NOT NULL CHECK(spread_bps BETWEEN 0 AND 9999),
 from_mark_ms INTEGER NOT NULL, to_mark_ms INTEGER NOT NULL, quoted_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
 booked_ms INTEGER NOT NULL, slot_ms INTEGER NOT NULL, CHECK(owner<>dealer AND source<>target),
 CHECK((mode='instant' AND quote_id IS NOT NULL AND plan IS NULL AND expires_ms>booked_ms)
    OR (mode IN('limit','recurring') AND plan IS NOT NULL AND quote_id IS NULL AND unit='from' AND expires_ms=0)),
 UNIQUE(plan,slot_ms)
);
CREATE INDEX IF NOT EXISTS convert_owner_fills ON convert_fills(owner,seq);
CREATE TABLE IF NOT EXISTS convert_events(
 seq INTEGER PRIMARY KEY, owner TEXT NOT NULL REFERENCES users(id), plan TEXT REFERENCES convert_plans(id), fill TEXT UNIQUE REFERENCES convert_fills(id),
 action TEXT NOT NULL CHECK(action IN('created','filled','skipped','paused','resumed','cancelled','expired','restricted')),
 reason TEXT NOT NULL DEFAULT '', at_ms INTEGER NOT NULL, slot_ms INTEGER NOT NULL DEFAULT 0, missed INTEGER NOT NULL DEFAULT 0 CHECK(missed>=0),
 CHECK(plan IS NOT NULL OR fill IS NOT NULL), CHECK((action='filled')=(fill IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS convert_owner_events ON convert_events(owner,seq);
CREATE INDEX IF NOT EXISTS convert_plan_events ON convert_events(plan,seq);
CREATE TABLE IF NOT EXISTS convert_inventory_moves(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, owner TEXT NOT NULL REFERENCES users(id), asset TEXT NOT NULL,
 direction TEXT NOT NULL CHECK(direction IN('add','remove')), quantity INTEGER NOT NULL CHECK(quantity>0), at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS convert_inventory_owner ON convert_inventory_moves(owner,seq);
CREATE INDEX IF NOT EXISTS convert_movement_ref ON movements(ref,uid,wallet,asset,reason)
 WHERE reason IN('闪兑支付','闪兑到账','闪兑库存收入','闪兑库存支出','闪兑限价冻结','闪兑限价退回','闪兑库存划出','闪兑库存划入');
CREATE TRIGGER IF NOT EXISTS convert_fill_immutable BEFORE UPDATE ON convert_fills BEGIN SELECT RAISE(ABORT,'immutable convert fill'); END;
CREATE TRIGGER IF NOT EXISTS convert_fill_keep BEFORE DELETE ON convert_fills BEGIN SELECT RAISE(ABORT,'immutable convert fill'); END;
CREATE TRIGGER IF NOT EXISTS convert_event_immutable BEFORE UPDATE ON convert_events BEGIN SELECT RAISE(ABORT,'immutable convert event'); END;
CREATE TRIGGER IF NOT EXISTS convert_event_keep BEFORE DELETE ON convert_events BEGIN SELECT RAISE(ABORT,'immutable convert event'); END;
CREATE TRIGGER IF NOT EXISTS convert_inventory_immutable BEFORE UPDATE ON convert_inventory_moves BEGIN SELECT RAISE(ABORT,'immutable inventory receipt'); END;
CREATE TRIGGER IF NOT EXISTS convert_inventory_keep BEFORE DELETE ON convert_inventory_moves BEGIN SELECT RAISE(ABORT,'immutable inventory receipt'); END;
