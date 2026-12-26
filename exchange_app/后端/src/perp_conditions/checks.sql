SELECT
 (SELECT count(*) FROM perp_condition_events e WHERE
    NOT EXISTS(SELECT 1 FROM perp_conditional_orders p WHERE p.event=e.seq)
    OR e.mark_price IS NOT NULL AND NOT EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=e.symbol AND m.observed_ms=e.mark_ms AND m.price=e.mark_price)
    OR e.fill_seq IS NOT NULL AND NOT EXISTS(SELECT 1 FROM fills f WHERE f.seq=e.fill_seq AND f.symbol=e.symbol AND f.venue='perp' AND f.price=e.trade_price AND e.trade_ms=f.created*1000+COALESCE(f.subsecond_ms,0)))
 +(SELECT count(*) FROM perp_conditional_orders p JOIN users u ON u.id=p.uid LEFT JOIN perp_condition_events e ON e.seq=p.event LEFT JOIN orders o ON o.id=p.child
   WHERE (p.state IN ('armed','queued') AND (u.frozen OR u.banned))
    OR p.working='mark' AND NOT EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=p.symbol AND m.observed_ms=p.reference_ms AND m.price=p.reference)
    OR p.working='contract' AND NOT EXISTS(SELECT 1 FROM fills f WHERE f.seq=p.reference_seq AND f.symbol=p.symbol AND f.venue='perp' AND f.price=p.reference AND p.reference_ms=f.created*1000+COALESCE(f.subsecond_ms,0))
    OR p.event IS NOT NULL AND (e.symbol<>p.symbol OR p.protect_bps IS NULL AND e.source<>p.working OR
      CASE p.working WHEN 'mark' THEN e.mark_price ELSE e.trade_price END IS NULL OR
      CASE p.above WHEN 1 THEN (CASE p.working WHEN 'mark' THEN e.mark_price ELSE e.trade_price END)<p.trigger_price ELSE (CASE p.working WHEN 'mark' THEN e.mark_price ELSE e.trade_price END)>p.trigger_price END)
    OR p.protect_bps IS NOT NULL AND (p.rule_revision IS NULL AND p.protect_bps<>500 OR p.rule_revision IS NOT NULL AND NOT EXISTS(SELECT 1 FROM perp_trigger_rules r WHERE r.seq=p.rule_revision AND r.symbol=p.symbol AND r.bps=p.protect_bps))
    OR p.child IS NOT NULL AND (o.uid IS NOT p.uid OR o.venue IS NOT 'perp' OR o.symbol IS NOT p.symbol OR o.intent IS NOT 'open' OR o.side IS NOT p.side OR o.lev IS NOT p.leverage OR o.kind IS NOT p.execution
      OR o.amend_seq=0 AND p.fee_revision<>COALESCE((SELECT t.revision FROM trade_order_fee_editions t WHERE t.order_id=p.child AND t.after_fill=0),0)
      OR o.amend_seq=0 AND (o.quantity IS NOT p.quantity OR p.limit_price IS NOT NULL AND o.price<>p.limit_price)
      OR p.price_match IS NOT NULL AND NOT EXISTS(SELECT 1 FROM order_price_matches s WHERE s.order_id=p.child AND s.revision=0 AND json_extract(s.snapshot,'$.priceMatch')=p.price_match)
      OR p.deadline IS NOT NULL AND NOT EXISTS(SELECT 1 FROM order_deadlines d WHERE d.order_id=p.child AND d.good_till_ms=p.deadline AND d.owner=p.uid))
    OR p.fee_revision<>0 AND NOT EXISTS(SELECT 1 FROM trade_fee_schedules f WHERE f.seq=p.fee_revision AND f.symbol=p.symbol AND f.venue='perp'))
 +(SELECT count(*) FROM commands c LEFT JOIN perp_conditional_orders p ON p.uid=c.uid AND p.id=json_extract(c.result,'$.conditional.id') WHERE json_type(c.result,'$.conditional')='object' AND p.seq IS NULL)
 +(SELECT count(*) FROM perp_trigger_rules r WHERE NOT EXISTS(SELECT 1 FROM commands c WHERE c.uid=r.actor AND json_extract(c.result,'$.triggerRule.symbol')=r.symbol AND json_extract(c.result,'$.triggerRule.revision')=CAST(r.seq AS TEXT) AND json_extract(c.result,'$.triggerRule.bps')=r.bps)
    OR r.previous IS NOT (SELECT MAX(s.seq) FROM perp_trigger_rules s WHERE s.symbol=r.symbol AND s.seq<r.seq))
 +(SELECT count(*) FROM order_cancel_items i JOIN order_cancel_batches b ON b.seq=i.batch LEFT JOIN perp_conditional_orders p ON p.id=i.subject WHERE i.kind='conditional_open'
    AND (p.uid IS NOT b.uid OR p.symbol IS NOT i.symbol OR p.quantity IS NOT i.quantity OR p.side IS NOT i.side OR p.state IS NOT 'cancelled' OR p.reason IS NOT '用户批量撤单' OR i.order_id IS NOT NULL OR i.order_hold<>0 OR i.plan_hold<>0))

 +(SELECT count(*) FROM commands c WHERE json_type(c.result,'$.triggerRule')='object' AND NOT EXISTS(SELECT 1 FROM perp_trigger_rules r WHERE r.actor=c.uid AND CAST(r.seq AS TEXT)=json_extract(c.result,'$.triggerRule.revision')))

 +(SELECT count(*) FROM perp_conditional_orders p WHERE p.state='queued' AND NOT EXISTS(SELECT 1 FROM perp_conditional_dispatch q WHERE q.symbol=p.symbol)
       AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=p.symbol AND r.stage<>'done'))
