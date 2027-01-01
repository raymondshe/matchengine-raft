CREATE TABLE IF NOT EXISTS spot_plans(
  seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
  symbol TEXT NOT NULL, wallet TEXT NOT NULL, side TEXT NOT NULL CHECK(side IN ('buy','sell')),
  quantity INTEGER NOT NULL CHECK(quantity>0),
  take_kind TEXT, take_trigger INTEGER, take_price INTEGER, take_tif TEXT,
  stop_kind TEXT, stop_trigger INTEGER, stop_price INTEGER, stop_tif TEXT,
  high_trigger INTEGER GENERATED ALWAYS AS (CASE side WHEN 'sell' THEN take_trigger ELSE stop_trigger END) VIRTUAL,
  low_trigger INTEGER GENERATED ALWAYS AS (CASE side WHEN 'sell' THEN stop_trigger ELSE take_trigger END) VIRTUAL,
  reference_price INTEGER NOT NULL, reference_seq INTEGER NOT NULL REFERENCES fills(seq), created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
  maker_id TEXT REFERENCES orders(id), child_id TEXT REFERENCES orders(id), replaces TEXT REFERENCES spot_plans(id),
  reserve INTEGER NOT NULL CHECK(reserve>=0),
  state TEXT NOT NULL CHECK(state IN ('armed','queued','working','filled','cancelled','expired')),
  winner TEXT CHECK(winner IN ('takeProfit','stopLoss')), observed_price INTEGER, observed_seq INTEGER REFERENCES fills(seq), observed_ms INTEGER, reason TEXT NOT NULL DEFAULT '',
  CHECK(take_kind IN ('maker','market','limit')), CHECK(stop_kind IN ('market','limit')),
  CHECK(take_kind IS NOT NULL OR stop_kind IS NOT NULL),
  CHECK(high_trigger IS NULL OR low_trigger IS NULL OR high_trigger>low_trigger)
);
CREATE INDEX IF NOT EXISTS spot_plan_high ON spot_plans(symbol,high_trigger) WHERE state='armed' AND high_trigger IS NOT NULL;
CREATE INDEX IF NOT EXISTS spot_plan_low ON spot_plans(symbol,low_trigger) WHERE state='armed' AND low_trigger IS NOT NULL;
CREATE INDEX IF NOT EXISTS spot_plan_queue ON spot_plans(symbol,observed_seq,seq) WHERE state='queued';
CREATE UNIQUE INDEX IF NOT EXISTS spot_plan_maker ON spot_plans(maker_id) WHERE maker_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS spot_plan_child ON spot_plans(child_id) WHERE child_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS spot_plan_owner ON spot_plans(uid,seq DESC);
CREATE INDEX IF NOT EXISTS spot_plan_wallet ON spot_plans(uid,wallet,seq DESC);
CREATE INDEX IF NOT EXISTS spot_plan_active ON spot_plans(uid,wallet,seq) WHERE state IN ('armed','working');
CREATE TABLE IF NOT EXISTS spot_condition_reductions(
 seq INTEGER PRIMARY KEY, reference TEXT NOT NULL UNIQUE, plan TEXT NOT NULL REFERENCES spot_plans(id),
 order_id TEXT REFERENCES orders(id), stage TEXT NOT NULL CHECK(stage IN ('armed','working')),
 old_total INTEGER NOT NULL, old_left INTEGER NOT NULL, new_left INTEGER NOT NULL,
 filled INTEGER NOT NULL, prevented INTEGER NOT NULL, book_before INTEGER NOT NULL, book_after INTEGER NOT NULL,
 extra_before INTEGER NOT NULL, extra_after INTEGER NOT NULL, at_ms INTEGER NOT NULL,
 market_seq INTEGER NOT NULL REFERENCES fills(seq), nonce TEXT NOT NULL,
 CHECK(new_left>0 AND new_left<old_left AND old_total=old_left+filled+prevented),
 CHECK(book_before>=book_after AND book_after>=0 AND extra_before>=extra_after AND extra_after>=0)
);
CREATE INDEX IF NOT EXISTS spot_reductions_plan ON spot_condition_reductions(plan,seq DESC);
CREATE INDEX IF NOT EXISTS spot_reduction_journal ON movements(ref) WHERE reason='条件委托减量解冻';
DROP TRIGGER IF EXISTS spot_plan_child_done;
CREATE TRIGGER IF NOT EXISTS spot_plan_child_done_v2 AFTER UPDATE OF state ON orders
WHEN OLD.venue='spot' AND OLD.state='open' AND NEW.state<>'open'
BEGIN
  UPDATE spot_plans SET state=CASE NEW.state WHEN 'expired_in_match' THEN 'expired' ELSE NEW.state END,
    reason=CASE WHEN NEW.state='expired_in_match' THEN '子单因自成交保护到期' WHEN NEW.state='cancelled' THEN '子单剩余委托已撤销' ELSE reason END,updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
  WHERE child_id=NEW.id AND state='working';
END;
