CREATE TABLE IF NOT EXISTS tron_payout_intents(
 wid TEXT PRIMARY KEY REFERENCES withdrawals(id),genesis TEXT NOT NULL,token TEXT NOT NULL,source TEXT NOT NULL,
 ref_height INTEGER NOT NULL,ref_block TEXT NOT NULL,ref_ms INTEGER NOT NULL,
 timestamp_ms INTEGER NOT NULL,expiration_ms INTEGER NOT NULL,fee_limit_sun INTEGER NOT NULL CHECK(fee_limit_sun>0),
 txid TEXT NOT NULL UNIQUE,signed BLOB NOT NULL DEFAULT X'',stop INTEGER NOT NULL DEFAULT 0,last_send INTEGER NOT NULL DEFAULT 0,
 stage TEXT NOT NULL CHECK(stage IN ('scan','conflict','found','paid','failed','expired')),
 scan_height INTEGER NOT NULL,scan_hash TEXT NOT NULL,scan_ms INTEGER NOT NULL,contract_ret INTEGER,burned_sun INTEGER,
 note TEXT NOT NULL DEFAULT '',UNIQUE(source,timestamp_ms)
);
CREATE INDEX IF NOT EXISTS tron_payout_scan ON tron_payout_intents(scan_height,wid) WHERE stage='scan';
CREATE INDEX IF NOT EXISTS tron_payout_conflicts ON tron_payout_intents(scan_height,wid) WHERE stage='conflict';
CREATE INDEX IF NOT EXISTS tron_payout_receipts ON tron_payout_intents(wid) WHERE stage='found';
CREATE INDEX IF NOT EXISTS tron_payout_broadcast ON tron_payout_intents(last_send,wid) WHERE stage='scan' AND stop=0 AND length(signed)>0;
CREATE TABLE IF NOT EXISTS tron_lab_identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1),genesis TEXT NOT NULL,token TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS tron_payout_blocks(
 genesis TEXT NOT NULL,height INTEGER NOT NULL,block_id TEXT NOT NULL,parent TEXT NOT NULL,at_ms INTEGER NOT NULL,
 tx_count INTEGER NOT NULL,PRIMARY KEY(genesis,height,block_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tron_payout_inclusions(wid TEXT PRIMARY KEY REFERENCES tron_payout_intents(wid),wire BLOB NOT NULL,position INTEGER NOT NULL) WITHOUT ROWID;
