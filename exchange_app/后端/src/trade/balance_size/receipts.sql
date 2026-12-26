-- The stored JSON ID is a string. Unary + preserves the ID and removes the column's
-- TEXT affinity so SQLite can seek the expression index for this single order.
SELECT s.*,o.uid,o.wallet,o.side,o.venue,o.intent,o.symbol,o.lev,
        COALESCE((SELECT old_price FROM order_amendments WHERE original=s.order_id ORDER BY seq LIMIT 1),o.price) initial_price,
        COALESCE((SELECT old_total FROM order_amendments WHERE original=s.order_id ORDER BY seq LIMIT 1),o.quantity) initial_size,
        x.uid signer,x.result,m.uid move_owner,m.wallet move_wallet,m.asset move_asset,m.ref move_ref,
        m.free_delta,m.held_delta,m.free_after,f.symbol fee_symbol,f.venue fee_venue,f.maker_ppm,f.taker_ppm
        FROM order_balance_sizes s LEFT JOIN orders o ON o.id=s.order_id LEFT JOIN movements m ON m.seq=s.hold_move
        LEFT JOIN trade_fee_schedules f ON f.seq=s.fee_revision
        LEFT JOIN commands x ON json_type(x.result,'$.balanceSizing')='object' AND json_extract(x.result,'$.id')=+s.order_id
