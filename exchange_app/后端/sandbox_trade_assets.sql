-- Exists exclusively on the isolated ledger. Each asset amount is fixed in
-- the issuer and replayed independently in the read-only ledger audit.
CREATE TABLE IF NOT EXISTS sandbox_trade_grants(
 uid TEXT PRIMARY KEY REFERENCES users(id), ref TEXT NOT NULL UNIQUE, nonce TEXT NOT NULL,
 created_ms INTEGER NOT NULL CHECK(created_ms>0), UNIQUE(uid,nonce)
) STRICT;
CREATE TRIGGER IF NOT EXISTS sandbox_trade_lock BEFORE UPDATE ON sandbox_trade_grants
 BEGIN SELECT RAISE(ABORT,'immutable test asset grant'); END;
CREATE TRIGGER IF NOT EXISTS sandbox_trade_keep BEFORE DELETE ON sandbox_trade_grants
 BEGIN SELECT RAISE(ABORT,'retain test asset grant'); END;
CREATE INDEX IF NOT EXISTS sandbox_trade_audit ON audit(target,actor) WHERE action='sandbox_trade_assets';
CREATE INDEX IF NOT EXISTS sandbox_trade_credit ON movements(ref,uid,asset) WHERE reason='领取隔离联调交易币';
