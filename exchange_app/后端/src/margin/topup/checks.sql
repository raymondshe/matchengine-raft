SELECT 'policy_order' issue,CAST(p.seq AS TEXT) id FROM margin_topup_policies p
 LEFT JOIN margin_topup_policies previous ON previous.uid=p.uid AND previous.symbol=p.symbol AND previous.revision=p.revision-1
 WHERE (p.revision=1 AND (p.enabled<>1 OR p.after_event<>0)) OR
 (p.revision>1 AND (previous.seq IS NULL OR previous.seq>=p.seq OR previous.enabled=p.enabled OR previous.after_event>p.after_event))
UNION ALL
SELECT 'missing_policy',k.nonce FROM commands k LEFT JOIN margin_topup_policies p ON p.uid=k.uid AND p.nonce=k.nonce
 WHERE json_type(k.result,'$.topUpPolicy') IS NOT NULL AND p.seq IS NULL
UNION ALL
SELECT 'authorization',t.id FROM margin_topups t LEFT JOIN margin_topup_policies p ON p.seq=t.policy
 LEFT JOIN margin_topup_policies n ON n.uid=p.uid AND n.symbol=p.symbol AND n.revision=p.revision+1
 WHERE p.uid IS NOT t.uid OR p.symbol IS NOT t.symbol OR p.enabled IS NOT 1 OR t.seq<=p.after_event OR t.seq>n.after_event
 OR (t.created_ms-t.observed_ms) NOT BETWEEN 0 AND 90000
 OR EXISTS (SELECT 1 FROM mark_samples m WHERE m.symbol=t.symbol AND m.observed_ms=t.observed_ms AND m.price<>t.mark)
UNION ALL
SELECT 'unlinked_transfer',m.ref FROM movements m LEFT JOIN margin_topups t ON t.id=m.ref
 WHERE m.reason IN('逐仓自动补仓划出','逐仓自动补仓划入') AND t.seq IS NULL
UNION ALL
SELECT 'transfer_count',t.id FROM margin_topups t WHERE (SELECT count(*) FROM movements m
 WHERE m.ref=t.id AND m.reason IN('逐仓自动补仓划出','逐仓自动补仓划入')) <> 2*((t.quote_paid>0)+(t.base_paid>0))
UNION ALL
SELECT 'transfer_leg',t.id FROM margin_topups t JOIN movements m ON m.ref=t.id AND m.reason IN('逐仓自动补仓划出','逐仓自动补仓划入')
 WHERE m.uid<>t.uid OR m.asset NOT IN('USDT',t.symbol) OR m.held_delta<>0 OR m.seq<=t.journal_before
 OR (m.reason='逐仓自动补仓划出' AND (m.wallet<>'spot'
     OR m.free_delta<>-CASE m.asset WHEN 'USDT' THEN t.quote_paid ELSE t.base_paid END
     OR m.free_after-m.free_delta<>CASE m.asset WHEN 'USDT' THEN t.spot_quote ELSE t.spot_base END))
 OR (m.reason='逐仓自动补仓划入' AND (m.wallet<>('margin:'||t.symbol)
     OR m.free_delta<>CASE m.asset WHEN 'USDT' THEN t.quote_paid ELSE t.base_paid END
     OR m.free_after-m.free_delta<>CASE m.asset WHEN 'USDT' THEN t.quote_free ELSE t.base_free END
     OR m.held_after<>CASE m.asset WHEN 'USDT' THEN t.quote_held ELSE t.base_held END))
UNION ALL
SELECT 'unpaired_transfer',t.id FROM margin_topups t CROSS JOIN (SELECT 0 base UNION ALL SELECT 1) coins
 WHERE CASE coins.base WHEN 0 THEN t.quote_paid ELSE t.base_paid END>0 AND
 (SELECT count(DISTINCT reason) FROM movements m WHERE m.ref=t.id AND m.asset=CASE coins.base WHEN 0 THEN 'USDT' ELSE t.symbol END
 AND m.reason IN('逐仓自动补仓划出','逐仓自动补仓划入'))<>2
UNION ALL
SELECT 'wallet_snapshot',t.id FROM margin_topups t CROSS JOIN (SELECT 0 base UNION ALL SELECT 1) coins
 CROSS JOIN (SELECT 0 spot UNION ALL SELECT 1) wallets LEFT JOIN movements m ON m.seq=(
    SELECT x.seq FROM movements x WHERE x.uid=t.uid AND x.wallet=CASE wallets.spot WHEN 1 THEN 'spot' ELSE ('margin:'||t.symbol) END
    AND x.asset=CASE coins.base WHEN 1 THEN t.symbol ELSE 'USDT' END AND x.seq<=t.journal_before ORDER BY x.seq DESC LIMIT 1)
 WHERE COALESCE(m.free_after,0)<>CASE WHEN wallets.spot=1 THEN CASE coins.base WHEN 1 THEN t.spot_base ELSE t.spot_quote END
 ELSE CASE coins.base WHEN 1 THEN t.base_free ELSE t.quote_free END END
 OR (wallets.spot=0 AND COALESCE(m.held_after,0)<>CASE coins.base WHEN 1 THEN t.base_held ELSE t.quote_held END)
UNION ALL
SELECT 'missing_debt',t.id FROM margin_topups t WHERE (SELECT count(*) FROM margin_topup_debt_checks c WHERE c.event=t.seq)<>2
UNION ALL
SELECT 'loan_checkpoint',t.id FROM margin_topup_debt_checks c JOIN margin_topups t ON t.seq=c.event
 LEFT JOIN margin_loan_events e ON e.seq=c.loan_event
 WHERE c.asset NOT IN ('USDT',t.symbol)
 OR c.loan_event IS NOT (SELECT max(n.seq) FROM margin_loan_events n WHERE n.uid=t.uid AND n.symbol=t.symbol AND n.asset=c.asset AND n.seq>0 AND n.seq<=c.through_event)
 OR COALESCE(e.principal_after,0)<>c.principal OR COALESCE(e.interest_after,0)<>c.interest
 OR (c.loan_event IS NULL AND (c.updated<>0 OR c.carry<>0))
 OR c.evaluated>t.created_ms/1000 OR c.evaluated<=0
UNION ALL
SELECT 'shortfall_state',t.id FROM margin_topups t JOIN margin_topup_policies p ON p.seq=t.policy
 WHERE t.shortfall_open=1 AND (t.status<>'insufficient' OR
 EXISTS(SELECT 1 FROM margin_topup_policies n WHERE n.uid=t.uid AND n.symbol=t.symbol AND n.revision>p.revision)
 OR EXISTS(SELECT 1 FROM margin_topups n WHERE n.policy=t.policy AND n.seq>t.seq)
 OR NOT EXISTS(SELECT 1 FROM loans l WHERE l.uid=t.uid AND l.symbol=t.symbol AND (l.principal>0 OR l.interest>0)))
