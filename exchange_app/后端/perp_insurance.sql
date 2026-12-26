CREATE TABLE IF NOT EXISTS perp_liquidations(
 seq INTEGER PRIMARY KEY, contract TEXT NOT NULL UNIQUE REFERENCES contracts(id),
 origin TEXT NOT NULL REFERENCES contracts(id), symbol TEXT NOT NULL,
 buyer TEXT NOT NULL REFERENCES users(id), seller TEXT NOT NULL REFERENCES users(id),
 side TEXT NOT NULL CHECK(side IN('long','short')), route TEXT NOT NULL CHECK(route IN('book','paired','legacy')),
 mark INTEGER NOT NULL CHECK(mark>0), sample_ms INTEGER, closed_ms INTEGER NOT NULL,
 journal TEXT NOT NULL UNIQUE, risk_order TEXT REFERENCES orders(id), fill_seq INTEGER UNIQUE REFERENCES fills(seq),
 trigger_quantity INTEGER NOT NULL, trigger_long INTEGER NOT NULL, trigger_short INTEGER NOT NULL, basis_seq INTEGER,
 paid INTEGER NOT NULL CHECK(typeof(paid)='integer' AND paid>=0),
 CHECK((route='book')=(risk_order IS NOT NULL)), CHECK((route='legacy')=(sample_ms IS NULL))
);
CREATE INDEX IF NOT EXISTS perp_liq_buyer ON perp_liquidations(buyer,seq DESC);
CREATE INDEX IF NOT EXISTS perp_liq_seller ON perp_liquidations(seller,seq DESC);
CREATE INDEX IF NOT EXISTS perp_liq_symbol ON perp_liquidations(symbol,seq DESC);
CREATE INDEX IF NOT EXISTS perp_liq_origin ON perp_liquidations(origin,seq DESC);
CREATE INDEX IF NOT EXISTS perp_liq_order ON perp_liquidations(risk_order,seq) WHERE risk_order IS NOT NULL;
CREATE TABLE IF NOT EXISTS perp_insurance_entries(
 seq INTEGER PRIMARY KEY, ref TEXT NOT NULL UNIQUE, bucket TEXT NOT NULL CHECK(bucket IN('major','sol')),
 kind TEXT NOT NULL CHECK(kind IN('capital','cover')), uid TEXT NOT NULL REFERENCES users(id),
 contract TEXT UNIQUE REFERENCES contracts(id), delta INTEGER NOT NULL CHECK(typeof(delta)='integer'),
 balance_after INTEGER NOT NULL CHECK(typeof(balance_after)='integer' AND balance_after>=0), at_ms INTEGER NOT NULL,
 CHECK((kind='capital' AND delta>0 AND contract IS NULL) OR (kind='cover' AND delta<0 AND contract IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS perp_insurance_bucket ON perp_insurance_entries(bucket,seq DESC);
CREATE INDEX IF NOT EXISTS perp_insurance_ledger ON movements(ref,uid,wallet,seq)
 WHERE reason IN('合约保险基金注资扣款','合约保险基金注资','合约保险基金赔付','强平保险基金到账');
CREATE INDEX IF NOT EXISTS perp_liq_settlement_ledger ON movements(ref,uid)
 WHERE reason='逐仓合约盈亏结算';
CREATE TABLE IF NOT EXISTS perp_liq_cancellations(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), origin TEXT NOT NULL REFERENCES contracts(id),
 uid TEXT NOT NULL REFERENCES users(id), quantity INTEGER NOT NULL CHECK(quantity>0),
 released INTEGER NOT NULL CHECK(released>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_liq_cancel_origin ON perp_liq_cancellations(origin);
CREATE INDEX IF NOT EXISTS perp_risk_open_orders ON orders(uid,symbol,seq)
 WHERE venue='perp' AND state='open' AND intent='open';
CREATE INDEX IF NOT EXISTS perp_risk_order_release ON movements(ref,uid) WHERE reason='强平前撤回开仓余量';

CREATE INDEX IF NOT EXISTS perp_insurance_operator_log ON audit(target,actor) WHERE action='fund_insurance';
CREATE INDEX IF NOT EXISTS perp_insurance_pool_movements ON movements(uid,wallet,seq)
 WHERE uid='@reserve' AND wallet IN ('insurance:major','insurance:sol');
