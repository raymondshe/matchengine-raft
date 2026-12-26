-- Trades and money movements already have durable account-scoped sequences.
-- Only order transitions need a small replay window. SQLite serializes writers,
-- so the per-owner sequence and its ring advance in the order transactions commit.
CREATE INDEX IF NOT EXISTS account_ticks_owner_sequence ON account_ticks(uid,seq DESC,side);
CREATE INDEX IF NOT EXISTS account_ticks_owner_date ON account_ticks(uid,created,seq,side);
CREATE INDEX IF NOT EXISTS orders_owner_date ON orders(uid,created,seq);
CREATE TABLE IF NOT EXISTS account_order_events(
 uid TEXT NOT NULL, revision INTEGER NOT NULL CHECK(typeof(revision)='integer' AND revision>0),
 order_seq INTEGER NOT NULL, state TEXT NOT NULL, quantity INTEGER NOT NULL,
 remaining INTEGER NOT NULL, prevented INTEGER NOT NULL, price INTEGER NOT NULL,
 PRIMARY KEY(uid,revision)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS account_order_event_input(uid,order_seq,state,quantity,remaining,prevented,price)
 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS account_order_event_append INSTEAD OF INSERT ON account_order_event_input BEGIN
 INSERT INTO account_order_events
 SELECT NEW.uid,COALESCE(MAX(revision),0)+1,NEW.order_seq,NEW.state,NEW.quantity,NEW.remaining,NEW.prevented,NEW.price
 FROM account_order_events WHERE uid=NEW.uid;
END;
CREATE TRIGGER IF NOT EXISTS account_order_event_prune AFTER INSERT ON account_order_events
 WHEN NEW.revision>256 BEGIN
 DELETE FROM account_order_events WHERE uid=NEW.uid AND revision=NEW.revision-256;
END;
CREATE TRIGGER IF NOT EXISTS account_order_event_open AFTER INSERT ON orders BEGIN
 INSERT INTO account_order_event_input VALUES(NEW.uid,NEW.seq,NEW.state,NEW.quantity,NEW.remaining,NEW.stp_prevented,NEW.price);
END;
CREATE TRIGGER IF NOT EXISTS account_order_event_change AFTER UPDATE ON orders
 WHEN (OLD.uid,OLD.wallet,OLD.symbol,OLD.side,OLD.state,OLD.quantity,OLD.remaining,OLD.stp_prevented,OLD.price,OLD.amend_seq,OLD.reserve,OLD.borrow_reserve)
   <> (NEW.uid,NEW.wallet,NEW.symbol,NEW.side,NEW.state,NEW.quantity,NEW.remaining,NEW.stp_prevented,NEW.price,NEW.amend_seq,NEW.reserve,NEW.borrow_reserve) BEGIN
 INSERT INTO account_order_event_input VALUES(NEW.uid,NEW.seq,NEW.state,NEW.quantity,NEW.remaining,NEW.stp_prevented,NEW.price);
END;

-- A historical repair may remove an order or transfer its ownership. Advancing
-- the former owner's cursor forces a fresh snapshot without revealing the new owner.
CREATE TRIGGER IF NOT EXISTS account_order_event_moved AFTER UPDATE OF uid ON orders WHEN OLD.uid<>NEW.uid BEGIN
 INSERT INTO account_order_event_input VALUES(OLD.uid,OLD.seq,OLD.state,OLD.quantity,OLD.remaining,OLD.stp_prevented,OLD.price);
END;
CREATE TRIGGER IF NOT EXISTS account_order_event_removed AFTER DELETE ON orders BEGIN
 INSERT INTO account_order_event_input VALUES(OLD.uid,OLD.seq,OLD.state,OLD.quantity,OLD.remaining,OLD.stp_prevented,OLD.price);
END;

CREATE VIEW IF NOT EXISTS account_order_details AS
SELECT o.*, CAST(o.seq AS TEXT) AS stream_seq, m.mode AS price_match, CAST(o.amend_seq AS TEXT) AS edit_revision,
 CASE WHEN o.state='open' AND o.venue='spot' THEN COALESCE(
   (SELECT p.id FROM spot_plans p WHERE p.maker_id=o.id AND p.state='armed'),
   (SELECT p.id FROM spot_plans p WHERE p.child_id=o.id AND p.state='working')
 ) END AS condition_id,
 CASE WHEN o.state='open' AND o.venue='spot' THEN (
   SELECT l.working_id FROM spot_order_lists l WHERE l.working_id=o.id AND l.state='waiting'
 ) END AS order_list_id
FROM deadline_orders o
LEFT JOIN order_price_matches m ON m.order_id=o.id AND m.revision=o.amend_seq;
