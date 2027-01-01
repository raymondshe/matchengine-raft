CREATE TABLE IF NOT EXISTS bnb_fee_preferences(
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users(id), enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),
 after_fill INTEGER NOT NULL, at_ms INTEGER NOT NULL, futures_enabled INTEGER CHECK(futures_enabled IN(0,1))
);
CREATE INDEX IF NOT EXISTS bnb_preference_by_owner ON bnb_fee_preferences(uid,seq DESC);
CREATE INDEX IF NOT EXISTS bnb_preference_by_fill ON bnb_fee_preferences(uid,after_fill DESC,seq DESC);
CREATE INDEX IF NOT EXISTS bnb_fee_setting_audit ON audit(actor,target) WHERE action='set_bnb_fee';
CREATE TABLE IF NOT EXISTS bnb_fee_fills(
 seq INTEGER PRIMARY KEY, fill_seq INTEGER NOT NULL, order_id TEXT NOT NULL, uid TEXT NOT NULL REFERENCES users(id),
 preference INTEGER NOT NULL REFERENCES bnb_fee_preferences(seq), normal INTEGER NOT NULL CHECK(normal>0),
 bnb INTEGER NOT NULL CHECK(bnb>=0), asset_rate INTEGER NOT NULL CHECK(asset_rate>=0), bnb_rate INTEGER NOT NULL CHECK(bnb_rate>=0),
 asset_through INTEGER NOT NULL, bnb_through INTEGER NOT NULL, at_ms INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN('applied','pending','standard')), reason TEXT NOT NULL,
 settled_ms INTEGER, opening_cash INTEGER, opening_witness INTEGER REFERENCES movements(seq),
 closing_cash INTEGER, closing_witness INTEGER REFERENCES movements(seq),
 payment_move INTEGER UNIQUE REFERENCES movements(seq), refund_move INTEGER UNIQUE REFERENCES movements(seq),
 UNIQUE(fill_seq,order_id), FOREIGN KEY(fill_seq,order_id) REFERENCES trade_fill_fees(fill_seq,order_id)
);
CREATE INDEX IF NOT EXISTS bnb_fee_history ON bnb_fee_fills(uid,seq DESC);
CREATE INDEX IF NOT EXISTS bnb_fee_pending ON bnb_fee_fills(seq) WHERE state='pending';
CREATE INDEX IF NOT EXISTS bnb_fee_postings ON movements(ref,reason)
 WHERE reason IN('BNB抵扣成交手续费','平台BNB成交手续费','逐仓返还成交手续费','平台退回逐仓成交手续费');
CREATE TABLE IF NOT EXISTS bnb_fee_order_totals(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), native_offset TEXT NOT NULL, bnb_paid TEXT NOT NULL
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS bnb_fee_proofs AS SELECT seq AS bnb_id,fill_seq AS bnb_fill,order_id AS bnb_order,
 preference AS bnb_preference,normal AS bnb_normal,bnb AS bnb_amount,asset_rate AS bnb_asset_rate,bnb_rate AS bnb_rate,
 asset_through AS bnb_asset_through,bnb_through,at_ms AS bnb_at,state AS bnb_state,reason AS bnb_reason,settled_ms AS bnb_settled,
 payment_move AS bnb_payment,refund_move AS bnb_refund FROM bnb_fee_fills;
