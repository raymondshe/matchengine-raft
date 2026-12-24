-- Each new portion must trace back to a fill or a same-owner prevention.
WITH bad_order AS (
 SELECT 1 FROM iceberg_receipts i
 LEFT JOIN orders o ON o.id=i.order_id LEFT JOIN commands c ON c.uid=i.uid AND c.nonce=i.nonce
 WHERE o.id IS NULL OR o.uid<>i.uid OR o.price<>i.price OR o.quantity<>i.quantity
 OR o.wallet<>i.wallet OR o.side<>i.side OR o.symbol<>i.symbol OR o.created<>i.created
 OR o.time_in_force<>i.policy OR o.venue<>'spot' OR o.kind<>'limit' OR o.iceberg_qty<>i.peak
 OR c.fingerprint IS NOT i.fingerprint OR json_extract(c.result,'$.id') IS NOT i.order_id
 OR json_extract(c.result,'$.iceberg.parts') IS NOT 1+(i.quantity-1)/i.peak
 OR o.remaining NOT BETWEEN 0 AND o.quantity OR o.stp_prevented>o.quantity-o.remaining
 OR o.state='filled' AND o.remaining<>0
 OR o.state='open' AND (o.remaining<=0 OR o.reserve<>CASE i.side WHEN 'buy' THEN (o.remaining/1000)*(o.price/100000) ELSE o.remaining END)
 OR o.state<>'open' AND o.reserve<>0
 OR o.quantity-o.remaining-o.stp_prevented <> CASE i.side
  WHEN 'buy' THEN (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=i.order_id)
  ELSE (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE sell=i.order_id) END
 OR o.stp_prevented<>(SELECT COALESCE(SUM(taker_removed),0) FROM prevented_matches WHERE taker=i.order_id)
                  +(SELECT COALESCE(SUM(maker_removed),0) FROM prevented_matches WHERE maker=i.order_id)
 OR o.iceberg_turn<>COALESCE((SELECT seq FROM iceberg_refills r WHERE r.order_id=i.order_id ORDER BY part DESC LIMIT 1),0)
 OR o.queue_anchor IS NOT (SELECT anchor FROM iceberg_refills r WHERE r.seq=o.iceberg_turn)
 OR o.remaining>0 AND 1+(i.quantity-o.remaining)/i.peak<>COALESCE((SELECT part FROM iceberg_refills r WHERE r.seq=o.iceberg_turn),1)
 OR o.remaining=0 AND o.state='filled' AND 1+(i.quantity-1)/i.peak<>COALESCE((SELECT part FROM iceberg_refills r WHERE r.seq=o.iceberg_turn),1)
),
bad_refill AS (
 SELECT 1 FROM iceberg_refills r LEFT JOIN orders o ON r.order_id=o.id
 LEFT JOIN fills f ON f.seq=r.fill_seq LEFT JOIN prevented_matches p ON p.seq=r.stp_seq
 WHERE o.id IS NULL OR o.iceberg_qty<=0 OR r.anchor<o.seq OR r.remaining<o.remaining
 OR r.before_qty>o.quantity OR r.prevented>o.stp_prevented
 OR r.part<>1+(o.quantity-r.remaining)/o.iceberg_qty
 OR r.visible<>min(r.remaining,o.iceberg_qty-(o.quantity-r.remaining)%o.iceberg_qty)
 OR 1+(o.quantity-r.before_qty)/o.iceberg_qty<>COALESCE(
    (SELECT part FROM iceberg_refills prev WHERE prev.order_id=r.order_id AND prev.seq<r.seq ORDER BY seq DESC LIMIT 1),1)
 OR r.fill_seq IS NOT NULL AND (
   f.seq IS NULL OR (f.buy<>r.order_id AND f.sell<>r.order_id) OR r.at_ms<>f.created*1000+f.subsecond_ms
   OR r.before_qty-r.remaining<>f.quantity OR (o.quantity-r.remaining)%o.iceberg_qty<>0
   OR o.quantity-r.remaining-r.prevented<>CASE o.side
    WHEN 'buy' THEN (SELECT SUM(quantity) FROM fills WHERE buy=o.id AND seq<=f.seq)
    ELSE (SELECT SUM(quantity) FROM fills WHERE sell=o.id AND seq<=f.seq) END)
 OR r.stp_seq IS NOT NULL AND (
   p.seq IS NULL OR p.mode<>'DECREMENT' OR r.at_ms<>p.created_ms
   OR r.before_qty IS NOT CASE r.order_id WHEN p.maker THEN p.maker_left WHEN p.taker THEN p.taker_left END
   OR r.before_qty-r.remaining<>p.maker_removed
   OR r.prevented<>(SELECT COALESCE(SUM(taker_removed),0) FROM prevented_matches WHERE taker=r.order_id AND seq<=p.seq)
                 +(SELECT COALESCE(SUM(maker_removed),0) FROM prevented_matches WHERE maker=r.order_id AND seq<=p.seq))
),
touched AS (
 SELECT DISTINCT symbol,side,price FROM iceberg_receipts
),
expected AS (
 SELECT t.symbol,t.side,t.price,COALESCE(SUM(o.book_left/100000000),0) whole,COALESCE(SUM(o.book_left%100000000),0) atoms
 FROM touched t LEFT JOIN orders o ON o.venue='spot' AND o.state='open' AND o.symbol=t.symbol AND o.side=t.side AND o.price=t.price
 AND EXISTS (SELECT 1 FROM users WHERE id=o.uid AND banned=0 AND frozen=0)
 GROUP BY t.symbol,t.side,t.price
)
SELECT NOT EXISTS(SELECT 1 FROM bad_order)
 AND NOT EXISTS(SELECT 1 FROM bad_refill)
 AND NOT EXISTS(SELECT 1 FROM expected e LEFT JOIN depth_levels d ON d.venue='spot' AND d.symbol=e.symbol AND d.side=e.side AND d.price=e.price
   WHERE COALESCE(d.units,0)<>e.whole+e.atoms/100000000 OR COALESCE(d.atoms,0)<>e.atoms%100000000)
 AND NOT EXISTS(SELECT 1 FROM orders o WHERE o.iceberg_qty>0 AND NOT EXISTS(SELECT 1 FROM iceberg_receipts i WHERE i.order_id=o.id));
