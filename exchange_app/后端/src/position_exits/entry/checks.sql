SELECT
 (SELECT count(*) FROM perp_entry_exits p JOIN orders o ON o.id=p.order_id WHERE o.uid<>p.uid OR o.symbol<>p.symbol
   OR o.intent<>'open' OR o.venue<>'perp' OR (o.side='buy')<>p.is_long
   OR p.first_fill IS NOT CASE p.is_long WHEN 1 THEN (SELECT min(seq) FROM fills WHERE buy=o.id AND p.state<>'cancelled') ELSE (SELECT min(seq) FROM fills WHERE sell=o.id AND p.state<>'cancelled') END AND p.state<>'cancelled'
   OR p.state='waiting' AND (o.state<>'open' OR p.first_fill IS NOT NULL)
   OR p.fee_revision<>0 AND NOT EXISTS(SELECT 1 FROM trade_fee_schedules s WHERE s.seq=p.fee_revision AND s.venue='perp' AND s.symbol=p.symbol)
   OR (p.state='triggered')<>(EXISTS(SELECT 1 FROM perp_entry_attempts a WHERE a.parent=p.seq AND a.filled>0))
   OR p.state='armed' AND p.first_fill IS NULL
   OR (p.take_live=1 AND EXISTS(SELECT 1 FROM perp_entry_attempts a WHERE a.parent=p.seq AND a.leg='takeProfit'))
   OR (p.stop_live=1 AND EXISTS(SELECT 1 FROM perp_entry_attempts a WHERE a.parent=p.seq AND a.leg='stopLoss')))
 +(SELECT count(*) FROM perp_entry_attempts a JOIN perp_entry_exits p ON p.seq=a.parent WHERE
    (p.working='contract')<>(a.fill_seq IS NOT NULL)
    OR (p.working='mark' AND NOT EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=p.symbol AND m.observed_ms=a.observed_ms AND m.price=a.price))
    OR a.fill_seq IS NOT NULL AND NOT EXISTS(SELECT 1 FROM fills f WHERE f.seq=a.fill_seq AND f.seq>=p.first_fill AND f.venue='perp' AND f.symbol=p.symbol AND f.price=a.price AND a.observed_ms=f.created*1000+COALESCE(f.subsecond_ms,0))
    OR ((a.leg='takeProfit')=p.is_long AND a.price<CASE a.leg WHEN 'takeProfit' THEN p.take_price ELSE p.stop_price END)
    OR ((a.leg='takeProfit')<>p.is_long AND a.price>CASE a.leg WHEN 'takeProfit' THEN p.take_price ELSE p.stop_price END)
    OR a.filled<>COALESCE((SELECT sum(o.quantity-o.remaining-o.stp_prevented) FROM perp_entry_lots l JOIN orders o ON o.id=l.child WHERE l.attempt=a.seq),0)
    OR a.filled>p.quantity OR (a.filled>0)<>(a.state IN ('filled','partial')) OR a.state='executing'
    OR (SELECT count(*) FROM perp_entry_attempts b WHERE b.parent=p.seq AND b.filled>0)>1)
 +(SELECT count(*) FROM perp_entry_lots l JOIN perp_entry_attempts a ON a.seq=l.attempt JOIN perp_entry_exits p ON p.seq=a.parent
    JOIN contracts c ON c.id=l.contract LEFT JOIN orders o ON o.id=l.child WHERE c.symbol<>p.symbol OR (CASE p.is_long WHEN 1 THEN c.buyer ELSE c.seller END)<>p.uid
    OR (l.child IS NOT NULL AND (o.intent<>'close' OR o.venue<>'perp' OR o.uid<>p.uid OR o.symbol<>p.symbol OR (o.side='sell')<>p.is_long OR o.contract_id<>l.contract
    OR o.kind<>'market' OR o.price<>a.bound OR o.quantity>l.quantity OR o.state='open' OR o.stp_mode IS NOT p.stp
    OR COALESCE((SELECT revision FROM trade_order_fees WHERE order_id=o.id),0)<>p.fee_revision)))
 +(SELECT count(*) FROM commands c LEFT JOIN perp_entry_exits p ON p.order_id=json_extract(c.result,'$.entryExit.id') AND p.uid=c.uid
    WHERE json_type(c.result,'$.entryExit')='object' AND p.seq IS NULL)

 +(SELECT count(*) FROM perp_entry_exits p JOIN users u ON u.id=p.uid WHERE p.state IN ('waiting','armed') AND (u.frozen<>0 OR u.banned<>0))
 +(SELECT count(*) FROM order_cancel_items i JOIN order_cancel_batches b ON b.seq=i.batch LEFT JOIN perp_entry_exits p ON p.order_id=i.subject
    WHERE i.kind='entry_exit' AND (p.uid IS NOT b.uid OR p.symbol IS NOT i.symbol OR i.quantity IS NOT p.quantity OR p.state IS NOT 'cancelled' OR i.order_id IS NOT NULL
    OR i.side IS NOT CASE WHEN p.is_long THEN 'sell' ELSE 'buy' END OR p.reason IS NOT '用户批量撤单' OR i.order_hold<>0 OR i.plan_hold<>0))
