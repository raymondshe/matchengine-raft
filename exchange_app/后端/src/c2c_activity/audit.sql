WITH parties AS (SELECT id,buyer uid,seller peer FROM p2p_orders UNION ALL SELECT id,seller,buyer FROM p2p_orders)
SELECT COUNT(*) FROM (
 SELECT 1 FROM parties p LEFT JOIN c2c_party_activity a ON (a.uid,a.order_id)=(p.uid,p.id)
 WHERE a.uid IS NULL OR a.activity>a.revision OR a.revision<=0 OR a.seen>a.incoming
 OR a.last_chat<>COALESCE((SELECT MAX(seq) FROM c2c_messages WHERE order_id=p.id),0)
 OR a.incoming<>COALESCE((SELECT MAX(seq) FROM c2c_messages WHERE order_id=p.id AND sender=p.peer),0)
 OR (a.seen<>0 AND NOT EXISTS(SELECT 1 FROM c2c_messages WHERE order_id=p.id AND sender=p.peer AND seq=a.seen))
 UNION ALL SELECT 1 FROM c2c_party_activity a LEFT JOIN p2p_orders o ON o.id=a.order_id
 LEFT JOIN c2c_activity_heads h ON h.uid=a.uid WHERE o.id IS NULL OR a.uid NOT IN(o.buyer,o.seller) OR h.uid IS NULL
 UNION ALL SELECT 1 FROM c2c_activity_heads h WHERE h.revision IS NOT
 (SELECT MAX(revision) FROM c2c_party_activity a WHERE a.uid=h.uid)
 OR h.unread<>(SELECT COUNT(*) FROM c2c_party_activity a WHERE a.uid=h.uid AND a.incoming>a.seen)
)
