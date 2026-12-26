WITH sized AS MATERIALIZED (
 SELECT s.*,p.uid,p.symbol,p.wallet,p.side,p.maker_id,p.child_id,p.quantity current_total,
 s.old_total-s.old_left+s.new_left next_total,s.book_before-s.book_after+s.extra_before-s.extra_after released,
 LEAD(s.old_total) OVER (PARTITION BY s.plan ORDER BY s.seq) later_total
 FROM spot_condition_reductions s JOIN spot_plans p ON p.id=s.plan
), entries AS MATERIALIZED (
 SELECT ref,COUNT(*) n,uid,wallet,asset,free_delta,held_delta FROM movements WHERE reason='条件委托减量解冻' GROUP BY ref
)
SELECT COUNT(*) n,COUNT(s.order_id) book,
 (SELECT count(*) FROM entries e WHERE NOT EXISTS(SELECT 1 FROM spot_condition_reductions s WHERE s.reference=e.ref))
 + COALESCE(SUM(s.next_total IS NOT COALESCE(s.later_total,s.current_total) OR s.released<=0
 OR e.n IS NOT 1 OR e.free_delta IS NOT s.released OR e.held_delta IS NOT -s.released OR e.uid IS NOT s.uid
 OR e.wallet IS NOT s.wallet OR e.asset IS NOT CASE s.side WHEN 'buy' THEN 'USDT' ELSE s.symbol END
 OR f.venue IS NOT 'spot' OR f.symbol IS NOT s.symbol
 OR s.order_id IS NOT CASE s.stage WHEN 'armed' THEN s.maker_id ELSE s.child_id END
 OR (s.order_id IS NOT NULL AND (o.uid IS NOT s.uid OR o.side IS NOT s.side OR o.wallet IS NOT s.wallet OR o.symbol IS NOT s.symbol))
 OR json_extract(d.result,'$.kind') IS NOT 'reduce_spot_condition' OR json_extract(d.result,'$.reference') IS NOT s.reference
 OR json_extract(d.result,'$.marketSeq') IS NOT CAST(s.market_seq AS TEXT) OR json_extract(d.result,'$.revision') IS NOT CAST(s.seq AS TEXT)
 OR json_extract(d.result,'$.id') IS NOT s.plan),0) differences
FROM sized s LEFT JOIN entries e ON e.ref=s.reference LEFT JOIN fills f ON f.seq=s.market_seq
 LEFT JOIN orders o ON o.id=s.order_id LEFT JOIN commands d ON d.uid=s.uid AND d.nonce=s.nonce
