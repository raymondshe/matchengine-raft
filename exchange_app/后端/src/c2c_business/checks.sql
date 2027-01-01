WITH issues AS (
 SELECT s.owner,'shop_head' code FROM c2c_shop_status s LEFT JOIN c2c_shop_events e ON e.seq=s.event
 WHERE e.owner IS NOT s.owner OR e.mode IS NOT s.mode OR e.due_ms IS NOT s.due_ms OR e.seq IS NOT (SELECT max(v.seq) FROM c2c_shop_events v WHERE v.owner=s.owner)
 UNION ALL SELECT e.owner,'shop_event' FROM c2c_shop_events e WHERE NOT EXISTS(SELECT 1 FROM c2c_shop_status s WHERE s.owner=e.owner)
 OR e.previous IS NOT (SELECT max(v.seq) FROM c2c_shop_events v WHERE v.owner=e.owner AND v.seq<e.seq)
 UNION ALL SELECT j.owner,'shop_close_queue' FROM c2c_shop_jobs j LEFT JOIN c2c_shop_events e ON e.seq=j.event LEFT JOIN c2c_shop_status s ON s.owner=j.owner
 WHERE e.owner IS NOT j.owner OR s.event IS NOT j.event OR s.mode IS NOT 'closed'
 UNION ALL SELECT e.owner,'shop_ad_pause' FROM c2c_shop_pauses p JOIN c2c_shop_events e ON e.seq=p.event
 LEFT JOIN c2c_ad_changes v USING(listing,revision) LEFT JOIN c2c_ad_editions d ON d.ad=v.ad
 WHERE e.mode<>'closed' OR v.action IS NOT 'pause' OR v.state IS NOT 'paused' OR v.previous_state IS NOT 'online' OR v.quantity IS NOT v.before_qty
 OR v.actor IS NOT e.owner OR d.owner IS NOT e.owner OR v.at_ms<e.effective_ms
 UNION ALL SELECT s.owner,'shop_outstanding_inventory' FROM c2c_shop_status s WHERE s.mode='closed'
 AND NOT EXISTS(SELECT 1 FROM c2c_shop_jobs j WHERE j.owner=s.owner)
 AND EXISTS(SELECT 1 FROM c2c_ad_editions d WHERE d.owner=s.owner AND d.state='online')
 UNION ALL SELECT e.owner,'shop_booked_order' FROM c2c_shop_bookings b JOIN c2c_shop_events e ON e.seq=b.event
 LEFT JOIN p2p_orders o ON o.id=b.order_id LEFT JOIN ads a ON a.id=o.ad WHERE a.owner IS NOT e.owner OR e.mode<>'open'
 OR b.accepted_ms<e.effective_ms OR b.accepted_ms>=e.due_ms
 OR EXISTS(SELECT 1 FROM c2c_shop_events later WHERE later.owner=e.owner AND later.seq>e.seq AND later.effective_ms<b.accepted_ms)
 UNION ALL SELECT s.owner,'shop_missing_order_authorization' FROM c2c_shop_status s JOIN ads a ON a.owner=s.owner JOIN p2p_orders o ON o.ad=a.id
 WHERE o.created*1000>(SELECT e.recorded_ms FROM c2c_shop_events e WHERE e.owner=s.owner ORDER BY seq LIMIT 1)
 AND NOT EXISTS(SELECT 1 FROM c2c_shop_bookings b WHERE b.order_id=o.id)
 UNION ALL SELECT c.uid,'shop_missing_operation' FROM commands c WHERE json_type(c.result,'$.businessEvent')='object'
 AND NOT EXISTS(SELECT 1 FROM c2c_shop_events e WHERE e.owner=c.uid AND e.nonce=c.nonce AND CAST(e.seq AS TEXT)=json_extract(c.result,'$.businessEvent.revision'))
) SELECT owner,code FROM issues
