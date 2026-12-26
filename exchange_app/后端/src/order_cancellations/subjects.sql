-- A live child and its condition describe a single cancellable instruction. Derive
-- membership from the book, so a fully executed or previously cancelled child is absent.
SELECT o.uid,o.wallet,o.symbol,o.side,'order' kind,o.seq origin_seq,o.amend_seq revision,o.id subject,o.id order_id,
 CASE WHEN o.venue='perp' OR o.side='buy' THEN 'USDT' ELSE o.symbol END asset,
 o.remaining quantity,o.quantity-o.remaining-o.stp_prevented filled,o.reserve order_hold,0 plan_hold,
 CASE WHEN o.repay_on_cancel THEN o.borrow_reserve ELSE 0 END repay_cap,0 size_revision
FROM orders o WHERE o.state='open'
 AND NOT EXISTS(SELECT 1 FROM spot_plans p WHERE p.maker_id=o.id OR p.child_id=o.id)
 AND NOT EXISTS(SELECT 1 FROM exit_plans p WHERE p.order_id=o.id)
UNION ALL
SELECT p.uid,p.wallet,p.symbol,p.side,'spot_condition',p.seq,COALESCE(o.amend_seq,0),p.id,o.id,
 CASE p.side WHEN 'buy' THEN 'USDT' ELSE p.symbol END,COALESCE(o.remaining,p.quantity-p.stp_prevented),
 COALESCE(o.quantity-o.remaining-o.stp_prevented,0),COALESCE(o.reserve,0),p.reserve,CASE WHEN g.repay_cancel THEN g.extra_credit+COALESCE(o.borrow_reserve,0) ELSE 0 END,
 COALESCE((SELECT MAX(r.seq) FROM spot_condition_reductions r WHERE r.plan=p.id),0)
FROM spot_plans p LEFT JOIN spot_margin_plans g ON g.plan=p.id LEFT JOIN orders o ON o.id=CASE p.state WHEN 'armed' THEN p.maker_id WHEN 'working' THEN p.child_id END AND o.state='open'
WHERE p.state IN ('armed','queued','working')
UNION ALL
SELECT p.uid,'futures',p.symbol,CASE p.is_long WHEN 1 THEN 'sell' ELSE 'buy' END,p.strategy,p.seq,0,
 p.id,NULL,'USDT',p.quantity,0,0,0,0,0 FROM exit_plans p WHERE p.state='armed'
UNION ALL
SELECT o.uid,o.wallet,o.symbol,o.side,p.strategy,p.seq,o.amend_seq,p.id,o.id,'USDT',o.remaining,o.quantity-o.remaining-o.stp_prevented,o.reserve,0,0,0
FROM orders o JOIN exit_plans p ON p.order_id=o.id AND p.uid=o.uid AND p.state='triggered' WHERE o.venue='perp' AND o.state='open'
UNION ALL
SELECT p.uid,'futures',p.symbol,CASE p.is_long WHEN 1 THEN 'sell' ELSE 'buy' END,'entry_exit',p.seq,0,p.order_id,NULL,'USDT',p.quantity,0,0,0,0,0
FROM perp_entry_exits p WHERE p.state IN ('waiting','armed')
UNION ALL
SELECT p.uid,'futures',p.symbol,p.side,'conditional_open',p.seq,0,p.id,NULL,'USDT',p.quantity,0,0,0,0,0
FROM perp_conditional_orders p WHERE p.state IN ('armed','queued')
