CREATE TABLE IF NOT EXISTS c2c_ad_notes(
 ad TEXT PRIMARY KEY REFERENCES c2c_ad_editions(ad),
 remarks TEXT NOT NULL CHECK(length(remarks)<=1200),
 auto_reply TEXT NOT NULL CHECK(length(auto_reply)<=1200)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_remarks_approvals(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) DEFERRABLE INITIALLY DEFERRED,
 ad TEXT NOT NULL REFERENCES c2c_ad_notes(ad), quote_id TEXT NOT NULL UNIQUE,
 taker TEXT NOT NULL REFERENCES users(id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_opening_messages(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id),
 message INTEGER NOT NULL UNIQUE REFERENCES c2c_messages(seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_ad_notes_touched ON commands(uid,nonce) WHERE json_type(result,'$.adNotesHash')='text';
CREATE TRIGGER IF NOT EXISTS c2c_ad_notes_inherit AFTER UPDATE OF listing,edition ON c2c_ad_editions
 WHEN NEW.ad<>NEW.listing AND NOT EXISTS(SELECT 1 FROM c2c_ad_notes WHERE ad=NEW.ad) BEGIN
 INSERT INTO c2c_ad_notes SELECT NEW.ad,n.remarks,n.auto_reply FROM c2c_ad_notes n
 WHERE n.ad=(SELECT p.ad FROM c2c_ad_editions p WHERE p.listing=NEW.listing AND p.edition<NEW.edition ORDER BY p.edition DESC LIMIT 1);
END;
CREATE TRIGGER IF NOT EXISTS c2c_remarks_required BEFORE INSERT ON p2p_orders
 WHEN EXISTS(SELECT 1 FROM c2c_ad_notes WHERE ad=NEW.ad AND remarks<>'') AND NOT EXISTS(
 SELECT 1 FROM c2c_remarks_approvals p JOIN ads a ON a.id=p.ad WHERE p.order_id=NEW.id AND p.ad=NEW.ad
 AND p.taker=CASE a.side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END)
 BEGIN SELECT RAISE(ABORT,'merchant remarks require reviewed quote'); END;
CREATE TRIGGER IF NOT EXISTS c2c_merchant_greeting AFTER INSERT ON c2c_order_events
 WHEN NEW.action='create' AND EXISTS(SELECT 1 FROM p2p_orders o JOIN c2c_ad_notes n ON n.ad=o.ad WHERE o.id=NEW.order_id AND n.auto_reply<>'') BEGIN
 INSERT INTO c2c_messages(order_id,sender,body,at_ms)
 SELECT o.id,a.owner,n.auto_reply,NEW.at_ms FROM p2p_orders o JOIN ads a ON a.id=o.ad JOIN c2c_ad_notes n ON n.ad=o.ad WHERE o.id=NEW.order_id;
 INSERT INTO c2c_opening_messages(order_id,message) VALUES(NEW.order_id,last_insert_rowid());
END;
CREATE VIEW IF NOT EXISTS c2c_human_messages AS SELECT m.* FROM c2c_messages m
 WHERE NOT EXISTS(SELECT 1 FROM c2c_opening_messages g WHERE g.message=m.seq);
CREATE TRIGGER IF NOT EXISTS c2c_cancel_human_wait BEFORE INSERT ON c2c_cancellations
 WHEN NEW.state='unanswered' AND EXISTS(SELECT 1 FROM c2c_opening_messages WHERE message=NEW.chat_seq)
 BEGIN SELECT RAISE(ABORT,'automatic greeting cannot start the response deadline'); END;
CREATE TRIGGER IF NOT EXISTS c2c_ad_notes_fixed BEFORE UPDATE ON c2c_ad_notes BEGIN SELECT RAISE(ABORT,'immutable edition notes'); END;
CREATE TRIGGER IF NOT EXISTS c2c_ad_notes_retained BEFORE DELETE ON c2c_ad_notes BEGIN SELECT RAISE(ABORT,'retained edition notes'); END;
CREATE TRIGGER IF NOT EXISTS c2c_remarks_approval_fixed BEFORE UPDATE ON c2c_remarks_approvals BEGIN SELECT RAISE(ABORT,'immutable reviewed remarks'); END;
CREATE TRIGGER IF NOT EXISTS c2c_remarks_approval_retained BEFORE DELETE ON c2c_remarks_approvals BEGIN SELECT RAISE(ABORT,'retained reviewed remarks'); END;
CREATE TRIGGER IF NOT EXISTS c2c_opening_message_fixed BEFORE UPDATE ON c2c_opening_messages BEGIN SELECT RAISE(ABORT,'immutable opening message'); END;
CREATE TRIGGER IF NOT EXISTS c2c_opening_message_retained BEFORE DELETE ON c2c_opening_messages BEGIN SELECT RAISE(ABORT,'retained opening message'); END;
CREATE TRIGGER IF NOT EXISTS c2c_greeting_text_fixed BEFORE UPDATE ON c2c_messages
 WHEN EXISTS(SELECT 1 FROM c2c_opening_messages WHERE message=OLD.seq) BEGIN SELECT RAISE(ABORT,'immutable greeting'); END;
