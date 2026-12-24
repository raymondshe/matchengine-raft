-- Customer-initiated, append-only trading limits. Payment and loan records remain authoritative.
CREATE TABLE IF NOT EXISTS trade_cooling(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),
 market TEXT NOT NULL CHECK(market IN('futures','margin')),days INTEGER NOT NULL CHECK(days IN(1,3,7,30)),
 started_ms INTEGER NOT NULL,until_ms INTEGER NOT NULL CHECK(until_ms=started_ms+days*86400000),
 nonce TEXT NOT NULL,request TEXT NOT NULL CHECK(json_valid(request)),receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 released INTEGER NOT NULL CHECK(typeof(released)='integer' AND released>=0),
 movement INTEGER UNIQUE REFERENCES movements(seq), order_tip INTEGER NOT NULL,condition_tip INTEGER NOT NULL,
 loan_tip INTEGER NOT NULL,leverage_tip INTEGER NOT NULL,margin_tip INTEGER NOT NULL,
 UNIQUE(uid,nonce),CHECK((released=0)=(movement IS NULL)),CHECK(market='futures' OR released=0)
);
CREATE INDEX IF NOT EXISTS cooling_latest ON trade_cooling(uid,market,until_ms DESC);
CREATE INDEX IF NOT EXISTS cooling_owner ON trade_cooling(uid,seq DESC);
CREATE INDEX IF NOT EXISTS cooling_market ON trade_cooling(market,seq DESC);
CREATE INDEX IF NOT EXISTS cooling_until ON trade_cooling(until_ms);
CREATE INDEX IF NOT EXISTS cooling_audit ON audit(target) WHERE action='trade_cooling';
CREATE TABLE IF NOT EXISTS trade_cooling_items(
 seq INTEGER PRIMARY KEY,period TEXT NOT NULL REFERENCES trade_cooling(id),
 kind TEXT NOT NULL CHECK(kind IN('order','conditional')),subject TEXT NOT NULL,
 symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('buy','sell')),quantity INTEGER NOT NULL CHECK(quantity>0),
 price INTEGER NOT NULL CHECK(price>0),reserve INTEGER NOT NULL CHECK(reserve>=0),prior TEXT NOT NULL,
 UNIQUE(kind,subject),CHECK((kind='order' AND prior='open') OR (kind='conditional' AND reserve=0 AND prior IN('armed','queued')))
);
CREATE INDEX IF NOT EXISTS cooling_item_page ON trade_cooling_items(period,seq);
CREATE TRIGGER IF NOT EXISTS cooling_no_overlap BEFORE INSERT ON trade_cooling WHEN EXISTS(
 SELECT 1 FROM trade_cooling WHERE uid=NEW.uid AND market=NEW.market AND until_ms>NEW.started_ms
) BEGIN SELECT RAISE(ABORT,'cooling period already active'); END;
CREATE TRIGGER IF NOT EXISTS cooling_fixed BEFORE UPDATE ON trade_cooling BEGIN SELECT RAISE(ABORT,'cooling period is final'); END;
CREATE TRIGGER IF NOT EXISTS cooling_keep BEFORE DELETE ON trade_cooling BEGIN SELECT RAISE(ABORT,'cooling history retained'); END;
CREATE TRIGGER IF NOT EXISTS cooling_item_fixed BEFORE UPDATE ON trade_cooling_items BEGIN SELECT RAISE(ABORT,'fixed cancellation'); END;
CREATE TRIGGER IF NOT EXISTS cooling_item_keep BEFORE DELETE ON trade_cooling_items BEGIN SELECT RAISE(ABORT,'retained cancellation'); END;
-- The application returns a human-readable message before attempting a restricted write.
-- Database guards also apply to any coexisting writer that has not loaded the feature yet.
CREATE TRIGGER IF NOT EXISTS cooling_perp_order BEFORE INSERT ON orders
WHEN NEW.venue='perp' AND NEW.intent='open' AND EXISTS(SELECT 1 FROM trade_cooling
 WHERE uid=NEW.uid AND market='futures' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
BEGIN SELECT RAISE(ABORT,'cooling futures'); END;
CREATE TRIGGER IF NOT EXISTS cooling_perp_plan BEFORE INSERT ON perp_conditional_orders
WHEN EXISTS(SELECT 1 FROM trade_cooling WHERE uid=NEW.uid AND market='futures' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
BEGIN SELECT RAISE(ABORT,'cooling conditional entry'); END;
CREATE TRIGGER IF NOT EXISTS cooling_loan BEFORE INSERT ON margin_loan_events
WHEN NEW.action='borrow' AND EXISTS(SELECT 1 FROM trade_cooling
 WHERE uid=NEW.uid AND market='margin' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
BEGIN SELECT RAISE(ABORT,'cooling borrow'); END;
CREATE TRIGGER IF NOT EXISTS cooling_leverage BEFORE INSERT ON position_leverage_changes
WHEN NEW.target>NEW.previous AND EXISTS(SELECT 1 FROM trade_cooling
 WHERE uid=NEW.uid AND market='futures' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
BEGIN SELECT RAISE(ABORT,'cooling leverage'); END;
CREATE TRIGGER IF NOT EXISTS cooling_collateral BEFORE INSERT ON position_margin_changes
WHEN NEW.direction='remove' AND EXISTS(SELECT 1 FROM trade_cooling
 WHERE uid=NEW.uid AND market='futures' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))
BEGIN SELECT RAISE(ABORT,'cooling collateral'); END;
