WITH receipts AS (
 SELECT uid,json_extract(result,'$.id') id,COALESCE(json_extract(result,'$.exitProtection.revision'),json_extract(result,'$.entryExit.exitProtection.revision')) revision,
 COALESCE(json_extract(result,'$.exitProtection.bps'),json_extract(result,'$.entryExit.exitProtection.bps')) bps,
 json_type(result,'$.entryExit.exitProtection') IS 'object' attached FROM commands
 WHERE json_type(result,'$.exitProtection')='object' OR json_type(result,'$.entryExit.exitProtection')='object'
 UNION ALL SELECT a.uid,json_extract(l.value,'$.id'),json_extract(l.value,'$.exitProtection.revision'),json_extract(l.value,'$.exitProtection.bps'),0
 FROM commands a,json_each(a.result,'$.exitLevels') l WHERE json_type(a.result,'$.exitLevels')='array' AND json_type(l.value,'$.exitProtection')='object'
), issues AS (
 SELECT r.id FROM receipts r LEFT JOIN exit_spread_terms t ON t.id=r.id LEFT JOIN exit_plans p ON p.seq=t.plan LEFT JOIN perp_entry_exits e ON e.seq=t.entry
 WHERE t.id IS NULL OR COALESCE(p.uid,e.uid) IS NOT r.uid OR (t.entry IS NOT NULL)<>r.attached
 OR CAST(COALESCE(t.revision,0) AS TEXT) IS NOT r.revision OR t.bps IS NOT r.bps
 UNION ALL SELECT t.id FROM exit_spread_terms t LEFT JOIN exit_plans p ON p.seq=t.plan LEFT JOIN perp_entry_exits e ON e.seq=t.entry
 LEFT JOIN exit_coverage c ON c.plan=t.id LEFT JOIN exit_spread_terms parent ON parent.id=c.parent
 WHERE t.id IS NOT COALESCE(p.id,e.order_id) OR (p.seq IS NOT NULL AND p.strategy<>'fixed') OR (t.edit_confirmed=1 AND p.state IS NOT 'replaced')
 OR (t.revision IS NULL AND t.bps<>500) OR (t.revision IS NOT NULL AND NOT EXISTS(SELECT 1 FROM perp_trigger_rules r WHERE r.seq=t.revision AND r.bps=t.bps AND r.symbol=COALESCE(p.symbol,e.symbol)))
 OR (c.parent IS NULL AND NOT EXISTS(SELECT 1 FROM receipts a WHERE a.id=t.id)) OR (c.parent IS NOT NULL AND (parent.id IS NULL OR parent.revision IS NOT t.revision OR parent.bps<>t.bps))
 UNION ALL SELECT c.plan FROM exit_coverage c JOIN exit_spread_terms parent ON parent.id=c.parent WHERE NOT EXISTS(SELECT 1 FROM exit_spread_terms t WHERE t.id=c.plan)
 UNION ALL SELECT t.id FROM exit_spread_terms t JOIN exit_spread_authorizations a ON a.id=t.id AND a.target IS NOT NULL LEFT JOIN exit_spread_levels l ON l.terms=t.id AND l.leg=a.leg
 WHERE l.seq IS NULL OR l.bps<>t.bps OR (l.symbol,l.working,l.above,l.target)<>(a.symbol,a.working,a.above,a.target)
 OR l.active<>CASE WHEN a.live=2 THEN 2 ELSE (a.live AND l.matched IS NULL AND (t.plan IS NULL OR NOT EXISTS(SELECT 1 FROM exit_spread_levels s WHERE s.terms=t.id AND s.matched IS NOT NULL))) END
 UNION ALL SELECT l.terms FROM exit_spread_levels l WHERE NOT EXISTS(SELECT 1 FROM exit_spread_authorizations a WHERE a.id=l.terms AND a.leg=l.leg AND a.target IS NOT NULL)
 UNION ALL SELECT l.terms FROM exit_spread_levels l JOIN exit_spread_samples s ON s.seq IN(l.held,l.matched)
 WHERE s.symbol<>l.symbol OR (l.held IS NOT NULL AND l.matched IS NOT NULL AND l.held>=l.matched)
 OR CASE l.above WHEN 1 THEN CASE l.working WHEN 'mark' THEN s.mark_price ELSE s.trade_price END<l.target ELSE CASE l.working WHEN 'mark' THEN s.mark_price ELSE s.trade_price END>l.target END
 -- Compare integer atoms without multiplying a full price by the basis-point denominator.
 OR ((s.seq IS l.matched)<>(abs(s.mark_price-s.trade_price)<=(s.trade_price/10000)*l.bps+((s.trade_price%10000)*l.bps)/10000))
 UNION ALL SELECT s.seq FROM exit_spread_samples s
 WHERE NOT EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=s.symbol AND m.observed_ms=s.mark_ms AND m.price=s.mark_price)
 OR NOT EXISTS(SELECT 1 FROM fills f WHERE f.seq=s.fill_seq AND f.symbol=s.symbol AND f.venue='perp' AND f.price=s.trade_price AND f.created*1000+COALESCE(f.subsecond_ms,0)=s.trade_ms)
 OR NOT EXISTS(SELECT 1 FROM exit_spread_levels l WHERE l.held=s.seq OR l.matched=s.seq)
 UNION ALL SELECT p.id FROM exit_plans p JOIN exit_spread_terms t ON t.plan=p.seq
 WHERE (p.leg IS NOT NULL OR p.order_id IS NOT NULL OR p.state='triggered') AND NOT EXISTS(
 SELECT 1 FROM exit_spread_matches m WHERE m.terms=p.id AND m.leg=p.leg AND m.price=p.observed_price AND m.at_ms=p.observed_ms AND m.observed_seq IS p.observed_seq)
 UNION ALL SELECT e.order_id FROM perp_entry_attempts a JOIN exit_spread_terms t ON t.entry=a.parent JOIN perp_entry_exits e ON e.seq=t.entry
 WHERE NOT EXISTS(SELECT 1 FROM exit_spread_matches m WHERE m.terms=e.order_id AND m.leg=a.leg AND m.price=a.price AND m.at_ms=a.observed_ms AND m.observed_seq IS a.fill_seq)
 UNION ALL SELECT t.id FROM exit_spread_terms t JOIN exit_spread_levels l ON l.terms=t.id WHERE t.plan IS NOT NULL AND l.matched IS NOT NULL GROUP BY t.id HAVING COUNT(*)>1
)
SELECT (SELECT COUNT(*) FROM issues)+(SELECT COUNT(*) FROM exit_spread_intake)
