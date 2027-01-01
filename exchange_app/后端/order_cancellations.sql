CREATE TABLE IF NOT EXISTS order_cancel_batches(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),nonce TEXT NOT NULL,
 wallet TEXT NOT NULL,symbol TEXT NOT NULL,side TEXT NOT NULL,category TEXT NOT NULL,
 reviewed INTEGER NOT NULL,created_ms INTEGER NOT NULL,UNIQUE(uid,nonce)
);
CREATE INDEX IF NOT EXISTS order_cancel_batches_owner ON order_cancel_batches(uid,seq DESC);
CREATE TABLE IF NOT EXISTS order_cancel_items(
 seq INTEGER PRIMARY KEY,batch INTEGER NOT NULL REFERENCES order_cancel_batches(seq),kind TEXT NOT NULL,
 subject TEXT NOT NULL,order_id TEXT REFERENCES orders(id),symbol TEXT NOT NULL,side TEXT NOT NULL,
 asset TEXT NOT NULL,quantity INTEGER,filled INTEGER NOT NULL DEFAULT 0,
 order_hold INTEGER NOT NULL,plan_hold INTEGER NOT NULL,repay_cap INTEGER NOT NULL,
 repaid INTEGER NOT NULL DEFAULT 0,repay_reference TEXT UNIQUE REFERENCES margin_loan_events(reference),
 CHECK(order_hold>=0 AND plan_hold>=0 AND repay_cap BETWEEN 0 AND (order_hold+plan_hold) AND repaid BETWEEN 0 AND repay_cap),
 CHECK((repaid=0)=(repay_reference IS NULL)), UNIQUE(batch,kind,subject)
);
CREATE UNIQUE INDEX IF NOT EXISTS order_cancel_one_child ON order_cancel_items(batch,order_id) WHERE order_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS order_cancel_page ON order_cancel_items(batch,seq DESC);
CREATE INDEX IF NOT EXISTS order_cancel_abandoned ON commands(uid,fingerprint) WHERE fingerprint GLOB 'cancel-orders-abandoned/*';
CREATE INDEX IF NOT EXISTS order_cancel_journal ON movements(ref,asset) WHERE reason='批量撤单解冻';
CREATE INDEX IF NOT EXISTS order_cancel_open ON orders(uid,wallet,symbol,side,seq) WHERE state='open';
CREATE INDEX IF NOT EXISTS order_cancel_spot ON spot_plans(uid,wallet,symbol,side,seq) WHERE state IN ('armed','queued','working');
CREATE INDEX IF NOT EXISTS order_cancel_exit ON exit_plans(uid,symbol,seq) WHERE state='armed';
