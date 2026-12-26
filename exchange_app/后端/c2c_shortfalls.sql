-- A review records actual fiat declarations independently of the USDT principal.
CREATE TABLE IF NOT EXISTS c2c_shortfall_events(
 seq INTEGER PRIMARY KEY,review INTEGER NOT NULL REFERENCES c2c_reviews(seq),revision INTEGER NOT NULL CHECK(revision>0),
 round INTEGER NOT NULL CHECK(round BETWEEN 1 AND revision),order_id TEXT NOT NULL REFERENCES p2p_orders(id),
 actor TEXT NOT NULL REFERENCES users(id),nonce TEXT NOT NULL,channel TEXT NOT NULL CHECK(channel IN('alipay','wechat','bank')),
 action TEXT NOT NULL CHECK(action IN('report','accept','sent','confirm','contest','withdraw','dismiss')),
 amount INTEGER,reference TEXT,happened INTEGER,evidence INTEGER REFERENCES c2c_evidence(seq),reason TEXT,prior_full INTEGER,
 at_ms INTEGER NOT NULL CHECK(at_ms>0), UNIQUE(review,revision), UNIQUE(actor,nonce),
 FOREIGN KEY(actor,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(order_id,prior_full) REFERENCES c2c_incoming(order_id,revision),
 CHECK((action='report')=(round=revision)), CHECK(action='report' OR prior_full IS NULL),
 CHECK((action IN('report','sent','confirm'))=(amount IS NOT NULL)),CHECK(amount IS NULL OR (amount>0 AND amount%1000000=0)),
 CHECK((amount IS NULL)=(reference IS NULL) AND (amount IS NULL)=(happened IS NULL) AND (amount IS NULL)=(evidence IS NULL)),
 CHECK(reference IS NULL OR length(reference) BETWEEN 1 AND 96),
 CHECK((action IN('contest','dismiss','withdraw'))=(reason IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS c2c_shortfall_by_order ON c2c_shortfall_events(order_id,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_shortfall_by_round ON c2c_shortfall_events(review,round,action,revision DESC);
CREATE INDEX IF NOT EXISTS c2c_shortfall_reference ON c2c_shortfall_events(actor,channel,reference) WHERE reference IS NOT NULL;
CREATE INDEX IF NOT EXISTS c2c_shortfall_operations ON c2c_operations(action,uid,nonce) WHERE action GLOB 'short_*';
CREATE VIEW IF NOT EXISTS c2c_shortfall_heads AS SELECT e.* FROM c2c_shortfall_events e WHERE
 NOT EXISTS(SELECT 1 FROM c2c_shortfall_events n WHERE n.review=e.review AND n.revision>e.revision);
CREATE VIEW IF NOT EXISTS c2c_shortfall_credits AS SELECT e.* FROM c2c_shortfall_events e WHERE e.action IN ('report','confirm')
 AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_events n WHERE n.review=e.review AND n.round=e.round AND n.action IN('dismiss','withdraw'));
CREATE TABLE IF NOT EXISTS c2c_shortfall_closures(
 review INTEGER PRIMARY KEY,revision INTEGER NOT NULL,actor TEXT NOT NULL REFERENCES users(id),result TEXT NOT NULL,
 FOREIGN KEY(review,revision) REFERENCES c2c_shortfall_events(review,revision)
);
CREATE TABLE IF NOT EXISTS c2c_shortfall_claims(
 claim TEXT PRIMARY KEY REFERENCES merchant_claims(id),review INTEGER NOT NULL,revision INTEGER NOT NULL,
 FOREIGN KEY(review,revision) REFERENCES c2c_shortfall_events(review,revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_shortfall_releases(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id),review INTEGER NOT NULL,revision INTEGER NOT NULL,
 challenge TEXT NOT NULL UNIQUE,
 FOREIGN KEY(review,revision) REFERENCES c2c_shortfall_events(review,revision)
) WITHOUT ROWID;
-- A returned transfer can be based on two independently recorded credits. Store this
-- before the refund in the same transaction so older workers cannot silently opt in.
CREATE VIEW IF NOT EXISTS c2c_shortfall_pairs AS
 SELECT h.order_id,h.review,h.revision,i.amount original,h.amount supplement,i.reference original_ref,h.reference supplement_ref,
   max(i.happened,h.happened) received,i.evidence first_image,h.evidence last_image
 FROM c2c_shortfall_heads h JOIN c2c_shortfall_events i ON i.review=h.review AND i.revision=h.round WHERE h.action='confirm';
CREATE TABLE IF NOT EXISTS c2c_shortfall_refund_sources(
 review INTEGER NOT NULL,revision INTEGER NOT NULL,source_review INTEGER NOT NULL,source_revision INTEGER NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN('combined','additional')),PRIMARY KEY(review,revision),
 FOREIGN KEY(review,revision) REFERENCES c2c_fiat_refunds(review,revision) DEFERRABLE INITIALLY DEFERRED,
 FOREIGN KEY(source_review,source_revision) REFERENCES c2c_shortfall_events(review,revision)
) WITHOUT ROWID;
DROP TRIGGER IF EXISTS c2c_shortfall_source_insert;
CREATE TRIGGER c2c_shortfall_source_insert BEFORE INSERT ON c2c_shortfall_refund_sources WHEN
 EXISTS(SELECT 1 FROM c2c_shortfall_refund_sources s WHERE s.review=NEW.review AND s.revision=NEW.revision)
 OR NOT EXISTS(SELECT 1 FROM c2c_shortfall_pairs p JOIN c2c_reviews r ON r.order_id=p.order_id JOIN p2p_orders o ON o.id=p.order_id
   WHERE r.seq=NEW.review AND r.state='open' AND p.review=NEW.source_review AND p.revision=NEW.source_revision
   AND ((NEW.kind='combined' AND r.phase='escrow' AND o.state='disputed') OR (NEW.kind='additional' AND r.phase='after_sale' AND (o.state='filled' OR o.state='refunded' AND EXISTS(
     SELECT 1 FROM c2c_shortfall_refund_sources z JOIN c2c_fiat_refunds f ON f.review=z.review AND f.revision=z.revision
     WHERE z.source_review=p.review AND z.source_revision=p.revision AND z.kind='combined' AND f.state='applied')))))
 BEGIN SELECT RAISE(ABORT,'refund evidence or review changed'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_source_fixed BEFORE UPDATE ON c2c_shortfall_refund_sources BEGIN SELECT RAISE(ABORT,'immutable refund source'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_source_keep BEFORE DELETE ON c2c_shortfall_refund_sources BEGIN SELECT RAISE(ABORT,'retained refund source'); END;
-- Release mail records can age out. The command and its binding to the final fiat evidence are permanent.
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_event_insert BEFORE INSERT ON c2c_shortfall_events WHEN
 NEW.revision<>1+coalesce((SELECT max(revision) FROM c2c_shortfall_events WHERE review=NEW.review),0)
 OR EXISTS(SELECT 1 FROM c2c_shortfall_events WHERE seq=NEW.seq)
 OR NOT EXISTS(SELECT 1 FROM c2c_reviews r WHERE r.seq=NEW.review AND r.order_id=NEW.order_id AND r.state='open')
 OR (NEW.action<>'report' AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_events r WHERE r.review=NEW.review AND r.revision=NEW.round AND r.action='report'))
 OR EXISTS(SELECT 1 FROM c2c_shortfall_events WHERE actor=NEW.actor AND nonce=NEW.nonce)
 BEGIN SELECT RAISE(ABORT,'shortfall revision or order changed'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_incoming_guard BEFORE INSERT ON c2c_incoming WHEN
 EXISTS(SELECT 1 FROM c2c_shortfall_credits e WHERE e.actor=NEW.seller AND e.channel=NEW.channel AND e.reference=NEW.reference)
 OR EXISTS(SELECT 1 FROM c2c_shortfall_heads h WHERE h.order_id=NEW.order_id AND h.action NOT IN('dismiss','withdraw'))
 BEGIN SELECT RAISE(ABORT,'incoming payment is under shortfall review'); END;
DROP TRIGGER IF EXISTS c2c_shortfall_refund_guard;
CREATE TRIGGER c2c_shortfall_refund_guard BEFORE INSERT ON c2c_fiat_refunds WHEN
 EXISTS(SELECT 1 FROM c2c_shortfall_credits e WHERE e.actor=NEW.seller AND e.channel=NEW.channel
   AND (e.reference=NEW.sent_ref OR (e.reference=NEW.paid_ref AND e.order_id<>NEW.order_id)))
 OR EXISTS(SELECT 1 FROM c2c_shortfall_heads h JOIN c2c_shortfall_events i ON i.review=h.review AND i.revision=h.round
   WHERE h.order_id=NEW.order_id AND h.action NOT IN('withdraw','dismiss','confirm')
   AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_closures c JOIN c2c_fiat_refunds f ON f.review=c.review
     WHERE c.review=h.review AND c.result='resolve_refund' AND f.state='applied' AND f.paid_ref=i.reference AND f.amount=i.amount)
   AND
   (NEW.review<>h.review OR NEW.purpose<>'full' OR NEW.paid_ref<>i.reference OR NEW.paid_amount<>i.amount OR NEW.amount<>i.amount OR NEW.sent_at<i.happened
    OR EXISTS(SELECT 1 FROM c2c_shortfall_events e WHERE e.review=h.review AND e.round=h.round AND e.action='sent')))
 OR EXISTS(SELECT 1 FROM c2c_shortfall_pairs p WHERE p.order_id=NEW.order_id AND NOT EXISTS(
   SELECT 1 FROM c2c_shortfall_refund_sources s WHERE s.review=NEW.review AND s.revision=NEW.revision
   AND s.source_review=p.review AND s.source_revision=p.revision AND NEW.purpose='full' AND NEW.amount=NEW.paid_amount AND NEW.sent_at>=p.received
   AND (s.kind='combined' AND NEW.paid_ref=p.original_ref AND NEW.amount=p.original+p.supplement
     OR s.kind='additional' AND NEW.paid_ref NOT IN(p.original_ref,p.supplement_ref))))
 BEGIN SELECT RAISE(ABORT,'refund conflicts with shortfall evidence'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_confirmed_escrow BEFORE UPDATE OF state ON p2p_orders WHEN OLD.state='disputed' AND NEW.state='refunded'
 AND EXISTS(SELECT 1 FROM c2c_shortfall_pairs p WHERE p.order_id=NEW.id AND NOT EXISTS(
   SELECT 1 FROM c2c_shortfall_refund_sources s JOIN c2c_fiat_refunds f ON f.review=s.review AND f.revision=s.revision
   JOIN c2c_reviews r ON r.seq=s.review WHERE s.source_review=p.review AND s.source_revision=p.revision AND s.kind='combined'
   AND f.state='confirmed' AND r.phase='escrow' AND r.state='open'))
 BEGIN SELECT RAISE(ABORT,'both verified credits must be returned before refunding escrow'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_close_guard BEFORE UPDATE OF state ON c2c_reviews WHEN
 OLD.state='open' AND NEW.state='closed' AND EXISTS(SELECT 1 FROM c2c_shortfall_heads h WHERE h.review=OLD.seq AND NOT EXISTS(
  SELECT 1 FROM c2c_shortfall_closures p WHERE p.review=h.review AND p.revision=h.revision AND p.result=NEW.result AND p.actor=NEW.closed_by))
 BEGIN SELECT RAISE(ABORT,'review the current shortfall before closing'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_escrow_guard BEFORE UPDATE OF state ON p2p_orders WHEN OLD.state='disputed' AND NEW.state<>OLD.state AND
 EXISTS(SELECT 1 FROM c2c_reviews r JOIN c2c_shortfall_heads h ON h.review=r.seq WHERE r.order_id=NEW.id AND r.phase='escrow' AND r.state='open'
  AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_closures p WHERE p.review=r.seq AND p.revision=h.revision AND p.result=CASE NEW.state
   WHEN 'filled' THEN 'resolve_release' WHEN 'refunded' THEN 'resolve_refund' WHEN 'paid' THEN 'appeal_withdrawn' END))
 BEGIN SELECT RAISE(ABORT,'shortfall escrow resolution requires current evidence'); END;
CREATE VIEW IF NOT EXISTS c2c_shortfall_release_terms AS
 SELECT h.order_id,h.review,h.revision,orig.amount original_amount,h.amount supplement FROM c2c_shortfall_heads h
 JOIN c2c_shortfall_events orig ON orig.review=h.review AND orig.revision=h.round
 JOIN c2c_shortfall_closures p ON p.review=h.review AND p.revision=h.revision
 WHERE h.action='confirm' AND p.result='appeal_withdrawn';
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_release_guard BEFORE UPDATE OF state ON p2p_orders WHEN OLD.state='paid' AND NEW.state='filled' AND
 EXISTS(SELECT 1 FROM c2c_shortfall_release_terms t WHERE t.order_id=NEW.id AND NOT EXISTS(
 SELECT 1 FROM c2c_shortfall_releases p WHERE p.order_id=t.order_id AND p.review=t.review AND p.revision=t.revision))
 BEGIN SELECT RAISE(ABORT,'release requires authorization for both fiat receipts'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_event_fixed BEFORE UPDATE ON c2c_shortfall_events BEGIN SELECT RAISE(ABORT,'immutable shortfall evidence'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_event_keep BEFORE DELETE ON c2c_shortfall_events BEGIN SELECT RAISE(ABORT,'retained shortfall evidence'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_closures_once BEFORE INSERT ON c2c_shortfall_closures WHEN EXISTS(SELECT 1 FROM c2c_shortfall_closures WHERE review=NEW.review) BEGIN SELECT RAISE(ABORT,'duplicate shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_closures_fixed BEFORE UPDATE ON c2c_shortfall_closures BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_closures_keep BEFORE DELETE ON c2c_shortfall_closures BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_claims_once BEFORE INSERT ON c2c_shortfall_claims WHEN EXISTS(SELECT 1 FROM c2c_shortfall_claims WHERE claim=NEW.claim) BEGIN SELECT RAISE(ABORT,'duplicate shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_claims_fixed BEFORE UPDATE ON c2c_shortfall_claims BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_claims_keep BEFORE DELETE ON c2c_shortfall_claims BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_releases_once BEFORE INSERT ON c2c_shortfall_releases WHEN EXISTS(SELECT 1 FROM c2c_shortfall_releases WHERE order_id=NEW.order_id) BEGIN SELECT RAISE(ABORT,'duplicate shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_releases_fixed BEFORE UPDATE ON c2c_shortfall_releases BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
CREATE TRIGGER IF NOT EXISTS c2c_shortfall_releases_keep BEFORE DELETE ON c2c_shortfall_releases BEGIN SELECT RAISE(ABORT,'immutable shortfall decision'); END;
