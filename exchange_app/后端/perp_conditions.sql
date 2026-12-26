CREATE TABLE IF NOT EXISTS perp_trigger_rules(
 seq INTEGER PRIMARY KEY,symbol TEXT NOT NULL,bps INTEGER NOT NULL CHECK(bps BETWEEN 1 AND 10000),
 actor TEXT NOT NULL REFERENCES users(id),previous INTEGER REFERENCES perp_trigger_rules(seq),at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS perp_trigger_rule_market ON perp_trigger_rules(symbol,seq DESC);
-- One immutable pair of prices can qualify a whole FIFO of conditions.
CREATE TABLE IF NOT EXISTS perp_condition_events(
 seq INTEGER PRIMARY KEY,symbol TEXT NOT NULL,source TEXT NOT NULL CHECK(source IN ('contract','mark')),
 mark_price INTEGER,mark_ms INTEGER,trade_price INTEGER,trade_ms INTEGER,fill_seq INTEGER REFERENCES fills(seq),
 CHECK((mark_price IS NULL)=(mark_ms IS NULL)),CHECK((trade_price IS NULL)=(fill_seq IS NULL)),
 CHECK((trade_price IS NULL)=(trade_ms IS NULL)),CHECK(mark_price>0 AND trade_price>0),
 CHECK(CASE source WHEN 'mark' THEN mark_ms IS NOT NULL ELSE fill_seq IS NOT NULL END)
);
CREATE UNIQUE INDEX IF NOT EXISTS perp_condition_mark_event ON perp_condition_events(symbol,mark_ms) WHERE source='mark';
CREATE UNIQUE INDEX IF NOT EXISTS perp_condition_trade_event ON perp_condition_events(fill_seq) WHERE source='contract';
CREATE TABLE IF NOT EXISTS perp_conditional_orders(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),symbol TEXT NOT NULL,
 side TEXT NOT NULL CHECK(side IN ('buy','sell')),working TEXT NOT NULL CHECK(working IN ('contract','mark')),
 above INTEGER NOT NULL CHECK(above IN (0,1)),trigger_price INTEGER NOT NULL CHECK(trigger_price>0 AND trigger_price%1000000=0),
 reference INTEGER NOT NULL CHECK(reference>0),reference_ms INTEGER NOT NULL,reference_seq INTEGER REFERENCES fills(seq),
 quantity INTEGER NOT NULL CHECK(quantity>0 AND quantity%10000=0),leverage INTEGER NOT NULL CHECK(leverage IN (1,2,3,5,10)),
 execution TEXT NOT NULL CHECK(execution IN ('market','limit')),limit_price INTEGER,price_match TEXT,tif TEXT NOT NULL,
 deadline INTEGER,stp TEXT NOT NULL,fee_revision INTEGER NOT NULL,protect_bps INTEGER CHECK(protect_bps BETWEEN 1 AND 10000),
 rule_revision INTEGER REFERENCES perp_trigger_rules(seq),created_ms INTEGER NOT NULL,
 state TEXT NOT NULL DEFAULT 'armed' CHECK(state IN ('armed','queued','triggered','rejected','expired','cancelled')),
 event INTEGER REFERENCES perp_condition_events(seq),child TEXT UNIQUE REFERENCES orders(id),reason TEXT NOT NULL DEFAULT '',
 updated_ms INTEGER NOT NULL, CHECK((working='contract')=(reference_seq IS NOT NULL)),
 CHECK(CASE above WHEN 1 THEN trigger_price>reference ELSE trigger_price<reference END),
 CHECK((deadline IS NOT NULL)=(tif='GTD')),CHECK(tif IN ('GTC','IOC','FOK','GTX','GTD')),
 CHECK(CASE execution WHEN 'limit' THEN (limit_price IS NOT NULL)+(price_match IS NOT NULL)=1 ELSE limit_price IS NULL AND price_match IS NULL AND tif='IOC' END),
 CHECK((state='triggered')=(child IS NOT NULL)),CHECK(state!='armed' OR event IS NULL),CHECK(state NOT IN ('queued','triggered','rejected') OR event IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS perp_conditional_book ON perp_conditional_orders(symbol,working,above,trigger_price,seq) WHERE state='armed';
CREATE INDEX IF NOT EXISTS perp_conditional_queue ON perp_conditional_orders(symbol,event,seq) WHERE state='queued';
CREATE INDEX IF NOT EXISTS perp_conditional_customer ON perp_conditional_orders(uid,seq DESC);
CREATE INDEX IF NOT EXISTS perp_conditional_pending ON perp_conditional_orders(uid,symbol,side,seq) WHERE state IN ('armed','queued');
CREATE INDEX IF NOT EXISTS perp_conditional_deadline ON perp_conditional_orders(deadline,seq) WHERE deadline IS NOT NULL AND state IN ('armed','queued');
CREATE INDEX IF NOT EXISTS perp_conditional_receipt ON commands(uid,json_extract(result,'$.conditional.id')) WHERE json_type(result,'$.conditional')='object';
CREATE TRIGGER IF NOT EXISTS perp_conditional_terms BEFORE UPDATE OF id,uid,symbol,side,working,above,trigger_price,reference,reference_ms,reference_seq,quantity,leverage,execution,limit_price,price_match,tif,deadline,stp,fee_revision,protect_bps,rule_revision,created_ms ON perp_conditional_orders
BEGIN SELECT RAISE(ABORT,'immutable conditional terms'); END;
CREATE TRIGGER IF NOT EXISTS perp_conditional_account AFTER UPDATE OF frozen,banned ON users WHEN NEW.frozen OR NEW.banned BEGIN
 UPDATE perp_conditional_orders SET state='cancelled',updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER),reason='账户资金操作受限' WHERE uid=NEW.id AND state IN ('armed','queued');
END;
CREATE TRIGGER IF NOT EXISTS position_conditional_new AFTER INSERT ON perp_conditional_orders BEGIN
 INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol);
END;
CREATE TRIGGER IF NOT EXISTS position_conditional_change AFTER UPDATE OF state ON perp_conditional_orders WHEN OLD.state<>NEW.state BEGIN
 INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol);
END;
CREATE INDEX IF NOT EXISTS perp_conditions_observed ON perp_conditional_orders(event,seq) WHERE event IS NOT NULL;
CREATE INDEX IF NOT EXISTS perp_trigger_rule_ack ON commands(uid,json_extract(result,'$.triggerRule.revision')) WHERE json_type(result,'$.triggerRule')='object';

-- Ordinary contract prints can activate more conditions than fit in one writer turn.
-- Each plan already carries its triggering observation and immutable priority.
CREATE TABLE IF NOT EXISTS perp_conditional_dispatch(
 symbol TEXT PRIMARY KEY, received_ms INTEGER NOT NULL, turn_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS perp_admission_markets AS
 SELECT symbol FROM perp_busy_markets UNION ALL SELECT symbol FROM perp_conditional_dispatch;
