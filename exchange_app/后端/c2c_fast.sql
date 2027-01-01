-- A lien allocates already-posted USDT. It never creates wallet balance.
CREATE TABLE IF NOT EXISTS c2c_fast_holds(
 seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL UNIQUE REFERENCES p2p_orders(id),
 review INTEGER NOT NULL UNIQUE REFERENCES c2c_reviews(seq), merchant TEXT NOT NULL REFERENCES users(id),
 party TEXT NOT NULL REFERENCES users(id), action TEXT NOT NULL CHECK(action IN('fast_release','fast_cancel')),
 quantity INTEGER NOT NULL CHECK(quantity>0), fiat INTEGER NOT NULL CHECK(fiat>0), channel TEXT NOT NULL CHECK(channel IN('bank','wechat','alipay')),
 posted INTEGER NOT NULL CHECK(posted>=quantity), prior_held INTEGER NOT NULL CHECK(prior_held>=0), other_claims INTEGER NOT NULL CHECK(other_claims>=0),
 bond_entry INTEGER NOT NULL REFERENCES movements(seq), evidence INTEGER REFERENCES c2c_evidence(seq), proof_digest TEXT,
 nonce TEXT NOT NULL, grant_id TEXT NOT NULL, generation INTEGER NOT NULL, reply_due INTEGER NOT NULL,
 started_ms INTEGER NOT NULL, due_ms INTEGER NOT NULL, check_ms INTEGER NOT NULL, ended_ms INTEGER,
 payout_claim TEXT UNIQUE REFERENCES merchant_claims(id), paid INTEGER NOT NULL DEFAULT 0 CHECK(paid BETWEEN 0 AND quantity),
 event INTEGER NOT NULL UNIQUE REFERENCES c2c_order_events(seq),
 UNIQUE(merchant,nonce), FOREIGN KEY(merchant,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED,
 CHECK(merchant<>party AND reply_due<=started_ms AND due_ms-started_ms=259200000),
 CHECK((action='fast_release')=(evidence IS NOT NULL)),CHECK((evidence IS NULL)=(proof_digest IS NULL)),
 CHECK((paid=0)=(payout_claim IS NULL)),CHECK(ended_ms IS NULL OR ended_ms>=due_ms OR paid=quantity)
);
CREATE INDEX IF NOT EXISTS c2c_fast_owner ON c2c_fast_holds(merchant,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_fast_counterparty ON c2c_fast_holds(party,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_fast_reserved ON c2c_fast_holds(merchant,order_id,quantity,paid) WHERE ended_ms IS NULL;
CREATE INDEX IF NOT EXISTS c2c_fast_due ON c2c_fast_holds(check_ms,seq) WHERE ended_ms IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_fast_photo ON c2c_fast_holds(evidence) WHERE evidence IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_fast_merchant_proof ON c2c_fast_holds(merchant,proof_digest) WHERE evidence IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS c2c_fast_grant ON c2c_fast_holds(grant_id);
CREATE TABLE IF NOT EXISTS c2c_fast_cases(
 review INTEGER PRIMARY KEY REFERENCES c2c_reviews(seq), hold INTEGER NOT NULL REFERENCES c2c_fast_holds(seq), reported_ms INTEGER NOT NULL
);
CREATE VIEW IF NOT EXISTS c2c_fast_covered_reviews AS
 SELECT x.review,x.hold,h.merchant,h.order_id FROM c2c_fast_cases x JOIN c2c_fast_holds h ON h.seq=x.hold
 WHERE h.ended_ms IS NULL;
DROP TRIGGER IF EXISTS c2c_fast_capacity;
CREATE TRIGGER c2c_fast_capacity BEFORE INSERT ON c2c_fast_holds WHEN
 NEW.posted IS NOT (SELECT held FROM wallets WHERE uid=NEW.merchant AND wallet='merchant_bond' AND asset='USDT')
 OR NEW.prior_held<>(SELECT COALESCE(SUM(quantity-paid),0) FROM c2c_fast_holds WHERE merchant=NEW.merchant AND ended_ms IS NULL)
 OR NEW.other_claims<>(SELECT COALESCE(SUM(m.amount),0) FROM merchant_claims m WHERE m.merchant=NEW.merchant AND m.state='pending'
  AND NOT EXISTS(SELECT 1 FROM c2c_fast_covered_reviews x WHERE x.review=m.review_seq AND x.order_id=m.order_id))
 OR NEW.quantity>NEW.posted/5*4+(NEW.posted%5)*4/5-NEW.prior_held
 OR NEW.quantity>NEW.posted-NEW.prior_held-NEW.other_claims
BEGIN SELECT RAISE(ABORT,'insufficient posted guarantee'); END;
CREATE INDEX IF NOT EXISTS c2c_fast_case_hold ON c2c_fast_cases(hold,review);
CREATE INDEX IF NOT EXISTS c2c_fast_ticket_assignment ON support_queue_history(ticket) WHERE agent IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS c2c_fast_case_keep BEFORE DELETE ON c2c_fast_cases BEGIN SELECT RAISE(ABORT,'protected review is retained'); END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_case_terms BEFORE UPDATE ON c2c_fast_cases BEGIN SELECT RAISE(ABORT,'protected review is immutable'); END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_terms BEFORE UPDATE OF order_id,review,merchant,party,action,quantity,fiat,channel,posted,prior_held,other_claims,bond_entry,evidence,proof_digest,nonce,grant_id,generation,reply_due,started_ms,due_ms,event ON c2c_fast_holds
BEGIN SELECT RAISE(ABORT,'immutable merchant guarantee'); END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_keep BEFORE DELETE ON c2c_fast_holds BEGIN SELECT RAISE(ABORT,'merchant guarantee is retained'); END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_finish_once BEFORE UPDATE ON c2c_fast_holds
WHEN OLD.ended_ms IS NOT NULL OR OLD.payout_claim IS NOT NULL AND (NEW.paid<>OLD.paid OR NEW.payout_claim IS NOT OLD.payout_claim)
BEGIN SELECT RAISE(ABORT,'merchant guarantee already settled'); END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_after_sale AFTER INSERT ON c2c_reviews WHEN NEW.phase='after_sale' BEGIN
 INSERT INTO c2c_fast_cases(review,hold,reported_ms) SELECT NEW.seq,h.seq,CAST(unixepoch('subsec')*1000 AS INTEGER)
 FROM c2c_fast_holds h WHERE h.order_id=NEW.order_id AND h.ended_ms IS NULL AND h.due_ms>CAST(unixepoch('subsec')*1000 AS INTEGER);
END;
CREATE TRIGGER IF NOT EXISTS c2c_fast_case_closed AFTER UPDATE OF state ON c2c_reviews WHEN NEW.phase='after_sale' AND NEW.state='closed' BEGIN
 UPDATE c2c_fast_holds SET check_ms=due_ms WHERE seq=(SELECT hold FROM c2c_fast_cases WHERE review=NEW.seq) AND ended_ms IS NULL AND check_ms>due_ms;
END;
DROP TRIGGER IF EXISTS c2c_fast_claim_paid;
CREATE TRIGGER c2c_fast_claim_paid AFTER UPDATE OF state ON merchant_claims
WHEN NEW.state='approved' AND NEW.disposition='bond_only' AND NEW.amount>0 BEGIN
 UPDATE c2c_fast_holds SET paid=NEW.amount,payout_claim=NEW.id,
  ended_ms=CASE WHEN NEW.amount=quantity THEN CAST(unixepoch('subsec')*1000 AS INTEGER) END
 WHERE order_id=NEW.order_id AND merchant=NEW.merchant AND party=NEW.beneficiary AND ended_ms IS NULL
 AND seq=(SELECT hold FROM c2c_fast_cases WHERE review=NEW.review_seq);
END;
CREATE INDEX IF NOT EXISTS c2c_fast_acks ON commands(uid,json_extract(result,'$.fastGuarantee.order')) WHERE json_type(result,'$.fastGuarantee')='object';
CREATE INDEX IF NOT EXISTS c2c_fast_case_acks ON commands(json_extract(result,'$.fastProtection.order')) WHERE json_type(result,'$.fastProtection')='object';
