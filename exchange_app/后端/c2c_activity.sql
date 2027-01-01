-- Per-party revisions are committed with the order or message. Reading a chat
-- advances revision without moving the thread above newer conversations.
CREATE TABLE IF NOT EXISTS c2c_activity_heads(
 uid TEXT PRIMARY KEY REFERENCES users(id), revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
 unread INTEGER NOT NULL DEFAULT 0 CHECK(typeof(unread)='integer' AND unread>=0)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_party_activity(
 uid TEXT NOT NULL REFERENCES users(id), order_id TEXT NOT NULL REFERENCES p2p_orders(id),
 revision INTEGER NOT NULL, activity INTEGER NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('order','chat','cancel','review')),
 at_ms INTEGER NOT NULL, last_chat INTEGER NOT NULL DEFAULT 0, incoming INTEGER NOT NULL DEFAULT 0,
 seen INTEGER NOT NULL DEFAULT 0 CHECK(seen BETWEEN 0 AND incoming),
 PRIMARY KEY(uid,order_id)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_party_changes ON c2c_party_activity(uid,revision);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_party_recent ON c2c_party_activity(uid,activity);
CREATE INDEX IF NOT EXISTS c2c_party_unread ON c2c_party_activity(uid,activity) WHERE incoming>seen;

CREATE VIEW IF NOT EXISTS c2c_activity_input(order_id,kind,at_ms,chat,sender) AS
 SELECT NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS c2c_activity_add INSTEAD OF INSERT ON c2c_activity_input BEGIN
 INSERT INTO c2c_activity_heads(uid,revision)
 SELECT buyer,1 FROM p2p_orders WHERE id=NEW.order_id UNION ALL
 SELECT seller,1 FROM p2p_orders WHERE id=NEW.order_id
 ON CONFLICT(uid) DO UPDATE SET revision=revision+1;
 INSERT INTO c2c_party_activity(uid,order_id,revision,activity,kind,at_ms,last_chat,incoming)
 SELECT h.uid,o.id,h.revision,h.revision,NEW.kind,NEW.at_ms,NEW.chat,
   CASE WHEN NEW.sender<>h.uid THEN NEW.chat ELSE 0 END
 FROM p2p_orders o CROSS JOIN c2c_activity_heads h WHERE o.id=NEW.order_id AND h.uid IN(o.buyer,o.seller)
 ON CONFLICT(uid,order_id) DO UPDATE SET revision=excluded.revision,activity=excluded.activity,
   kind=excluded.kind,at_ms=excluded.at_ms,last_chat=MAX(last_chat,excluded.last_chat),
   incoming=MAX(incoming,excluded.incoming);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_first_unread AFTER INSERT ON c2c_party_activity
 WHEN NEW.incoming>NEW.seen BEGIN UPDATE c2c_activity_heads SET unread=unread+1 WHERE uid=NEW.uid; END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_unread_change AFTER UPDATE OF incoming,seen ON c2c_party_activity
 WHEN (NEW.incoming>NEW.seen)<>(OLD.incoming>OLD.seen) BEGIN
 UPDATE c2c_activity_heads SET unread=unread+(NEW.incoming>NEW.seen)-(OLD.incoming>OLD.seen) WHERE uid=NEW.uid;
END;

CREATE TRIGGER IF NOT EXISTS c2c_activity_order_created AFTER INSERT ON p2p_orders BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.id,'order',NEW.created*1000,0,NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_order_changed AFTER UPDATE OF state,deadline ON p2p_orders
 WHEN (OLD.state,OLD.deadline)<>(NEW.state,NEW.deadline) BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.id,'order',CAST(unixepoch('subsec')*1000 AS INTEGER),0,NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_message AFTER INSERT ON c2c_messages BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.order_id,'chat',NEW.at_ms,NEW.seq,NEW.sender);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_cancel_requested AFTER INSERT ON c2c_cancellations WHEN NEW.state='waiting' BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.order_id,'cancel',NEW.opened_ms,0,NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_cancel_answer AFTER UPDATE OF state ON c2c_cancellations
 WHEN OLD.state='waiting' AND NEW.state<>OLD.state BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.order_id,'cancel',NEW.ended_ms,0,NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_review_open AFTER INSERT ON c2c_reviews BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.order_id,'review',CAST(unixepoch('subsec')*1000 AS INTEGER),0,NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_activity_review_closed AFTER UPDATE OF state ON c2c_reviews WHEN OLD.state<>NEW.state BEGIN
 INSERT INTO c2c_activity_input VALUES(NEW.order_id,'review',CAST(unixepoch('subsec')*1000 AS INTEGER),0,NULL);
END;
