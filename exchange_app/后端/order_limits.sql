CREATE TABLE IF NOT EXISTS order_limit_versions(
 seq INTEGER PRIMARY KEY, scope TEXT NOT NULL CHECK(scope IN ('spot','margin','futures')),
 symbol TEXT NOT NULL CHECK(symbol IN ('BTC','ETH','BNB','SOL')),
 max_orders INTEGER NOT NULL CHECK(max_orders BETWEEN 1 AND 100000),
 max_algo INTEGER NOT NULL CHECK(max_algo BETWEEN 0 AND max_orders),
 max_lists INTEGER NOT NULL CHECK(max_lists BETWEEN 0 AND max_orders AND (scope<>'futures' OR max_lists=0)),
 previous INTEGER REFERENCES order_limit_versions(seq), actor TEXT NOT NULL REFERENCES users(id),
 reason TEXT NOT NULL CHECK(length(reason) BETWEEN 1 AND 200), at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS order_limit_history ON order_limit_versions(scope,symbol,seq DESC);
CREATE TRIGGER IF NOT EXISTS order_limit_keep_version BEFORE UPDATE ON order_limit_versions
 BEGIN SELECT RAISE(ABORT,'immutable order limit version'); END;
CREATE TRIGGER IF NOT EXISTS order_limit_retain_versions BEFORE DELETE ON order_limit_versions
 BEGIN SELECT RAISE(ABORT,'order limit history is retained'); END;
CREATE TRIGGER IF NOT EXISTS order_limit_predecessor BEFORE INSERT ON order_limit_versions
 WHEN NEW.previous IS NOT (SELECT MAX(seq) FROM order_limit_versions WHERE scope=NEW.scope AND symbol=NEW.symbol)
 BEGIN SELECT RAISE(ABORT,'order limit revision changed'); END;

CREATE VIEW IF NOT EXISTS order_limit_defaults(scope,orders,algo,lists) AS
 VALUES('spot',200,5,20),('margin',200,5,20),('futures',200,200,0);
CREATE VIEW IF NOT EXISTS order_limit_rules AS
 WITH symbols(symbol) AS (VALUES('BTC'),('ETH'),('BNB'),('SOL'))
 SELECT d.scope,s.symbol,COALESCE(v.seq,0) revision,COALESCE(v.max_orders,d.orders) max_orders,
 COALESCE(v.max_algo,d.algo) max_algo,COALESCE(v.max_lists,d.lists) max_lists
 FROM order_limit_defaults d CROSS JOIN symbols s LEFT JOIN order_limit_versions v
 ON v.seq=(SELECT MAX(h.seq) FROM order_limit_versions h WHERE h.scope=d.scope AND h.symbol=s.symbol);

-- Every term is a live financial record. Closed-order history is never scanned for headroom.
CREATE INDEX IF NOT EXISTS order_limits_open_book ON orders(uid,wallet,symbol) WHERE state='open';
CREATE INDEX IF NOT EXISTS order_limits_spot_plans ON spot_plans(uid,wallet,symbol) WHERE state IN ('armed','queued','working');
CREATE INDEX IF NOT EXISTS order_limits_waiting_lists ON spot_order_lists(owner,wallet,symbol) WHERE state='waiting';
CREATE INDEX IF NOT EXISTS order_limits_lot_exits ON exit_plans(uid,symbol) WHERE state='armed';
CREATE INDEX IF NOT EXISTS order_limits_entry_exits ON perp_entry_exits(uid,symbol) WHERE state IN ('waiting','armed');
CREATE INDEX IF NOT EXISTS order_limits_entry_queue ON perp_entry_attempts(parent) WHERE state IN ('queued','executing');
CREATE INDEX IF NOT EXISTS order_limit_admitted_commands ON commands(uid,json_extract(result,'$.id'))
 WHERE json_type(result,'$.orderCapacity')='object';
CREATE INDEX IF NOT EXISTS order_limit_rule_commands ON commands(json_extract(result,'$.orderLimitRule.revision'))
 WHERE json_type(result,'$.orderLimitRule')='object';
CREATE VIEW IF NOT EXISTS order_limit_receipts(owner,id,proof) AS
 SELECT uid,json_extract(result,'$.id'),json_extract(result,'$.orderCapacity') FROM commands
 WHERE json_type(result,'$.orderCapacity')='object';

-- Descendants following the same passive position share one authorization per leg,
-- even if a bilateral close carries the entitlement onto several smaller lots.
CREATE VIEW IF NOT EXISTS order_limit_protection AS
 SELECT p.uid,p.symbol,COALESCE(k.root,p.id) family,
 MAX(p.strategy='trailing' OR p.high_trigger IS NOT NULL)+MAX(p.low_trigger IS NOT NULL) legs
 FROM exit_plans p LEFT JOIN exit_coverage k ON k.plan=p.id
 WHERE p.state='armed' GROUP BY p.uid,p.symbol,COALESCE(k.root,p.id);
CREATE VIEW IF NOT EXISTS order_limit_components(owner,wallet,symbol,orders,algo,lists) AS
 SELECT uid,wallet,symbol,1,0,0 FROM orders WHERE state='open'
 UNION ALL
 SELECT p.uid,p.wallet,p.symbol,
 CASE p.state WHEN 'armed' THEN (p.take_kind IS NOT NULL AND p.take_kind<>'maker')+(p.stop_kind IS NOT NULL) WHEN 'queued' THEN 1 ELSE 0 END,
 CASE p.state WHEN 'armed' THEN (p.take_kind IS NOT NULL AND p.take_kind<>'maker')+(p.stop_kind IS NOT NULL) WHEN 'queued' THEN 1
 ELSE CASE p.winner WHEN 'takeProfit' THEN p.take_kind IS NOT NULL AND p.take_kind<>'maker' ELSE p.stop_kind IS NOT NULL END END,
 ((p.take_kind IS NOT NULL AND p.stop_kind IS NOT NULL) OR EXISTS(SELECT 1 FROM spot_list_versions v WHERE v.plan=p.id))
 FROM spot_plans p WHERE p.state IN ('armed','queued','working')
 UNION ALL
 SELECT owner,wallet,symbol,(take_leg IS NOT NULL)+(stop_leg IS NOT NULL),
 (take_leg IS NOT NULL AND json_extract(take_leg,'$.execution')<>'maker')+(stop_leg IS NOT NULL),1
 FROM spot_order_lists WHERE state='waiting'
 UNION ALL
 SELECT uid,'futures',symbol,1,1,0 FROM perp_conditional_orders WHERE state IN ('armed','queued')
 UNION ALL
 SELECT uid,'futures',symbol,legs,legs,0 FROM order_limit_protection
 UNION ALL
 SELECT uid,'futures',symbol,take_live+stop_live,take_live+stop_live,0 FROM perp_entry_exits WHERE state IN ('waiting','armed')
 UNION ALL
 SELECT p.uid,'futures',p.symbol,1,1,0 FROM perp_entry_exits p JOIN perp_entry_attempts a ON a.parent=p.seq
 WHERE p.state IN ('waiting','armed') AND a.state IN ('queued','executing');

-- Older writers do not send an admission receipt. Check the book they would actually
-- leave at the durable command boundary, after all substitutions and settlements.
CREATE VIEW IF NOT EXISTS order_limit_targets(id,owner,wallet,symbol) AS
 SELECT id,uid,wallet,symbol FROM orders WHERE state='open'
 UNION ALL SELECT working_id,owner,wallet,symbol FROM spot_order_lists WHERE state IN ('waiting','activated')
 UNION ALL SELECT order_id,uid,'futures',symbol FROM perp_entry_exits WHERE state IN ('waiting','armed')
 UNION ALL SELECT id,uid,wallet,symbol FROM spot_plans WHERE state IN ('armed','queued','working')
 UNION ALL SELECT id,uid,'futures',symbol FROM exit_plans WHERE state='armed'
 UNION ALL SELECT id,uid,'futures',symbol FROM perp_conditional_orders WHERE state IN ('armed','queued');
CREATE TRIGGER IF NOT EXISTS order_limit_legacy_commit BEFORE INSERT ON commands
 WHEN json_type(NEW.result,'$.orderCapacity') IS NULL AND (
 (json_type(NEW.result,'$.timeInForce')='text' AND json_type(NEW.result,'$.filled')='text' AND json_type(NEW.result,'$.amendment') IS NULL)
 OR json_type(NEW.result,'$.conditional')='object'
 OR (json_extract(NEW.result,'$.state')='armed' AND (json_type(NEW.result,'$.reserved')='text' OR json_type(NEW.result,'$.strategy')='text')))
 BEGIN
 SELECT RAISE(ABORT,'open order capacity exceeded') FROM order_limit_targets t JOIN order_limit_rules r
 ON r.scope=CASE t.wallet WHEN 'spot' THEN 'spot' WHEN 'futures' THEN 'futures' ELSE 'margin' END AND r.symbol=t.symbol
 WHERE t.id=json_extract(NEW.result,'$.id') AND t.owner=NEW.uid AND EXISTS(
 SELECT 1 FROM order_limit_components c WHERE c.owner=t.owner AND c.wallet=t.wallet AND c.symbol=t.symbol
 GROUP BY c.owner,c.wallet,c.symbol HAVING SUM(c.orders)>r.max_orders OR SUM(c.algo)>r.max_algo OR SUM(c.lists)>r.max_lists);
 END;
CREATE TRIGGER IF NOT EXISTS order_limit_keep_receipt BEFORE UPDATE OF result,uid,nonce,fingerprint ON commands
 WHEN (json_type(OLD.result,'$.orderCapacity')='object' OR json_type(OLD.result,'$.orderLimitRule')='object')
 AND (OLD.uid IS NOT NEW.uid OR OLD.nonce IS NOT NEW.nonce OR OLD.fingerprint IS NOT NEW.fingerprint
 OR json_extract(OLD.result,'$.id') IS NOT json_extract(NEW.result,'$.id')
 OR json_extract(OLD.result,'$.orderCapacity') IS NOT json_extract(NEW.result,'$.orderCapacity')
 OR json_extract(OLD.result,'$.orderLimitRule') IS NOT json_extract(NEW.result,'$.orderLimitRule'))
 BEGIN SELECT RAISE(ABORT,'order limit receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS order_limit_retain_receipt BEFORE DELETE ON commands
 WHEN json_type(OLD.result,'$.orderCapacity')='object' OR json_type(OLD.result,'$.orderLimitRule')='object'
 BEGIN SELECT RAISE(ABORT,'order limit receipt is retained'); END;
