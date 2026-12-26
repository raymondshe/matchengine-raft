-- A withdrawal ends one case. The existing unique open-review index protects a new round.
DROP INDEX IF EXISTS c2c_original_escrow;
CREATE INDEX IF NOT EXISTS c2c_appeal_deadline ON c2c_reviews(reply_due_ms,seq)
 WHERE phase='escrow' AND state='open' AND appeal_stage='reply';
CREATE INDEX IF NOT EXISTS c2c_appeal_lane ON c2c_reviews(appeal_stage,seq DESC)
 WHERE phase='escrow' AND state='open';
CREATE INDEX IF NOT EXISTS c2c_appeal_respondent ON c2c_reviews(respondent,seq DESC,reply_due_ms)
 WHERE phase='escrow' AND state='open' AND appeal_stage='reply';
CREATE INDEX IF NOT EXISTS c2c_appeal_confirmation ON c2c_reviews(opened_by,seq DESC)
 WHERE phase='escrow' AND state='open' AND appeal_stage='agreement';
CREATE INDEX IF NOT EXISTS c2c_appeal_cooldown ON c2c_reviews(order_id,opened_by,withdrawn_ms DESC)
 WHERE withdrawn_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS c2c_appeal_linked_event ON c2c_order_events(appeal_review,action) WHERE appeal_review IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_restricted AFTER UPDATE OF restricted_at ON c2c_reviews
 WHEN NEW.phase='escrow' AND NEW.state='open' AND NEW.restricted_at IS NOT NULL AND OLD.restricted_at IS NULL BEGIN
 UPDATE c2c_reviews SET appeal_stage='staff',handoff=COALESCE(handoff,'restriction'),
 handoff_ms=COALESCE(handoff_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)) WHERE seq=NEW.seq;
END;
CREATE TABLE IF NOT EXISTS c2c_appeal_notices(
 seq INTEGER PRIMARY KEY,review INTEGER NOT NULL REFERENCES c2c_reviews(seq),recipient TEXT NOT NULL REFERENCES users(id),
 event TEXT NOT NULL CHECK(event IN ('reply','agreement','staff','withdrawn','settled')),
 mail_id TEXT NOT NULL UNIQUE DEFAULT(lower(hex(randomblob(16)))),
 state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','sending','sent','obsolete','unbound')),
 ready_ms INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,lease TEXT,delivered_ms INTEGER,transport TEXT,
 UNIQUE(review,recipient,event)
);
CREATE INDEX IF NOT EXISTS c2c_appeal_mail_due ON c2c_appeal_notices(ready_ms,seq) WHERE state IN ('queued','sending');
CREATE TRIGGER IF NOT EXISTS c2c_appeal_mail_open AFTER INSERT ON c2c_reviews
 WHEN NEW.phase='escrow' AND NEW.appeal_stage='reply' BEGIN
 INSERT INTO c2c_appeal_notices(review,recipient,event,ready_ms) VALUES(NEW.seq,NEW.respondent,'reply',CAST(unixepoch('subsec')*1000 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_mail_update AFTER UPDATE OF state,appeal_stage ON c2c_reviews
 WHEN NEW.phase='escrow' AND NEW.reply_due_ms IS NOT NULL AND
 ((NEW.state='open' AND OLD.appeal_stage<>NEW.appeal_stage) OR (OLD.state='open' AND NEW.state='closed')) BEGIN
 UPDATE c2c_appeal_notices SET state='obsolete' WHERE review=NEW.seq AND state IN ('queued','sending');
 INSERT INTO c2c_appeal_notices(review,recipient,event,ready_ms)
 SELECT NEW.seq,NEW.opened_by,CASE WHEN NEW.state='closed' THEN 'settled' ELSE NEW.appeal_stage END,CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE NEW.state='open' OR NEW.result<>'appeal_withdrawn';
 INSERT INTO c2c_appeal_notices(review,recipient,event,ready_ms)
 SELECT NEW.seq,NEW.respondent,CASE WHEN NEW.state='open' THEN 'staff' WHEN NEW.result='appeal_withdrawn' THEN 'withdrawn' ELSE 'settled' END,CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE NEW.state='closed' OR NEW.appeal_stage='staff';
END;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_assigned AFTER UPDATE OF agent ON tickets
 WHEN NEW.agent IS NOT NULL AND OLD.agent IS NOT NEW.agent AND NEW.state='open' AND NEW.linked<>'' BEGIN
 UPDATE c2c_reviews SET appeal_stage='staff',
 handoff=CASE WHEN appeal_stage='reply' AND reply_due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER) THEN 'timeout' ELSE 'agent' END,
 handoff_ms=CASE WHEN appeal_stage='reply' AND reply_due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER) THEN reply_due_ms ELSE CAST(unixepoch('subsec')*1000 AS INTEGER) END
 WHERE seq=(SELECT review_seq FROM c2c_review_rooms WHERE ticket=NEW.id) AND phase='escrow' AND state='open' AND appeal_stage IN ('reply','agreement');
END;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_revoke_release AFTER UPDATE OF state ON p2p_orders
 WHEN OLD.state='paid' AND NEW.state='disputed' BEGIN
 UPDATE c2c_release_challenges SET status='superseded'
 WHERE seller=NEW.seller AND order_id=NEW.id AND status IN ('sending','ready');
END;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_order_event AFTER INSERT ON c2c_order_events
 WHEN NEW.state='disputed' OR NEW.previous='disputed' BEGIN
 UPDATE c2c_order_events SET appeal_review=(SELECT seq FROM c2c_reviews WHERE order_id=NEW.order_id AND phase='escrow' ORDER BY seq DESC LIMIT 1)
 WHERE seq=NEW.seq;
END;
CREATE TRIGGER IF NOT EXISTS c2c_appeal_closed AFTER UPDATE OF state ON c2c_reviews
 WHEN NEW.phase='escrow' AND OLD.state='open' AND NEW.state='closed' AND NEW.handoff IS NULL
 AND ((OLD.appeal_stage='reply' AND OLD.reply_due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER))
      OR (OLD.reply_due_ms IS NOT NULL AND NEW.result IN ('resolve_refund','resolve_release'))) BEGIN
 UPDATE c2c_reviews SET appeal_stage='staff',
 handoff=CASE WHEN OLD.appeal_stage='reply' AND OLD.reply_due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER) THEN 'timeout' ELSE 'agent' END,
 handoff_ms=CASE WHEN OLD.appeal_stage='reply' AND OLD.reply_due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER) THEN OLD.reply_due_ms ELSE CAST(unixepoch('subsec')*1000 AS INTEGER) END
 WHERE seq=NEW.seq;
END;
