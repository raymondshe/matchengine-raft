-- Reconcile the delivery journal against the fee edition pinned to each order.
WITH sides AS (
 SELECT d.fill_seq,d.journal,f.symbol,f.buy AS id,'buy' AS side,f.quantity gross
 FROM spot_deliveries d JOIN fills f ON f.seq=d.fill_seq
 UNION ALL
 SELECT d.fill_seq,d.journal,f.symbol,f.sell,'sell',m.free_delta
 FROM spot_deliveries d JOIN fills f ON f.seq=d.fill_seq JOIN movements m ON m.seq=d.sell_cash
), terms AS (
 SELECT a.*,o.uid,o.wallet,a.journal||'/'||a.side fee_ref,
   CASE a.side WHEN 'buy' THEN a.symbol ELSE 'USDT' END asset,
   (SELECT revision FROM trade_order_fee_editions WHERE order_id=a.id AND after_fill<a.fill_seq ORDER BY after_fill DESC LIMIT 1) revision
 FROM sides a JOIN orders o ON o.id=a.id
)
SELECT v.fill_seq FROM terms v LEFT JOIN trade_fill_fees x ON x.fill_seq=v.fill_seq AND x.order_id=v.id
WHERE x.revision IS NOT v.revision OR x.waived>0 OR x.paid>v.gross
 OR (SELECT count(*) FROM movements m WHERE m.ref=v.fee_ref AND m.reason IN ('成交手续费','平台成交手续费'))
   <>CASE WHEN coalesce(x.paid,0)>0 THEN 2 ELSE 0 END
 OR (x.paid>0 AND (
   NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=v.fee_ref AND m.reason IN ('成交手续费','平台成交手续费')
    AND m.reason='成交手续费' AND m.asset=v.asset AND m.uid=v.uid AND m.wallet=v.wallet AND m.free_delta=-x.paid AND m.held_delta=0)
   OR NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=v.fee_ref AND m.reason IN ('成交手续费','平台成交手续费')
    AND m.reason='平台成交手续费' AND m.asset=v.asset AND m.uid='@reserve' AND m.wallet='commissions' AND m.free_delta=x.paid AND m.held_delta=0)))
