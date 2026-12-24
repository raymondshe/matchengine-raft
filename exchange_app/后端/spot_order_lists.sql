CREATE TABLE IF NOT EXISTS spot_order_lists(
 seq INTEGER PRIMARY KEY, working_id TEXT NOT NULL UNIQUE REFERENCES orders(id), owner TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL, wallet TEXT NOT NULL CHECK(wallet='spot' OR (symbol IN('ETH','BTC','BNB','SOL') AND wallet=('margin:'||symbol))), side TEXT NOT NULL CHECK(side IN('buy','sell')),
 sizing TEXT NOT NULL CHECK(sizing IN('fixed','net')), specified INTEGER CHECK(specified>0),
 take_leg TEXT, stop_leg TEXT, stp TEXT NOT NULL, fee_revision INTEGER REFERENCES trade_fee_schedules(seq),
 state TEXT NOT NULL CHECK(state IN('waiting','activated','rejected','cancelled')), created_ms INTEGER NOT NULL,
 activation_seq INTEGER REFERENCES fills(seq), actual INTEGER CHECK(actual>=0), plan TEXT UNIQUE REFERENCES spot_plans(id),
 ended_ms INTEGER, reason TEXT NOT NULL DEFAULT '',
 CHECK((sizing='fixed')=(specified IS NOT NULL)),CHECK(take_leg IS NOT NULL OR stop_leg IS NOT NULL),
 CHECK((state='activated')=(plan IS NOT NULL)), CHECK((state='waiting')=(ended_ms IS NULL)),
 CHECK((state IN('activated','rejected'))=(activation_seq IS NOT NULL)),
 CHECK((activation_seq IS NULL)=(actual IS NULL))
);
CREATE INDEX IF NOT EXISTS spot_lists_owner ON spot_order_lists(owner,seq DESC);
CREATE INDEX IF NOT EXISTS spot_lists_market ON spot_order_lists(owner,wallet,symbol,seq DESC);
CREATE TRIGGER IF NOT EXISTS spot_list_working_ended AFTER UPDATE OF state ON orders
WHEN OLD.venue='spot' AND OLD.state='open' AND NEW.state NOT IN('open','filled')
BEGIN
 UPDATE spot_order_lists SET state='cancelled',ended_ms=CAST(unixepoch('subsec')*1000 AS INTEGER),
 reason=CASE WHEN NEW.state='expired_in_match' THEN '主单发生自成交保护，未足额成交'
  WHEN NEW.state='expired' THEN '主单已到期，未足额成交' ELSE '主单已撤销，未足额成交' END
 WHERE working_id=NEW.id AND state='waiting';
END;
CREATE TABLE IF NOT EXISTS spot_list_requests(
 working_id TEXT PRIMARY KEY REFERENCES orders(id), owner TEXT NOT NULL, nonce TEXT NOT NULL,
 UNIQUE(owner,nonce),FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_list_versions(
 working_id TEXT NOT NULL REFERENCES spot_order_lists(working_id), revision INTEGER NOT NULL CHECK(revision>0),
 plan TEXT NOT NULL UNIQUE REFERENCES spot_plans(id), PRIMARY KEY(working_id,revision)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS spot_list_first_plan AFTER UPDATE OF plan ON spot_order_lists
WHEN OLD.plan IS NULL AND NEW.plan IS NOT NULL BEGIN
 INSERT INTO spot_list_versions(working_id,revision,plan) VALUES(NEW.working_id,1,NEW.plan);
END;
CREATE TRIGGER IF NOT EXISTS spot_list_replaced_plan AFTER INSERT ON spot_plans WHEN NEW.replaces IS NOT NULL BEGIN
 INSERT INTO spot_list_versions(working_id,revision,plan)
 SELECT working_id,revision+1,NEW.id FROM spot_list_versions WHERE plan=NEW.replaces;
END;
CREATE INDEX IF NOT EXISTS spot_plan_replacement ON spot_plans(replaces) WHERE replaces IS NOT NULL;
