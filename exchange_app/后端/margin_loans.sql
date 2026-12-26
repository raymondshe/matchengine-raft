CREATE TABLE IF NOT EXISTS loans(
 uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL, asset TEXT NOT NULL DEFAULT 'USDT' CHECK(symbol IN ('ETH','BTC','BNB','SOL') AND (asset='USDT' OR asset=symbol)),
 principal INTEGER NOT NULL CHECK(principal>=0), interest INTEGER NOT NULL CHECK(interest>=0),
 updated INTEGER NOT NULL, carry INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(uid,symbol,asset)
);
CREATE INDEX IF NOT EXISTS margin_open_debt ON loans(symbol,uid) WHERE principal>0 OR interest>0;
CREATE INDEX IF NOT EXISTS margin_loans_updated ON loans(updated DESC,uid,asset);
CREATE TABLE IF NOT EXISTS margin_loan_events(
 seq INTEGER PRIMARY KEY, reference TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL,
 asset TEXT NOT NULL, action TEXT NOT NULL, source TEXT NOT NULL,
 order_id TEXT REFERENCES orders(id) DEFERRABLE INITIALLY DEFERRED,
 amount INTEGER NOT NULL CHECK(amount>0), principal_part INTEGER NOT NULL, interest_part INTEGER NOT NULL,
 principal_after INTEGER NOT NULL, interest_after INTEGER NOT NULL, open_principal INTEGER NOT NULL DEFAULT 0 CHECK(open_principal>=0),
 created INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS margin_events_owner ON margin_loan_events(uid,seq DESC);
CREATE INDEX IF NOT EXISTS margin_events_market ON margin_loan_events(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS margin_open_lots ON margin_loan_events(uid,symbol,asset,seq) WHERE open_principal>0;
CREATE INDEX IF NOT EXISTS margin_order_lot ON margin_loan_events(order_id) WHERE open_principal>0;
CREATE INDEX IF NOT EXISTS margin_events_currency ON margin_loan_events(uid,symbol,asset,seq DESC) WHERE seq>0;
