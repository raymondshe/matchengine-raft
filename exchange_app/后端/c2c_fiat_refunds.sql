CREATE TABLE IF NOT EXISTS c2c_fiat_refunds(
 seq INTEGER PRIMARY KEY, review INTEGER NOT NULL REFERENCES c2c_reviews(seq), revision INTEGER NOT NULL CHECK(revision>0),
 order_id TEXT NOT NULL REFERENCES p2p_orders(id), seller TEXT NOT NULL REFERENCES users(id), buyer TEXT NOT NULL REFERENCES users(id),
 channel TEXT NOT NULL CHECK(channel IN('bank','wechat','alipay')), purpose TEXT NOT NULL CHECK(purpose IN('full','excess','additional')),
 paid_ref TEXT NOT NULL CHECK(length(paid_ref) BETWEEN 1 AND 96), sent_ref TEXT NOT NULL CHECK(length(sent_ref) BETWEEN 1 AND 96 AND paid_ref<>sent_ref), paid_amount INTEGER NOT NULL CHECK(paid_amount>0 AND paid_amount%1000000=0),
 amount INTEGER NOT NULL CHECK(amount>0 AND amount<=paid_amount AND amount%1000000=0), sent_at INTEGER NOT NULL,
 evidence INTEGER NOT NULL REFERENCES c2c_evidence(seq), incoming_revision INTEGER,
 state TEXT NOT NULL CHECK(state IN('reported','contested','confirmed','withdrawn','dismissed','applied')),
 UNIQUE(review,revision), CHECK(purpose<>'additional' OR incoming_revision IS NOT NULL), CHECK(seller<>buyer), CHECK((purpose<>'excess')=(amount=paid_amount)),
 FOREIGN KEY(order_id,incoming_revision) REFERENCES c2c_incoming(order_id,revision)
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_refund_open_order ON c2c_fiat_refunds(order_id) WHERE state IN('reported','contested','confirmed');
CREATE UNIQUE INDEX IF NOT EXISTS c2c_refund_original_ref ON c2c_fiat_refunds(seller,channel,paid_ref) WHERE state NOT IN('withdrawn','dismissed');
CREATE UNIQUE INDEX IF NOT EXISTS c2c_refund_payment_ref ON c2c_fiat_refunds(seller,channel,sent_ref) WHERE state NOT IN('withdrawn','dismissed');
CREATE INDEX IF NOT EXISTS c2c_refund_by_order ON c2c_fiat_refunds(order_id,seq DESC);
CREATE TABLE IF NOT EXISTS c2c_fiat_refund_events(
 seq INTEGER PRIMARY KEY, refund INTEGER NOT NULL REFERENCES c2c_fiat_refunds(seq),
 action TEXT NOT NULL CHECK(action IN('report','contest','confirm','withdraw','dismiss','apply')),
 actor TEXT NOT NULL REFERENCES users(id), nonce TEXT, at_ms INTEGER NOT NULL, reason TEXT,
 channel TEXT, received_ref TEXT, received_at INTEGER, evidence INTEGER REFERENCES c2c_evidence(seq),
 settlement_event INTEGER UNIQUE REFERENCES c2c_order_events(seq),
 UNIQUE(refund,action), UNIQUE(actor,nonce), CHECK((action='apply')=(nonce IS NULL)),
 CHECK((action='confirm')=(received_ref IS NOT NULL) AND (action='confirm')=(received_at IS NOT NULL)
   AND (action='confirm')=(channel IS NOT NULL) AND (action='confirm')=(evidence IS NOT NULL)),
 CHECK((action IN('contest','withdraw','dismiss'))=(reason IS NOT NULL)),
 CHECK(settlement_event IS NULL OR action='apply'),
 FOREIGN KEY(actor,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_refund_received_ref ON c2c_fiat_refund_events(actor,channel,received_ref) WHERE action='confirm';
CREATE TABLE IF NOT EXISTS c2c_fiat_refund_claims(
 claim TEXT PRIMARY KEY REFERENCES merchant_claims(id), refund INTEGER NOT NULL REFERENCES c2c_fiat_refunds(seq),
 state TEXT NOT NULL CHECK(state IN('confirmed','withdrawn','dismissed'))
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS c2c_refund_fixed_terms BEFORE UPDATE OF review,revision,order_id,seller,buyer,channel,purpose,paid_ref,sent_ref,paid_amount,amount,sent_at,evidence,incoming_revision,seq ON c2c_fiat_refunds
 BEGIN SELECT RAISE(ABORT,'immutable refund declaration'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_valid_event BEFORE INSERT ON c2c_fiat_refund_events
 WHEN NOT EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.seq=NEW.refund AND CASE NEW.action
 WHEN 'report' THEN f.state='reported' AND f.seller=NEW.actor
 WHEN 'contest' THEN f.state='reported' AND f.buyer=NEW.actor
 WHEN 'confirm' THEN f.state IN('reported','contested') AND f.buyer=NEW.actor AND NEW.channel=f.channel
 WHEN 'withdraw' THEN f.state IN('reported','contested') AND f.seller=NEW.actor
 WHEN 'dismiss' THEN f.state IN('reported','contested') AND EXISTS(SELECT 1 FROM users WHERE id=NEW.actor AND role='admin' AND id NOT IN(f.seller,f.buyer))
 WHEN 'apply' THEN f.state='confirmed' END)
 BEGIN SELECT RAISE(ABORT,'invalid refund event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_progress AFTER INSERT ON c2c_fiat_refund_events WHEN NEW.action<>'report'
 BEGIN UPDATE c2c_fiat_refunds SET state=CASE NEW.action WHEN 'contest' THEN 'contested' WHEN 'confirm' THEN 'confirmed'
 WHEN 'withdraw' THEN 'withdrawn' WHEN 'dismiss' THEN 'dismissed' WHEN 'apply' THEN 'applied' END WHERE seq=NEW.refund; END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_keep_event BEFORE UPDATE ON c2c_fiat_refund_events
 BEGIN SELECT RAISE(ABORT,'immutable refund event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_retain_event BEFORE DELETE ON c2c_fiat_refund_events
 BEGIN SELECT RAISE(ABORT,'refund evidence is retained'); END;
CREATE INDEX IF NOT EXISTS c2c_refund_operations ON c2c_operations(action,uid,nonce) WHERE status='posted' AND action IN('refund_report','refund_contest','refund_confirm','refund_withdraw','refund_dismiss');

CREATE TRIGGER IF NOT EXISTS c2c_refund_state_event BEFORE UPDATE OF state ON c2c_fiat_refunds
 WHEN NEW.state IS NOT (SELECT CASE action WHEN 'contest' THEN 'contested' WHEN 'confirm' THEN 'confirmed' WHEN 'withdraw' THEN 'withdrawn' WHEN 'dismiss' THEN 'dismissed' WHEN 'apply' THEN 'applied' ELSE 'reported' END
  FROM c2c_fiat_refund_events WHERE refund=OLD.seq ORDER BY seq DESC LIMIT 1)
 BEGIN SELECT RAISE(ABORT,'refund state requires its matching event'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_retain_declaration BEFORE DELETE ON c2c_fiat_refunds
 BEGIN SELECT RAISE(ABORT,'refund declaration is retained'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_fixed_claim BEFORE UPDATE ON c2c_fiat_refund_claims
 BEGIN SELECT RAISE(ABORT,'refund claim binding is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_refund_retain_claim BEFORE DELETE ON c2c_fiat_refund_claims
 BEGIN SELECT RAISE(ABORT,'refund claim binding is retained'); END;
CREATE INDEX IF NOT EXISTS c2c_refund_wait_buyer ON c2c_fiat_refunds(buyer,review DESC) WHERE state='reported';
CREATE INDEX IF NOT EXISTS c2c_refund_wait_seller ON c2c_fiat_refunds(seller,review DESC) WHERE state='contested';
