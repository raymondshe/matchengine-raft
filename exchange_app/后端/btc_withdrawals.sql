CREATE TABLE IF NOT EXISTS btc_lab_identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1),anchor TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS btc_funding_transactions(txid TEXT PRIMARY KEY,raw BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS btc_payout_inputs(
 wid TEXT NOT NULL REFERENCES withdrawals(id), txid TEXT NOT NULL REFERENCES btc_funding_transactions(txid),vout INTEGER NOT NULL,
 source TEXT NOT NULL,amount_sat INTEGER NOT NULL CHECK(amount_sat>0),active INTEGER NOT NULL DEFAULT 1,
 PRIMARY KEY(wid,txid,vout)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS btc_one_reservation ON btc_payout_inputs(txid,vout) WHERE active=1;
CREATE TABLE IF NOT EXISTS btc_payout_versions(
 wid TEXT NOT NULL REFERENCES withdrawals(id),revision INTEGER NOT NULL,terms TEXT NOT NULL,txid TEXT NOT NULL UNIQUE,
 signed BLOB NOT NULL DEFAULT X'',last_send INTEGER NOT NULL DEFAULT 0,note TEXT NOT NULL DEFAULT '',
 PRIMARY KEY(wid,revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS btc_payout_watch(
 wid TEXT PRIMARY KEY REFERENCES withdrawals(id),final_revision INTEGER,observed_revision INTEGER,
 confirmations INTEGER NOT NULL DEFAULT 0,seen_height INTEGER,seen_hash TEXT NOT NULL DEFAULT '',
 network_fee_sat INTEGER,merkle BLOB,tx_position INTEGER,held INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS btc_watch_pending ON btc_payout_watch(wid) WHERE final_revision IS NULL;
CREATE INDEX IF NOT EXISTS btc_watch_final_blocks ON btc_payout_watch(seen_height DESC,wid) WHERE final_revision IS NOT NULL;
CREATE INDEX IF NOT EXISTS btc_watch_quarantine ON btc_payout_watch(wid) WHERE held=1;
CREATE TABLE IF NOT EXISTS btc_payout_proofs(
 wid TEXT NOT NULL,revision INTEGER NOT NULL,height INTEGER NOT NULL,block_hash TEXT NOT NULL,
 tx_position INTEGER NOT NULL,merkle BLOB NOT NULL,raw BLOB NOT NULL,recorded INTEGER NOT NULL,
 PRIMARY KEY(wid,revision,block_hash),
 FOREIGN KEY(wid,revision) REFERENCES btc_payout_versions(wid,revision)
) WITHOUT ROWID;
