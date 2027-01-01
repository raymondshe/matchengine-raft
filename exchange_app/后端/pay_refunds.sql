-- A refund is a new, fully authorized funding payment, tied to one earlier
-- payment in the opposite direction. No change to the original two movements.
CREATE TABLE pay_refunds(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE REFERENCES pay_receipts(id),
 original TEXT NOT NULL REFERENCES pay_receipts(id) CHECK(original<>id),
 prior INTEGER NOT NULL CHECK(prior>=0), cumulative INTEGER NOT NULL CHECK(cumulative>prior AND cumulative<=100000000000000000),
 UNIQUE(original,prior), UNIQUE(original,cumulative)
) STRICT;
CREATE INDEX pay_refund_origin ON pay_refunds(original,seq DESC);
CREATE TABLE pay_refund_closed(
 uid TEXT NOT NULL REFERENCES users,nonce TEXT NOT NULL,fingerprint TEXT NOT NULL CHECK(length(fingerprint)=64),
 original TEXT NOT NULL REFERENCES pay_receipts(id),created INTEGER NOT NULL,PRIMARY KEY(uid,nonce)
) STRICT;
CREATE TRIGGER pr_guard BEFORE INSERT ON pay_refunds WHEN NOT EXISTS(
 SELECT 1 FROM pay_receipts a JOIN pay_requests p ON p.id=a.id
 JOIN pay_receipts b ON b.id=NEW.id JOIN pay_requests q ON q.id=b.id
 WHERE a.id=NEW.original AND a.sender=b.recipient AND a.recipient=b.sender
 AND a.seq<b.seq AND a.created<=b.created AND p.asset=q.asset
 AND NOT EXISTS(SELECT 1 FROM pay_refunds WHERE id=a.id OR original=b.id)
 AND NEW.prior=COALESCE((SELECT cumulative FROM pay_refunds WHERE original=a.id ORDER BY seq DESC LIMIT 1),0)
 AND NEW.cumulative=NEW.prior+q.amount AND NEW.cumulative<=p.amount
 AND NOT EXISTS(SELECT 1 FROM pay_refund_closed WHERE uid=b.sender AND nonce=b.nonce))
 BEGIN SELECT RAISE(ABORT,'invalid payment refund'); END;
CREATE TRIGGER pr_fence BEFORE INSERT ON pay_refund_closed
 WHEN NOT EXISTS(SELECT 1 FROM pay_receipts a WHERE a.id=NEW.original AND a.recipient=NEW.uid)
 OR EXISTS(SELECT 1 FROM pay_receipts WHERE sender=NEW.uid AND nonce=NEW.nonce)
 OR EXISTS(SELECT 1 FROM pay_refunds WHERE id=NEW.original)
 BEGIN SELECT RAISE(ABORT,'settled refund cannot be closed'); END;
CREATE TRIGGER pr_late BEFORE INSERT ON pay_receipts
 WHEN EXISTS(SELECT 1 FROM pay_refund_closed WHERE uid=NEW.sender AND nonce=NEW.nonce)
 BEGIN SELECT RAISE(ABORT,'payment operation closed'); END;
CREATE TRIGGER pr_0_update BEFORE UPDATE ON pay_refunds
 BEGIN SELECT RAISE(ABORT,'payment refund evidence retained'); END;
CREATE TRIGGER pr_0_delete BEFORE DELETE ON pay_refunds
 BEGIN SELECT RAISE(ABORT,'payment refund evidence retained'); END;
CREATE TRIGGER pr_1_update BEFORE UPDATE ON pay_refund_closed
 BEGIN SELECT RAISE(ABORT,'payment refund evidence retained'); END;
CREATE TRIGGER pr_1_delete BEFORE DELETE ON pay_refund_closed
 BEGIN SELECT RAISE(ABORT,'payment refund evidence retained'); END;
