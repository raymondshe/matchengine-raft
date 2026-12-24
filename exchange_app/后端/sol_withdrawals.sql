CREATE TABLE IF NOT EXISTS sol_lab_identity(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), genesis TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sol_custody_accounts(
 address TEXT PRIMARY KEY, role TEXT NOT NULL CHECK(role IN ('source','nonce'))
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sol_payouts(
 wid TEXT PRIMARY KEY REFERENCES withdrawals(id), genesis TEXT NOT NULL, source TEXT NOT NULL,
 nonce_account TEXT NOT NULL, durable_nonce TEXT NOT NULL, anchor_slot INTEGER NOT NULL CHECK(anchor_slot>=0),
 fee_lamports INTEGER NOT NULL CHECK(fee_lamports>=0), fee_cap INTEGER NOT NULL CHECK(fee_cap>=fee_lamports),
 scan_before TEXT NOT NULL DEFAULT '', note TEXT NOT NULL DEFAULT '',
 final_revision INTEGER CHECK(final_revision IN (1,2)), final_slot INTEGER, final_block TEXT,
 network_fee INTEGER, proof TEXT, held INTEGER NOT NULL DEFAULT 0 CHECK(held IN (0,1)),
 UNIQUE(genesis,nonce_account,durable_nonce),
 CHECK((final_revision IS NULL AND final_slot IS NULL AND final_block IS NULL AND network_fee IS NULL AND proof IS NULL)
    OR (final_revision IS NOT NULL AND final_slot IS NOT NULL AND final_slot>=anchor_slot AND final_block IS NOT NULL
        AND network_fee IS NOT NULL AND network_fee>=0 AND proof IS NOT NULL))
);
CREATE UNIQUE INDEX IF NOT EXISTS sol_one_nonce ON sol_payouts(genesis,nonce_account) WHERE final_revision IS NULL;
CREATE INDEX IF NOT EXISTS sol_pending_source ON sol_payouts(genesis,source,wid) WHERE final_revision IS NULL;
CREATE INDEX IF NOT EXISTS sol_final_source ON sol_payouts(genesis,source,final_slot DESC) WHERE final_revision IS NOT NULL;
CREATE INDEX IF NOT EXISTS sol_final_monitor ON sol_payouts(wid) WHERE final_revision IS NOT NULL AND held=0;
CREATE TABLE IF NOT EXISTS sol_payout_versions(
 wid TEXT NOT NULL REFERENCES sol_payouts(wid), revision INTEGER NOT NULL CHECK(revision IN (1,2)),
 action TEXT NOT NULL, message_hash TEXT NOT NULL, raw TEXT NOT NULL DEFAULT '', signature TEXT UNIQUE,
 last_send INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(wid,revision),
 CHECK((revision=1 AND action='pay') OR (revision=2 AND action='void')),
 CHECK((raw='' AND signature IS NULL) OR (raw<>'' AND signature IS NOT NULL))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sol_work ON sol_payouts(wid) WHERE final_revision IS NULL;
CREATE INDEX IF NOT EXISTS sol_verified_page ON sol_payouts(wid) WHERE final_revision IS NOT NULL;
CREATE TABLE IF NOT EXISTS sol_payout_rechecks(
 seq INTEGER PRIMARY KEY,wid TEXT NOT NULL REFERENCES sol_payouts(wid),original_revision INTEGER NOT NULL,
 original_proof TEXT NOT NULL,observed_revision INTEGER NOT NULL,observed_proof TEXT NOT NULL,
 block TEXT NOT NULL,signature TEXT NOT NULL,same_outcome INTEGER NOT NULL CHECK(same_outcome IN(0,1)),checked INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS sol_recheck_page ON sol_payout_rechecks(wid,seq DESC);
CREATE INDEX IF NOT EXISTS sol_final_head ON sol_payouts(genesis,final_slot DESC) WHERE final_revision IS NOT NULL;
CREATE TABLE IF NOT EXISTS sol_source_reserves(
 genesis TEXT NOT NULL,source TEXT NOT NULL,lamports INTEGER NOT NULL CHECK(typeof(lamports)='integer' AND lamports>=0),
 requests INTEGER NOT NULL CHECK(requests>=0 AND (requests>0 OR lamports=0)),PRIMARY KEY(genesis,source)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS sol_reserve_nonce AFTER INSERT ON sol_payouts WHEN NEW.final_revision IS NULL BEGIN
 INSERT INTO sol_source_reserves(genesis,source,lamports,requests)
 SELECT NEW.genesis,NEW.source,amount*10+NEW.fee_lamports,1 FROM withdrawals WHERE id=NEW.wid
 ON CONFLICT(genesis,source) DO UPDATE SET lamports=lamports+excluded.lamports,requests=requests+1;
END;
CREATE TRIGGER IF NOT EXISTS sol_release_nonce AFTER UPDATE OF final_revision ON sol_payouts
WHEN OLD.final_revision IS NULL AND NEW.final_revision IS NOT NULL BEGIN
 SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM sol_source_reserves WHERE genesis=NEW.genesis AND source=NEW.source)
 THEN RAISE(ABORT,'missing SOL source reservation') END;
 UPDATE sol_source_reserves SET lamports=lamports-(SELECT amount*10 FROM withdrawals WHERE id=NEW.wid)-NEW.fee_lamports,
 requests=requests-1 WHERE genesis=NEW.genesis AND source=NEW.source;
END;
