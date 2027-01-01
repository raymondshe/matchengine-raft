CREATE TABLE IF NOT EXISTS c2c_cancellations(
 seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL REFERENCES p2p_orders(id),
 buyer TEXT NOT NULL REFERENCES users(id), seller TEXT NOT NULL REFERENCES users(id), taker_buyer INTEGER NOT NULL,
 reason TEXT NOT NULL CHECK(reason IN ('buyer_changed','buyer_payment','buyer_cancel','seller_requested','seller_details','seller_silent','unpaid_expiry')),
 state TEXT NOT NULL CHECK(state IN ('waiting','direct','accepted','automatic','unanswered','withdrawn','paid','review','expired')),
 opened_ms INTEGER NOT NULL, due_ms INTEGER, ended_ms INTEGER, actor TEXT REFERENCES users(id), chat_seq INTEGER REFERENCES c2c_messages(seq),
 bucket TEXT GENERATED ALWAYS AS (CASE WHEN taker_buyer=1 THEN CASE
  WHEN state IN ('direct','expired') THEN 'buyer' WHEN state IN ('accepted','automatic','unanswered') THEN 'seller' END END) VIRTUAL,
 CHECK((state='waiting')=(ended_ms IS NULL)), CHECK(state<>'waiting' OR due_ms IS NOT NULL),
 CHECK((state='unanswered')=(chat_seq IS NOT NULL))
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_cancel_waiting ON c2c_cancellations(order_id) WHERE state='waiting';
CREATE UNIQUE INDEX IF NOT EXISTS c2c_cancel_final ON c2c_cancellations(order_id) WHERE state IN ('direct','accepted','automatic','unanswered','expired');
CREATE INDEX IF NOT EXISTS c2c_cancel_history ON c2c_cancellations(order_id,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_cancel_inbox ON c2c_cancellations(seller,seq DESC) WHERE state='waiting';
CREATE INDEX IF NOT EXISTS c2c_cancel_day ON c2c_cancellations(buyer,bucket,ended_ms) WHERE bucket IS NOT NULL;
CREATE INDEX IF NOT EXISTS c2c_chat_response ON c2c_messages(order_id,sender,seq);

CREATE TABLE IF NOT EXISTS c2c_cancel_notices(
 seq INTEGER PRIMARY KEY,request INTEGER NOT NULL REFERENCES c2c_cancellations(seq),recipient TEXT NOT NULL REFERENCES users(id),
 event TEXT NOT NULL CHECK(event IN ('confirm','accepted','automatic','withdrawn')),
 mail_id TEXT NOT NULL UNIQUE DEFAULT(lower(hex(randomblob(16)))),
 state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN ('queued','sending','sent','obsolete','unbound')),
 ready_ms INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,lease TEXT,delivered_ms INTEGER,transport TEXT,
 UNIQUE(request,recipient,event)
);
CREATE INDEX IF NOT EXISTS c2c_cancel_mail_due ON c2c_cancel_notices(ready_ms,seq) WHERE state IN ('queued','sending');
CREATE TRIGGER IF NOT EXISTS c2c_cancel_mail_request AFTER INSERT ON c2c_cancellations WHEN NEW.state='waiting' BEGIN
 INSERT INTO c2c_cancel_notices(request,recipient,event,ready_ms) VALUES(NEW.seq,NEW.seller,'confirm',NEW.opened_ms);
END;
CREATE TRIGGER IF NOT EXISTS c2c_cancel_mail_outcome AFTER UPDATE OF state ON c2c_cancellations
 WHEN OLD.state='waiting' AND NEW.state<>'waiting' BEGIN
 UPDATE c2c_cancel_notices SET state='obsolete' WHERE request=NEW.seq AND event='confirm' AND state IN ('queued','sending');
 INSERT INTO c2c_cancel_notices(request,recipient,event,ready_ms)
 SELECT NEW.seq,NEW.buyer,NEW.state,NEW.ended_ms WHERE NEW.state IN ('accepted','automatic');
 INSERT INTO c2c_cancel_notices(request,recipient,event,ready_ms)
 SELECT NEW.seq,NEW.seller,NEW.state,NEW.ended_ms WHERE NEW.state IN ('withdrawn','automatic');
END;

-- Queue the original payment deadline or the pending seller response deadline.
-- Updates use the same transaction as payment, account restriction or cancellation.
CREATE TABLE IF NOT EXISTS c2c_pending_deadlines(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) ON DELETE CASCADE, due_ms INTEGER NOT NULL, retry_ms INTEGER NOT NULL DEFAULT 0, taker TEXT REFERENCES users(id),bucket TEXT NOT NULL DEFAULT 'buyer' CHECK(bucket IN ('buyer','seller'))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_next_deadline ON c2c_pending_deadlines(MAX(due_ms,retry_ms),order_id);
CREATE INDEX IF NOT EXISTS c2c_due_quota ON c2c_pending_deadlines(taker,bucket,due_ms) WHERE taker IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS c2c_due_new AFTER INSERT ON p2p_orders WHEN NEW.state='pending' BEGIN
 INSERT INTO c2c_pending_deadlines(order_id,due_ms,taker)
 SELECT NEW.id,NEW.deadline*1000,CASE WHEN a.owner<>NEW.buyer THEN NEW.buyer END FROM ads a WHERE a.id=NEW.ad;
END;
CREATE TRIGGER IF NOT EXISTS c2c_due_order AFTER UPDATE OF state,deadline ON p2p_orders
WHEN OLD.state IS NOT NEW.state OR OLD.deadline IS NOT NEW.deadline BEGIN
 UPDATE c2c_cancellations SET state=CASE NEW.state WHEN 'paid' THEN 'paid' ELSE 'review' END,
   ended_ms=CAST(unixepoch('subsec')*1000 AS INTEGER),actor=CASE WHEN NEW.state='paid' THEN NEW.buyer END
 WHERE order_id=NEW.id AND state='waiting' AND NEW.state IN ('paid','disputed');
 DELETE FROM c2c_pending_deadlines WHERE order_id=NEW.id AND NEW.state<>'pending';
 INSERT INTO c2c_pending_deadlines(order_id,due_ms,taker,bucket)
 SELECT NEW.id,COALESCE(r.due_ms,NEW.deadline*1000),CASE WHEN a.owner<>NEW.buyer THEN NEW.buyer END,
 CASE WHEN r.seq IS NULL THEN 'buyer' ELSE 'seller' END FROM ads a LEFT JOIN c2c_cancellations r ON r.order_id=NEW.id AND r.state='waiting'
 WHERE a.id=NEW.ad AND NEW.state='pending' ON CONFLICT(order_id) DO UPDATE SET due_ms=excluded.due_ms,bucket=excluded.bucket,retry_ms=0;
END;
CREATE TRIGGER IF NOT EXISTS c2c_due_request AFTER INSERT ON c2c_cancellations WHEN NEW.state='waiting' BEGIN
 UPDATE c2c_pending_deadlines SET bucket='seller',retry_ms=0,due_ms=NEW.due_ms WHERE order_id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS c2c_due_changed AFTER UPDATE OF state,due_ms ON c2c_cancellations WHEN OLD.state='waiting' BEGIN
 UPDATE c2c_pending_deadlines SET bucket=CASE WHEN NEW.state='waiting' THEN 'seller' ELSE 'buyer' END,retry_ms=0,due_ms=CASE WHEN NEW.state='waiting' THEN NEW.due_ms
   ELSE (SELECT deadline*1000 FROM p2p_orders WHERE id=NEW.order_id) END WHERE order_id=NEW.order_id;
END;
