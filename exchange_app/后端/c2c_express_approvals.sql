CREATE TABLE IF NOT EXISTS c2c_express_approvals(
    order_id TEXT PRIMARY KEY REFERENCES c2c_express_orders(order_id) DEFERRABLE INITIALLY DEFERRED,
    quote_id TEXT NOT NULL UNIQUE,
    taker TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL,
    session_binding TEXT NOT NULL CHECK(length(session_binding)=64),
    proof TEXT NOT NULL, booked_tag TEXT NOT NULL CHECK(length(booked_tag)=64),
    UNIQUE(taker,nonce),
    FOREIGN KEY(taker,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_express_approved_command ON commands(json_extract(result,'$.expressReceiving.quoteId'))
 WHERE json_type(result,'$.expressReceiving.quoteId')='text';
CREATE TRIGGER IF NOT EXISTS c2c_express_approval_fixed BEFORE UPDATE ON c2c_express_approvals
 BEGIN SELECT RAISE(ABORT,'immutable express approval'); END;
CREATE TRIGGER IF NOT EXISTS c2c_express_approval_retained BEFORE DELETE ON c2c_express_approvals
 BEGIN SELECT RAISE(ABORT,'retained express approval'); END;
-- A worker from before this migration can still serve existing receipts. Its
-- unsigned receiving instructions cannot create another escrow on this ledger.
CREATE TRIGGER IF NOT EXISTS c2c_express_requires_approval BEFORE INSERT ON c2c_express_orders
 WHEN NOT EXISTS(SELECT 1 FROM c2c_express_approvals p WHERE p.order_id=NEW.order_id AND p.quote_id=NEW.quote_id AND p.taker=NEW.taker)
 BEGIN SELECT RAISE(ABORT,'express receiving approval required'); END;
