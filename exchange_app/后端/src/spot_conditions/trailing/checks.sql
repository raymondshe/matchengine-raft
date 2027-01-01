WITH direct AS MATERIALIZED (
 SELECT c.uid owner,json_extract(c.result,'$.id') plan,j.key leg,json_extract(j.value,'$.trailingDelta') delta,
 json_extract(j.value,'$.activationPrice') gate FROM commands c,json_each(c.result,'$.trailingLegs') j
 WHERE json_type(c.result,'$.trailingLegs')='object'
), pending AS MATERIALIZED (
 SELECT working_id,owner,state,plan,activation_seq,'takeProfit' leg,take_leg term FROM spot_order_lists WHERE json_type(take_leg,'$.trailingDelta')='integer'
 UNION ALL SELECT working_id,owner,state,plan,activation_seq,'stopLoss',stop_leg FROM spot_order_lists WHERE json_type(stop_leg,'$.trailingDelta')='integer'
), expected AS MATERIALIZED (
 SELECT * FROM direct UNION ALL SELECT owner,plan,leg,json_extract(term,'$.trailingDelta'),json_extract(term,'$.trigger') FROM pending WHERE state='activated'
), recorded AS MATERIALIZED (
 SELECT l.plan,l.leg,l.delta,p.uid owner,
 CASE WHEN l.activation IS NULL THEN NULL WHEN l.activation%100000000=0 THEN CAST(l.activation/100000000 AS TEXT)
 ELSE printf('%d.%s',l.activation/100000000,rtrim(printf('%08d',l.activation%100000000),'0')) END gate
 FROM spot_trail_legs l JOIN spot_plans p ON p.id=l.plan
)
SELECT (SELECT count(*) FROM expected e WHERE NOT EXISTS(SELECT 1 FROM recorded a WHERE a.plan=e.plan AND a.leg=e.leg AND a.owner=e.owner AND a.delta IS e.delta AND a.gate IS e.gate))
 + (SELECT count(*) FROM recorded a WHERE (SELECT count(*) FROM expected e WHERE a.plan=e.plan AND a.leg=e.leg)<>1)
 + (SELECT count(*) FROM (SELECT DISTINCT working_id,activation_seq FROM pending WHERE state IN('activated','rejected')) l
 LEFT JOIN spot_trail_list_activations a ON a.working_id=l.working_id WHERE a.fill IS NOT l.activation_seq)
 + (SELECT count(*) FROM spot_trail_list_activations a WHERE NOT EXISTS(SELECT 1 FROM pending l WHERE l.working_id=a.working_id AND l.activation_seq=a.fill AND l.state IN('activated','rejected')))
 + (SELECT count(*) FROM spot_trail_resolutions r JOIN spot_plans p ON p.id=r.plan
 WHERE p.winner IS NOT r.winner OR p.observed_seq IS NOT r.fill OR NOT EXISTS(SELECT 1 FROM spot_trail_hits h WHERE h.plan=r.plan AND h.fill=r.fill))
 + (SELECT count(*) FROM spot_trail_bands b LEFT JOIN fills f ON f.seq=b.extreme_fill WHERE f.venue IS NOT 'spot' OR f.symbol IS NOT b.symbol OR f.price IS NOT b.extreme
 OR NOT EXISTS(SELECT 1 FROM spot_trail_legs l WHERE l.band=b.id AND l.end_fill IS NULL AND l.delta=b.delta AND l.symbol=b.symbol AND l.side=b.side))
 + (SELECT count(*) FROM (SELECT id FROM spot_trail_bands GROUP BY symbol,side,delta,extreme_fill HAVING count(*)<>1))
 + (SELECT count(*) FROM spot_trail_hits h LEFT JOIN spot_trail_resolutions r ON r.plan=h.plan AND r.fill=h.fill
 LEFT JOIN spot_trail_legs l ON l.plan=h.plan AND l.leg=h.leg WHERE l.plan IS NULL OR r.plan IS NULL)
 + (SELECT count(*) FROM spot_trail_legs l LEFT JOIN spot_plans p ON p.id=l.plan WHERE p.id IS NULL)
