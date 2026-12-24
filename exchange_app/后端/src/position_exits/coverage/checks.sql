WITH plans AS (SELECT * FROM exit_plans),
 approvals AS (
 SELECT uid,json_extract(result,'$.id') id FROM commands WHERE json_extract(result,'$.followPosition')=1
 UNION ALL SELECT a.uid,json_extract(l.value,'$.id') FROM commands a,json_each(a.result,'$.exitLevels') l
 WHERE json_type(a.result,'$.exitLevels')='array' AND json_extract(l.value,'$.followPosition')=1),
 children AS (SELECT e.*,SUM(granted) OVER(PARTITION BY parent ORDER BY seq ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) previous
 FROM exit_coverage e WHERE parent IS NOT NULL),
issues AS (
 SELECT g.plan FROM exit_coverage g WHERE NOT EXISTS(SELECT 1 FROM exit_plans p WHERE p.id=g.plan)
 UNION ALL
 SELECT e.plan FROM exit_coverage e JOIN exit_plans p ON p.id=e.plan
 WHERE e.active<>(p.state='armed') OR e.delegated<>COALESCE((SELECT SUM(granted) FROM exit_coverage d WHERE d.parent=e.plan),0)
 OR (p.quantity IS NOT NULL AND e.granted<>p.quantity)
 OR (e.parent IS NULL AND NOT EXISTS(SELECT 1 FROM approvals a WHERE a.uid=p.uid AND a.id=p.id))
 UNION ALL SELECT c.plan FROM children c WHERE NOT EXISTS(SELECT 1 FROM exit_coverage p WHERE p.plan=c.parent)
 OR NOT EXISTS(SELECT 1 FROM exit_coverage p WHERE p.plan=c.root AND p.parent IS NULL AND p.root=p.plan)
 UNION ALL
 SELECT c.plan FROM children c JOIN exit_coverage g ON g.plan=c.parent JOIN plans p ON p.id=g.plan
 JOIN plans x ON x.id=c.plan JOIN contracts lot ON lot.id=x.contract_id
 LEFT JOIN trade_exit_plan_fees pf ON pf.plan=p.id LEFT JOIN trade_exit_plan_fees xf ON xf.plan=x.id
 WHERE g.root<>c.root OR g.seq>=c.seq OR p.contract_id=x.contract_id OR x.symbol<>lot.symbol
 OR x.uid<>CASE x.is_long WHEN 1 THEN lot.buyer ELSE lot.seller END OR x.tier<>p.tier OR x.ladder IS NOT p.ladder OR x.tier_offset>=c.origin_size
 OR c.before_cap<>MIN(c.origin_size-x.tier_offset,g.granted-COALESCE(c.previous,0))+MIN(x.tier_offset,c.origin_size-c.moved)
 OR c.granted<>c.before_cap-MIN(c.before_cap,c.origin_size-c.moved)
 OR (p.uid,p.symbol,p.working,p.strategy,p.is_long,p.high_trigger,p.low_trigger,p.high_limit,p.low_limit,p.high_tif,p.low_tif,p.high_match,p.low_match,p.stp_mode,pf.revision,p.quantity IS NULL)
 IS NOT (x.uid,x.symbol,x.working,x.strategy,x.is_long,x.high_trigger,x.low_trigger,x.high_limit,x.low_limit,x.high_tif,x.low_tif,x.high_match,x.low_match,x.stp_mode,xf.revision,x.quantity IS NULL)
 OR (NOT EXISTS(
     SELECT 1 FROM perp_close_receipts r JOIN fills f ON f.seq=r.fill_seq
     JOIN orders b ON b.id=f.buy JOIN orders s ON s.id=f.sell
     LEFT JOIN contracts bl ON bl.id=b.contract_id LEFT JOIN contracts sl ON sl.id=s.contract_id
     WHERE r.journal=c.journal AND r.origin=p.contract_id AND r.uid<>p.uid
       AND r.order_id=CASE WHEN p.is_long=1 THEN f.buy ELSE f.sell END
       AND f.quantity=c.moved AND f.price=lot.entry AND f.symbol=x.symbol AND f.venue='perp'
       AND lot.buyer=CASE WHEN b.intent='close' THEN bl.buyer ELSE b.uid END
       AND lot.seller=CASE WHEN s.intent='close' THEN sl.seller ELSE s.uid END)
   AND NOT EXISTS(SELECT 1 FROM perp_liquidations l JOIN perp_adl_executions a ON a.seq=l.seq JOIN contracts k ON k.id=l.contract
     WHERE l.journal=c.journal AND a.carried=x.contract_id AND p.contract_id IN(l.origin,a.peer_origin) AND k.quantity=c.moved AND k.exit=lot.entry))
 UNION ALL SELECT c.plan FROM children c JOIN exit_plans p ON p.id=c.parent JOIN exit_plans x ON x.id=c.plan
 LEFT JOIN trailing_terms a ON a.plan_seq=p.seq LEFT JOIN trailing_terms b ON b.plan_seq=x.seq LEFT JOIN trailing_bands bb ON bb.id=b.band
 WHERE (x.strategy='trailing')<>(b.plan_seq IS NOT NULL)
 OR (a.bps,a.activation,a.reference_price,a.reference_ms,a.reference_seq) IS NOT (b.bps,b.activation,b.reference_price,b.reference_ms,b.reference_seq)
 OR (c.inherited_extreme IS NOT NULL AND (b.activated_ms IS NULL OR (a.activated_price,a.activated_ms,a.activated_seq) IS NOT (b.activated_price,b.activated_ms,b.activated_seq)
 OR CASE x.is_long WHEN 1 THEN COALESCE(bb.extreme,b.final_extreme)<c.inherited_extreme ELSE COALESCE(bb.extreme,b.final_extreme)>c.inherited_extreme END))
 UNION ALL SELECT a.id FROM approvals a WHERE NOT EXISTS
 (SELECT 1 FROM exit_coverage e JOIN exit_plans p ON p.id=e.plan WHERE e.parent IS NULL AND e.plan=a.id AND p.uid=a.uid)
) SELECT COUNT(*) FROM issues
