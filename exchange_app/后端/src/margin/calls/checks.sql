SELECT 'rule_order' issue,r.nonce id FROM margin_call_rules r LEFT JOIN margin_call_rules p ON p.uid=r.uid AND p.symbol=r.symbol AND p.revision=r.revision-1
 WHERE (r.revision=1 AND r.threshold=122 AND r.hours=24) OR
 (r.revision>1 AND (p.seq IS NULL OR p.seq>=r.seq OR p.after_notice>r.after_notice OR r.changed_ms-p.changed_ms<3600000 OR (p.threshold=r.threshold AND p.hours=r.hours)))
UNION ALL
SELECT 'missing_rule',k.nonce FROM commands k LEFT JOIN margin_call_rules r ON r.uid=k.uid AND r.nonce=k.nonce
 WHERE json_type(k.result,'$.callSettings') IS NOT NULL AND r.seq IS NULL
UNION ALL
SELECT 'terms',n.id FROM margin_call_notices n LEFT JOIN margin_call_rules r ON r.seq=n.rule
 WHERE (n.rule IS NOT NULL AND (r.uid IS NOT n.uid OR r.symbol IS NOT n.symbol OR n.seq<=r.after_notice OR r.changed_ms>n.created_ms))
 OR COALESCE(r.threshold,122)<>n.threshold OR COALESCE(r.hours,24)<>n.hours
 OR EXISTS(SELECT 1 FROM margin_call_rules s WHERE s.uid=n.uid AND s.symbol=n.symbol AND s.revision=COALESCE(r.revision,0)+1 AND n.seq>s.after_notice)
 OR (n.created_ms-n.observed_ms) NOT BETWEEN 0 AND 90000
 OR EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=n.symbol AND m.observed_ms=n.observed_ms AND m.price<>n.mark)
UNION ALL
SELECT 'cycle',n.id FROM margin_call_notices n JOIN margin_call_cycles c ON c.seq=n.cycle LEFT JOIN margin_call_notices p ON p.seq=n.previous
 WHERE c.uid<>n.uid OR c.symbol<>n.symbol OR n.created_ms<c.opened_ms OR n.created_ms>c.closed_ms
 OR n.previous IS NOT (SELECT max(t.seq) FROM margin_call_notices t WHERE t.cycle=n.cycle AND t.seq<n.seq)
 OR (p.seq IS NULL AND n.created_ms<>c.opened_ms)
 OR (p.seq IS NOT NULL AND (p.created_ms>n.created_ms OR (n.created_ms-p.created_ms<n.hours*3600000 AND NOT(n.event='liquidation' AND p.event='call'))))
UNION ALL
SELECT 'cycle_state',CAST(c.seq AS TEXT) FROM margin_call_cycles c WHERE
 NOT EXISTS(SELECT 1 FROM margin_call_notices n WHERE n.cycle=c.seq)
 OR (c.closed_ms IS NULL AND NOT EXISTS(SELECT 1 FROM loans WHERE uid=c.uid AND symbol=c.symbol AND (principal>0 OR interest>0)))
 OR EXISTS(SELECT 1 FROM margin_call_cycles x WHERE x.uid=c.uid AND x.symbol=c.symbol AND x.seq<c.seq AND (x.closed_ms IS NULL OR x.closed_ms>c.opened_ms))
UNION ALL
SELECT 'mail',n.id FROM margin_call_notices n LEFT JOIN margin_call_delivery d ON d.seq=n.seq WHERE d.seq IS NULL OR d.ready_ms<n.created_ms
 OR (d.state='sent' AND (d.attempts<1 OR d.delivered_ms<n.created_ms OR d.transport NOT IN('smtp','local-mailbox')))
UNION ALL
SELECT 'wallet_snapshot',n.id FROM margin_call_notices n CROSS JOIN (SELECT 0 base UNION ALL SELECT 1) coin
 LEFT JOIN movements m ON m.seq=(SELECT t.seq FROM movements t WHERE t.uid=n.uid AND t.wallet='margin:'||n.symbol
     AND t.asset=CASE coin.base WHEN 1 THEN n.symbol ELSE 'USDT' END AND t.seq<=n.journal_before ORDER BY t.seq DESC LIMIT 1)
 WHERE COALESCE(m.free_after,0)<>CASE coin.base WHEN 1 THEN n.base_free ELSE n.quote_free END
   OR COALESCE(m.held_after,0)<>CASE coin.base WHEN 1 THEN n.base_held ELSE n.quote_held END
UNION ALL
SELECT 'missing_debt',n.id FROM margin_call_notices n WHERE (SELECT count(*) FROM margin_call_debt_checks c WHERE c.event=n.seq)<>2
UNION ALL
SELECT 'loan_checkpoint',n.id FROM margin_call_debt_checks c JOIN margin_call_notices n ON n.seq=c.event LEFT JOIN margin_loan_events e ON e.seq=c.loan_event
 WHERE c.asset NOT IN ('USDT',n.symbol) OR c.loan_event IS NOT (SELECT max(b.seq) FROM margin_loan_events b
   WHERE b.uid=n.uid AND b.symbol=n.symbol AND b.asset=c.asset AND b.seq>0 AND b.seq<=c.through_event)
 OR COALESCE(e.principal_after,0)<>c.principal OR COALESCE(e.interest_after,0)<>c.interest OR (c.loan_event IS NULL AND (c.updated<>0 OR c.carry<>0))
 OR c.evaluated<>n.created_ms/1000
UNION ALL
SELECT 'read_owner',r.uid FROM margin_call_reads r JOIN margin_call_notices n ON n.seq=r.through_event WHERE n.uid<>r.uid
UNION ALL
SELECT 'stream_revision',n.uid FROM margin_call_notices n LEFT JOIN margin_call_heads h ON h.uid=n.uid GROUP BY n.uid HAVING h.revision IS NULL OR h.revision<count(*)
UNION ALL
SELECT 'stream_owner',h.uid FROM margin_call_heads h WHERE NOT EXISTS(SELECT 1 FROM margin_call_notices n WHERE n.uid=h.uid)
