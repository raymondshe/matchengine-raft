CREATE TABLE IF NOT EXISTS c2c_block_changes (
 seq INTEGER PRIMARY KEY, owner TEXT NOT NULL REFERENCES users(id), peer TEXT NOT NULL REFERENCES users(id),
 blocked INTEGER NOT NULL CHECK(blocked IN(0,1)), reason TEXT, detail TEXT NOT NULL DEFAULT '',
 changed_ms INTEGER NOT NULL, after_event INTEGER NOT NULL CHECK(after_event>=0),
 previous INTEGER REFERENCES c2c_block_changes(seq), nonce TEXT NOT NULL, UNIQUE(owner,nonce),
 CHECK(owner<>peer), CHECK(length(detail)<=160),
 CHECK((blocked=0 AND reason IS NULL AND detail='') OR
       (blocked=1 AND reason IS NOT NULL AND reason IN('payment','communication','terms','other') AND (reason<>'other' OR length(detail)>0))),
 FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX IF NOT EXISTS c2c_block_history ON c2c_block_changes(owner,peer,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_block_heads (
 owner TEXT NOT NULL REFERENCES users(id), peer TEXT NOT NULL REFERENCES users(id), revision INTEGER NOT NULL UNIQUE REFERENCES c2c_block_changes(seq),
 blocked INTEGER NOT NULL CHECK(blocked IN(0,1)), PRIMARY KEY(owner,peer)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_block_list ON c2c_block_heads(owner,revision DESC) WHERE blocked=1;
CREATE VIEW IF NOT EXISTS c2c_unavailable_pairs AS
 SELECT owner AS viewer,peer AS counterparty FROM c2c_block_heads WHERE blocked=1
 UNION ALL SELECT peer,owner FROM c2c_block_heads WHERE blocked=1;
CREATE TRIGGER IF NOT EXISTS c2c_block_transition BEFORE INSERT ON c2c_block_changes
 WHEN NEW.previous IS NOT (SELECT revision FROM c2c_block_heads WHERE owner=NEW.owner AND peer=NEW.peer)
 OR NEW.blocked=COALESCE((SELECT blocked FROM c2c_block_heads WHERE owner=NEW.owner AND peer=NEW.peer),0)
 BEGIN SELECT RAISE(ABORT,'C2C relationship changed'); END;
CREATE TRIGGER IF NOT EXISTS c2c_block_head AFTER INSERT ON c2c_block_changes BEGIN
 INSERT INTO c2c_block_heads(owner,peer,revision,blocked) VALUES(NEW.owner,NEW.peer,NEW.seq,NEW.blocked)
 ON CONFLICT(owner,peer) DO UPDATE SET revision=excluded.revision,blocked=excluded.blocked;
END;
CREATE TRIGGER IF NOT EXISTS c2c_block_keep_changes BEFORE UPDATE ON c2c_block_changes
 BEGIN SELECT RAISE(ABORT,'C2C relationship record is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_block_keep_history BEFORE DELETE ON c2c_block_changes
 BEGIN SELECT RAISE(ABORT,'C2C relationship history is retained'); END;
CREATE TABLE IF NOT EXISTS c2c_block_bookings (
 event INTEGER PRIMARY KEY REFERENCES c2c_order_events(seq), as_of INTEGER NOT NULL REFERENCES c2c_block_changes(seq)
);
CREATE TRIGGER IF NOT EXISTS c2c_block_new_order BEFORE INSERT ON p2p_orders
 WHEN EXISTS(SELECT 1 FROM c2c_unavailable_pairs WHERE viewer=NEW.buyer AND counterparty=NEW.seller)
 BEGIN SELECT RAISE(ABORT,'C2C counterparty unavailable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_block_booked AFTER INSERT ON c2c_order_events
 WHEN NEW.action='create' AND EXISTS(SELECT 1 FROM c2c_block_changes)
 BEGIN INSERT INTO c2c_block_bookings(event,as_of) SELECT NEW.seq,MAX(seq) FROM c2c_block_changes; END;
CREATE TRIGGER IF NOT EXISTS c2c_block_keep_booking BEFORE UPDATE ON c2c_block_bookings
 BEGIN SELECT RAISE(ABORT,'C2C booking check is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_block_keep_booking_event BEFORE DELETE ON c2c_block_bookings
 BEGIN SELECT RAISE(ABORT,'C2C booking check is retained'); END;
