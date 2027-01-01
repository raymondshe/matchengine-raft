-- A code requests one exact amount. No wallet posting is made until final authorization.
CREATE TABLE IF NOT EXISTS pay_requests(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, recipient TEXT NOT NULL REFERENCES users,
 asset TEXT NOT NULL CHECK(asset IN ('USDT','BTC','ETH','BNB','SOL')),
 amount INTEGER NOT NULL CHECK(typeof(amount)='integer' AND amount BETWEEN 1 AND 100000000000000000),
 created INTEGER NOT NULL, expires INTEGER NOT NULL CHECK(expires=created+1800),
 cancelled INTEGER, CHECK(cancelled IS NULL OR cancelled>=created)
);
CREATE INDEX IF NOT EXISTS pay_requests_owner ON pay_requests(recipient,seq);
CREATE INDEX IF NOT EXISTS pay_requests_active ON pay_requests(recipient,expires) WHERE cancelled IS NULL;

CREATE TABLE IF NOT EXISTS pay_receipts(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE REFERENCES pay_requests(id),
 sender TEXT NOT NULL REFERENCES users, recipient TEXT NOT NULL REFERENCES users CHECK(sender<>recipient),
 nonce TEXT NOT NULL, fingerprint TEXT NOT NULL CHECK(length(fingerprint)=64),
 challenge TEXT NOT NULL UNIQUE, generation INTEGER NOT NULL CHECK(generation>0),
 factor INTEGER NOT NULL CHECK(factor IN(0,1)), policy_revision INTEGER NOT NULL CHECK(policy_revision>=0),
 debit INTEGER NOT NULL UNIQUE REFERENCES movements(seq), credit INTEGER NOT NULL UNIQUE REFERENCES movements(seq),
 created INTEGER NOT NULL, CHECK(debit<credit), UNIQUE(sender,nonce)
);
CREATE INDEX IF NOT EXISTS pay_sent ON pay_receipts(sender,seq);
CREATE INDEX IF NOT EXISTS pay_received ON pay_receipts(recipient,seq);
CREATE INDEX IF NOT EXISTS pay_legs ON movements(ref,seq) WHERE reason IN ('站内付款','站内收款');

CREATE TRIGGER IF NOT EXISTS pay_request_fixed BEFORE UPDATE ON pay_requests
 WHEN OLD.cancelled IS NOT NULL OR NEW.cancelled IS NULL OR NEW.id<>OLD.id OR NEW.seq<>OLD.seq
 OR NEW.recipient<>OLD.recipient OR NEW.asset<>OLD.asset OR NEW.amount<>OLD.amount OR NEW.expires<>OLD.expires
 OR NEW.created<>OLD.created OR EXISTS(SELECT 1 FROM pay_receipts WHERE id=OLD.id)
 BEGIN SELECT RAISE(ABORT,'immutable payment terms'); END;
CREATE TRIGGER IF NOT EXISTS pay_request_keep BEFORE DELETE ON pay_requests
 BEGIN SELECT RAISE(ABORT,'payment request retained'); END;
CREATE TRIGGER IF NOT EXISTS pay_receipt_fixed BEFORE UPDATE ON pay_receipts
 BEGIN SELECT RAISE(ABORT,'payment proof retained'); END;
CREATE TRIGGER IF NOT EXISTS pay_receipt_keep BEFORE DELETE ON pay_receipts
 BEGIN SELECT RAISE(ABORT,'payment proof retained'); END;
CREATE TRIGGER IF NOT EXISTS pay_cancel_restricted AFTER UPDATE OF frozen,banned ON users
 WHEN NEW.frozen OR NEW.banned BEGIN
 UPDATE email_challenges SET status='used' WHERE email=(
   SELECT email FROM account_devices WHERE uid=NEW.id
 ) AND purpose='wallet_pay' AND status IN ('sending','ready');
 UPDATE pay_requests SET cancelled=MAX(created,unixepoch()) WHERE recipient=NEW.id AND cancelled IS NULL
  AND expires>unixepoch() AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=pay_requests.id);
END;
CREATE TRIGGER IF NOT EXISTS pay_cancel_device AFTER UPDATE OF generation ON account_devices
 WHEN NEW.generation<>OLD.generation BEGIN
 UPDATE pay_requests SET cancelled=MAX(created,unixepoch()) WHERE recipient=NEW.uid AND cancelled IS NULL
  AND expires>unixepoch() AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=pay_requests.id);
END;

-- Both postings, the original challenge, and the active policy must agree at commit.
CREATE TRIGGER IF NOT EXISTS pay_check_receipt BEFORE INSERT ON pay_receipts
 WHEN NOT EXISTS(
  SELECT 1 FROM pay_requests p
  JOIN users a ON a.id=NEW.sender JOIN users b ON b.id=p.recipient
  JOIN account_devices d ON d.uid=a.id AND d.generation=NEW.generation
  JOIN email_challenges e ON e.uid=a.id AND e.id=NEW.challenge AND e.purpose='wallet_pay'
  JOIN movements m ON m.seq=NEW.debit AND m.ref=p.id AND m.uid=a.id
  JOIN movements r ON r.seq=NEW.credit AND r.ref=p.id AND r.uid=b.id
  LEFT JOIN withdrawal_book_settings s ON s.uid=a.id
  WHERE p.id=NEW.id AND p.recipient=NEW.recipient AND p.cancelled IS NULL
    AND NEW.created>=p.created AND NEW.created<p.expires AND e.status='used' AND e.generation=d.generation
    AND e.created<=NEW.created AND NEW.created<e.expires AND e.email=d.email
    AND NEW.factor=EXISTS(SELECT 1 FROM account_authenticators WHERE uid=a.id)
    AND COALESCE(s.revision,0)=NEW.policy_revision AND NOT COALESCE(s.enabled,0) AND COALESCE(s.hold_until,0)<=NEW.created
    AND a.role='customer' AND b.role='customer' AND NOT (a.banned OR a.frozen OR b.banned OR b.frozen)
    AND m.asset=p.asset AND r.asset=p.asset AND m.wallet='funding' AND r.wallet='funding'
    AND m.free_delta=-p.amount AND r.free_delta=p.amount AND m.held_delta=0 AND r.held_delta=0
    AND m.reason='站内付款' AND r.reason='站内收款')
 BEGIN SELECT RAISE(ABORT,'invalid wallet payment'); END;
