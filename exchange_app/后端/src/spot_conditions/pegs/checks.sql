WITH direct AS MATERIALIZED (
 SELECT c.uid,json_extract(c.result,'$.id') plan,j.key leg,j.value terms FROM commands c,json_each(c.result,'$.pegLegs') j
 WHERE json_type(c.result,'$.pegLegs')='object'
), details AS MATERIALIZED (
 SELECT l.working_id,l.owner,l.state,l.plan,l.activation_seq,'takeProfit' leg,l.take_leg source FROM spot_order_lists l WHERE json_type(l.take_leg,'$.pegPriceType')='text'
 UNION ALL SELECT l.working_id,l.owner,l.state,l.plan,l.activation_seq,'stopLoss',l.stop_leg FROM spot_order_lists l WHERE json_type(l.stop_leg,'$.pegPriceType')='text'
), expected AS MATERIALIZED (
 SELECT d.plan,d.uid,d.leg,d.terms FROM direct d
 UNION ALL SELECT l.plan,l.owner,l.leg,json_remove(l.source,'$.execution','$.trigger','$.timeInForce','$.trailingDelta') FROM details l WHERE l.state='activated'
)
SELECT (SELECT count(*) FROM expected e LEFT JOIN spot_condition_peg_legs a ON a.plan=e.plan AND a.leg=e.leg LEFT JOIN spot_plans p ON p.id=a.plan
 WHERE p.uid IS NOT e.uid OR a.terms IS NOT e.terms)
 + (SELECT count(*) FROM spot_condition_peg_legs a WHERE NOT EXISTS(SELECT 1 FROM expected e WHERE e.plan=a.plan AND e.leg=a.leg AND e.terms=a.terms))
 + (SELECT count(*) FROM (SELECT DISTINCT working_id,activation_seq FROM details WHERE state IN('activated','rejected')) d
 LEFT JOIN spot_list_peg_activations x ON x.working_id=d.working_id WHERE x.fill IS NOT d.activation_seq)
 + (SELECT count(*) FROM spot_list_peg_activations x WHERE NOT EXISTS(SELECT 1 FROM details d WHERE d.working_id=x.working_id AND d.activation_seq=x.fill AND d.state IN('activated','rejected')))
 + (SELECT count(*) FROM spot_condition_peg_samples s LEFT JOIN spot_condition_peg_legs a ON a.plan=s.plan AND a.leg=s.leg WHERE a.plan IS NULL)
