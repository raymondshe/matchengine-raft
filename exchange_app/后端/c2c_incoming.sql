CREATE TABLE IF NOT EXISTS c2c_incoming (
 order_id TEXT NOT NULL REFERENCES p2p_orders(id), revision INTEGER NOT NULL CHECK(revision>0),
 seller TEXT NOT NULL REFERENCES users(id), channel TEXT NOT NULL CHECK(channel IN('alipay','wechat','bank')),
 reference TEXT NOT NULL CHECK(length(reference) BETWEEN 1 AND 96), amount INTEGER NOT NULL CHECK(amount>0 AND amount%1000000=0),
 received INTEGER NOT NULL, recorded_ms INTEGER NOT NULL, source TEXT NOT NULL CHECK(source IN('manual','statement')),
 comparison TEXT NOT NULL CHECK(comparison IN('same','different','absent')),
 payee_id TEXT, payee_revision INTEGER, record_nonce TEXT NOT NULL, void_nonce TEXT,
 voided_ms INTEGER, void_reason TEXT CHECK(void_reason IN('wrong_entry','wrong_order','reversed')),
 release_event INTEGER UNIQUE REFERENCES c2c_order_events(seq),
 UNIQUE(seller,record_nonce), UNIQUE(seller,void_nonce),
 FOREIGN KEY(seller,record_nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(seller,void_nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED,
 CHECK((voided_ms IS NULL)=(void_nonce IS NULL)),
 CHECK((payee_id IS NULL)=(payee_revision IS NULL)), CHECK((voided_ms IS NULL)=(void_reason IS NULL)),
 CHECK(voided_ms IS NULL OR (voided_ms>=recorded_ms AND release_event IS NULL)),
 FOREIGN KEY(payee_id,payee_revision) REFERENCES c2c_payee_versions(method,revision),
 PRIMARY KEY(order_id,revision)
) WITHOUT ROWID;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_incoming_active ON c2c_incoming(order_id) WHERE voided_ms IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_incoming_reference ON c2c_incoming(seller,channel,reference)
 WHERE voided_ms IS NULL OR void_reason='reversed';
CREATE TRIGGER IF NOT EXISTS c2c_incoming_no_replace BEFORE INSERT ON c2c_incoming
 WHEN EXISTS(SELECT 1 FROM c2c_incoming WHERE order_id=NEW.order_id AND (revision=NEW.revision OR voided_ms IS NULL))
 OR EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=NEW.seller AND channel=NEW.channel AND reference=NEW.reference AND (voided_ms IS NULL OR void_reason='reversed'))
 BEGIN SELECT RAISE(ABORT,'existing incoming payment'); END;
CREATE TRIGGER IF NOT EXISTS c2c_incoming_keep_details BEFORE UPDATE OF order_id,revision,seller,channel,reference,amount,received,recorded_ms,source,comparison,payee_id,payee_revision,record_nonce ON c2c_incoming
 BEGIN SELECT RAISE(ABORT,'incoming payment details are immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_incoming_finish_once BEFORE UPDATE ON c2c_incoming
 WHEN OLD.voided_ms IS NOT NULL OR OLD.release_event IS NOT NULL OR (NEW.voided_ms IS NULL AND NEW.release_event IS NULL)
 BEGIN SELECT RAISE(ABORT,'incoming payment disposition already recorded'); END;
CREATE TRIGGER IF NOT EXISTS c2c_incoming_keep_history BEFORE DELETE ON c2c_incoming
 BEGIN SELECT RAISE(ABORT,'incoming payment history is retained'); END;
CREATE INDEX IF NOT EXISTS c2c_incoming_operations ON c2c_operations(action,uid,nonce) WHERE status='posted' AND action IN('record_incoming','void_incoming');
