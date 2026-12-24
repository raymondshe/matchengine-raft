-- Match the final release to the single journal debit and, if used,
-- to this order's own automatic loan payment. Earlier STP releases are distinct.
SELECT
 (SELECT count(*) FROM order_deadlines d JOIN orders o ON d.order_id=o.id
    LEFT JOIN spot_deadline_releases r ON r.order_id=o.id
    WHERE (o.venue='spot' AND d.expired_ms IS NOT NULL)<>(r.order_id IS NOT NULL))
 + (SELECT count(*) FROM spot_deadline_releases r
    LEFT JOIN order_deadlines d ON d.order_id=r.order_id LEFT JOIN orders o ON o.id=d.order_id
    LEFT JOIN movements m ON m.seq=r.movement
    LEFT JOIN margin_loan_events e ON e.reference=r.repayment
    WHERE o.venue IS NOT 'spot' OR d.expired_ms IS NULL OR o.state IS NOT 'expired'
       OR m.ref IS NOT r.order_id OR m.reason IS NOT '现货限价委托按时到期'
       OR m.uid IS NOT o.uid OR m.wallet IS NOT o.wallet OR m.free_delta IS NOT d.released
       OR m.held_delta IS NOT -d.released OR m.asset IS NOT CASE o.side WHEN 'buy' THEN 'USDT' ELSE o.symbol END
       OR r.borrowed>d.released OR (r.borrowed>0 AND (o.wallet='spot' OR o.margin_effect NOT IN ('MARGIN_BUY','AUTO_BORROW_REPAY')))
       OR (r.repayment IS NOT NULL AND (e.reference IS NULL OR e.action<>'repay' OR e.source<>'gtd'
          OR o.repay_on_cancel<>1 OR e.order_id IS NOT o.id OR e.asset<>m.asset OR e.symbol<>o.symbol
          OR e.uid<>o.uid OR e.amount>r.borrowed OR e.amount<>e.interest_part+e.principal_part)))
 + (SELECT count(*) FROM margin_loan_events e LEFT JOIN spot_deadline_releases r ON r.repayment=e.reference
    WHERE e.source='gtd' AND r.order_id IS NULL)
