-- The stored JSON ID is a string. Unary + preserves the ID and removes the column's
-- TEXT affinity so SQLite can seek the expression index for this single order.
SELECT d.*,p.source,p.interval,p.open_ms,p.field,p.price,o.symbol,o.uid,
        x.uid signer,x.result FROM order_chart_drawings d JOIN order_chart_origins p USING(order_id)
        JOIN orders o ON o.id=d.order_id LEFT JOIN commands x ON json_extract(x.result,'$.chartPrice.field')='drawing' AND json_extract(x.result,'$.id')=+d.order_id
