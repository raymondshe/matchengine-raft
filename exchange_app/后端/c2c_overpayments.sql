CREATE TABLE IF NOT EXISTS c2c_overpayments(
 order_id TEXT NOT NULL, revision INTEGER NOT NULL, seller TEXT NOT NULL REFERENCES users(id),
 fiat INTEGER NOT NULL CHECK(fiat>0 AND fiat%1000000=0), excess INTEGER NOT NULL CHECK(excess>0 AND excess%1000000=0),
 challenge TEXT UNIQUE, review INTEGER UNIQUE REFERENCES c2c_reviews(seq),
 PRIMARY KEY(order_id,revision), FOREIGN KEY(order_id,revision) REFERENCES c2c_incoming(order_id,revision)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_overpayment_seller ON c2c_overpayments(seller,review) WHERE review IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_prevent_shortfall BEFORE INSERT ON c2c_shortfall_events
 WHEN NEW.action='report' AND EXISTS(SELECT 1 FROM c2c_overpayments x JOIN c2c_incoming i USING(order_id,revision)
 WHERE x.order_id=NEW.order_id AND i.voided_ms IS NULL)
 BEGIN SELECT RAISE(ABORT,'reconcile the registered excess payment'); END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_declare BEFORE INSERT ON c2c_overpayments
 WHEN NEW.challenge IS NOT NULL OR NEW.review IS NOT NULL OR NOT EXISTS(
  SELECT 1 FROM c2c_incoming i JOIN p2p_orders o ON o.id=i.order_id
  WHERE i.order_id=NEW.order_id AND i.revision=NEW.revision AND i.seller=NEW.seller AND i.voided_ms IS NULL
  AND o.fiat=NEW.fiat AND i.amount-o.fiat=NEW.excess AND o.state IN('paid','disputed'))
 OR EXISTS(SELECT 1 FROM c2c_overpayments WHERE order_id=NEW.order_id AND revision=NEW.revision)
 BEGIN SELECT RAISE(ABORT,'invalid excess payment declaration'); END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_fixed BEFORE UPDATE OF order_id,revision,seller,fiat,excess ON c2c_overpayments
 BEGIN SELECT RAISE(ABORT,'immutable excess payment'); END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_keep BEFORE DELETE ON c2c_overpayments
 BEGIN SELECT RAISE(ABORT,'retain excess payment'); END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_grant BEFORE UPDATE OF challenge ON c2c_overpayments
 WHEN OLD.challenge IS NOT NULL OR NOT EXISTS(SELECT 1 FROM c2c_release_challenges g WHERE g.id=NEW.challenge
  AND g.order_id=NEW.order_id AND g.seller=NEW.seller AND g.status='used')
 BEGIN SELECT RAISE(ABORT,'invalid excess payment release'); END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_authorized BEFORE UPDATE OF state ON p2p_orders
 WHEN OLD.state='paid' AND NEW.state='filled' AND EXISTS(
  SELECT 1 FROM c2c_overpayments x JOIN c2c_incoming i USING(order_id,revision)
  WHERE x.order_id=NEW.id AND i.voided_ms IS NULL AND x.challenge IS NULL)
 BEGIN SELECT RAISE(ABORT,'excess payment release verification required'); END;

CREATE VIEW IF NOT EXISTS c2c_pending_excess AS
 SELECT x.order_id FROM c2c_overpayments x JOIN c2c_incoming i USING(order_id,revision)
 JOIN p2p_orders o ON o.id=x.order_id WHERE o.state='filled' AND i.voided_ms IS NULL AND x.review IS NULL;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_on_release AFTER UPDATE OF state ON p2p_orders
 WHEN OLD.state='paid' AND NEW.state='filled' BEGIN
 INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,created)
 SELECT order_id,'after_sale','filled','overpaid',unixepoch() FROM c2c_pending_excess WHERE order_id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_on_decision AFTER UPDATE OF state ON c2c_reviews
 WHEN NEW.phase='escrow' AND NEW.state='closed' AND NEW.result='resolve_release' BEGIN
 INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,created)
 SELECT order_id,'after_sale','filled','overpaid',unixepoch() FROM c2c_pending_excess WHERE order_id=NEW.order_id;
END;
-- A fast settlement installs its USDT guarantee after closing the escrow case.
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_on_fast AFTER INSERT ON c2c_fast_holds
 WHEN NEW.action='fast_release' BEGIN
 INSERT INTO c2c_reviews(order_id,phase,origin_state,issue,created)
 SELECT order_id,'after_sale','filled','overpaid',unixepoch() FROM c2c_pending_excess WHERE order_id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_link AFTER INSERT ON c2c_reviews
 WHEN NEW.phase='after_sale' AND NEW.issue='overpaid' AND NEW.opened_by IS NULL BEGIN
 UPDATE c2c_overpayments SET review=NEW.seq WHERE order_id=NEW.order_id AND review IS NULL AND revision=(
  SELECT revision FROM c2c_incoming WHERE order_id=NEW.order_id AND voided_ms IS NULL);
END;
CREATE TRIGGER IF NOT EXISTS c2c_overpayment_review_fixed BEFORE UPDATE OF review ON c2c_overpayments
 WHEN OLD.review IS NOT NULL OR NOT EXISTS(SELECT 1 FROM c2c_reviews WHERE seq=NEW.review AND order_id=NEW.order_id
  AND phase='after_sale' AND issue='overpaid' AND origin_state='filled' AND opened_by IS NULL AND state='open')
 BEGIN SELECT RAISE(ABORT,'invalid excess payment review'); END;
CREATE TABLE IF NOT EXISTS c2c_excess_bond_claims(
 claim TEXT PRIMARY KEY REFERENCES merchant_claims(id) DEFERRABLE INITIALLY DEFERRED,
 review INTEGER NOT NULL REFERENCES c2c_overpayments(review), buyer TEXT NOT NULL REFERENCES users(id),
 price INTEGER NOT NULL CHECK(price>0), quantity INTEGER NOT NULL CHECK(quantity>0 AND quantity%100=0),
 accept_nonce TEXT, accepted_ms INTEGER, UNIQUE(buyer,accept_nonce),
 CHECK((accept_nonce IS NULL)=(accepted_ms IS NULL)),
 FOREIGN KEY(buyer,accept_nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_excess_bond_review ON c2c_excess_bond_claims(review);
CREATE INDEX IF NOT EXISTS c2c_excess_bond_waiting ON c2c_excess_bond_claims(buyer,review) WHERE accepted_ms IS NULL;
CREATE VIEW IF NOT EXISTS c2c_excess_bond_attention AS SELECT b.buyer,b.review FROM c2c_excess_bond_claims b
 JOIN merchant_claims m ON m.id=b.claim WHERE m.state='pending' AND b.accepted_ms IS NULL
 AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=b.review AND f.state IN('reported','contested','confirmed'));
CREATE INDEX IF NOT EXISTS c2c_excess_bond_receipts ON commands(uid,nonce) WHERE json_type(result,'$.excessBondConsent')='object';
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_declare BEFORE INSERT ON c2c_excess_bond_claims
 WHEN NEW.accept_nonce IS NOT NULL OR EXISTS(SELECT 1 FROM c2c_excess_bond_claims WHERE claim=NEW.claim)
 OR NOT EXISTS(SELECT 1 FROM c2c_overpayments x JOIN p2p_orders o ON o.id=x.order_id JOIN ads a ON a.id=o.ad
  JOIN c2c_reviews r ON r.seq=x.review WHERE x.review=NEW.review AND r.state='open' AND a.owner=o.seller
  AND o.buyer=NEW.buyer AND NEW.price=(SELECT v.price FROM c2c_order_events v WHERE v.order_id=o.id AND v.previous IS NULL ORDER BY v.seq LIMIT 1) AND NEW.quantity<=o.quantity)
 BEGIN SELECT RAISE(ABORT,'invalid excess bond proposal'); END;
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_fixed BEFORE UPDATE OF claim,review,buyer,price,quantity ON c2c_excess_bond_claims
 BEGIN SELECT RAISE(ABORT,'immutable excess bond terms'); END;
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_keep BEFORE DELETE ON c2c_excess_bond_claims
 BEGIN SELECT RAISE(ABORT,'retain excess bond terms'); END;
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_accept_once BEFORE UPDATE OF accept_nonce,accepted_ms ON c2c_excess_bond_claims
 WHEN OLD.accept_nonce IS NOT NULL OR NEW.accept_nonce IS NULL OR NOT EXISTS(SELECT 1 FROM merchant_claims WHERE id=OLD.claim AND state='pending')
 BEGIN SELECT RAISE(ABORT,'invalid excess bond consent'); END;
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_proposal BEFORE INSERT ON merchant_claims
 WHEN NEW.disposition='bond_only' AND EXISTS(SELECT 1 FROM c2c_overpayments x WHERE x.review=NEW.review_seq)
 AND NOT EXISTS(SELECT 1 FROM c2c_excess_bond_claims b JOIN c2c_overpayments x ON x.review=b.review
  WHERE b.claim=NEW.id AND x.seller=NEW.merchant AND b.buyer=NEW.beneficiary AND x.order_id=NEW.order_id
  AND b.review=NEW.review_seq AND b.quantity=NEW.amount)
 BEGIN SELECT RAISE(ABORT,'excess bond terms required'); END;
CREATE TRIGGER IF NOT EXISTS c2c_excess_bond_approval BEFORE UPDATE OF state ON merchant_claims
 WHEN NEW.state='approved' AND NEW.disposition='bond_only' AND EXISTS(SELECT 1 FROM c2c_overpayments WHERE review=NEW.review_seq)
 AND (NOT EXISTS(SELECT 1 FROM c2c_excess_bond_claims b WHERE b.claim=NEW.id AND b.accept_nonce IS NOT NULL)
  OR EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=NEW.review_seq AND f.state IN('reported','contested','confirmed','applied')))
 BEGIN SELECT RAISE(ABORT,'buyer acceptance of excess bond required'); END;
CREATE VIEW IF NOT EXISTS c2c_excess_bond_paid AS
 SELECT b.claim,b.review,b.buyer,b.quantity FROM c2c_excess_bond_claims b JOIN merchant_claims m ON m.id=b.claim
 WHERE m.state='approved' AND m.disposition='bond_only' AND m.review_seq=b.review AND m.beneficiary=b.buyer
 AND m.amount=b.quantity AND m.reviewed_by<>m.proposed_by AND b.accept_nonce IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS c2c_excess_one_return BEFORE INSERT ON c2c_fiat_refunds
 WHEN EXISTS(SELECT 1 FROM c2c_excess_bond_claims b JOIN merchant_claims m ON m.id=b.claim
  JOIN c2c_overpayments x ON x.review=b.review WHERE x.order_id=NEW.order_id AND x.revision=NEW.incoming_revision
  AND b.accept_nonce IS NOT NULL AND m.state IN('pending','approved') AND NEW.purpose='excess')
 BEGIN SELECT RAISE(ABORT,'excess already bound to buyer accepted bond'); END;
DROP TRIGGER IF EXISTS c2c_overpayment_require_return;
CREATE TRIGGER c2c_overpayment_require_return BEFORE UPDATE OF state ON c2c_reviews
 WHEN NEW.state='closed' AND EXISTS(SELECT 1 FROM c2c_overpayments x WHERE x.review=NEW.seq AND NOT (
  (NEW.result='bond_paid' AND EXISTS(SELECT 1 FROM c2c_excess_bond_paid b WHERE b.review=NEW.seq)) OR
  (NEW.result<>'bond_paid' AND EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=x.review AND f.order_id=x.order_id AND f.incoming_revision=x.revision
  AND f.purpose='excess' AND f.amount=x.excess AND f.state='applied'))))
 BEGIN SELECT RAISE(ABORT,'original excess refund not yet reconciled'); END;
CREATE VIEW IF NOT EXISTS c2c_overpayment_attention AS
 SELECT x.seller,x.review FROM c2c_overpayments x JOIN c2c_reviews r ON r.seq=x.review
 WHERE r.state='open' AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=x.review AND f.state IN('reported','contested','confirmed'));
