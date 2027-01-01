WITH events AS (
 SELECT e.*,
   LAG(principal_after,1,0) OVER (PARTITION BY uid,symbol,asset ORDER BY seq) AS previous,
   LAG(interest_after,1,0) OVER (PARTITION BY uid,symbol,asset ORDER BY seq) AS previous_interest,
   LAG(seq) OVER (PARTITION BY uid,symbol,asset ORDER BY seq) AS prior_seq,
   ROW_NUMBER() OVER (PARTITION BY uid,symbol,asset ORDER BY seq DESC) AS latest
 FROM margin_loan_events e
), journal AS (
 SELECT m.ref,m.uid,m.wallet,m.asset,m.free_delta,m.held_delta,m.reason
 FROM movements m WHERE m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息')
), entries AS (
 SELECT e.reference, COUNT(j.ref) AS lines,
   COUNT(CASE WHEN j.uid=e.uid AND j.wallet=('margin:'||e.symbol) AND j.asset=e.asset AND j.held_delta=0
     AND j.free_delta=CASE e.action WHEN 'borrow' THEN e.amount ELSE -e.amount END
     AND j.reason=CASE e.action WHEN 'borrow' THEN '逐仓借款' ELSE '逐仓还款' END THEN 1 END) AS customer,
   COUNT(CASE WHEN j.uid='@reserve' AND j.wallet='lending' AND j.asset=e.asset AND j.held_delta=0
     AND j.free_delta=CASE e.action WHEN 'borrow' THEN -e.amount ELSE e.amount END
     AND j.reason=CASE e.action WHEN 'borrow' THEN '借贷池借出' ELSE '收回本息' END THEN 1 END) AS pool
 FROM margin_loan_events e LEFT JOIN journal j ON j.ref=e.reference
 WHERE e.action IN('borrow','repay') GROUP BY e.reference
)
SELECT 'loan_event' issue,e.reference id FROM events e LEFT JOIN loans l USING(uid,symbol,asset)
 LEFT JOIN orders o ON o.id=e.order_id
 WHERE l.uid IS NULL OR e.symbol NOT IN ('ETH','BTC','BNB','SOL') OR e.asset NOT IN(e.symbol,'USDT')
 OR e.action NOT IN('opening','borrow','repay') OR e.amount-e.principal_part<>e.interest_part
 OR min(e.principal_part,e.interest_part,e.principal_after,e.interest_after)<0 OR e.open_principal>e.principal_part
 OR (e.action='opening' AND (e.source<>'migration' OR e.previous<>0 OR e.order_id IS NOT NULL))
 OR (e.action='borrow' AND e.interest_part<>0) OR (e.action='repay' AND e.open_principal<>0)
 OR e.principal_after-e.previous<>CASE e.action WHEN 'repay' THEN -e.principal_part ELSE e.principal_part END
 OR (e.latest=1 AND (l.principal<>e.principal_after OR l.interest<>e.interest_after))
 OR (e.order_id IS NOT NULL AND (o.uid IS NOT e.uid OR o.venue IS NOT 'spot' OR o.symbol IS NOT e.symbol OR o.wallet IS NOT ('margin:'||e.symbol)))
UNION ALL
SELECT 'interest_balance',reference FROM events
 WHERE (action='opening' AND (prior_seq IS NOT NULL OR interest_after<>interest_part))
 OR (action='borrow' AND interest_after<previous_interest)
 OR (action='repay' AND (interest_after-previous_interest < -interest_part OR (principal_part>0 AND interest_after>0)))
 OR (prior_seq IS NULL AND action='borrow' AND interest_after<>0)
UNION ALL
SELECT 'loan_journal',reference FROM entries WHERE lines<>2 OR customer<>1 OR pool<>1
UNION ALL
SELECT 'open_principal',l.uid||'/'||l.symbol||'/'||l.asset FROM loans l
 WHERE l.principal<>COALESCE((SELECT SUM(e.open_principal) FROM margin_loan_events e
      WHERE e.uid=l.uid AND e.symbol=l.symbol AND e.asset=l.asset AND e.open_principal>0),0)
 OR (l.interest>0 AND NOT EXISTS(SELECT 1 FROM margin_loan_events e WHERE e.uid=l.uid AND e.symbol=l.symbol AND e.asset=l.asset))
 OR l.carry<0 OR l.carry>=3153600000
UNION ALL
SELECT 'wallet_asset',w.uid||'/'||w.wallet||'/'||w.asset FROM wallets w WHERE w.wallet LIKE 'margin:%'
 AND (w.wallet NOT IN ('margin:ETH','margin:BTC','margin:BNB','margin:SOL') OR w.asset NOT IN ('USDT',substr(w.wallet,8)))
UNION ALL
SELECT 'order_wallet',o.id FROM orders o WHERE o.wallet LIKE 'margin:%'
 AND (o.venue<>'spot' OR o.wallet<>('margin:'||o.symbol) OR o.symbol NOT IN ('ETH','BTC','BNB','SOL'))
UNION ALL
SELECT 'unlinked_journal',j.ref FROM journal j LEFT JOIN margin_loan_events e ON e.reference=j.ref
 WHERE j.wallet IN('margin:BTC','margin:BNB','margin:SOL') AND e.seq IS NULL
