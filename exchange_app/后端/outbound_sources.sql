SELECT p.seller uid,'USDT' asset,p.quantity,'c2c' kind,p.id ref,'hold' phase,
 COALESCE((SELECT at_ms/1000 FROM c2c_order_events e WHERE e.order_id=p.id AND e.previous IS NULL AND e.state='pending' LIMIT 1),p.created) at
 FROM p2p_orders p
UNION ALL
SELECT p.seller,'USDT',p.quantity,'c2c',p.id,CASE WHEN p.state='filled' THEN 'settled' ELSE 'released' END,
 COALESCE((SELECT at_ms/1000 FROM c2c_order_events e WHERE e.order_id=p.id AND e.state=p.state ORDER BY seq DESC LIMIT 1),
 (SELECT created FROM movements WHERE ref=p.id AND uid=p.seller AND wallet='funding' AND asset='USDT' AND reason='C2C 已放币' LIMIT 1),p.created)
 FROM p2p_orders p WHERE p.state IN('filled','cancelled','expired','refunded')
UNION ALL
SELECT r.sender,p.asset,p.amount,'pay',p.id,'settled',r.created FROM pay_receipts r JOIN pay_requests p ON p.id=r.id
UNION ALL
SELECT w.uid,w.asset,w.amount+w.fee,'withdrawal',w.id,
 CASE m.reason WHEN '链上提币申请' THEN 'hold' WHEN '链上提币最终到账' THEN 'settled' ELSE 'released' END,m.created
 FROM movements m JOIN withdrawals w ON w.id=m.ref AND m.uid=w.uid
 WHERE m.wallet IN ('funding','withdrawal','withdrawal_fees') AND
 ((m.wallet='funding' AND m.reason='链上提币申请') OR (m.wallet='withdrawal' AND m.reason IN ('链上提币最终到账','解除提币占用')))
