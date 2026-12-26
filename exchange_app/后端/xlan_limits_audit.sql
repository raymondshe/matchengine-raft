-- Recompute each day's running total independently of the online cursor.
WITH running AS (
  SELECT s.*, SUM(MAX(-s.delta,0)) OVER (PARTITION BY uid, ((at_ms+28800000)/86400000)
    ORDER BY seq ROWS UNBOUNDED PRECEDING) spent FROM xlan_settlements s
), settings AS (
  SELECT p.*, __HOLDING_RULE__ AS protection FROM xlan_preferences p
), revisions AS (
  SELECT p.*, COALESCE(margin_mode,mode) m, COALESCE(perp_mode,mode) f,
    LAG(seq) OVER(PARTITION BY uid ORDER BY seq) prior,
    CASE WHEN margin_mode IS NULL THEN 'set_xlan_mode' ELSE 'set_xlan_rules' END kind,
    CASE WHEN margin_mode IS NULL THEN mode ELSE mode||'|'||margin_mode||'|'||perp_mode||'|'||
     reserve||'|'||COALESCE(daily_limit,0)||'|'||after_fill||'|'||at_ms||
     CASE WHEN protection IS NULL THEN '' ELSE '|hold/'||protection END END proof
  FROM settings p
)
SELECT NOT EXISTS(SELECT 1 FROM xlan_limits_start WHERE singleton=1 AND
 (preferences=0 OR EXISTS(SELECT 1 FROM xlan_preferences WHERE seq=preferences)) AND
 (settlements=0 OR EXISTS(SELECT 1 FROM xlan_settlements WHERE seq=settlements)))
 OR EXISTS(SELECT 1 FROM revisions p CROSS JOIN xlan_limits_start x
    LEFT JOIN revisions old ON old.seq=p.prior LEFT JOIN users u ON u.id=p.uid
    WHERE u.role IS NOT 'customer'
    OR (p.seq<=x.preferences AND (p.margin_mode IS NOT NULL OR p.perp_mode IS NOT NULL OR p.reserve<>0 OR p.daily_limit IS NOT NULL))
    OR (p.seq>x.preferences AND (p.margin_mode IS NULL OR p.perp_mode IS NULL))
    OR (p.mode=COALESCE(old.mode,'off') AND p.m=COALESCE(old.m,'off') AND p.f=COALESCE(old.f,'off')
        AND p.reserve=COALESCE(old.reserve,0) AND p.daily_limit IS old.daily_limit
        AND COALESCE(p.protection,'off')=COALESCE(old.protection,'off'))
    OR p.after_fill<COALESCE(old.after_fill,0)
    OR (p.after_fill<>0 AND NOT EXISTS(SELECT 1 FROM fills WHERE seq=p.after_fill))
    OR (SELECT COUNT(*) FROM audit a WHERE a.action IN ('set_xlan_mode','set_xlan_rules') AND a.actor=p.uid AND a.target=CAST(p.seq AS TEXT)
          AND a.action=p.kind AND a.reason=p.proof)<>1)
 OR EXISTS(SELECT 1 FROM audit a WHERE a.action IN ('set_xlan_mode','set_xlan_rules')
   AND NOT EXISTS(SELECT 1 FROM revisions p WHERE p.uid=a.actor AND p.seq=CAST(a.target AS INTEGER)
       AND CAST(p.seq AS TEXT)=a.target AND a.action=p.kind AND a.reason=p.proof))
 OR EXISTS(SELECT 1 FROM running s CROSS JOIN xlan_limits_start x LEFT JOIN revisions p ON p.seq=s.preference
    WHERE p.uid IS NOT s.uid OR (s.seq<=x.settlements AND (s.free_before IS NOT NULL OR s.spent_after IS NOT NULL))
    OR (s.seq>x.settlements AND (s.free_before IS NULL OR s.spent_after IS NOT s.spent
       OR (s.delta<0 AND (s.free_before+s.delta<p.reserve OR s.spent>p.daily_limit)))))
