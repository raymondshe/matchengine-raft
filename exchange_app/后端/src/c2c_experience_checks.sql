WITH epoch AS (SELECT through_event FROM c2c_experience_epoch WHERE singleton=1),
old_parties AS (
 SELECT buyer uid FROM p2p_orders o WHERE state='filled' AND NOT EXISTS(SELECT 1 FROM c2c_order_events e WHERE e.order_id=o.id AND e.state='filled' AND e.seq>(SELECT through_event FROM epoch))
 UNION ALL SELECT seller FROM p2p_orders o WHERE state='filled' AND NOT EXISTS(SELECT 1 FROM c2c_order_events e WHERE e.order_id=o.id AND e.state='filled' AND e.seq>(SELECT through_event FROM epoch))
), baseline AS (SELECT uid,count(*) n FROM old_parties GROUP BY uid)
SELECT 'experience_schema' issue,NULL uid,NULL order_id WHERE NOT EXISTS(SELECT 1 FROM epoch)
 OR (SELECT through_event FROM epoch)>(SELECT COALESCE(max(seq),0) FROM c2c_order_events)
 OR NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='c2c_experience_now')
 OR (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN('c2c_experience_fill','c2c_ad_limits_inherit','c2c_experience_accept','c2c_experience_receipt','c2c_experience_keep_count','c2c_experience_keep_history','c2c_experience_keep_limits','c2c_experience_retain_limits','c2c_experience_keep_receipt','c2c_experience_retain_receipt','c2c_experience_keep_epoch','c2c_experience_retain_epoch'))<>12
UNION ALL
SELECT 'experience_duplicate_fill',NULL,order_id FROM c2c_order_events WHERE state='filled' AND previous IS NOT 'filled' GROUP BY order_id HAVING count(*)>1
UNION ALL
SELECT 'experience_baseline',b.uid,NULL FROM baseline b LEFT JOIN c2c_experience x ON x.uid=b.uid AND x.event=0 WHERE x.completed IS NOT b.n
UNION ALL
SELECT 'experience_baseline',x.uid,NULL FROM c2c_experience x LEFT JOIN baseline b ON b.uid=x.uid WHERE x.event=0 AND b.uid IS NULL
UNION ALL
SELECT 'experience_fill',x.uid,e.order_id FROM c2c_experience x LEFT JOIN c2c_order_events e ON e.seq=x.event LEFT JOIN p2p_orders o ON o.id=e.order_id WHERE x.event>0
 AND (x.event<=(SELECT through_event FROM epoch) OR e.state IS NOT 'filled' OR e.previous IS 'filled' OR o.state IS NOT 'filled' OR x.uid NOT IN(o.buyer,o.seller)
 OR x.completed<>1+COALESCE((SELECT prev.completed FROM c2c_experience prev WHERE prev.uid=x.uid AND prev.event<x.event ORDER BY prev.event DESC LIMIT 1),0))
UNION ALL
SELECT 'experience_fill_missing',NULL,e.order_id FROM c2c_order_events e JOIN p2p_orders o ON o.id=e.order_id
WHERE e.seq>(SELECT through_event FROM epoch) AND e.state='filled' AND e.previous IS NOT 'filled' AND
 ((SELECT count(*) FROM c2c_experience x WHERE x.event=e.seq AND x.uid IN(o.buyer,o.seller))<>2 OR o.state<>'filled')
UNION ALL
SELECT 'experience_ad_terms',json_extract(c.result,'$.owner'),NULL FROM commands c LEFT JOIN c2c_ad_limits l ON l.ad=json_extract(c.result,'$.id')
WHERE json_type(c.result,'$.orderLimits')='object' AND (l.ad IS NULL OR json_extract(c.result,'$.orderLimits.min') IS NOT l.min_completed OR json_extract(c.result,'$.orderLimits.max') IS NOT l.max_completed)
UNION ALL
SELECT 'experience_order_missing',NULL,o.id FROM c2c_ad_limits l JOIN p2p_orders o ON o.ad=l.ad
WHERE (l.min_completed>0 OR l.max_completed IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM c2c_order_eligibility g WHERE g.order_id=o.id)
UNION ALL
SELECT 'experience_order',g.taker,g.order_id FROM c2c_order_eligibility g
LEFT JOIN c2c_order_events e ON e.seq=g.event LEFT JOIN p2p_orders o ON o.id=g.order_id LEFT JOIN ads a ON a.id=o.ad LEFT JOIN c2c_ad_limits l ON l.ad=o.ad
WHERE e.order_id IS NOT g.order_id OR e.action IS NOT 'create' OR a.id IS NOT g.ad OR l.ad IS NULL OR (l.min_completed=0 AND l.max_completed IS NULL)
 OR g.taker IS NOT CASE a.side WHEN 'sell' THEN o.buyer ELSE o.seller END OR g.min_completed IS NOT l.min_completed OR g.max_completed IS NOT l.max_completed
 OR g.witness<>COALESCE((SELECT max(x.event) FROM c2c_experience x WHERE x.uid=g.taker AND x.event<g.event),0)
 OR g.completed<>COALESCE((SELECT x.completed FROM c2c_experience x WHERE x.uid=g.taker AND x.event=g.witness),0)
 OR g.completed<l.min_completed OR g.completed>l.max_completed
