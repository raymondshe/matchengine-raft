CREATE TABLE IF NOT EXISTS trade_fee_schedules(
 seq INTEGER PRIMARY KEY, venue TEXT NOT NULL CHECK(venue IN ('spot','perp')), symbol TEXT NOT NULL,
 maker_ppm INTEGER NOT NULL CHECK(maker_ppm BETWEEN 0 AND 1000000),
 taker_ppm INTEGER NOT NULL CHECK(taker_ppm BETWEEN 0 AND 1000000),
 previous INTEGER REFERENCES trade_fee_schedules(seq), actor TEXT NOT NULL REFERENCES users(id), at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS trade_fee_current ON trade_fee_schedules(venue,symbol,seq DESC);
CREATE TABLE IF NOT EXISTS trade_order_fees(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq),
 remainder INTEGER NOT NULL DEFAULT 0 CHECK(remainder BETWEEN 0 AND 999999),
 paid TEXT NOT NULL DEFAULT '0', waived TEXT NOT NULL DEFAULT '0'
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS trade_order_fee_editions(
 order_id TEXT NOT NULL REFERENCES orders(id), after_fill INTEGER NOT NULL CHECK(after_fill>=0), revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq),
 PRIMARY KEY(order_id,after_fill)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS trade_fill_fees(
 venue TEXT NOT NULL, symbol TEXT NOT NULL, fill_seq INTEGER NOT NULL REFERENCES fills(seq), order_id TEXT NOT NULL REFERENCES orders(id),
 revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq), journal TEXT NOT NULL UNIQUE,
 carry_in INTEGER NOT NULL CHECK(carry_in BETWEEN 0 AND 999999), carry_out INTEGER NOT NULL CHECK(carry_out BETWEEN 0 AND 999999),
 paid INTEGER NOT NULL CHECK(typeof(paid)='integer' AND paid>=0), waived INTEGER NOT NULL CHECK(typeof(waived)='integer' AND waived>=0),
 available INTEGER CHECK(available IS NULL OR available>=0), balance_seq INTEGER REFERENCES movements(seq),
 PRIMARY KEY(fill_seq,order_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS trade_market_charges ON trade_fill_fees(venue,symbol,fill_seq DESC);
CREATE INDEX IF NOT EXISTS trade_fees_by_order ON trade_fill_fees(order_id,fill_seq);
CREATE INDEX IF NOT EXISTS trade_commission_movements ON movements(ref,uid,wallet,asset) WHERE reason IN ('成交手续费','平台成交手续费');
CREATE INDEX IF NOT EXISTS trade_commission_cash ON movements(uid,wallet,seq) WHERE uid='@reserve' AND wallet='commissions';
CREATE INDEX IF NOT EXISTS trade_fee_operator_record ON audit(target,actor) WHERE action='set_trade_fees';
CREATE TABLE IF NOT EXISTS trade_spot_plan_fees(
 plan TEXT PRIMARY KEY REFERENCES spot_plans(id), revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS trade_exit_plan_fees(
 plan TEXT PRIMARY KEY REFERENCES exit_plans(id), revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS trade_batch_fees(
 batch INTEGER NOT NULL REFERENCES close_batches(seq), symbol TEXT NOT NULL, revision INTEGER NOT NULL REFERENCES trade_fee_schedules(seq),
 PRIMARY KEY(batch,symbol)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS trade_fee_close_balance ON movements(uid,seq DESC) WHERE wallet='futures' AND asset='USDT';
