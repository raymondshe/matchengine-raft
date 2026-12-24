SELECT
 (SELECT COUNT(*) FROM disconnect_guards g LEFT JOIN users u ON u.id=g.uid WHERE u.role IS NOT 'customer'
    OR (SELECT COUNT(*) FROM disconnect_orders WHERE guard=g.id)<>g.size
    OR (SELECT COUNT(*) FROM disconnect_results WHERE guard=g.id)<>CASE g.state WHEN 'armed' THEN 0 ELSE g.size END
    OR (SELECT count(*) FROM disconnect_results WHERE guard=g.id AND applied=1)<>g.cancelled
    OR (g.beat=0 AND g.seen_ms<>g.start_ms)
    OR (g.beat>0 AND (g.seen_ms-g.start_ms<g.beat*1000 OR g.seen_ms-g.start_ms>=g.beat*g.seconds*1000))
    OR (g.state='stopped' AND g.end_ms>=g.deadline_ms))
 + (SELECT COUNT(*) FROM disconnect_orders m LEFT JOIN disconnect_guards g ON g.id=m.guard
    LEFT JOIN orders o ON o.id=m.order_id LEFT JOIN disconnect_results z ON z.guard=m.guard AND z.order_id=m.order_id
    LEFT JOIN movements a ON a.seq=z.movement LEFT JOIN margin_loan_events l ON l.reference=z.repay
    WHERE g.uid IS NULL OR o.uid IS NOT g.uid OR o.id IS NOT json_extract(g.terms,'$.orders['||m.pos||'].id')
     OR o.symbol IS NOT json_extract(g.terms,'$.orders['||m.pos||'].symbol')
     OR o.wallet IS NOT json_extract(g.terms,'$.orders['||m.pos||'].wallet')
     OR o.side IS NOT json_extract(g.terms,'$.orders['||m.pos||'].side')
     OR (g.state<>'stopped' AND (o.intent<>'open' OR o.kind<>'limit' OR o.remaining>m.initial_left
         OR CAST(o.amend_seq AS TEXT) IS NOT json_extract(g.terms,'$.orders['||m.pos||'].revision')))
     OR (g.state IN ('finished','fired') AND (o.state='open' OR o.state IS NOT z.status
         OR z.remaining IS NOT o.remaining OR z.filled IS NOT o.quantity-o.remaining-o.stp_prevented))
     OR (z.applied=1 AND (g.state<>'fired' OR o.reserve<>0 OR o.borrow_reserve<>0 OR z.released>m.initial_hold))
     OR (z.released>0 AND (a.uid IS NOT g.uid OR a.ref IS NOT m.order_id OR a.wallet IS NOT o.wallet
         OR a.reason IS NOT '断线保护撤单解冻' OR a.free_delta IS NOT z.released OR a.held_delta IS NOT -z.released
         OR a.asset IS NOT CASE WHEN o.venue='perp' OR o.side='buy' THEN 'USDT' ELSE o.symbol END))
     OR (z.repay IS NOT NULL AND (l.order_id IS NOT o.id OR l.uid IS NOT o.uid OR l.source IS NOT 'cancel'
          OR l.action IS NOT 'repay' OR l.amount IS NOT z.repaid OR l.asset IS NOT a.asset OR o.repay_on_cancel<>1))
     OR (g.state IN ('finished','fired') AND EXISTS(SELECT 1 FROM fills f WHERE (f.buy=o.id OR f.sell=o.id)
           AND f.created*1000+f.subsecond_ms>=g.deadline_ms)))
 + (SELECT count(*) FROM movements a WHERE a.reason='断线保护撤单解冻'
      AND NOT EXISTS(SELECT 1 FROM disconnect_results z WHERE z.movement=a.seq))
 + (SELECT count(*) FROM audit a WHERE a.action IN ('disconnect_arm','disconnect_fired','disconnect_stop','disconnect_finished')
      AND NOT EXISTS(SELECT 1 FROM disconnect_guards g WHERE g.id=a.target AND g.uid=a.actor AND
         (a.action='disconnect_arm' OR (a.action='disconnect_stop' AND g.state='stopped') OR a.action='disconnect_'||g.state)))
 + (SELECT count(*) FROM commands c WHERE json_valid(c.result) AND json_extract(c.result,'$.kind') IN ('disconnect_arm','disconnect_stop')
      AND NOT EXISTS(SELECT 1 FROM disconnect_guards g WHERE g.uid=c.uid AND (g.nonce=c.nonce OR g.stop_nonce=c.nonce)))
