-- Indexed account legs. Only a still-live reduce-only order consumes capacity.
-- Keep the two sides of the same symbol separate even when net exposure is zero.
WITH owned AS (
 SELECT rowid AS rid,1 AS is_long FROM contracts INDEXED BY own_open_long
  WHERE buyer=?1 AND state='open'
 UNION ALL
 SELECT rowid AS rid,0 AS is_long FROM contracts INDEXED BY own_open_short
  WHERE seller=?1 AND buyer<>?1 AND state='open'
)
SELECT c.id,c.symbol,c.quantity,c.entry,c.long_margin,c.short_margin,c.created,owned.is_long,
 CASE owned.is_long WHEN 1 THEN m.long_leverage ELSE m.short_leverage END AS leverage,
 COALESCE((SELECT SUM(o.remaining) FROM deadline_orders o
   WHERE o.contract_id=c.id AND o.uid=?1 AND o.state='open' AND o.intent='close'
   AND (o.good_till_ms IS NULL OR o.good_till_ms>?2)),0) AS locked
FROM owned CROSS JOIN contracts c ON c.rowid=owned.rid
LEFT JOIN position_margin_terms m ON m.contract_id=c.id
ORDER BY owned.rid
