CREATE TABLE IF NOT EXISTS margin_topup_policies (
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL CHECK(symbol IN('ETH','BTC','BNB','SOL')),
 revision INTEGER NOT NULL CHECK(revision>0), enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),
 after_event INTEGER NOT NULL CHECK(after_event>=0), nonce TEXT NOT NULL, created_ms INTEGER NOT NULL, rule INTEGER NOT NULL CHECK(rule=1),
 UNIQUE(uid,symbol,revision), UNIQUE(uid,nonce), FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE TABLE IF NOT EXISTS margin_topups (
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, policy INTEGER NOT NULL REFERENCES margin_topup_policies(seq),
 uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL, mark INTEGER NOT NULL CHECK(mark BETWEEN 1 AND 100000000000000000), observed_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL,
 journal_before INTEGER NOT NULL CHECK(journal_before>=0), quote_free INTEGER NOT NULL, quote_held INTEGER NOT NULL, base_free INTEGER NOT NULL, base_held INTEGER NOT NULL,
 quote_owed INTEGER NOT NULL, base_owed INTEGER NOT NULL, spot_quote INTEGER NOT NULL, spot_base INTEGER NOT NULL,
 quote_paid INTEGER NOT NULL CHECK(quote_paid>=0), base_paid INTEGER NOT NULL CHECK(base_paid>=0),
 shortfall_open INTEGER NOT NULL CHECK(shortfall_open IN(0,1)), status TEXT NOT NULL CHECK(status IN('applied','insufficient')),
 CHECK(shortfall_open=0 OR status='insufficient'),
 CHECK(min(quote_free,quote_held,base_free,base_held,quote_owed,base_owed,spot_quote,spot_base)>=0),
 CHECK((status='applied')=(quote_paid>0 OR base_paid>0))
);
CREATE UNIQUE INDEX IF NOT EXISTS margin_topup_waiting ON margin_topups(uid,symbol) WHERE shortfall_open=1;
CREATE INDEX IF NOT EXISTS margin_topups_owner ON margin_topups(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS margin_topups_market ON margin_topups(symbol,seq DESC);
CREATE INDEX IF NOT EXISTS margin_topups_policy ON margin_topups(policy,seq DESC);
CREATE INDEX IF NOT EXISTS margin_topup_journal ON movements(ref,seq) WHERE reason IN('逐仓自动补仓划出','逐仓自动补仓划入');
CREATE TABLE IF NOT EXISTS margin_topup_debt_checks (
 event INTEGER NOT NULL REFERENCES margin_topups(seq), asset TEXT NOT NULL, through_event INTEGER NOT NULL CHECK(through_event>=0),
 loan_event INTEGER REFERENCES margin_loan_events(seq), evaluated INTEGER NOT NULL, updated INTEGER NOT NULL,
 principal INTEGER NOT NULL CHECK(principal>=0), interest INTEGER NOT NULL CHECK(interest>=0),
 carry INTEGER NOT NULL CHECK(carry>=0 AND carry<3153600000), PRIMARY KEY(event,asset)
) WITHOUT ROWID;
