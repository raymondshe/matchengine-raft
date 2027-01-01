-- Merge the customer's relevant pockets in ledger order. Look up only
-- this side of the trade. An old trade may have cash legs but no delivery ID.
SELECT m.seq,m.wallet,m.ref,m.created,m.free_after,m.held_after,m.free_delta,m.held_delta,m.reason,
       c.seq cash_move,c.free_delta cash_free,c.held_delta cash_held,
       d.fill_seq delivery, CASE m.reason WHEN '买入成交交割' THEN d.buy_coin ELSE d.sell_coin END coin_move,
       f.seq fill_no,f.quantity qty,f.price,o.id order_no,
       t.order_id charged,t.paid,t.fill_seq fee_fill, fee.seq fee_move,fee.free_delta fee_paid,fee.held_delta fee_held,
       b.bnb,b.bnb_rate,b.payment_move,bp.free_delta bnb_paid,bp.held_delta bnb_held,
       v.id swap,v.source,v.target,v.pay,v.receive,v.pay_wallet,v.receive_wallet,
       e.reward_credit AS rolled_reward,e.debit AS rolled_debit,e.credit AS rolled_credit
FROM (
 SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='spot' AND asset=?2
 UNION ALL SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='funding' AND asset=?2
 UNION ALL SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='earn' AND asset=?2
 UNION ALL SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='margin:'||?2 AND asset=?2
 UNION ALL SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='futures' AND asset=?2
 UNION ALL SELECT * FROM movements INDEXED BY wallet_journal_history WHERE uid=?1 AND wallet='withdrawal' AND asset=?2
 ORDER BY seq
) m
LEFT JOIN movements c INDEXED BY spot_delivery_journal
 ON m.wallet='spot' AND m.reason IN ('买入成交交割','卖出成交交割') AND c.ref=m.ref AND c.uid=m.uid AND c.asset='USDT' AND c.wallet='spot'
 AND c.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账')
 AND c.reason=CASE m.reason WHEN '买入成交交割' THEN '买入成交扣款' ELSE '卖出成交到账' END
LEFT JOIN spot_deliveries d ON m.wallet='spot' AND m.reason IN ('买入成交交割','卖出成交交割') AND d.journal=m.ref
LEFT JOIN trade_fill_fees t ON m.wallet='spot' AND t.journal=m.ref||CASE m.reason WHEN '买入成交交割' THEN '/buy' WHEN '卖出成交交割' THEN '/sell' END
LEFT JOIN fills f ON f.seq=COALESCE(d.fill_seq,t.fill_seq) AND f.venue='spot' AND f.symbol=m.asset
LEFT JOIN orders o ON o.id=CASE m.reason WHEN '买入成交交割' THEN f.buy ELSE f.sell END
 AND o.uid=m.uid AND o.wallet='spot' AND o.symbol=m.asset AND o.venue='spot'
 AND o.side=CASE m.reason WHEN '买入成交交割' THEN 'buy' ELSE 'sell' END
LEFT JOIN movements fee INDEXED BY trade_commission_movements
 ON fee.ref=t.journal AND fee.uid=m.uid AND fee.wallet='spot'
 AND fee.asset=CASE m.reason WHEN '买入成交交割' THEN m.asset ELSE 'USDT' END
 AND fee.reason IN ('成交手续费','平台成交手续费') AND fee.reason='成交手续费'
LEFT JOIN bnb_fee_fills b ON b.fill_seq=t.fill_seq AND b.order_id=t.order_id AND b.uid=m.uid AND b.state='applied'
LEFT JOIN movements bp ON bp.seq=b.payment_move AND bp.uid=m.uid AND bp.asset='BNB' AND bp.wallet='spot'
 AND bp.reason='BNB抵扣成交手续费' AND bp.ref=t.journal||'/bnb'
LEFT JOIN convert_fills v ON m.reason IN ('闪兑到账','闪兑支付') AND v.id=m.ref AND v.owner=m.uid
LEFT JOIN earn_events e ON m.reason='活期奖励复投' AND e.uid=m.uid AND e.id=m.ref AND e.amount>0 AND e.op IN ('collect','reward')
ORDER BY m.seq
