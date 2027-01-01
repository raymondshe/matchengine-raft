CREATE TABLE IF NOT EXISTS c2c_reviews(
 seq INTEGER PRIMARY KEY,
 order_id TEXT NOT NULL REFERENCES p2p_orders(id), phase TEXT NOT NULL CHECK(phase IN ('escrow','after_sale')),
 origin_state TEXT NOT NULL, issue TEXT NOT NULL, opened_by TEXT REFERENCES users(id), created INTEGER NOT NULL,
 state TEXT NOT NULL DEFAULT 'open' CHECK(state IN ('open','closed')),
 restricted_uid TEXT REFERENCES users(id), restricted_at INTEGER,
 result TEXT, conclusion TEXT, closed_by TEXT REFERENCES users(id), finished INTEGER,
 agreement_id TEXT, agreement_by TEXT REFERENCES users(id), agreement_text TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_one_open_review ON c2c_reviews(order_id) WHERE state='open';
CREATE UNIQUE INDEX IF NOT EXISTS c2c_aftersale_issue ON c2c_reviews(order_id,opened_by,issue) WHERE phase='after_sale';
CREATE INDEX IF NOT EXISTS c2c_reviews_history ON c2c_reviews(order_id,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_reviews_queue ON c2c_reviews(state,phase,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_review_rooms(
 ticket TEXT PRIMARY KEY REFERENCES tickets(id),review_seq INTEGER NOT NULL REFERENCES c2c_reviews(seq),
 party TEXT NOT NULL REFERENCES users(id),UNIQUE(review_seq,party)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_evidence(
 seq INTEGER PRIMARY KEY,review_seq INTEGER NOT NULL REFERENCES c2c_reviews(seq),sender TEXT NOT NULL REFERENCES users(id),
 original_hash TEXT,digest TEXT NOT NULL,created INTEGER NOT NULL,width INTEGER NOT NULL,height INTEGER NOT NULL,jpeg BLOB NOT NULL,
 UNIQUE(review_seq,sender,digest)
);
CREATE INDEX IF NOT EXISTS c2c_evidence_case ON c2c_evidence(review_seq,sender,seq);
CREATE TABLE IF NOT EXISTS c2c_review_migration(version INTEGER PRIMARY KEY);
CREATE INDEX IF NOT EXISTS c2c_audit_stock ON ads(owner,remaining) WHERE active=1 AND side='sell';
CREATE INDEX IF NOT EXISTS c2c_audit_escrow ON p2p_orders(seller,quantity) WHERE state IN ('pending','paid','disputed');
CREATE INDEX IF NOT EXISTS c2c_audit_funding ON wallets(uid,held) WHERE wallet='funding' AND asset='USDT' AND held<>0;
CREATE INDEX IF NOT EXISTS c2c_audit_bond ON movements(uid,held_delta,free_delta) WHERE wallet='merchant_bond' AND asset='USDT';
