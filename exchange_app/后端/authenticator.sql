CREATE TABLE IF NOT EXISTS authenticator_authority (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), key_id TEXT NOT NULL CHECK(length(key_id)=64)
);
CREATE TABLE IF NOT EXISTS authenticator_pending (
 uid TEXT PRIMARY KEY REFERENCES users, enrollment TEXT NOT NULL UNIQUE, session_hash TEXT NOT NULL,
 generation INTEGER NOT NULL, mail TEXT NOT NULL, expires INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS account_authenticators (
 uid TEXT PRIMARY KEY REFERENCES users, enrollment TEXT NOT NULL UNIQUE, recovery_hash TEXT NOT NULL,
 enabled_ms INTEGER NOT NULL, last_step INTEGER NOT NULL, failed_since INTEGER NOT NULL DEFAULT 0,
 failures INTEGER NOT NULL DEFAULT 0 CHECK(failures>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS authenticator_pending_expiry ON authenticator_pending(expires);
CREATE TABLE IF NOT EXISTS authenticator_revocations (
 challenge TEXT PRIMARY KEY, event INTEGER NOT NULL UNIQUE REFERENCES device_audit(seq), device_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS authenticator_outbound ON device_audit(uid,at_ms DESC)
 WHERE action IN ('authenticator_remove','authenticator_reset');
CREATE VIEW IF NOT EXISTS account_outbound_changes(uid,restored_ms) AS
 SELECT uid,restored_ms FROM account_protection_cases WHERE restored_ms IS NOT NULL
 UNION ALL SELECT uid,at_ms FROM device_audit WHERE action IN ('authenticator_remove','authenticator_reset');

DROP VIEW IF EXISTS device_notifiable_actions;
CREATE VIEW device_notifiable_actions(action) AS VALUES
 ('device'),('recover'),('password'),('forget'),('disable'),('restore'),('device_declined'),
 ('authenticator_enable'),('authenticator_remove'),('authenticator_reset');
