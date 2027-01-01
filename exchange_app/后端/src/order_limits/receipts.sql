WITH receipts AS (
 SELECT uid,nonce,json_extract(result,'$.id') id,json_extract(result,'$.timeInForce') tif,
 json_extract(result,'$.orderCapacity') proof, json_array_length(result,'$.exitLevels') levels FROM commands WHERE json_type(result,'$.orderCapacity')='object'
)
SELECT c.id,c.uid,c.tif,c.proof,c.levels,
 COALESCE(o.uid,p.uid,k.uid,f.uid) recorded_owner,COALESCE(o.symbol,p.symbol,k.symbol,f.symbol) recorded_symbol,
 COALESCE(o.wallet,p.wallet,CASE WHEN k.id IS NOT NULL OR f.id IS NOT NULL THEN 'futures' END) recorded_wallet,
 CASE WHEN l.working_id IS NOT NULL THEN 'spot_order_list' WHEN e.order_id IS NOT NULL THEN 'perp_entry_order'
 WHEN o.id IS NOT NULL THEN 'order' WHEN p.id IS NOT NULL THEN 'spot_condition' WHEN k.id IS NOT NULL THEN 'position_exit' WHEN f.id IS NOT NULL THEN 'perp_conditional' END recorded_kind,
 COALESCE(o.venue='perp' AND o.intent='close' AND (o.kind='market' OR c.tif IN ('IOC','FOK')),0) immediate,
 (l.take_leg IS NOT NULL)+(l.stop_leg IS NOT NULL)+(e.take_price IS NOT NULL)+(e.stop_price IS NOT NULL) pending_legs,
 COALESCE(json_extract(l.take_leg,'$.execution')='maker',0) maker_leg,
 CASE WHEN json_extract(c.proof,'$.revision')='0' THEN '0' ELSE CAST(v.seq AS TEXT) END expected_revision,
 COALESCE(v.max_orders,d.orders) max_orders,COALESCE(v.max_algo,d.algo) max_algo,COALESCE(v.max_lists,d.lists) max_lists
FROM receipts c LEFT JOIN orders o ON o.id=c.id LEFT JOIN spot_plans p ON p.id=c.id
 LEFT JOIN exit_plans k ON k.id=c.id LEFT JOIN perp_conditional_orders f ON f.id=c.id
 LEFT JOIN spot_order_lists l ON l.working_id=o.id LEFT JOIN perp_entry_exits e ON e.order_id=o.id
 LEFT JOIN order_limit_defaults d ON d.scope=json_extract(c.proof,'$.scope')
 LEFT JOIN order_limit_versions v ON v.seq=CAST(json_extract(c.proof,'$.revision') AS INTEGER)
 AND v.scope=d.scope AND v.symbol=json_extract(c.proof,'$.symbol');
