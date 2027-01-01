CREATE TABLE IF NOT EXISTS merchant_claims(
 id TEXT PRIMARY KEY, order_id TEXT NOT NULL REFERENCES p2p_orders, merchant TEXT NOT NULL REFERENCES users,
 beneficiary TEXT NOT NULL REFERENCES users, amount INTEGER NOT NULL CHECK(typeof(amount)='integer' AND amount>=0),
 disposition TEXT NOT NULL CHECK(disposition IN ('resolve_release','resolve_refund','bond_only')),
 proposed_by TEXT NOT NULL REFERENCES users, reason TEXT NOT NULL, created INTEGER NOT NULL,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','approved','rejected')),
 reviewed_by TEXT REFERENCES users, review_reason TEXT, reviewed INTEGER, review_seq INTEGER REFERENCES c2c_reviews(seq),
 CHECK(disposition<>'bond_only' OR amount>0));
CREATE UNIQUE INDEX IF NOT EXISTS merchant_claim_pending ON merchant_claims(order_id) WHERE state='pending';
CREATE UNIQUE INDEX IF NOT EXISTS merchant_approved_payout ON merchant_claims(order_id) WHERE state='approved' AND amount>0;
CREATE UNIQUE INDEX IF NOT EXISTS merchant_approved_escrow ON merchant_claims(order_id) WHERE state='approved' AND disposition<>'bond_only';
CREATE INDEX IF NOT EXISTS merchant_claim_review ON merchant_claims(review_seq,created DESC);
CREATE INDEX IF NOT EXISTS merchant_claim_budget ON merchant_claims(merchant,state);
CREATE INDEX IF NOT EXISTS merchant_claim_order ON merchant_claims(order_id,created DESC);
CREATE VIEW IF NOT EXISTS bonded_merchants AS
 SELECT u.id,t.required,w.held AS posted FROM users u JOIN merchant_terms t ON t.uid=u.id
 JOIN wallets w ON w.uid=u.id AND w.wallet='merchant_bond' AND w.asset='USDT'
 WHERE u.role='customer' AND u.merchant='approved' AND u.banned=0 AND u.frozen=0 AND w.held>=t.required
 AND NOT EXISTS(SELECT 1 FROM merchant_claims c WHERE c.merchant=u.id AND c.state='pending' AND c.amount>0);
