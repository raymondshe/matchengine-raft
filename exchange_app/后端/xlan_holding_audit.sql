-- This check is shared by the fee and wallet reconciliation paths.
WITH tiers(rule,amount) AS (VALUES('off',0),('vip1',5000000),('vip2',50000000),('vip3',500000000),('vip4',5000000000),('vip5',25000000000))
SELECT NOT EXISTS(SELECT 1 FROM xlan_holding_start h JOIN xlan_limits_start x USING(singleton)
 WHERE h.preferences>=x.preferences AND h.settlements>=x.settlements AND h.singleton=1
 AND (h.preferences=0 OR EXISTS(SELECT 1 FROM xlan_preferences WHERE seq=h.preferences))
 AND (h.settlements=0 OR EXISTS(SELECT 1 FROM xlan_settlements WHERE seq=h.settlements)))
 OR EXISTS(SELECT 1 FROM xlan_preferences p CROSS JOIN xlan_holding_start h
  WHERE (p.seq<=h.preferences)<>(p.holding_rule IS NULL)
   OR (p.holding_rule<>'follow' AND p.holding_rule NOT IN(SELECT rule FROM tiers)))
 OR EXISTS(SELECT 1 FROM xlan_settlements s CROSS JOIN xlan_holding_start h
   LEFT JOIN xlan_preferences p ON p.seq=s.preference AND p.uid=s.uid
   WHERE p.seq IS NULL OR (s.seq<=h.settlements)<>(s.holding_floor IS NULL)
   OR (s.seq<=h.settlements AND p.seq>h.preferences)
   OR (s.delta<0 AND s.before_amount+s.delta<s.holding_floor)
   OR (s.seq>h.settlements AND s.holding_floor IS NOT
     CASE WHEN p.holding_rule='follow' THEN (SELECT MAX(amount) FROM tiers WHERE amount<=s.before_amount)
     ELSE (SELECT amount FROM tiers WHERE rule=COALESCE(p.holding_rule,'off')) END))
