CREATE TABLE IF NOT EXISTS withdrawals(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users,
 request_key TEXT NOT NULL, network TEXT NOT NULL,asset TEXT NOT NULL,address TEXT NOT NULL,
 amount INTEGER NOT NULL CHECK(amount>0),fee INTEGER NOT NULL CHECK(fee>=0),source TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('verify','review','sign','broadcast','done','refunded','cancelled','declined')),
 watch INTEGER NOT NULL DEFAULT 0 CHECK(watch IN (0,1)),nonce INTEGER,revision INTEGER NOT NULL DEFAULT 0,reason TEXT NOT NULL DEFAULT '',
 tx_hash TEXT NOT NULL DEFAULT '',block_height INTEGER,block_hash TEXT NOT NULL DEFAULT '',network_fee_wei TEXT NOT NULL DEFAULT '',
 created INTEGER NOT NULL,updated INTEGER NOT NULL,UNIQUE(uid,request_key)
);
CREATE UNIQUE INDEX IF NOT EXISTS withdrawal_source_nonce ON withdrawals(network,source,nonce) WHERE nonce IS NOT NULL;
CREATE INDEX IF NOT EXISTS withdrawal_owner ON withdrawals(uid,seq DESC);
CREATE INDEX IF NOT EXISTS withdrawal_review ON withdrawals(state,seq);
CREATE INDEX IF NOT EXISTS withdrawal_processing ON withdrawals(seq) WHERE watch=1 AND state IN ('sign','broadcast');
CREATE INDEX IF NOT EXISTS withdrawal_destination ON withdrawals(network,address);
CREATE INDEX IF NOT EXISTS withdrawal_sources ON withdrawals(network,source);
CREATE TABLE IF NOT EXISTS withdrawal_codes(
 id TEXT PRIMARY KEY,wid TEXT NOT NULL REFERENCES withdrawals(id),uid TEXT NOT NULL REFERENCES users,
 session_hash TEXT NOT NULL,mac BLOB NOT NULL,issued INTEGER NOT NULL,expires INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0,state TEXT NOT NULL CHECK(state IN ('sending','ready','used','failed','replaced'))
);
CREATE INDEX IF NOT EXISTS withdrawal_code_owner ON withdrawal_codes(uid,issued DESC);
CREATE INDEX IF NOT EXISTS withdrawal_code_request ON withdrawal_codes(wid,issued DESC);
CREATE INDEX IF NOT EXISTS withdrawal_code_expiry ON withdrawal_codes(expires);
CREATE TABLE IF NOT EXISTS withdrawal_intents(
 wid TEXT NOT NULL REFERENCES withdrawals(id),revision INTEGER NOT NULL,action TEXT NOT NULL CHECK(action IN ('pay','void')),
 gas_price INTEGER NOT NULL CHECK(gas_price>0),gas_limit INTEGER NOT NULL CHECK(gas_limit>=21000),
 digest TEXT NOT NULL,raw TEXT NOT NULL DEFAULT '',tx_hash TEXT,last_send INTEGER NOT NULL DEFAULT 0,
 note TEXT NOT NULL DEFAULT '',PRIMARY KEY(wid,revision),UNIQUE(tx_hash)
);
CREATE INDEX IF NOT EXISTS withdrawal_journal_reference ON movements(ref,seq) WHERE wallet IN ('funding','withdrawal','withdrawal_fees');
CREATE TABLE IF NOT EXISTS payout_approval_authority(singleton INTEGER PRIMARY KEY CHECK(singleton=1), seed BLOB NOT NULL CHECK(length(seed)=32));
CREATE INDEX IF NOT EXISTS withdrawal_wallet_balances ON wallets(uid,asset) WHERE wallet IN ('withdrawal','withdrawal_fees');
CREATE INDEX IF NOT EXISTS withdrawal_named_journal ON movements(ref) WHERE wallet IN ('withdrawal','withdrawal_fees') OR reason IN ('链上提币申请','提币退回资金账户');
CREATE INDEX IF NOT EXISTS withdrawal_abandoned_drafts ON withdrawals(created) WHERE state='verify';
CREATE TABLE IF NOT EXISTS withdrawal_email_receipts(
 wid TEXT PRIMARY KEY REFERENCES withdrawals(id),challenge TEXT NOT NULL UNIQUE,device_generation INTEGER NOT NULL,verified_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS withdrawal_owner_state ON withdrawals(uid,state,seq);
