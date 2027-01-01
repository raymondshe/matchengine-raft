-- All individual changes still use the original ledger, triggers and risk bounds.
CREATE TABLE IF NOT EXISTS leverage_batches(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL, symbol TEXT NOT NULL CHECK(symbol IN ('BTC','ETH','BNB','SOL')),
 side TEXT NOT NULL CHECK(side IN ('all','long','short')), target INTEGER NOT NULL CHECK(target IN (1,2,3,5,10)),
 size INTEGER NOT NULL CHECK(size BETWEEN 1 AND 32), created_ms INTEGER NOT NULL,
 intent TEXT NOT NULL CHECK(json_valid(intent)), result_hash TEXT NOT NULL CHECK(length(result_hash)=64),
 UNIQUE(uid,nonce), CHECK(nonce='lv-'||id),
 FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX IF NOT EXISTS leverage_batches_user ON leverage_batches(uid,seq DESC);
CREATE TABLE IF NOT EXISTS leverage_batch_items(
 batch TEXT NOT NULL REFERENCES leverage_batches(id), ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 31),
 reference TEXT NOT NULL UNIQUE REFERENCES position_leverage_changes(ref),
 contract TEXT NOT NULL REFERENCES contracts(id), PRIMARY KEY (batch,ordinal), UNIQUE(batch,contract)
) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS leverage_batch_contract ON leverage_batch_items(contract,batch);
CREATE TRIGGER IF NOT EXISTS leverage_batch_update BEFORE UPDATE ON leverage_batches BEGIN SELECT RAISE(ABORT,'immutable leverage batch'); END;
CREATE TRIGGER IF NOT EXISTS leverage_batch_delete BEFORE DELETE ON leverage_batches BEGIN SELECT RAISE(ABORT,'retain leverage batch'); END;
CREATE TRIGGER IF NOT EXISTS leverage_items_update BEFORE UPDATE ON leverage_batch_items BEGIN SELECT RAISE(ABORT,'immutable leverage receipt'); END;
CREATE TRIGGER IF NOT EXISTS leverage_items_delete BEFORE DELETE ON leverage_batch_items BEGIN SELECT RAISE(ABORT,'retain leverage receipt'); END;
CREATE TRIGGER IF NOT EXISTS leverage_item_owner BEFORE INSERT ON leverage_batch_items
 WHEN NOT EXISTS (SELECT 1 FROM leverage_batches b JOIN position_leverage_changes l ON l.ref=NEW.reference
 WHERE b.id=NEW.batch AND NEW.ordinal<b.size AND l.uid=b.uid AND l.symbol=b.symbol AND l.target=b.target
 AND (b.side='all' OR b.side=l.side) AND l.contract_id=NEW.contract)
 BEGIN SELECT RAISE(ABORT,'leverage batch mismatch'); END;
