CREATE TABLE IF NOT EXISTS transfer_batches(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL CHECK(nonce='bt-'||id), at_ms INTEGER NOT NULL, size INTEGER NOT NULL CHECK(size BETWEEN 1 AND 12),
 intent TEXT NOT NULL CHECK(json_valid(intent)), receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 UNIQUE(uid,nonce), FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX IF NOT EXISTS transfer_batch_owner ON transfer_batches(uid,seq);
CREATE TABLE IF NOT EXISTS transfer_legs(
 batch TEXT NOT NULL REFERENCES transfer_batches(id), position INTEGER NOT NULL CHECK(position BETWEEN 0 AND 11),
 reference TEXT NOT NULL UNIQUE, debit INTEGER NOT NULL UNIQUE REFERENCES movements(seq),
 credit INTEGER NOT NULL UNIQUE REFERENCES movements(seq) CHECK(credit>debit), asset TEXT NOT NULL,
 source TEXT NOT NULL, destination TEXT NOT NULL CHECK(source<>destination), amount INTEGER NOT NULL CHECK(amount>0),
 PRIMARY KEY(batch,position), UNIQUE(batch,source,destination,asset)
) STRICT;
CREATE INDEX IF NOT EXISTS transfer_leg_asset ON transfer_legs(asset,batch);
CREATE TRIGGER IF NOT EXISTS transfer_legs_validate BEFORE INSERT ON transfer_legs
 WHEN NOT EXISTS(SELECT 1 FROM transfer_batches b JOIN movements d ON d.seq=NEW.debit JOIN movements c ON c.seq=NEW.credit
 WHERE b.id=NEW.batch AND NEW.position<b.size AND d.uid=b.uid AND c.uid=b.uid
 AND d.ref=NEW.reference AND c.ref=d.ref AND d.reason='账户划出' AND c.reason='账户划入'
 AND d.asset=NEW.asset AND c.asset=NEW.asset AND d.wallet=NEW.source AND c.wallet=NEW.destination
 AND d.free_delta=-NEW.amount AND c.free_delta=NEW.amount AND d.held_delta=0 AND c.held_delta=0)
 BEGIN SELECT RAISE(ABORT,'transfer posting mismatch'); END;
CREATE TRIGGER IF NOT EXISTS transfer_batches_no_update BEFORE UPDATE ON transfer_batches
 BEGIN SELECT RAISE(ABORT,'immutable transfer evidence'); END;
CREATE TRIGGER IF NOT EXISTS transfer_batches_no_delete BEFORE DELETE ON transfer_batches
 BEGIN SELECT RAISE(ABORT,'immutable transfer evidence'); END;
CREATE TRIGGER IF NOT EXISTS transfer_legs_no_update BEFORE UPDATE ON transfer_legs
 BEGIN SELECT RAISE(ABORT,'immutable transfer evidence'); END;
CREATE TRIGGER IF NOT EXISTS transfer_legs_no_delete BEFORE DELETE ON transfer_legs
 BEGIN SELECT RAISE(ABORT,'immutable transfer evidence'); END;
