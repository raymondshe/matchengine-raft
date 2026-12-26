SELECT o.id order_id,done.seq event,a.owner merchant,CASE a.owner WHEN o.buyer THEN 'pay' ELSE 'release' END kind,
 done.at_ms finished_ms,CASE a.owner WHEN o.buyer THEN paid.at_ms-made.at_ms ELSE done.at_ms-paid.at_ms END elapsed_ms
FROM c2c_order_events done JOIN p2p_orders o ON o.id=done.order_id JOIN ads a ON a.id=o.ad
JOIN c2c_order_events paid ON paid.seq=(SELECT p.seq FROM c2c_order_events p WHERE p.order_id=o.id AND p.state='paid'
 AND p.previous='pending' AND p.action IN('paid','testpay') AND p.actor=o.buyer ORDER BY p.seq LIMIT 1)
LEFT JOIN c2c_order_events made ON made.seq=(SELECT m.seq FROM c2c_order_events m WHERE m.order_id=o.id AND m.previous IS NULL AND m.action='create' ORDER BY m.seq LIMIT 1)
WHERE done.action='release' AND done.state='filled' AND done.previous='paid' AND done.actor=o.seller
 AND a.owner IN(o.buyer,o.seller) AND done.seq>paid.seq AND done.at_ms>=paid.at_ms
 AND (a.owner=o.seller OR (made.seq<paid.seq AND made.at_ms<=paid.at_ms))
