CREATE TABLE IF NOT EXISTS native_deposit_addresses(
 network TEXT NOT NULL,address TEXT NOT NULL,start_height INTEGER NOT NULL CHECK(start_height>=0),
 PRIMARY KEY(network,address), FOREIGN KEY(network,address) REFERENCES addresses(network,address)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS eth_address_backfill(address TEXT PRIMARY KEY,assigned INTEGER NOT NULL,retry_after INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS eth_backfill_due ON eth_address_backfill(retry_after,assigned,address);
CREATE TRIGGER IF NOT EXISTS eth_address_assigned AFTER UPDATE OF uid ON addresses WHEN NEW.network='ERC20' AND NEW.uid IS NOT NULL BEGIN
 INSERT OR IGNORE INTO eth_address_backfill(address,assigned) VALUES(NEW.address,NEW.assigned);
END;
CREATE TRIGGER IF NOT EXISTS eth_address_imported AFTER INSERT ON addresses WHEN NEW.network='ERC20' AND NEW.uid IS NOT NULL BEGIN
 INSERT OR IGNORE INTO eth_address_backfill(address,assigned) VALUES(NEW.address,NEW.assigned);
END;
CREATE TRIGGER IF NOT EXISTS eth_address_ready AFTER INSERT ON native_deposit_addresses WHEN NEW.network='ERC20' BEGIN
 DELETE FROM eth_address_backfill WHERE address=NEW.address;
END;
INSERT OR IGNORE INTO eth_address_backfill(address,assigned)
 SELECT a.address,a.assigned FROM addresses a WHERE a.network='ERC20' AND a.uid IS NOT NULL AND NOT EXISTS
 (SELECT 1 FROM native_deposit_addresses n WHERE n.network=a.network AND n.address=a.address);
CREATE TABLE IF NOT EXISTS native_address_versions(network TEXT PRIMARY KEY,version INTEGER NOT NULL) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS native_address_registered AFTER INSERT ON native_deposit_addresses BEGIN
 INSERT INTO native_address_versions VALUES(NEW.network,1) ON CONFLICT(network) DO UPDATE SET version=version+1;
END;
CREATE INDEX IF NOT EXISTS native_first_height ON native_deposit_addresses(network,start_height);
CREATE TABLE IF NOT EXISTS native_deposit_receipts(
 seq INTEGER PRIMARY KEY,network TEXT NOT NULL,txid TEXT NOT NULL,idx INTEGER NOT NULL,uid TEXT NOT NULL REFERENCES users,
 address TEXT NOT NULL,asset TEXT NOT NULL,raw_units TEXT NOT NULL,height INTEGER NOT NULL,block_hash TEXT NOT NULL,
 block_time INTEGER NOT NULL,amount INTEGER NOT NULL CHECK(amount>=0),remainder INTEGER NOT NULL CHECK(remainder>=0),created INTEGER NOT NULL,
 UNIQUE(network,txid,idx), FOREIGN KEY(network,address) REFERENCES native_deposit_addresses(network,address)
);
CREATE INDEX IF NOT EXISTS native_owner_history ON native_deposit_receipts(uid,network,seq DESC);
CREATE INDEX IF NOT EXISTS native_latest_block ON native_deposit_receipts(network,height DESC);
CREATE INDEX IF NOT EXISTS wallet_eth_carry_receipts ON movements(ref,uid,wallet,asset,free_delta,held_delta)
 WHERE reason='ETH 历史尾数结转';
CREATE TABLE IF NOT EXISTS ethereum_credited_blocks(height INTEGER PRIMARY KEY,block_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS ethereum_token_proofs(txid TEXT NOT NULL,idx INTEGER NOT NULL,height INTEGER NOT NULL REFERENCES ethereum_credited_blocks,block_time INTEGER NOT NULL,PRIMARY KEY(txid,idx)) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS native_chain_blocks(network,height,block_hash) AS
 SELECT network,height,block_hash FROM native_deposit_receipts UNION ALL
 SELECT 'ERC20',height,block_hash FROM ethereum_credited_blocks;
CREATE INDEX IF NOT EXISTS deposits_network_height ON deposits(network,height,uid);
CREATE TABLE IF NOT EXISTS native_remainders(uid TEXT NOT NULL REFERENCES users,asset TEXT NOT NULL,units INTEGER NOT NULL CHECK(units>=0),PRIMARY KEY(uid,asset)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS native_block_cursor(network TEXT PRIMARY KEY,height INTEGER NOT NULL,block_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS native_signature_cursor(
 address TEXT PRIMARY KEY,settled TEXT NOT NULL,page_before TEXT NOT NULL,head TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS native_coinbase_pending(
 txid TEXT NOT NULL,address TEXT NOT NULL,height INTEGER NOT NULL,block_hash TEXT NOT NULL,PRIMARY KEY(txid,address)
);
CREATE INDEX IF NOT EXISTS native_coinbase_height ON native_coinbase_pending(height);
CREATE TABLE IF NOT EXISTS native_chain_holds(
 network TEXT PRIMARY KEY,height INTEGER NOT NULL,expected TEXT NOT NULL,observed TEXT NOT NULL,detected INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS native_account_holds(
 network TEXT NOT NULL REFERENCES native_chain_holds(network) ON DELETE CASCADE,uid TEXT NOT NULL REFERENCES users,
 height INTEGER NOT NULL,PRIMARY KEY(network,uid)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS native_account_hold_owner ON native_account_holds(uid,network);
CREATE TABLE IF NOT EXISTS native_guarded_accounts(
 uid TEXT PRIMARY KEY REFERENCES users,manual_frozen INTEGER NOT NULL CHECK(manual_frozen IN (0,1)),
 pending INTEGER NOT NULL CHECK(pending IN (0,1))
);
CREATE INDEX IF NOT EXISTS native_pending_guard ON native_guarded_accounts(uid) WHERE pending=1;

-- The confirmed TRC20 history API binds each opaque fingerprint to its original time window.
CREATE TABLE IF NOT EXISTS tron_index_progress(
 address TEXT PRIMARY KEY, checkpoint INTEGER NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL,
 target_ms INTEGER NOT NULL, fingerprint TEXT NOT NULL, CHECK(start_ms<=end_ms AND end_ms<=target_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tron_index_fingerprints(
 address TEXT NOT NULL REFERENCES tron_index_progress(address) ON DELETE CASCADE, digest TEXT NOT NULL,
 PRIMARY KEY(address,digest)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tron_solid_deposit_cursor(
 address TEXT PRIMARY KEY, height INTEGER NOT NULL CHECK(height>=0), block_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tron_token_proofs(
 txid TEXT NOT NULL, idx INTEGER NOT NULL, height INTEGER NOT NULL, block_time INTEGER NOT NULL, block_hash TEXT,
 PRIMARY KEY(txid,idx)
) WITHOUT ROWID;
