WITH receipts AS MATERIALIZED (
 SELECT uid,json_extract(result,'$.id') oid,CAST(COALESCE(json_extract(result,'$.revision'),0) AS INTEGER) rev,
   json_extract(result,'$.pricing') snap FROM commands WHERE json_type(result,'$.pricing')='object'
), children AS MATERIALIZED (
 SELECT p.uid,p.order_id oid,CASE WHEN (p.leg='takeProfit')=p.is_long THEN p.high_match ELSE p.low_match END mode
 FROM exit_plans p WHERE p.order_id IS NOT NULL AND (p.high_match IS NOT NULL OR p.low_match IS NOT NULL)
 /* additional approved children */
)
SELECT
 (SELECT count(*) FROM receipts r LEFT JOIN order_price_matches m ON m.order_id=r.oid AND m.revision=r.rev
    LEFT JOIN orders o ON o.id=m.order_id WHERE r.snap IS NOT m.snapshot OR r.uid IS NOT o.uid)
 + (SELECT count(*) FROM children e LEFT JOIN order_price_matches m ON m.order_id=e.oid AND m.revision=0
    WHERE e.mode IS NOT m.mode)
 + (SELECT count(*) FROM order_price_matches m JOIN orders o ON o.id=m.order_id
    WHERE NOT EXISTS(SELECT 1 FROM receipts r WHERE r.oid=m.order_id AND r.rev=m.revision AND r.uid=o.uid)
      AND NOT EXISTS(SELECT 1 FROM children e WHERE e.oid=m.order_id AND e.uid=o.uid AND m.revision=0 AND e.mode=m.mode))
