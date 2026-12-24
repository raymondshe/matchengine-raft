-- Validate both directions of each ledger link. Old 3x accounts have no check
-- rows. Never apply a newly raised or lowered limit to an earlier movement.
WITH rules AS (
 SELECT r.*,LAG(factor,1,6) OVER w old_factor,LAG(after_move,1,0) OVER w last_move,
 ROW_NUMBER() OVER w expected FROM margin_limits r
 WINDOW w AS (PARTITION BY uid,symbol ORDER BY seq)
)
SELECT EXISTS(
 SELECT 1 FROM rules r LEFT JOIN users u ON u.id=r.uid
 LEFT JOIN commands k ON k.uid=r.uid AND k.nonce=r.nonce
 WHERE u.role IS NOT 'customer' OR r.revision<>r.expected OR r.previous<>r.old_factor
 OR r.last_move>r.after_move OR (r.after_move>0 AND NOT EXISTS(SELECT 1 FROM movements WHERE seq=r.after_move))
 OR NOT json_valid(k.result) OR json_extract(k.result,'$.owner') IS NOT r.uid
 OR json_extract(k.result,'$.marginLimit.id') IS NOT r.id
 OR json_extract(k.result,'$.marginLimit.symbol') IS NOT r.symbol
 OR json_extract(k.result,'$.marginLimit.asset') IS NOT r.symbol
 OR json_extract(k.result,'$.marginLimit.wallet') IS NOT 'margin:'||r.symbol
 OR json_extract(k.result,'$.marginLimit.created') IS NOT r.changed_ms/1000
 OR json_extract(k.result,'$.marginLimit.amount') IS NOT json_extract(k.result,'$.marginLimit.factor')
 OR json_extract(k.result,'$.marginLimit.state') IS NOT CASE WHEN r.factor<r.previous THEN 'lowered' ELSE 'raised' END
 OR json_extract(k.result,'$.marginLimit.changedMs') IS NOT r.changed_ms
 OR json_extract(k.result,'$.marginLimit.revision') IS NOT CAST(r.revision AS TEXT)
 OR json_extract(k.result,'$.marginLimit.factor') IS NOT CASE r.factor WHEN 2 THEN '1' WHEN 3 THEN '1.5' WHEN 4 THEN '2' WHEN 5 THEN '2.5' WHEN 6 THEN '3' END
 OR json_extract(k.result,'$.marginLimit.previous') IS NOT CASE r.previous WHEN 2 THEN '1' WHEN 3 THEN '1.5' WHEN 4 THEN '2' WHEN 5 THEN '2.5' WHEN 6 THEN '3' END
 OR (SELECT count(*) FROM audit a WHERE a.action='margin_limit' AND a.target=r.id AND a.actor=r.uid
     AND a.reason=r.symbol||'|'||r.revision||'|'||r.previous||'|'||r.factor||'|'||r.after_move||'|'||r.changed_ms)<>1)
 OR (SELECT count(*) FROM audit WHERE action='margin_limit')<>(SELECT COUNT(*) FROM margin_limits)
 OR EXISTS(SELECT 1 FROM commands k WHERE json_valid(k.result) AND json_type(k.result,'$.marginLimit.id')='text'
   AND NOT EXISTS(SELECT 1 FROM margin_limits r WHERE r.uid=k.uid AND r.nonce=k.nonce))
 OR EXISTS(SELECT 1 FROM movements m
    WHERE m.wallet GLOB 'margin:*' AND m.reason IN('逐仓借款','账户划出')
    AND (SELECT factor FROM margin_limits r WHERE r.uid=m.uid AND r.symbol=substr(m.wallet,8)
       AND r.after_move<m.seq ORDER BY r.after_move DESC,r.seq DESC LIMIT 1)<6
    AND NOT EXISTS(SELECT 1 FROM margin_limit_checks WHERE movement=m.seq))
 OR EXISTS(SELECT 1 FROM margin_limit_checks x LEFT JOIN margin_limits r ON r.seq=x.rule
    LEFT JOIN movements m ON m.seq=x.movement
    WHERE r.uid IS NULL OR r.factor>=6 OR m.uid IS NOT r.uid OR m.wallet IS NOT 'margin:'||r.symbol
    OR m.asset IS NOT x.asset OR m.ref IS NOT x.ref OR m.held_delta<>0 OR m.free_delta<>x.delta
    OR x.asset NOT IN('USDT',r.symbol) OR m.reason IS NOT CASE WHEN x.delta>0 THEN '逐仓借款' ELSE '账户划出' END
    OR r.seq IS NOT (SELECT n.seq FROM margin_limits n WHERE n.uid=r.uid AND n.symbol=r.symbol AND n.after_move<m.seq ORDER BY n.after_move DESC,n.seq DESC LIMIT 1)
    OR (x.mark>0 AND NOT EXISTS(SELECT 1 FROM spot_reference_samples s WHERE s.symbol=r.symbol AND s.observed_ms=x.observed AND s.price=x.mark))
    OR x.checked_ms/1000>m.created OR (x.mark>0 AND (x.checked_ms-x.observed NOT BETWEEN 0 AND 90000))
    OR (SELECT count(*) FROM margin_limit_debts d WHERE d.event=x.seq)<>2
    OR (x.delta>0 AND NOT EXISTS(SELECT 1 FROM margin_loan_events l WHERE l.reference=x.ref AND l.uid=r.uid
        AND l.asset=x.asset AND l.symbol=r.symbol AND l.amount=x.delta AND l.action='borrow')))
 OR EXISTS(SELECT 1 FROM margin_limit_debts d LEFT JOIN margin_limit_checks x ON x.seq=d.event
    LEFT JOIN margin_limits r ON r.seq=x.rule LEFT JOIN margin_loan_events e ON e.seq=d.loan_event
    WHERE x.seq IS NULL OR d.asset NOT IN('USDT',r.symbol) OR d.evaluated<>x.checked_ms/1000
    OR d.through_event IS NOT (SELECT max(other.through_event) FROM margin_limit_debts other WHERE other.event=d.event)
    OR d.loan_event IS NOT (SELECT max(n.seq) FROM margin_loan_events n WHERE n.uid=r.uid AND n.symbol=r.symbol AND n.asset=d.asset AND n.seq>0 AND n.seq<=d.through_event)
    OR (d.through_event>0 AND NOT EXISTS(SELECT 1 FROM margin_loan_events n WHERE n.seq=d.through_event))
    OR (x.delta>0 AND d.through_event<>COALESCE((SELECT max(seq) FROM margin_loan_events WHERE seq<(SELECT seq FROM margin_loan_events WHERE reference=x.ref)),0))
    OR (CASE WHEN e.action IN ('borrow','repay') THEN e.reference END) IS NOT (
           SELECT m.ref FROM movements m WHERE m.uid=r.uid AND m.wallet='margin:'||r.symbol AND m.asset=d.asset
           AND m.reason IN ('逐仓借款','逐仓还款') AND m.seq<x.movement ORDER BY m.seq DESC LIMIT 1)
    OR COALESCE(e.principal_after,0)<>d.principal OR COALESCE(e.interest_after,0)<>d.interest
    OR (d.loan_event IS NULL AND (d.updated<>0 OR d.carry<>0)))
