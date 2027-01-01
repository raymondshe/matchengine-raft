CREATE TABLE IF NOT EXISTS account_mail_codes(
 uid TEXT PRIMARY KEY REFERENCES users(id),
 revision INTEGER NOT NULL CHECK(revision>0),
 iv BLOB NOT NULL CHECK(length(iv)=12),
 sealed BLOB NOT NULL CHECK(length(sealed) BETWEEN 22 AND 24),
 changed_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS mail_code_head_retain BEFORE DELETE ON account_mail_codes
 BEGIN SELECT RAISE(ABORT,'active mail identity is retained'); END;
CREATE TRIGGER IF NOT EXISTS mail_code_head_version BEFORE UPDATE ON account_mail_codes
 WHEN NEW.uid<>OLD.uid OR NEW.revision<>OLD.revision+1
 BEGIN SELECT RAISE(ABORT,'invalid mail identity revision'); END;
CREATE TABLE IF NOT EXISTS mail_code_changes(
 uid TEXT NOT NULL REFERENCES users(id), operation TEXT NOT NULL,
 fingerprint TEXT NOT NULL CHECK(length(fingerprint)=64),
 revision INTEGER NOT NULL CHECK(revision>0), at_ms INTEGER NOT NULL,
 event INTEGER NOT NULL UNIQUE REFERENCES device_audit(seq),
 PRIMARY KEY(uid,operation), UNIQUE(uid,revision)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS mail_code_change_retain BEFORE DELETE ON mail_code_changes
 BEGIN SELECT RAISE(ABORT,'mail identity change is retained'); END;
CREATE TRIGGER IF NOT EXISTS mail_code_change_immutable BEFORE UPDATE ON mail_code_changes
 BEGIN SELECT RAISE(ABORT,'mail identity change is immutable'); END;
-- Only an in-flight outbox attempt needs a copy. A retry with the same Message-ID
-- must produce the same message even when the recipient has since rotated their code.
CREATE TABLE IF NOT EXISTS mail_code_pending(
 mail_id TEXT PRIMARY KEY, recipient_hash TEXT CHECK(length(recipient_hash)=64),
 uid TEXT REFERENCES users(id), revision INTEGER, iv BLOB, sealed BLOB,
 CHECK((uid IS NULL AND revision IS NULL AND iv IS NULL AND sealed IS NULL)
    OR (uid IS NOT NULL AND recipient_hash IS NOT NULL AND revision IS NOT NULL AND revision>0 AND iv IS NOT NULL AND length(iv)=12
        AND sealed IS NOT NULL AND length(sealed) BETWEEN 22 AND 24))
) WITHOUT ROWID;
-- These Message-IDs were already attempted by the previous release.
INSERT OR IGNORE INTO mail_code_pending(mail_id)
 SELECT mail_id FROM device_change_mail WHERE attempts>0 AND state IN('queued','sending')
 UNION ALL SELECT mail_id FROM statement_ready_mail WHERE attempts>0 AND state IN('queued','sending')
 UNION ALL SELECT mail_id FROM c2c_appeal_notices WHERE attempts>0 AND state IN('queued','sending')
 UNION ALL SELECT mail_id FROM c2c_cancel_notices WHERE attempts>0 AND state IN('queued','sending')
 UNION ALL SELECT mail_id FROM c2c_release_notices WHERE attempts>0 AND state IN('queued','sending')
 UNION ALL SELECT n.id FROM margin_call_delivery m JOIN margin_call_notices n USING(seq)
   WHERE m.attempts>0 AND m.state IN('queued','sending');
CREATE TRIGGER IF NOT EXISTS mail_code_device_done AFTER UPDATE OF state ON device_change_mail
 WHEN NEW.state='sent' BEGIN DELETE FROM mail_code_pending WHERE mail_id=NEW.mail_id; END;
CREATE TRIGGER IF NOT EXISTS mail_code_statement_done AFTER UPDATE OF state ON statement_ready_mail
 WHEN NEW.state NOT IN('queued','sending') BEGIN DELETE FROM mail_code_pending WHERE mail_id=NEW.mail_id; END;
CREATE TRIGGER IF NOT EXISTS mail_code_appeal_done AFTER UPDATE OF state ON c2c_appeal_notices
 WHEN NEW.state NOT IN('queued','sending') BEGIN DELETE FROM mail_code_pending WHERE mail_id=NEW.mail_id; END;
CREATE TRIGGER IF NOT EXISTS mail_code_cancel_done AFTER UPDATE OF state ON c2c_cancel_notices
 WHEN NEW.state NOT IN('queued','sending') BEGIN DELETE FROM mail_code_pending WHERE mail_id=NEW.mail_id; END;
CREATE TRIGGER IF NOT EXISTS mail_code_release_done AFTER UPDATE OF state ON c2c_release_notices
 WHEN NEW.state NOT IN('queued','sending') BEGIN DELETE FROM mail_code_pending WHERE mail_id=NEW.mail_id; END;
CREATE TRIGGER IF NOT EXISTS mail_code_margin_done AFTER UPDATE OF state ON margin_call_delivery
 WHEN NEW.state NOT IN('queued','sending') BEGIN
 DELETE FROM mail_code_pending WHERE mail_id=(SELECT id FROM margin_call_notices WHERE seq=NEW.seq); END;
DROP VIEW IF EXISTS device_notifiable_actions;
CREATE VIEW device_notifiable_actions(action) AS VALUES
 ('device'),('recover'),('password'),('forget'),('disable'),('restore'),('device_declined'),
 ('authenticator_enable'),('authenticator_remove'),('authenticator_reset'),
 ('mail_code_enable'),('mail_code_change');
