CREATE TABLE IF NOT EXISTS c2c_feedback(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, order_id TEXT NOT NULL REFERENCES p2p_orders(id),
 author TEXT NOT NULL REFERENCES users(id), subject TEXT NOT NULL REFERENCES users(id),
 head INTEGER NOT NULL DEFAULT 0, content INTEGER REFERENCES c2c_feedback_events(seq),
 reply INTEGER REFERENCES c2c_feedback_events(seq), appeal INTEGER REFERENCES c2c_feedback_events(seq),
 state TEXT NOT NULL DEFAULT 'new' CHECK(state IN('new','visible','deleted','removed')),
 rating TEXT CHECK(rating IN('positive','negative')), UNIQUE(order_id,author), CHECK(author<>subject)
);
CREATE INDEX IF NOT EXISTS c2c_feedback_public ON c2c_feedback(subject,seq DESC) WHERE state='visible';
CREATE INDEX IF NOT EXISTS c2c_feedback_rating ON c2c_feedback(subject,rating,seq DESC) WHERE state='visible';
CREATE INDEX IF NOT EXISTS c2c_feedback_received ON c2c_feedback(subject,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_feedback_events(
 seq INTEGER PRIMARY KEY, feedback TEXT NOT NULL REFERENCES c2c_feedback(id), previous INTEGER NOT NULL,
 source INTEGER REFERENCES c2c_feedback_events(seq), action TEXT NOT NULL CHECK(action IN('write','delete','reply','appeal','keep','remove')),
 actor TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL CHECK(json_valid(data)),
 ticket TEXT REFERENCES tickets(id), CHECK((action='appeal')=(ticket IS NOT NULL)),
 UNIQUE(feedback,previous), UNIQUE(actor,nonce),
 FOREIGN KEY(actor,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX IF NOT EXISTS c2c_feedback_history ON c2c_feedback_events(feedback,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_feedback_cases(
 appeal INTEGER PRIMARY KEY REFERENCES c2c_feedback_events(seq), feedback TEXT NOT NULL REFERENCES c2c_feedback(id),
 ticket TEXT NOT NULL UNIQUE REFERENCES tickets(id), subject TEXT NOT NULL REFERENCES users(id),
 state TEXT NOT NULL CHECK(state IN('open','kept','removed','superseded')), closed INTEGER UNIQUE REFERENCES c2c_feedback_events(seq)
);
CREATE INDEX IF NOT EXISTS c2c_feedback_case_queue ON c2c_feedback_cases(state,appeal DESC);
CREATE INDEX IF NOT EXISTS c2c_feedback_case_owner ON c2c_feedback_cases(subject,appeal DESC);
CREATE TABLE IF NOT EXISTS c2c_feedback_totals(
 subject TEXT PRIMARY KEY REFERENCES users(id), positive INTEGER NOT NULL CHECK(positive>=0),
 negative INTEGER NOT NULL CHECK(negative>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_feedback_commands ON commands(uid,nonce) WHERE json_extract(result,'$.type')='c2cFeedback';

CREATE TRIGGER IF NOT EXISTS c2c_feedback_order BEFORE INSERT ON c2c_feedback WHEN
 EXISTS(SELECT 1 FROM c2c_feedback WHERE id=NEW.id OR (order_id=NEW.order_id AND author=NEW.author)) OR
 NOT EXISTS(SELECT 1 FROM p2p_orders o WHERE o.id=NEW.order_id AND
 ((o.buyer=NEW.author AND o.seller=NEW.subject) OR (o.seller=NEW.author AND o.buyer=NEW.subject))
 AND (o.state IN('filled','disputed','refunded') OR (o.state IN('paid','pending') AND EXISTS(
 SELECT 1 FROM c2c_reviews r WHERE r.order_id=o.id AND r.phase='escrow'))))
 BEGIN SELECT RAISE(ABORT,'feedback requires a qualifying counterparty order'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_identity BEFORE UPDATE OF id,seq,order_id,author,subject ON c2c_feedback
 BEGIN SELECT RAISE(ABORT,'immutable feedback identity'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_retain BEFORE DELETE ON c2c_feedback
 BEGIN SELECT RAISE(ABORT,'retained feedback identity'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_event_guard BEFORE INSERT ON c2c_feedback_events WHEN
 NOT EXISTS(SELECT 1 FROM c2c_feedback f WHERE f.id=NEW.feedback AND f.head=NEW.previous AND f.content IS NEW.source AND CASE NEW.action
 WHEN 'write' THEN NEW.actor=f.author AND f.state<>'removed' AND json_extract(NEW.data,'$.rating') IN('positive','negative')
 WHEN 'delete' THEN NEW.actor=f.author AND f.state='visible'
 WHEN 'reply' THEN NEW.actor=f.subject AND f.state='visible'
 WHEN 'appeal' THEN NEW.actor=f.subject AND f.state='visible' AND f.appeal IS NULL AND EXISTS(SELECT 1 FROM tickets WHERE id=NEW.ticket AND uid=f.subject)
 ELSE f.state='visible' AND NEW.actor NOT IN(f.subject,f.author) AND EXISTS(
 SELECT 1 FROM c2c_feedback_cases a JOIN tickets t ON t.id=a.ticket JOIN users u ON u.id=NEW.actor
 WHERE a.appeal=f.appeal AND a.state='open' AND CAST(a.appeal AS TEXT)=json_extract(NEW.data,'$.appeal')
 AND u.banned=0 AND u.frozen=0 AND (u.role='admin' OR u.role='support' AND t.agent=u.id)) END)
 BEGIN SELECT RAISE(ABORT,'invalid feedback transition'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_event_fixed BEFORE UPDATE ON c2c_feedback_events
 BEGIN SELECT RAISE(ABORT,'immutable feedback event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_event_keep BEFORE DELETE ON c2c_feedback_events
 BEGIN SELECT RAISE(ABORT,'retained feedback event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_apply AFTER INSERT ON c2c_feedback_events BEGIN
 UPDATE c2c_feedback_cases SET state=CASE NEW.action WHEN 'keep' THEN 'kept' WHEN 'remove' THEN 'removed' ELSE 'superseded' END,closed=NEW.seq
 WHERE appeal=(SELECT appeal FROM c2c_feedback WHERE id=NEW.feedback) AND state='open' AND NEW.action IN('write','delete','keep','remove');
 INSERT INTO c2c_feedback_cases(appeal,feedback,ticket,subject,state)
 SELECT NEW.seq,NEW.feedback,NEW.ticket,NEW.actor,'open' WHERE NEW.action='appeal';
 UPDATE c2c_feedback SET head=NEW.seq, content=CASE WHEN NEW.action='write' THEN NEW.seq ELSE content END,
 state=CASE NEW.action WHEN 'write' THEN 'visible' WHEN 'delete' THEN 'deleted' WHEN 'remove' THEN 'removed' ELSE state END,
 rating=CASE WHEN NEW.action='write' THEN json_extract(NEW.data,'$.rating') ELSE rating END,
 reply=CASE WHEN NEW.action IN('write','delete','remove') THEN NULL WHEN NEW.action='reply' THEN CASE WHEN json_extract(NEW.data,'$.text')<>'' THEN NEW.seq END ELSE reply END,
 appeal=CASE WHEN NEW.action IN('write','delete') THEN NULL WHEN NEW.action='appeal' THEN NEW.seq ELSE appeal END
 WHERE id=NEW.feedback;
END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_score AFTER UPDATE OF state,rating ON c2c_feedback WHEN OLD.state<>NEW.state OR OLD.rating IS NOT NEW.rating BEGIN
 INSERT INTO c2c_feedback_totals VALUES(NEW.subject,0,0) ON CONFLICT DO NOTHING;
 UPDATE c2c_feedback_totals SET positive=positive+CAST(NEW.state='visible' AND NEW.rating='positive' AS INTEGER)-coalesce(OLD.state='visible' AND OLD.rating='positive',0),
 negative=negative+CAST(NEW.state='visible' AND NEW.rating='negative' AS INTEGER)-coalesce(OLD.state='visible' AND OLD.rating='negative',0)
 WHERE subject=NEW.subject;
END;

CREATE TABLE IF NOT EXISTS c2c_feedback_files(
 seq INTEGER PRIMARY KEY, appeal INTEGER NOT NULL REFERENCES c2c_feedback_cases(appeal), sender TEXT NOT NULL REFERENCES users(id),
 at INTEGER NOT NULL, digest TEXT NOT NULL, jpeg BLOB NOT NULL CHECK(length(jpeg) BETWEEN 1 AND 1048576),
 UNIQUE(appeal,digest)
);
CREATE TRIGGER IF NOT EXISTS c2c_feedback_file_guard BEFORE INSERT ON c2c_feedback_files WHEN
 NOT EXISTS(SELECT 1 FROM c2c_feedback_cases WHERE appeal=NEW.appeal AND subject=NEW.sender AND state='open')
 OR (SELECT count(*) FROM c2c_feedback_files WHERE appeal=NEW.appeal)>=6
 BEGIN SELECT RAISE(ABORT,'feedback evidence requires an open owned case'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_file_keep BEFORE DELETE ON c2c_feedback_files
 BEGIN SELECT RAISE(ABORT,'retained feedback evidence'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_file_fixed BEFORE UPDATE ON c2c_feedback_files
 BEGIN SELECT RAISE(ABORT,'immutable feedback evidence'); END;
CREATE TRIGGER IF NOT EXISTS c2c_feedback_review_files BEFORE INSERT ON c2c_feedback_events WHEN NEW.action IN('keep','remove') AND
 coalesce(json_extract(NEW.data,'$.evidenceHead'),'0') IS NOT CAST(coalesce((SELECT max(seq) FROM c2c_feedback_files WHERE appeal=CAST(json_extract(NEW.data,'$.appeal') AS INTEGER)),0) AS TEXT)
 BEGIN SELECT RAISE(ABORT,'review the latest feedback evidence'); END;
