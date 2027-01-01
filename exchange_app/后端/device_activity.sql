CREATE TABLE IF NOT EXISTS device_activity_epoch (
 id INTEGER PRIMARY KEY CHECK(id=1), through_event INTEGER NOT NULL CHECK(through_event>=0)
);
INSERT OR IGNORE INTO device_activity_epoch SELECT 1,COALESCE(MAX(seq),0) FROM device_audit;
CREATE TRIGGER IF NOT EXISTS device_activity_keep_epoch BEFORE UPDATE ON device_activity_epoch
 BEGIN SELECT RAISE(ABORT,'device activity epoch is immutable'); END;
CREATE TRIGGER IF NOT EXISTS device_activity_retain_epoch BEFORE DELETE ON device_activity_epoch
 BEGIN SELECT RAISE(ABORT,'device activity epoch is retained'); END;

-- Only the opaque request number is shared with the currently trusted installation.
-- Challenge cleanup also removes these transient labels and request origins.
CREATE TABLE IF NOT EXISTS device_login_requests (
 id TEXT PRIMARY KEY NOT NULL DEFAULT(lower(hex(randomblob(16)))) CHECK(length(id)=32),
 challenge TEXT NOT NULL UNIQUE REFERENCES email_challenges(id) ON DELETE CASCADE,
 label TEXT CHECK(length(label) BETWEEN 1 AND 64),
 peer_ip TEXT CHECK(length(peer_ip) BETWEEN 2 AND 45)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS device_login_pending ON email_challenges(uid,generation,expires,id)
 WHERE purpose='device' AND status IN ('sending','ready');
CREATE TRIGGER IF NOT EXISTS device_login_request_created AFTER INSERT ON email_challenges
 WHEN NEW.purpose='device' AND NEW.uid IS NOT NULL
 BEGIN INSERT INTO device_login_requests(challenge) VALUES(NEW.id); END;
INSERT INTO device_login_requests(challenge)
 SELECT e.id FROM email_challenges e WHERE e.purpose='device' AND e.status IN ('sending','ready')
 AND e.uid IS NOT NULL AND e.expires>unixepoch() AND NOT EXISTS(SELECT 1 FROM device_login_requests r WHERE r.challenge=e.id);
CREATE TRIGGER IF NOT EXISTS device_login_request_identity BEFORE UPDATE ON device_login_requests
 WHEN NEW.id IS NOT OLD.id OR NEW.challenge IS NOT OLD.challenge OR OLD.peer_ip IS NOT NULL OR OLD.label IS NOT NULL
 BEGIN SELECT RAISE(ABORT,'device request identity is immutable'); END;

CREATE TABLE IF NOT EXISTS device_event_context (
 event INTEGER PRIMARY KEY REFERENCES device_audit(seq),
 peer_ip TEXT NOT NULL CHECK(length(peer_ip) BETWEEN 2 AND 45),
 installation TEXT NOT NULL CHECK(length(installation)=64 AND installation NOT GLOB '*[^0-9a-f]*'),
 request_id TEXT UNIQUE CHECK(length(request_id)=32),
 request_label TEXT CHECK(length(request_label) BETWEEN 1 AND 64),
 request_ip TEXT CHECK(length(request_ip) BETWEEN 2 AND 45), requested_ms INTEGER,
 CHECK((request_id IS NULL AND request_label IS NULL AND request_ip IS NULL AND requested_ms IS NULL)
 OR (request_id IS NOT NULL AND requested_ms IS NOT NULL AND requested_ms>0))
);
CREATE TRIGGER IF NOT EXISTS device_context_keep BEFORE UPDATE ON device_event_context
 BEGIN SELECT RAISE(ABORT,'device event context is immutable'); END;
CREATE TRIGGER IF NOT EXISTS device_context_retain BEFORE DELETE ON device_event_context
 BEGIN SELECT RAISE(ABORT,'device event context is retained'); END;

-- Capture the already-bound recipient at the same commit as the security event, including
-- events from older writers. Existing historical events never generate notifications.
CREATE TABLE IF NOT EXISTS device_change_mail (
 seq INTEGER PRIMARY KEY REFERENCES device_audit(seq),
 mail_id TEXT NOT NULL UNIQUE, email TEXT NOT NULL, created_ms INTEGER NOT NULL,
 state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','sending','sent')),
 attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0), ready_ms INTEGER NOT NULL, lease TEXT,
 delivered_ms INTEGER, transport TEXT,
 CHECK((state='sending')=(lease IS NOT NULL)),
 CHECK((state='sent')=(delivered_ms IS NOT NULL) AND (delivered_ms IS NOT NULL)=(transport IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS device_change_mail_due ON device_change_mail(ready_ms,seq) WHERE state IN ('queued','sending');
CREATE VIEW IF NOT EXISTS device_notifiable_actions(action) AS VALUES
 ('device'),('recover'),('password'),('forget'),('disable'),('restore'),('device_declined');
CREATE TRIGGER IF NOT EXISTS device_change_notice AFTER INSERT ON device_audit
 WHEN NEW.action IN (SELECT action FROM device_notifiable_actions)
 BEGIN INSERT INTO device_change_mail(seq,mail_id,email,created_ms,ready_ms)
 VALUES(NEW.seq,'device-event-'||lower(hex(randomblob(16))),(SELECT email FROM account_devices WHERE uid=NEW.uid),NEW.at_ms,NEW.at_ms); END;
CREATE TRIGGER IF NOT EXISTS device_mail_identity BEFORE UPDATE OF seq,mail_id,email,created_ms ON device_change_mail
 WHEN OLD.seq IS NOT NEW.seq OR OLD.mail_id IS NOT NEW.mail_id OR OLD.email IS NOT NEW.email OR OLD.created_ms IS NOT NEW.created_ms
 BEGIN SELECT RAISE(ABORT,'security notice identity is immutable'); END;
CREATE TRIGGER IF NOT EXISTS device_mail_final BEFORE UPDATE ON device_change_mail WHEN OLD.state='sent'
 BEGIN SELECT RAISE(ABORT,'security notice already sent'); END;
CREATE TRIGGER IF NOT EXISTS device_mail_retain BEFORE DELETE ON device_change_mail
 BEGIN SELECT RAISE(ABORT,'security notice is retained'); END;
CREATE TRIGGER IF NOT EXISTS device_audit_identity BEFORE UPDATE OF seq,uid,action,label ON device_audit
 WHEN (OLD.seq IS NOT NEW.seq OR OLD.uid IS NOT NEW.uid OR OLD.action IS NOT NEW.action OR OLD.label IS NOT NEW.label)
 AND (EXISTS(SELECT 1 FROM device_event_context x WHERE x.event=OLD.seq) OR EXISTS(SELECT 1 FROM device_change_mail m WHERE m.seq=OLD.seq))
 BEGIN SELECT RAISE(ABORT,'recorded device event identity is immutable'); END;
