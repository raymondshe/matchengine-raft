-- The immutable review links both debt currencies, an optional order, and both spot transfers.
CREATE TABLE IF NOT EXISTS margin_exits(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL CHECK(symbol IN ('BTC','ETH','BNB','SOL')), created_ms INTEGER NOT NULL,
 nonce TEXT NOT NULL, request TEXT NOT NULL CHECK(json_valid(request)),
 receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 order_id TEXT UNIQUE REFERENCES orders(id), quote_loan TEXT UNIQUE REFERENCES margin_loan_events(reference),
 base_loan TEXT UNIQUE REFERENCES margin_loan_events(reference),
 UNIQUE(uid,nonce), CHECK(order_id IS NOT NULL OR quote_loan IS NOT NULL OR base_loan IS NOT NULL
 OR json_extract(receipt,'$.legs[0].credit') IS NOT NULL OR json_extract(receipt,'$.legs[1].credit') IS NOT NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS margin_exits_uid ON margin_exits(uid,seq DESC);
CREATE INDEX IF NOT EXISTS margin_exits_pair ON margin_exits(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS margin_exits_symbol ON margin_exits(symbol,seq DESC);
CREATE TRIGGER IF NOT EXISTS margin_exit_keep BEFORE DELETE ON margin_exits
 BEGIN SELECT RAISE(ABORT,'retain margin exit'); END;
CREATE TRIGGER IF NOT EXISTS margin_exit_lock BEFORE UPDATE ON margin_exits
 BEGIN SELECT RAISE(ABORT,'immutable margin exit'); END;
CREATE INDEX IF NOT EXISTS margin_exit_logs ON audit(target,actor) WHERE action='margin_exit';
