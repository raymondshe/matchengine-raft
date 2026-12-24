-- Only an accepted, specifically chosen advertisement is persisted. The proof
-- contains the approved terms and a keyed commitment to the receiving method.
CREATE TABLE IF NOT EXISTS c2c_offer_receipts(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id), quote_id TEXT NOT NULL UNIQUE,
 taker TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL,
 session_binding TEXT NOT NULL CHECK(length(session_binding)=64), proof TEXT NOT NULL,
 accepted_ms INTEGER NOT NULL CHECK(accepted_ms>0), UNIQUE(taker,nonce),
 FOREIGN KEY(taker,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_offer_receipt_fixed BEFORE UPDATE ON c2c_offer_receipts
 BEGIN SELECT RAISE(ABORT,'immutable selected offer receipt'); END;
CREATE TRIGGER IF NOT EXISTS c2c_offer_receipt_retained BEFORE DELETE ON c2c_offer_receipts
 BEGIN SELECT RAISE(ABORT,'retained selected offer receipt'); END;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_offer_approved_command ON commands(json_extract(result,'$.offerQuote.id'))
 WHERE json_type(result,'$.offerQuote.id')='text';
