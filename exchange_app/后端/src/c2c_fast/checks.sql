SELECT h.order_id ref,'fast_collateral_or_settlement' reason FROM c2c_fast_holds h
 LEFT JOIN p2p_orders o ON o.id=h.order_id LEFT JOIN ads a ON a.id=o.ad LEFT JOIN c2c_reviews r ON r.seq=h.review
 LEFT JOIN c2c_order_events e ON e.seq=h.event LEFT JOIN movements b ON b.seq=h.bond_entry LEFT JOIN c2c_evidence p ON p.seq=h.evidence
 WHERE a.owner IS NOT h.merchant OR o.quantity IS NOT h.quantity OR o.fiat IS NOT h.fiat OR o.method IS NOT CASE h.channel WHEN 'bank' THEN '银行卡' WHEN 'wechat' THEN '微信支付' ELSE '支付宝' END
 OR r.order_id IS NOT h.order_id OR r.phase IS NOT 'escrow' OR r.origin_state IS NOT 'paid' OR r.state IS NOT 'closed' OR r.result IS NOT h.action OR r.opened_by IS NOT h.merchant OR r.respondent IS NOT h.party
 OR r.reply_due_ms IS NOT h.reply_due OR r.appeal_reply IS NOT NULL OR r.restricted_at IS NOT NULL
 OR e.action IS NOT h.action OR e.actor IS NOT h.merchant OR e.appeal_review IS NOT h.review OR e.order_id IS NOT h.order_id OR e.previous IS NOT 'disputed' OR e.state IS NOT o.state
 OR b.uid IS NOT h.merchant OR b.wallet IS NOT 'merchant_bond' OR b.asset IS NOT 'USDT' OR b.held_after IS NOT h.posted
 OR NOT EXISTS(SELECT 1 FROM c2c_operations s WHERE s.uid=h.merchant AND s.nonce=h.nonce AND s.status='posted' AND s.action=h.action AND s.order_id=h.order_id AND s.target=h.order_id)
 OR NOT EXISTS(SELECT 1 FROM audit t WHERE t.actor=h.merchant AND t.target=h.order_id AND t.action=h.action)
 OR h.action='fast_release' AND (o.buyer IS NOT h.merchant OR o.seller IS NOT h.party OR o.state IS NOT 'filled' OR e.settled_to IS NOT 'buyer' OR r.issue IS NOT 'release_delay'
   OR p.review_seq IS NOT h.review OR p.sender IS NOT h.merchant OR p.digest IS NOT h.proof_digest
   OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=h.order_id AND m.wallet='funding' AND m.asset='USDT' AND m.uid=h.party AND m.reason='C2C 已放币' AND m.held_delta=-h.quantity AND m.free_delta=0)
   OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=h.order_id AND m.wallet='funding' AND m.asset='USDT' AND m.uid=h.merchant AND m.reason='C2C 买币到账' AND m.held_delta=0 AND m.free_delta=h.quantity))
 OR h.action='fast_cancel' AND (o.seller IS NOT h.merchant OR o.buyer IS NOT h.party OR o.state IS NOT 'cancelled' OR e.settled_to IS NOT 'seller' OR r.issue IS NOT 'payment_missing'
   OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=h.order_id AND m.wallet='funding' AND m.asset='USDT' AND m.uid=h.merchant AND m.reason='C2C 交易退回' AND m.held_delta=-h.quantity AND m.free_delta=h.quantity))
 OR h.paid>0 AND NOT EXISTS(SELECT 1 FROM merchant_claims m JOIN c2c_fast_cases x ON x.review=m.review_seq WHERE x.hold=h.seq AND m.id=h.payout_claim AND m.order_id=h.order_id AND m.state='approved' AND m.disposition='bond_only' AND m.amount=h.paid AND m.beneficiary=h.party AND m.merchant=h.merchant)
 OR h.ended_ms IS NOT NULL AND h.paid<>h.quantity AND EXISTS(SELECT 1 FROM c2c_fast_cases x JOIN c2c_reviews z ON z.seq=x.review WHERE x.hold=h.seq AND (z.state='open' OR z.finished*1000>h.ended_ms))
UNION ALL SELECT e.order_id,'fast_event_unbound' FROM c2c_order_events e WHERE e.action IN('fast_release','fast_cancel') AND NOT EXISTS(SELECT 1 FROM c2c_fast_holds h WHERE h.event=e.seq)
UNION ALL SELECT json_extract(c.result,'$.fastGuarantee.order'),'fast_receipt_unbound' FROM commands c WHERE json_type(c.result,'$.fastGuarantee')='object' AND NOT EXISTS(SELECT 1 FROM c2c_fast_holds h WHERE h.order_id=json_extract(c.result,'$.fastGuarantee.order') AND h.merchant=c.uid AND h.nonce=c.nonce)
UNION ALL SELECT z.order_id,'fast_case_window' FROM c2c_fast_cases x LEFT JOIN c2c_reviews z ON z.seq=x.review LEFT JOIN c2c_fast_holds h ON h.seq=x.hold WHERE z.phase IS NOT 'after_sale' OR z.order_id IS NOT h.order_id OR x.reported_ms<h.started_ms OR x.reported_ms>=h.due_ms
UNION ALL SELECT json_extract(c.result,'$.fastProtection.order'),'fast_case_receipt' FROM commands c WHERE json_type(c.result,'$.fastProtection')='object'
 AND NOT EXISTS(SELECT 1 FROM c2c_fast_cases x JOIN c2c_fast_holds h ON h.seq=x.hold WHERE CAST(x.review AS TEXT)=json_extract(c.result,'$.review')
 AND h.order_id=json_extract(c.result,'$.fastProtection.order') AND CAST(h.seq AS TEXT)=json_extract(c.result,'$.fastProtection.hold') AND x.reported_ms=json_extract(c.result,'$.fastProtection.reportedMs'))
UNION ALL SELECT h.merchant,'fast_bond_coverage' FROM c2c_fast_holds h WHERE h.ended_ms IS NULL GROUP BY h.merchant HAVING SUM(h.quantity-h.paid)>
 COALESCE((SELECT held FROM wallets w WHERE w.uid=h.merchant AND w.wallet='merchant_bond' AND w.asset='USDT'),0)-
 (SELECT COALESCE(SUM(m.amount),0) FROM merchant_claims m WHERE m.merchant=h.merchant AND m.state='pending'
  AND NOT EXISTS(SELECT 1 FROM c2c_fast_cases x JOIN c2c_fast_holds g ON g.seq=x.hold WHERE x.review=m.review_seq AND g.order_id=m.order_id AND g.ended_ms IS NULL))
