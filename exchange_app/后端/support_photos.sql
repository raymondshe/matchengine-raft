-- Chat attachments belong to ordinary support messages. Official appeal
-- evidence and emergency account-recovery messages have separate policies.
CREATE TABLE IF NOT EXISTS support_photos(
 seq INTEGER PRIMARY KEY REFERENCES messages,
 ticket TEXT NOT NULL REFERENCES tickets,
 sender TEXT NOT NULL REFERENCES users,
 created INTEGER NOT NULL,
 expires INTEGER NOT NULL CHECK(expires=created+2592000),
 width INTEGER NOT NULL CHECK(width BETWEEN 1 AND 2400),
 height INTEGER NOT NULL CHECK(height BETWEEN 1 AND 2400),
 bytes INTEGER NOT NULL CHECK(bytes BETWEEN 1 AND 1048576),
 sha TEXT NOT NULL CHECK(length(sha)=64),
 preview_hash TEXT NOT NULL CHECK(length(preview_hash)=64),
 original_hash TEXT NOT NULL CHECK(length(original_hash)=64),
 purged INTEGER,
 preview BLOB,
 jpeg BLOB,
 CHECK((purged IS NULL AND typeof(preview)='blob' AND length(preview) BETWEEN 1 AND 24576 AND typeof(jpeg)='blob' AND length(jpeg)=bytes)
    OR (purged IS NOT NULL AND purged>=expires AND jpeg IS NULL AND preview IS NULL))
);
CREATE INDEX IF NOT EXISTS support_photo_history ON support_photos(ticket,seq);
CREATE INDEX IF NOT EXISTS support_photo_quota ON support_photos(sender,created);
CREATE INDEX IF NOT EXISTS support_photo_expiry ON support_photos(expires) WHERE purged IS NULL;
-- A null seq closes a request which has not reached the writer.
CREATE TABLE IF NOT EXISTS support_photo_ops(
 sender TEXT NOT NULL REFERENCES users, nonce TEXT NOT NULL CHECK(length(nonce) BETWEEN 12 AND 96),
 ticket TEXT NOT NULL REFERENCES tickets, seq INTEGER UNIQUE REFERENCES support_photos,
 created INTEGER NOT NULL, PRIMARY KEY(sender,nonce)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS support_photo_source BEFORE INSERT ON support_photos
 WHEN NOT EXISTS(SELECT 1 FROM messages m JOIN tickets t ON m.ticket=t.id
   WHERE m.seq=NEW.seq AND m.ticket=NEW.ticket AND m.sender=NEW.sender AND m.created=NEW.created AND m.body='[图片]'
    AND t.state='open' AND (t.uid=NEW.sender OR t.agent=NEW.sender OR EXISTS(SELECT 1 FROM users WHERE id=NEW.sender AND role='admin')))
    OR EXISTS(SELECT 1 FROM account_protection_help WHERE ticket=NEW.ticket)
    OR NEW.purged IS NOT NULL
 BEGIN SELECT RAISE(ABORT,'invalid support image source'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_operation BEFORE INSERT ON support_photo_ops
 WHEN NEW.seq IS NOT NULL AND NOT EXISTS(SELECT 1 FROM support_photos WHERE seq=NEW.seq AND ticket=NEW.ticket AND sender=NEW.sender AND created=NEW.created)
 BEGIN SELECT RAISE(ABORT,'support image submission mismatch'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_fixed BEFORE UPDATE ON support_photos
 WHEN OLD.purged IS NOT NULL OR NEW.purged IS NULL OR NEW.purged>CAST(strftime('%s','now') AS INTEGER)
 OR (NEW.seq,NEW.ticket,NEW.sender,NEW.created,NEW.expires,NEW.width,NEW.height,NEW.bytes,NEW.sha,NEW.preview_hash,NEW.original_hash)
 IS NOT (OLD.seq,OLD.ticket,OLD.sender,OLD.created,OLD.expires,OLD.width,OLD.height,OLD.bytes,OLD.sha,OLD.preview_hash,OLD.original_hash)
 BEGIN SELECT RAISE(ABORT,'support image can only expire'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_keep BEFORE DELETE ON support_photos BEGIN SELECT RAISE(ABORT,'retain support image receipt'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_message BEFORE UPDATE ON messages WHEN EXISTS(SELECT 1 FROM support_photos WHERE seq=OLD.seq) BEGIN SELECT RAISE(ABORT,'retain support image message'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_ops_fixed BEFORE UPDATE ON support_photo_ops BEGIN SELECT RAISE(ABORT,'immutable support image submission'); END;
CREATE TRIGGER IF NOT EXISTS support_photo_ops_keep BEFORE DELETE ON support_photo_ops BEGIN SELECT RAISE(ABORT,'retain support image submission'); END;
