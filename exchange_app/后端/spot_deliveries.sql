CREATE TABLE IF NOT EXISTS spot_delivery_epoch(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), after_fill INTEGER NOT NULL,
 after_movement INTEGER NOT NULL, after_loan INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS spot_deliveries(
 fill_seq INTEGER PRIMARY KEY REFERENCES fills(seq), journal TEXT NOT NULL UNIQUE,
 buy_cash INTEGER NOT NULL REFERENCES movements(seq), buy_coin INTEGER NOT NULL REFERENCES movements(seq),
 sell_coin INTEGER NOT NULL REFERENCES movements(seq), sell_cash INTEGER NOT NULL REFERENCES movements(seq)
);
CREATE TABLE IF NOT EXISTS spot_delivery_repayments(
 event INTEGER PRIMARY KEY REFERENCES margin_loan_events(seq),
 fill_seq INTEGER NOT NULL REFERENCES spot_deliveries(fill_seq),
 movement INTEGER NOT NULL UNIQUE REFERENCES movements(seq)
);
CREATE INDEX IF NOT EXISTS spot_delivery_loan_fill ON spot_delivery_repayments(fill_seq,event);
CREATE INDEX IF NOT EXISTS spot_delivery_journal ON movements(ref,reason)
 WHERE reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账');

-- SQLite serializes writers. The buyer's debit opens one matching operation and its
-- fill must consume the same journal before COMMIT, including when an older worker writes.
CREATE TABLE IF NOT EXISTS spot_delivery_pending(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), first_move INTEGER NOT NULL REFERENCES movements(seq),
 journal TEXT NOT NULL REFERENCES spot_deliveries(journal) DEFERRABLE INITIALLY DEFERRED,
 after_loan INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS spot_delivery_begin AFTER INSERT ON movements WHEN NEW.reason='买入成交扣款' BEGIN
 INSERT INTO spot_delivery_pending VALUES(1,NEW.seq,NEW.ref,(SELECT coalesce(max(seq),0) FROM margin_loan_events));
END;

-- Older fee receipts carry the matching journal for each charged side. Require the
-- exact order suffix and agreement between both sides before using that evidence.
CREATE VIEW IF NOT EXISTS spot_delivery_legacy_journals AS
 SELECT x.fill_seq,min(substr(x.journal,1,length(x.journal)-length(o.side)-1)) journal
 FROM trade_fill_fees x CROSS JOIN fills f ON f.seq=x.fill_seq CROSS JOIN orders o ON o.id=x.order_id
 WHERE f.venue='spot' AND x.fill_seq<=(SELECT after_fill FROM spot_delivery_epoch WHERE singleton=1)
 GROUP BY x.fill_seq HAVING min(x.venue=f.venue AND x.symbol=f.symbol AND
   x.order_id=CASE o.side WHEN 'buy' THEN f.buy WHEN 'sell' THEN f.sell END AND
   substr(x.journal,-length(o.side)-1)='/'||o.side AND length(x.journal)>length(o.side)+1)=1
 AND count(DISTINCT substr(x.journal,1,length(x.journal)-length(o.side)-1))=1;
CREATE VIEW IF NOT EXISTS spot_delivery_legacy AS
 SELECT j.fill_seq,j.journal,max(CASE m.reason WHEN '买入成交扣款' THEN m.seq END) buy_cash,
 max(CASE m.reason WHEN '买入成交交割' THEN m.seq END) buy_coin,
 max(CASE m.reason WHEN '卖出成交交割' THEN m.seq END) sell_coin,
 max(CASE m.reason WHEN '卖出成交到账' THEN m.seq END) sell_cash
 FROM spot_delivery_legacy_journals j CROSS JOIN movements m WHERE m.ref=j.journal
 AND m.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 AND NOT EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.journal IN(j.journal||'/buy',j.journal||'/sell') AND x.fill_seq<>j.fill_seq)
 GROUP BY j.fill_seq HAVING count(*)=4;

CREATE TRIGGER IF NOT EXISTS spot_delivery_verify AFTER INSERT ON spot_deliveries
 WHEN NOT EXISTS(SELECT 1 FROM spot_delivery_verified WHERE fill_seq=NEW.fill_seq)
 BEGIN SELECT RAISE(ABORT,'spot trade does not balance against both delivery legs'); END;

CREATE VIEW IF NOT EXISTS spot_delivery_valid_repayments AS
 SELECT d.event FROM spot_delivery_repayments d JOIN margin_loan_events e ON e.seq=d.event
 JOIN fills f ON f.seq=d.fill_seq JOIN orders o ON o.id=e.order_id JOIN movements m ON m.seq=d.movement
 WHERE f.venue='spot' AND o.id IN(f.buy,f.sell) AND o.uid=e.uid AND o.symbol=f.symbol
 AND o.wallet='margin:'||f.symbol AND e.symbol=f.symbol AND e.action='repay'
 AND e.amount>0 AND e.principal_part>=0 AND e.interest_part>=0 AND e.principal_part=e.amount-e.interest_part
 AND ((e.source='fill' AND e.asset=CASE o.side WHEN 'buy' THEN f.symbol ELSE 'USDT' END)
   OR (e.source='price_improvement' AND e.asset=CASE o.side WHEN 'buy' THEN 'USDT' ELSE f.symbol END))
 AND m.ref=e.reference AND m.uid=o.uid AND m.wallet=o.wallet AND m.asset=e.asset
 AND m.reason='逐仓还款' AND m.free_delta=-e.amount AND m.held_delta=0
 AND (SELECT count(*) FROM movements p WHERE p.ref=e.reference AND p.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息'))=2
 AND EXISTS(SELECT 1 FROM movements p WHERE p.ref=e.reference AND p.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息')
    AND p.reason='收回本息' AND p.uid='@reserve' AND p.wallet='lending' AND p.asset=e.asset AND p.free_delta=e.amount AND p.held_delta=0);
CREATE TRIGGER IF NOT EXISTS spot_delivery_verify_loan AFTER INSERT ON spot_delivery_repayments
 WHEN NOT EXISTS(SELECT 1 FROM spot_delivery_valid_repayments WHERE event=NEW.event)
 BEGIN SELECT RAISE(ABORT,'spot trade loan posting does not match the repaid side'); END;

CREATE TRIGGER IF NOT EXISTS spot_delivery_match AFTER INSERT ON fills
 WHEN NEW.venue='spot' AND EXISTS(SELECT 1 FROM spot_delivery_pending) BEGIN
 INSERT INTO spot_deliveries(fill_seq,journal,buy_cash,buy_coin,sell_coin,sell_cash)
 SELECT NEW.seq,p.journal,p.first_move,
   max(CASE m.reason WHEN '买入成交交割' THEN m.seq END),
   max(CASE m.reason WHEN '卖出成交交割' THEN m.seq END),
   max(CASE m.reason WHEN '卖出成交到账' THEN m.seq END)
 FROM spot_delivery_pending p CROSS JOIN movements m WHERE p.singleton=1 AND m.ref=p.journal
 AND m.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 GROUP BY p.singleton HAVING count(*)=4 AND max(CASE m.reason WHEN '买入成交扣款' THEN m.seq END)=p.first_move;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'incomplete spot delivery journal') END;
 INSERT INTO spot_delivery_repayments(event,fill_seq,movement)
 SELECT e.seq,NEW.seq,(SELECT m.seq FROM movements m WHERE m.ref=e.reference AND m.uid=e.uid
   AND m.wallet='margin:'||e.symbol AND m.asset=e.asset AND m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息')
   AND m.reason='逐仓还款' GROUP BY m.ref HAVING count(*)=1)
 FROM spot_delivery_pending p CROSS JOIN margin_loan_events e
 WHERE p.singleton=1 AND e.seq>p.after_loan AND e.action='repay' AND e.source IN('fill','price_improvement');
 DELETE FROM spot_delivery_pending WHERE singleton=1;
END;

CREATE TRIGGER IF NOT EXISTS spot_delivery_fixed BEFORE UPDATE ON spot_deliveries
 BEGIN SELECT RAISE(ABORT,'immutable spot delivery'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_keep BEFORE DELETE ON spot_deliveries
 BEGIN SELECT RAISE(ABORT,'retained spot delivery'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_loan_fixed BEFORE UPDATE ON spot_delivery_repayments
 BEGIN SELECT RAISE(ABORT,'immutable spot repayment link'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_loan_keep BEFORE DELETE ON spot_delivery_repayments
 BEGIN SELECT RAISE(ABORT,'retained spot repayment link'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_epoch_fixed BEFORE UPDATE ON spot_delivery_epoch
 BEGIN SELECT RAISE(ABORT,'immutable spot delivery boundary'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_epoch_keep BEFORE DELETE ON spot_delivery_epoch
 BEGIN SELECT RAISE(ABORT,'retained spot delivery boundary'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_no_extra BEFORE INSERT ON movements
 WHEN NEW.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 AND EXISTS(SELECT 1 FROM spot_deliveries WHERE journal=NEW.ref)
 BEGIN SELECT RAISE(ABORT,'spot delivery is already complete'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_move_fixed BEFORE UPDATE ON movements
 WHEN OLD.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 AND EXISTS(SELECT 1 FROM spot_deliveries WHERE journal=OLD.ref)
 BEGIN SELECT RAISE(ABORT,'immutable spot delivery movement'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_move_keep BEFORE DELETE ON movements
 WHEN OLD.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 AND EXISTS(SELECT 1 FROM spot_deliveries WHERE journal=OLD.ref)
 BEGIN SELECT RAISE(ABORT,'retained spot delivery movement'); END;

CREATE TRIGGER IF NOT EXISTS spot_delivery_open_journal BEFORE INSERT ON movements
 WHEN NEW.reason IN ('买入成交交割','卖出成交交割','卖出成交到账')
 AND NOT EXISTS(SELECT 1 FROM spot_delivery_pending WHERE singleton=1 AND journal=NEW.ref)
 BEGIN SELECT RAISE(ABORT,'spot delivery has no matching buyer debit'); END;

CREATE TRIGGER IF NOT EXISTS spot_delivery_keep_fill BEFORE DELETE ON fills
 WHEN EXISTS(SELECT 1 FROM spot_deliveries WHERE fill_seq=OLD.seq)
 BEGIN SELECT RAISE(ABORT,'retained posted spot fill'); END;
CREATE TRIGGER IF NOT EXISTS spot_delivery_fixed_fill BEFORE UPDATE OF seq,buy,sell,venue,symbol,price,quantity ON fills
 WHEN (NEW.seq<>OLD.seq OR NEW.buy<>OLD.buy OR NEW.sell<>OLD.sell OR NEW.venue<>OLD.venue
    OR NEW.symbol<>OLD.symbol OR NEW.price<>OLD.price OR NEW.quantity<>OLD.quantity)
 AND EXISTS(SELECT 1 FROM spot_deliveries WHERE fill_seq=OLD.seq)
 BEGIN SELECT RAISE(ABORT,'immutable posted spot fill'); END;
