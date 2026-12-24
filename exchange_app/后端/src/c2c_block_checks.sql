SELECT 'counterparty_history' issue, e.owner uid, NULL order_id FROM c2c_block_changes e
LEFT JOIN commands c ON c.uid=e.owner AND c.nonce=e.nonce
WHERE e.previous IS NOT (SELECT p.seq FROM c2c_block_changes p WHERE p.owner=e.owner AND p.peer=e.peer AND p.seq<e.seq ORDER BY p.seq DESC LIMIT 1)
 OR e.blocked=COALESCE((SELECT p.blocked FROM c2c_block_changes p WHERE p.seq=e.previous),0)
 OR e.after_event<COALESCE((SELECT p.after_event FROM c2c_block_changes p WHERE p.seq<e.seq ORDER BY p.seq DESC LIMIT 1),0)
 OR (e.after_event>0 AND NOT EXISTS(SELECT 1 FROM c2c_order_events a WHERE a.seq=e.after_event))
 OR NOT EXISTS(SELECT 1 FROM c2c_block_heads h WHERE h.owner=e.owner AND h.peer=e.peer)
 OR json_extract(c.result,'$.owner') IS NOT e.owner OR json_extract(c.result,'$.peer') IS NOT e.peer
 OR json_extract(c.result,'$.revision') IS NOT CAST(e.seq AS TEXT)
 OR json_extract(c.result,'$.previousRevision') IS NOT CAST(COALESCE(e.previous,0) AS TEXT)
 OR json_extract(c.result,'$.blocked') IS NOT e.blocked OR json_extract(c.result,'$.changedMs') IS NOT e.changed_ms
 OR json_extract(c.result,'$.reason') IS NOT e.reason OR json_extract(c.result,'$.detail') IS NOT e.detail
UNION ALL
SELECT 'counterparty_current',h.owner,NULL FROM c2c_block_heads h LEFT JOIN c2c_block_changes e ON e.seq=h.revision
WHERE e.owner IS NOT h.owner OR e.peer IS NOT h.peer OR e.blocked IS NOT h.blocked
 OR h.revision IS NOT (SELECT p.seq FROM c2c_block_changes p WHERE p.owner=h.owner AND p.peer=h.peer ORDER BY p.seq DESC LIMIT 1)
UNION ALL
SELECT 'counterparty_order_missing',NULL,o.order_id FROM c2c_order_events o
WHERE o.seq>(SELECT after_event FROM c2c_block_changes ORDER BY seq LIMIT 1) AND o.action='create'
 AND NOT EXISTS(SELECT 1 FROM c2c_block_bookings b WHERE b.event=o.seq)
UNION ALL
SELECT 'counterparty_booking',NULL,x.order_id FROM c2c_block_bookings b
LEFT JOIN c2c_order_events x ON x.seq=b.event LEFT JOIN p2p_orders o ON o.id=x.order_id
LEFT JOIN c2c_block_changes e ON e.seq=b.as_of
WHERE x.action IS NOT 'create' OR o.id IS NULL OR e.seq IS NULL OR b.event<=e.after_event
 OR b.event>(SELECT n.after_event FROM c2c_block_changes n WHERE n.seq>b.as_of ORDER BY n.seq LIMIT 1)
 OR 1=(SELECT p.blocked FROM c2c_block_changes p WHERE p.owner=o.buyer AND p.peer=o.seller AND p.seq<=b.as_of ORDER BY p.seq DESC LIMIT 1)
 OR 1=(SELECT p.blocked FROM c2c_block_changes p WHERE p.owner=o.seller AND p.peer=o.buyer AND p.seq<=b.as_of ORDER BY p.seq DESC LIMIT 1)
