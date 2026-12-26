-- Older clients had no read receipts. Preserve the available timeline and start
-- existing conversations at their last incoming message, without inventing notifications.
WITH parties AS (
 SELECT id,buyer AS uid,seller AS peer,created FROM p2p_orders
 UNION ALL SELECT id,seller,buyer,created FROM p2p_orders
), history AS MATERIALIZED (
 SELECT p.*,COALESCE((SELECT m.seq FROM c2c_messages m WHERE m.order_id=p.id ORDER BY seq DESC LIMIT 1),0) AS chat,
 COALESCE((SELECT m.seq FROM c2c_messages m WHERE m.order_id=p.id AND m.sender=p.peer ORDER BY seq DESC LIMIT 1),0) AS incoming,
 MAX(p.created*1000,
 COALESCE((SELECT e.at_ms FROM c2c_order_events e WHERE e.order_id=p.id ORDER BY seq DESC LIMIT 1),0),
 COALESCE((SELECT COALESCE(c.ended_ms,c.opened_ms) FROM c2c_cancellations c WHERE c.order_id=p.id ORDER BY seq DESC LIMIT 1),0),
 COALESCE((SELECT COALESCE(r.finished,r.created)*1000 FROM c2c_reviews r WHERE r.order_id=p.id ORDER BY seq DESC LIMIT 1),0)) AS order_ms
 FROM parties p
), dated AS (
 SELECT h.*,MAX(h.order_ms,COALESCE(m.at_ms,0)) AS stamp,CASE WHEN m.at_ms>=h.order_ms THEN 'chat' ELSE 'order' END AS kind
 FROM history h LEFT JOIN c2c_messages m ON m.seq=h.chat
), numbered AS (
 SELECT *,ROW_NUMBER() OVER(PARTITION BY uid ORDER BY stamp,id) AS revision FROM dated
)
INSERT INTO c2c_party_activity(uid,order_id,revision,activity,kind,at_ms,last_chat,incoming,seen)
 SELECT uid,id,revision,revision,kind,stamp,chat,incoming,incoming FROM numbered;
INSERT INTO c2c_activity_heads(uid,revision,unread) SELECT uid,MAX(revision),0 FROM c2c_party_activity GROUP BY uid;
