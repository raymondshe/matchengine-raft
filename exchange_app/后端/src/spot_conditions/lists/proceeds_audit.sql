WITH invalid(id) AS (
 SELECT e.working_id FROM spot_proceeds_entitlements e
 LEFT JOIN spot_proceeds_fills a ON a.fill=e.fill
 LEFT JOIN spot_proceeds_due due ON due.fill=e.fill
 LEFT JOIN movements m ON m.seq=a.movement
 WHERE a.working_id IS NOT e.working_id OR due.fill IS NULL OR a.income_fee<>e.income_fee
  OR a.locked<>e.quantity-e.income_fee OR (a.locked=0)<>(a.movement IS NULL)
  OR (a.locked>0 AND (m.uid IS NOT e.owner OR m.wallet<>'spot' OR m.asset<>e.symbol
      OR m.ref<>e.journal OR m.reason<>'组合委托锁定成交所得' OR m.free_delta<>-a.locked OR m.held_delta<>a.locked))
 UNION ALL
 SELECT h.working_id FROM spot_list_proceeds h JOIN spot_order_lists l USING(working_id)
 JOIN orders o ON o.id=h.working_id LEFT JOIN movements m ON m.seq=h.release_move
 WHERE l.sizing<>'net' OR l.wallet<>'spot' OR l.side<>'sell' OR o.side<>'buy' OR o.venue<>'spot'
  OR h.distributed<>(l.state<>'waiting') OR (h.secured>0 AND h.distributed=1)<>(h.release_move IS NOT NULL)
  OR h.secured<>COALESCE((SELECT SUM(locked) FROM spot_proceeds_fills WHERE working_id=h.working_id),0)
  OR h.income_fees<>COALESCE((SELECT SUM(income_fee) FROM spot_proceeds_fills WHERE working_id=h.working_id),0)
  OR h.secured+h.income_fees<>o.quantity-o.remaining-o.stp_prevented
  OR (h.release_move IS NOT NULL AND (m.uid IS NOT l.owner OR m.wallet<>'spot' OR m.asset<>l.symbol
      OR m.ref<>h.working_id OR m.reason<>'组合委托结转成交所得' OR m.free_delta<>h.secured OR m.held_delta<>-h.secured))
 UNION ALL
 SELECT a.working_id FROM spot_proceeds_fills a LEFT JOIN spot_proceeds_entitlements e USING(fill,working_id) WHERE e.fill IS NULL
 UNION ALL
 SELECT m.ref FROM movements m WHERE m.reason='组合委托锁定成交所得'
 AND NOT EXISTS (SELECT 1 FROM spot_proceeds_fills WHERE movement=m.seq)
 UNION ALL
 SELECT m.ref FROM movements m WHERE m.reason='组合委托结转成交所得'
 AND NOT EXISTS (SELECT 1 FROM spot_list_proceeds WHERE release_move=m.seq)
 UNION ALL
 SELECT i.subject FROM order_cancel_items i JOIN spot_list_proceeds h ON h.working_id=i.subject
 LEFT JOIN spot_proceeds_cancel_reports r ON r.batch=i.batch LEFT JOIN spot_proceeds_cancel_due d ON d.batch=i.batch
 WHERE i.kind='order' AND h.secured>0 AND (r.batch IS NULL OR d.batch IS NULL OR h.release_move IS NULL)
 UNION ALL
 SELECT b.id FROM spot_proceeds_cancel_reports r JOIN order_cancel_batches b ON b.seq=r.batch WHERE NOT EXISTS(
 SELECT 1 FROM order_cancel_items i JOIN spot_list_proceeds h ON h.working_id=i.subject
 WHERE i.batch=r.batch AND i.kind='order' AND h.secured>0 AND h.release_move IS NOT NULL)
) SELECT DISTINCT id FROM invalid
