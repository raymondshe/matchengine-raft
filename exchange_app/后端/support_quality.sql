CREATE TABLE IF NOT EXISTS support_ratings(
 seq INTEGER PRIMARY KEY, ticket TEXT NOT NULL UNIQUE REFERENCES tickets(id),
 owner TEXT NOT NULL REFERENCES users(id), responder TEXT NOT NULL REFERENCES users(id),
 reply_seq INTEGER NOT NULL REFERENCES messages(seq), stars INTEGER NOT NULL CHECK(stars BETWEEN 1 AND 5),
 solved INTEGER NOT NULL CHECK(solved IN (0,1)), requested INTEGER NOT NULL CHECK(requested IN (0,1) AND requested+solved<=1),
 tag TEXT NOT NULL CHECK(tag IN ('','speed','answer','attitude','other')),
 note TEXT NOT NULL CHECK(length(note)<=300), created_ms INTEGER NOT NULL, nonce TEXT NOT NULL,
 UNIQUE(owner,nonce), FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX IF NOT EXISTS support_rating_requests ON support_ratings(requested,seq);
CREATE INDEX IF NOT EXISTS support_rating_responders ON support_ratings(responder,seq);
CREATE TABLE IF NOT EXISTS support_callbacks(
 source TEXT PRIMARY KEY REFERENCES support_ratings(ticket), room TEXT NOT NULL UNIQUE REFERENCES tickets(id),
 admin TEXT NOT NULL REFERENCES users(id), first_seq INTEGER NOT NULL UNIQUE REFERENCES messages(seq),
 contacted_ms INTEGER NOT NULL, nonce TEXT NOT NULL,
 UNIQUE(admin,nonce), FOREIGN KEY(admin,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE TABLE IF NOT EXISTS support_confirmations(
 source TEXT PRIMARY KEY REFERENCES support_ratings(ticket), owner TEXT NOT NULL REFERENCES users(id),
 action TEXT NOT NULL CHECK(action IN ('confirmed','withdrawn')), last_seq INTEGER REFERENCES messages(seq),
 closed_ms INTEGER NOT NULL, nonce TEXT NOT NULL,
 UNIQUE(owner,nonce), FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;

-- Account recovery, case adjudication and callbacks have their own lifecycle.
CREATE VIEW IF NOT EXISTS support_eligible AS
 SELECT t.id ticket,t.uid owner,m.sender responder,m.seq reply_seq FROM tickets t
 JOIN users u ON u.id=t.uid AND u.role='customer'
 JOIN messages m ON m.seq=(SELECT r.seq FROM messages r JOIN users s ON s.id=r.sender
    WHERE r.ticket=t.id AND s.role IN ('support','admin') ORDER BY r.seq DESC LIMIT 1)
 WHERE t.state='closed' AND t.linked=''
 AND NOT EXISTS(SELECT 1 FROM account_protection_help WHERE ticket=t.id)
 AND NOT EXISTS(SELECT 1 FROM c2c_review_rooms WHERE ticket=t.id)
 AND NOT EXISTS(SELECT 1 FROM c2c_feedback_cases WHERE ticket=t.id)
 AND NOT EXISTS(SELECT 1 FROM support_callbacks WHERE room=t.id);
CREATE VIEW IF NOT EXISTS support_quality AS
 SELECT r.*,b.room,b.admin,b.first_seq,b.contacted_ms,f.closed_ms,f.last_seq,
   COALESCE(f.action,CASE WHEN b.room IS NOT NULL THEN 'contacted' WHEN r.requested THEN 'waiting' ELSE 'rated' END) status
 FROM support_ratings r LEFT JOIN support_callbacks b ON b.source=r.ticket
 LEFT JOIN support_confirmations f ON f.source=r.ticket;
CREATE TRIGGER IF NOT EXISTS support_rating_check BEFORE INSERT ON support_ratings
 WHEN NOT EXISTS(SELECT 1 FROM support_eligible WHERE ticket=NEW.ticket AND owner=NEW.owner
    AND responder=NEW.responder AND reply_seq=NEW.reply_seq)
 OR EXISTS(SELECT 1 FROM support_ratings WHERE ticket=NEW.ticket)
 BEGIN SELECT RAISE(ABORT,'ineligible support rating'); END;
CREATE TRIGGER IF NOT EXISTS support_callback_check BEFORE INSERT ON support_callbacks
 WHEN NOT EXISTS(SELECT 1 FROM support_quality q JOIN tickets t ON t.uid=q.owner AND t.id=NEW.room
   JOIN users a ON a.id=NEW.admin AND a.role='admin'
   JOIN messages m ON m.seq=NEW.first_seq AND m.sender=a.id AND m.ticket=t.id
   WHERE q.ticket=NEW.source AND q.status='waiting' AND t.agent=a.id AND t.state='open' AND t.linked=''
    AND m.seq=(SELECT min(seq) FROM messages WHERE ticket=t.id) AND NEW.contacted_ms>=q.created_ms)
 BEGIN SELECT RAISE(ABORT,'invalid support callback'); END;
CREATE TRIGGER IF NOT EXISTS support_confirmation_check BEFORE INSERT ON support_confirmations
 WHEN NOT EXISTS(SELECT 1 FROM support_quality q WHERE q.ticket=NEW.source AND q.owner=NEW.owner
   AND q.status IN ('waiting','contacted') AND NEW.closed_ms>=COALESCE(q.contacted_ms,q.created_ms)
   AND NEW.last_seq IS (SELECT max(seq) FROM messages WHERE ticket=q.room))
 BEGIN SELECT RAISE(ABORT,'stale support confirmation'); END;
CREATE TRIGGER IF NOT EXISTS support_callback_state BEFORE UPDATE OF state,agent,uid ON tickets
 WHEN EXISTS(SELECT 1 FROM support_callbacks b JOIN support_ratings r ON r.ticket=b.source
    WHERE b.room=OLD.id AND (NEW.uid<>r.owner OR NEW.agent IS NOT b.admin OR
    (NEW.state='closed')<>EXISTS(SELECT 1 FROM support_confirmations f WHERE f.source=b.source)))
 BEGIN SELECT RAISE(ABORT,'callback requires customer confirmation'); END;
CREATE TRIGGER IF NOT EXISTS support_ratings_no_update BEFORE UPDATE ON support_ratings
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
CREATE TRIGGER IF NOT EXISTS support_ratings_no_delete BEFORE DELETE ON support_ratings
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
CREATE TRIGGER IF NOT EXISTS support_callbacks_no_update BEFORE UPDATE ON support_callbacks
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
CREATE TRIGGER IF NOT EXISTS support_callbacks_no_delete BEFORE DELETE ON support_callbacks
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
CREATE TRIGGER IF NOT EXISTS support_confirmations_no_update BEFORE UPDATE ON support_confirmations
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
CREATE TRIGGER IF NOT EXISTS support_confirmations_no_delete BEFORE DELETE ON support_confirmations
 BEGIN SELECT RAISE(ABORT,'immutable support record'); END;
