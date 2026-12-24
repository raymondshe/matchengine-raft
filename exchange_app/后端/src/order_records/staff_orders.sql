-- The stored JSON ID is a string. Unary + preserves the ID and removes the column's
-- TEXT affinity so SQLite can seek the expression index for this single order.
SELECT o.*,CASE WHEN o.venue='spot' AND o.expired_ms IS NOT NULL THEN
  (SELECT COALESCE(e.amount,0) FROM spot_deadline_releases r LEFT JOIN margin_loan_events e ON r.repayment=e.reference WHERE r.order_id=o.id) END expiry_repaid,
 m.mode AS price_match,m.snapshot AS pricing,g.snapshot AS spot_peg,CAST(e.fill_seq AS TEXT) chart_trade,e.at_ms chart_trade_ms,p.price chart_trade_price,
            (SELECT json_extract(x.result,'$.chartPrice') FROM commands x WHERE json_extract(x.result,'$.chartPrice.field')='drawing'
              AND json_extract(x.result,'$.id')=+o.id AND x.uid=o.uid LIMIT 1) drawing_origin

FROM deadline_orders o
LEFT JOIN order_price_matches m ON m.order_id=o.id AND m.revision=o.amend_seq
LEFT JOIN spot_peg_orders g ON g.order_id=o.id
LEFT JOIN order_chart_executions e ON e.order_id=o.id
LEFT JOIN order_chart_origins p ON p.order_id=e.order_id
ORDER BY o.seq DESC
