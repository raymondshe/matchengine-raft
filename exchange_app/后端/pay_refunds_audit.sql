-- Rebuild each progression from receipt sequence, independent of stored counters.
WITH steps AS (
 SELECT f.*, lag(f.cumulative,1,0) OVER (PARTITION BY f.original ORDER BY f.seq) AS previous,
        lag(r.seq,1,0) OVER (PARTITION BY f.original ORDER BY f.seq) AS previous_seq
 FROM pay_refunds f LEFT JOIN pay_receipts r ON r.id=f.id
)
SELECT EXISTS(
 SELECT 1 FROM steps f
 LEFT JOIN pay_receipts r ON r.id=f.id LEFT JOIN pay_requests p ON p.id=f.id
 LEFT JOIN pay_receipts a ON a.id=f.original LEFT JOIN pay_requests o ON o.id=f.original
 WHERE p.id IS NULL OR o.id IS NULL OR a.id IS NULL OR r.id IS NULL
 OR a.sender IS NOT r.recipient OR a.recipient IS NOT r.sender OR o.asset IS NOT p.asset
 OR a.seq>=r.seq OR a.created>r.created OR f.previous_seq>=r.seq
 OR f.prior<>f.previous OR f.cumulative<>f.prior+p.amount OR f.cumulative>o.amount
 OR EXISTS(SELECT 1 FROM pay_refunds x WHERE x.id=a.id)
 OR NOT EXISTS(SELECT 1 FROM audit z WHERE z.action='wallet_refund' AND z.target=f.id AND z.actor=r.sender
  AND z.reason=(f.original||'|'||f.prior||'|'||f.cumulative||'|'||r.fingerprint||'|'||r.challenge))
)
OR (SELECT COUNT(*) FROM audit WHERE action='wallet_refund')<>(SELECT COUNT(*) FROM pay_refunds)
OR EXISTS(
 SELECT 1 FROM pay_refund_closed c LEFT JOIN pay_receipts r ON r.id=c.original
 WHERE r.recipient IS NOT c.uid OR EXISTS(SELECT 1 FROM pay_refunds WHERE id=c.original)
 OR EXISTS(SELECT 1 FROM pay_receipts WHERE sender=c.uid AND nonce=c.nonce)
)
