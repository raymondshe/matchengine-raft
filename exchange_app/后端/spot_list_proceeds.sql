-- Only working BUY orders whose owner selected OPO/OPOCO acquire a proceeds account.
CREATE TABLE IF NOT EXISTS spot_list_proceeds(
 working_id TEXT PRIMARY KEY REFERENCES spot_order_lists(working_id),
 secured INTEGER NOT NULL DEFAULT 0 CHECK(typeof(secured)='integer' AND secured>=0),
 income_fees INTEGER NOT NULL DEFAULT 0 CHECK(typeof(income_fees)='integer' AND income_fees>=0),
 distributed INTEGER NOT NULL DEFAULT 0 CHECK(distributed IN(0,1)),
 release_move INTEGER UNIQUE REFERENCES movements(seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_proceeds_fills(
 fill INTEGER PRIMARY KEY REFERENCES spot_deliveries(fill_seq),
 working_id TEXT NOT NULL REFERENCES spot_list_proceeds(working_id),
 locked INTEGER NOT NULL CHECK(locked>=0), income_fee INTEGER NOT NULL CHECK(income_fee>=0),
 movement INTEGER UNIQUE REFERENCES movements(seq)
);
CREATE INDEX IF NOT EXISTS spot_proceeds_order ON spot_proceeds_fills(working_id,fill);
CREATE INDEX IF NOT EXISTS spot_proceeds_journal ON movements(reason,seq)
 WHERE reason IN('组合委托锁定成交所得','组合委托结转成交所得');
-- An older writer may complete a partial fill only if it also committed its allocation.
CREATE TABLE IF NOT EXISTS spot_proceeds_due(
 fill INTEGER PRIMARY KEY REFERENCES spot_proceeds_fills(fill) DEFERRABLE INITIALLY DEFERRED
);
CREATE VIEW IF NOT EXISTS spot_proceeds_entitlements AS
 SELECT f.seq fill,f.buy working_id,l.owner,l.symbol,d.journal,f.quantity,
 CASE WHEN l.symbol='BNB' OR m.free_after-m.free_delta<COALESCE(x.paid,0)
      THEN COALESCE(x.paid,0) ELSE 0 END income_fee
 FROM spot_list_proceeds h JOIN spot_order_lists l USING(working_id)
 JOIN fills f ON f.buy=h.working_id JOIN spot_deliveries d ON d.fill_seq=f.seq
 JOIN movements m ON m.seq=d.buy_coin LEFT JOIN trade_fill_fees x ON x.order_id=f.buy AND x.fill_seq=f.seq;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_delivery AFTER INSERT ON spot_deliveries
WHEN EXISTS(SELECT 1 FROM fills f JOIN spot_list_proceeds h ON h.working_id=f.buy WHERE f.seq=NEW.fill_seq)
BEGIN
 INSERT INTO spot_proceeds_due VALUES(NEW.fill_seq);
 INSERT INTO spot_proceeds_fills(fill,working_id,locked,income_fee)
 SELECT fill,working_id,quantity-income_fee,income_fee FROM spot_proceeds_entitlements e WHERE fill=NEW.fill_seq
 AND NOT EXISTS(SELECT 1 FROM trade_order_fees x WHERE x.order_id=e.working_id);
END;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_fee AFTER INSERT ON trade_fill_fees
WHEN EXISTS(SELECT 1 FROM spot_list_proceeds WHERE working_id=NEW.order_id)
BEGIN
 INSERT INTO spot_proceeds_fills(fill,working_id,locked,income_fee)
 SELECT fill,working_id,quantity-income_fee,income_fee FROM spot_proceeds_entitlements
 WHERE fill=NEW.fill_seq AND working_id=NEW.order_id;
END;

-- Both postings use the same checked wallet and append-only journal as ordinary settlement.
CREATE VIEW IF NOT EXISTS spot_proceeds_move(working_id,fill,delta) AS SELECT NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_post INSTEAD OF INSERT ON spot_proceeds_move
WHEN NEW.delta<>0 BEGIN
 UPDATE wallets SET free=free-NEW.delta,held=held+NEW.delta
 WHERE (uid,wallet,asset)=(SELECT owner,wallet,symbol FROM spot_order_lists WHERE working_id=NEW.working_id)
 AND free>=NEW.delta AND held>=-NEW.delta;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'spot order list proceeds unavailable') END;
 INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
 SELECT COALESCE(d.journal,NEW.working_id),w.uid,w.wallet,w.asset,-NEW.delta,NEW.delta,w.free,w.held,
  CASE WHEN NEW.fill IS NULL THEN '组合委托结转成交所得' ELSE '组合委托锁定成交所得' END,unixepoch()
 FROM spot_order_lists l JOIN wallets w ON (w.uid,w.wallet,w.asset)=(l.owner,l.wallet,l.symbol)
 LEFT JOIN spot_deliveries d ON d.fill_seq=NEW.fill WHERE l.working_id=NEW.working_id;
 UPDATE spot_proceeds_fills SET movement=last_insert_rowid() WHERE fill=NEW.fill;
 UPDATE spot_list_proceeds SET release_move=last_insert_rowid() WHERE working_id=NEW.working_id AND NEW.fill IS NULL;
END;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_capture AFTER INSERT ON spot_proceeds_fills BEGIN
 UPDATE spot_list_proceeds SET secured=secured+NEW.locked,income_fees=income_fees+NEW.income_fee
 WHERE working_id=NEW.working_id AND distributed=0;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'spot order list already distributed') END;
 INSERT INTO spot_proceeds_move VALUES(NEW.working_id,NEW.fill,NEW.locked);
END;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_distribute AFTER UPDATE OF distributed ON spot_list_proceeds
WHEN OLD.distributed=0 AND NEW.distributed=1 BEGIN
 INSERT INTO spot_proceeds_move VALUES(NEW.working_id,NULL,-NEW.secured);
END;
-- This path includes ordinary, bulk, risk and staff cancellations, IOC/FOK and STP.
CREATE TRIGGER IF NOT EXISTS spot_proceeds_cancel AFTER UPDATE OF state ON spot_order_lists
WHEN OLD.state='waiting' AND NEW.state='cancelled' BEGIN
 UPDATE spot_list_proceeds SET distributed=1 WHERE working_id=NEW.working_id AND distributed=0;
END;
CREATE TRIGGER IF NOT EXISTS spot_proceeds_require_distribution BEFORE UPDATE OF state ON spot_order_lists
WHEN NEW.state IN('activated','rejected') AND EXISTS(
 SELECT 1 FROM spot_list_proceeds WHERE working_id=NEW.working_id AND distributed=0)
BEGIN SELECT RAISE(ABORT,'working proceeds must be distributed by an OPO-capable matcher'); END;

-- A batch that returns an additional asset must include that asset in its immutable receipt.
CREATE TABLE IF NOT EXISTS spot_proceeds_cancel_reports(
 batch INTEGER PRIMARY KEY REFERENCES order_cancel_batches(seq)
);
CREATE TABLE IF NOT EXISTS spot_proceeds_cancel_due(
 batch INTEGER PRIMARY KEY REFERENCES spot_proceeds_cancel_reports(batch) DEFERRABLE INITIALLY DEFERRED
);
CREATE TRIGGER IF NOT EXISTS spot_proceeds_batch_item AFTER INSERT ON order_cancel_items
WHEN NEW.kind='order' AND EXISTS(SELECT 1 FROM spot_list_proceeds
 WHERE working_id=NEW.subject AND distributed=0 AND secured>0)
BEGIN INSERT OR IGNORE INTO spot_proceeds_cancel_due VALUES(NEW.batch); END;
