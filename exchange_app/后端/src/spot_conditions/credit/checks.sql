SELECT 'condition_loan' issue,g.plan ref FROM spot_margin_plans g LEFT JOIN spot_plans p ON p.id=g.plan
 LEFT JOIN margin_loan_events e ON e.reference=g.loan
 LEFT JOIN orders o ON o.id=CASE WHEN p.state='armed' THEN p.maker_id ELSE p.child_id END
 WHERE p.wallet IS NOT ('margin:'||p.symbol) OR p.symbol NOT IN('ETH','BTC','BNB','SOL') OR g.extra_credit>p.reserve
 OR (p.state NOT IN('armed','queued') AND g.extra_credit<>0) OR COALESCE(o.borrow_reserve,0)>g.borrowed-g.extra_credit
 OR (g.loan IS NOT NULL AND (e.action IS NOT 'borrow' OR e.source IS NOT 'condition' OR e.order_id IS NOT NULL OR e.uid IS NOT p.uid OR e.symbol IS NOT p.symbol
   OR e.asset IS NOT CASE p.side WHEN 'buy' THEN 'USDT' ELSE p.symbol END OR e.principal_part IS NOT g.borrowed OR e.interest_part IS NOT 0
   OR e.open_principal IS NOT g.borrowed-COALESCE((SELECT sum(a.principal) FROM spot_margin_allocations a WHERE a.plan=g.plan),0)))
 OR NOT EXISTS (SELECT 1 FROM commands k WHERE json_type(k.result,'$.marginCredit.plan')='text' AND json_extract(k.result,'$.marginCredit.plan')=g.plan)
    AND NOT EXISTS(SELECT 1 FROM spot_order_lists l WHERE l.plan=g.plan)
UNION ALL SELECT 'missing_loan',e.reference FROM margin_loan_events e WHERE e.source='condition'
 AND NOT EXISTS(SELECT 1 FROM spot_margin_plans g WHERE g.loan=e.reference)
UNION ALL SELECT 'condition_leg',l.order_id FROM spot_margin_legs l LEFT JOIN spot_margin_plans g ON g.plan=l.plan
 LEFT JOIN spot_plans p ON p.id=g.plan LEFT JOIN orders o ON o.id=l.order_id
 WHERE o.uid IS NOT p.uid OR o.wallet IS NOT p.wallet OR o.side IS NOT p.side OR o.symbol IS NOT p.symbol OR o.venue IS NOT 'spot'
 OR (l.order_id IS NOT p.maker_id AND l.order_id IS NOT p.child_id) OR o.margin_effect IS NOT g.effect
 OR o.repay_on_cancel IS NOT g.repay_cancel OR l.credit>g.borrowed OR o.borrow_reserve>l.credit
UNION ALL SELECT 'missing_leg',p.id FROM spot_margin_plans g JOIN spot_plans p ON p.id=g.plan
 WHERE (p.maker_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM spot_margin_legs l WHERE l.order_id=p.maker_id AND l.plan=g.plan))
 OR (p.child_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM spot_margin_legs l WHERE l.order_id=p.child_id AND l.plan=g.plan))
UNION ALL SELECT 'loan_allocation',a.plan FROM spot_margin_allocations a LEFT JOIN spot_margin_plans g ON g.plan=a.plan
 LEFT JOIN margin_loan_events loan ON loan.reference=g.loan LEFT JOIN margin_loan_events paid ON paid.seq=a.event
 LEFT JOIN spot_margin_events v ON v.event=a.event
 WHERE paid.action IS NOT 'repay' OR paid.uid IS NOT loan.uid OR paid.asset IS NOT loan.asset OR paid.symbol IS NOT loan.symbol OR paid.seq<=loan.seq OR a.principal>paid.principal_part
 OR (paid.source IN('fill','price_improvement'))<>(a.fill_seq IS NOT NULL) OR (v.fill_seq IS NOT NULL AND v.fill_seq IS NOT a.fill_seq)
UNION ALL SELECT 'loan_allocation_total',e.reference FROM spot_margin_allocations a JOIN margin_loan_events e ON e.seq=a.event
 GROUP BY e.seq HAVING SUM(a.principal)>e.principal_part OR COUNT(DISTINCT a.fill_seq)>1
UNION ALL SELECT 'missing_loan_event',e.reference FROM margin_loan_events e WHERE
 (e.source IN('condition','condition_surplus','cancel','expiry','amend') AND e.order_id IS NULL
  OR EXISTS(SELECT 1 FROM spot_margin_legs l WHERE l.order_id=e.order_id))
 AND NOT EXISTS(SELECT 1 FROM spot_margin_events v WHERE v.event=e.seq)
UNION ALL SELECT 'loan_event',g.plan FROM spot_margin_events v JOIN spot_margin_plans g ON g.plan=v.plan JOIN spot_plans p ON p.id=g.plan
 LEFT JOIN margin_loan_events e ON e.seq=v.event LEFT JOIN spot_margin_legs l ON l.order_id=e.order_id
 WHERE e.uid IS NOT p.uid OR e.symbol IS NOT p.symbol OR e.amount IS NOT e.principal_part+e.interest_part
 OR (e.action='borrow' AND (e.reference IS NOT g.loan OR e.asset IS NOT CASE p.side WHEN 'buy' THEN 'USDT' ELSE p.symbol END))
 OR (e.action='repay' AND (e.asset IS NOT CASE WHEN (p.side='buy')=(e.source='fill') THEN p.symbol ELSE 'USDT' END
    OR (e.order_id IS NOT NULL AND l.plan IS NOT g.plan)
    OR (e.source<>'fill' AND e.principal_part IS NOT COALESCE((SELECT a.principal FROM spot_margin_allocations a WHERE a.plan=g.plan AND a.event=v.event),0))
    OR (e.source='fill' AND g.effect NOT IN('AUTO_REPAY','AUTO_BORROW_REPAY')) OR (e.source<>'fill' AND g.repay_cancel=0)))
 OR (e.source IN('fill','price_improvement'))<>(v.fill_seq IS NOT NULL)
 OR (SELECT COUNT(*) FROM movements m WHERE m.ref=e.reference AND m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息'))<>2
 OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=e.reference AND m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息') AND m.uid=p.uid AND m.wallet=p.wallet AND m.asset=e.asset AND m.held_delta=0
     AND m.reason=CASE e.action WHEN 'borrow' THEN '逐仓借款' ELSE '逐仓还款' END AND m.free_delta=CASE e.action WHEN 'borrow' THEN e.amount ELSE -e.amount END)
 OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=e.reference AND m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息') AND m.uid='@reserve' AND m.wallet='lending' AND m.asset=e.asset AND m.held_delta=0
     AND m.reason=CASE e.action WHEN 'borrow' THEN '借贷池借出' ELSE '收回本息' END AND m.free_delta=CASE e.action WHEN 'borrow' THEN -e.amount ELSE e.amount END)
UNION ALL SELECT 'condition_return',a.reference FROM spot_margin_adjustments a
 LEFT JOIN spot_condition_reductions s ON s.reference=a.reference LEFT JOIN prevented_matches x ON x.id=a.reference
 LEFT JOIN margin_loan_events e ON e.reference=a.repayment LEFT JOIN spot_margin_events v ON v.event=e.seq
 WHERE (a.kind='reduce' AND (s.plan IS NOT a.plan OR a.credit>s.book_before-s.book_after+s.extra_before-s.extra_after))
 OR (a.kind='stp' AND (x.oco IS NOT a.plan OR a.credit>x.oco_released))
 OR (a.repaid>0 AND (e.amount IS NOT a.repaid OR v.plan IS NOT a.plan OR e.source IS NOT CASE a.kind WHEN 'reduce' THEN 'amend' ELSE 'expiry' END))
UNION ALL SELECT 'missing_condition_return',s.reference FROM spot_condition_reductions s JOIN spot_margin_plans g ON g.plan=s.plan
 WHERE NOT EXISTS(SELECT 1 FROM spot_margin_adjustments a WHERE a.reference=s.reference AND a.plan=s.plan AND a.kind='reduce')
UNION ALL SELECT 'missing_sibling_return',x.id FROM prevented_matches x JOIN spot_margin_plans g ON g.plan=x.oco
 WHERE x.oco_released>0 AND NOT EXISTS(SELECT 1 FROM spot_margin_adjustments a WHERE a.reference=x.id AND a.plan=x.oco AND a.kind='stp')
UNION ALL SELECT 'batch_return',i.subject FROM order_cancel_items i JOIN spot_margin_plans g ON i.subject=g.plan
 LEFT JOIN margin_loan_events e ON e.reference=i.repay_reference LEFT JOIN spot_margin_events v ON v.event=e.seq
 WHERE i.kind='spot_condition' AND i.repaid>0 AND (v.plan IS NOT g.plan OR e.amount IS NOT i.repaid OR e.source IS NOT 'cancel')
UNION ALL SELECT 'owner_principal',p.uid FROM (SELECT DISTINCT s.uid,s.symbol FROM spot_margin_plans g JOIN spot_plans s ON s.id=g.plan) p
 CROSS JOIN (SELECT 0 base UNION ALL SELECT 1) coins LEFT JOIN loans loan ON loan.uid=p.uid AND loan.symbol=p.symbol AND loan.asset=CASE coins.base WHEN 1 THEN p.symbol ELSE 'USDT' END
 WHERE COALESCE(loan.principal,0)<>COALESCE((SELECT SUM(e.open_principal) FROM margin_loan_events e WHERE e.uid=p.uid AND e.symbol=p.symbol AND e.asset=CASE coins.base WHEN 1 THEN p.symbol ELSE 'USDT' END AND e.open_principal>0),0)
