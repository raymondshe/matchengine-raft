SELECT o.*,d.good_till_ms
FROM orders o LEFT JOIN order_deadlines d ON d.order_id=o.id
WHERE o.uid=?1 AND o.state='open' AND o.intent='open' AND o.kind='limit' AND o.remaining>0
 AND (d.good_till_ms IS NULL OR d.good_till_ms>?2)
 AND NOT EXISTS(SELECT 1 FROM spot_plans p WHERE p.maker_id=o.id OR p.child_id=o.id)
 AND NOT EXISTS(SELECT 1 FROM spot_list_versions p WHERE p.working_id=o.id)
 AND NOT EXISTS(SELECT 1 FROM perp_entry_exits p WHERE p.order_id=o.id)
 AND NOT EXISTS(SELECT 1 FROM perp_conditional_orders p WHERE p.child=o.id)
 AND NOT EXISTS(SELECT 1 FROM spot_grid_legs p WHERE p.child=o.id)
 AND NOT EXISTS(SELECT 1 FROM twap_events p WHERE p.child=o.id)
 AND NOT EXISTS(SELECT 1 FROM scaled_legs p WHERE p.child=o.id)
