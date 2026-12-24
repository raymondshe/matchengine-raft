CREATE TABLE tron_credited_blocks (
 height INTEGER PRIMARY KEY CHECK(height>0), block_hash TEXT NOT NULL
 CHECK(length(block_hash)=64 AND block_hash NOT GLOB '*[^0-9a-f]*' AND substr(block_hash,1,16)=printf('%016x',height))
);
CREATE TABLE tron_deposit_rechecks (
 txid TEXT PRIMARY KEY, retry_at INTEGER NOT NULL DEFAULT 0,
 conflict INTEGER NOT NULL DEFAULT 0 CHECK(conflict IN (0,1)), checked_at INTEGER NOT NULL DEFAULT 0, reason TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX tron_recheck_due ON tron_deposit_rechecks(retry_at,txid);
CREATE INDEX tron_recheck_conflict ON tron_deposit_rechecks(txid) WHERE conflict=1;
ALTER TABLE tron_token_proofs ADD COLUMN verified_address TEXT;
ALTER TABLE tron_token_proofs ADD COLUMN verified_amount INTEGER CHECK(verified_amount>0);
-- Older HTTP receipts have no block ID. Even receipts with a saved ID are
-- independently checked before joining the new canonical block history.
INSERT INTO tron_deposit_rechecks(txid) SELECT DISTINCT txid FROM deposits WHERE network='TRC20';
DROP VIEW native_chain_blocks;
CREATE VIEW native_chain_blocks(network,height,block_hash) AS
 SELECT network,height,block_hash FROM native_deposit_receipts UNION ALL
 SELECT 'ERC20',height,block_hash FROM ethereum_credited_blocks UNION ALL
 SELECT 'TRC20',height,block_hash FROM tron_credited_blocks;
CREATE TRIGGER tron_token_proof_anchor BEFORE INSERT ON tron_token_proofs
 WHEN NOT EXISTS(SELECT 1 FROM tron_credited_blocks WHERE height=NEW.height AND block_hash=NEW.block_hash)
 OR NOT EXISTS(SELECT 1 FROM deposits WHERE network='TRC20' AND txid=NEW.txid AND idx=NEW.idx AND asset='USDT'
     AND height=NEW.height AND address=NEW.verified_address AND amount=NEW.verified_amount)
 BEGIN SELECT RAISE(ABORT,'TRON deposit requires a matching solid block'); END;
CREATE TRIGGER tron_token_proof_update BEFORE UPDATE ON tron_token_proofs
 WHEN NEW.txid<>OLD.txid OR NEW.idx<>OLD.idx OR NEW.height<>OLD.height OR NEW.block_time<>OLD.block_time
 OR (OLD.block_hash IS NOT NULL AND OLD.block_hash IS NOT NEW.block_hash)
 OR (OLD.verified_amount IS NOT NULL AND (OLD.verified_amount IS NOT NEW.verified_amount OR OLD.verified_address IS NOT NEW.verified_address))
 OR NOT EXISTS(SELECT 1 FROM deposits WHERE network='TRC20' AND txid=NEW.txid AND idx=NEW.idx AND asset='USDT'
     AND height=NEW.height AND address=NEW.verified_address AND amount=NEW.verified_amount)
 OR NOT EXISTS(SELECT 1 FROM tron_credited_blocks WHERE height=NEW.height AND block_hash=NEW.block_hash)
 BEGIN SELECT RAISE(ABORT,'TRON deposit proof conflicts with its recorded event'); END;

CREATE TABLE tron_deposit_incidents(
 seq INTEGER PRIMARY KEY, scope TEXT NOT NULL, first_height INTEGER NOT NULL, height INTEGER NOT NULL,
 expected TEXT NOT NULL, observed TEXT NOT NULL, reason TEXT NOT NULL, opened INTEGER NOT NULL, closed INTEGER
);
CREATE UNIQUE INDEX tron_active_incident ON tron_deposit_incidents(scope) WHERE closed IS NULL;
CREATE TRIGGER tron_deposit_hold_open AFTER INSERT ON native_chain_holds
 WHEN NEW.network='TRC20' OR NEW.network GLOB 'TRC20-HISTORY:*' BEGIN
 INSERT INTO tron_deposit_incidents(scope,first_height,height,expected,observed,reason,opened)
 VALUES(NEW.network,NEW.height,NEW.height,NEW.expected,NEW.observed,
    COALESCE((SELECT reason FROM tron_deposit_rechecks WHERE txid=NEW.expected),'已入账固化区块的哈希发生变化'),NEW.detected);
END;
CREATE TRIGGER tron_deposit_hold_change AFTER UPDATE OF height,expected,observed ON native_chain_holds
 WHEN NEW.network='TRC20' OR NEW.network GLOB 'TRC20-HISTORY:*' BEGIN
 UPDATE tron_deposit_incidents SET height=NEW.height,expected=NEW.expected,observed=NEW.observed,
    reason=COALESCE((SELECT reason FROM tron_deposit_rechecks WHERE txid=NEW.expected),reason)
 WHERE scope=NEW.network AND closed IS NULL;
END;
CREATE TRIGGER tron_deposit_hold_close AFTER DELETE ON native_chain_holds
 WHEN OLD.network='TRC20' OR OLD.network GLOB 'TRC20-HISTORY:*' BEGIN
 UPDATE tron_deposit_incidents SET closed=unixepoch() WHERE scope=OLD.network AND closed IS NULL;
END;
