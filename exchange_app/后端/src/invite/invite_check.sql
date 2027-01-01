-- True denotes a discrepancy. Recompute the entire population from the fill
-- journal, independently of the settlement writer and its stored totals.
WITH net AS (
 SELECT t.fill_seq,t.order_id,o.symbol,m.uid guest,l.owner,m.seq member,f.venue,
   CASE WHEN f.venue='perp' THEN 'perp' WHEN o.wallet='spot' THEN 'spot' ELSE 'margin' END market,
   (SELECT CASE WHEN active=1 THEN seq END FROM invite_programs WHERE after_fill<t.fill_seq ORDER BY seq DESC LIMIT 1) policy,
   CASE WHEN o.venue='perp' THEN l.perp ELSE l.spot END share,
   CASE WHEN b.state='applied' THEN 'BNB' WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END asset,
   CASE WHEN b.state='applied' THEN b.bnb ELSE t.paid-COALESCE(x.refund,0) END-COALESCE(v.refund,0) basis,
   COALESCE((SELECT before_amount+delta FROM xlan_settlements WHERE uid=l.owner AND fill_seq<t.fill_seq ORDER BY fill_seq DESC LIMIT 1),0) held,
   MAX(f.created*1000+COALESCE(f.subsecond_ms,0),COALESCE(b.settled_ms,0)) at_ms,
   CASE WHEN other.uid=l.owner THEN 'direct' WHEN a.restricted OR g.restricted THEN 'restricted'
        WHEN a.device=g.device OR a.device='' OR g.device='' THEN 'device' ELSE 'ok' END reason
 FROM invite_members m JOIN invite_links l ON l.code=m.code JOIN orders o ON o.uid=m.uid
 JOIN trade_fill_fees t ON t.order_id=o.id AND t.fill_seq>m.after_fill JOIN fills f ON f.seq=t.fill_seq
 JOIN orders other ON other.id=CASE WHEN o.id=f.buy THEN f.sell ELSE f.buy END
 LEFT JOIN bnb_fee_fills b ON b.fill_seq=t.fill_seq AND b.order_id=o.id
 LEFT JOIN xlan_settlements x ON x.fill_seq=t.fill_seq AND x.order_id=o.id
 LEFT JOIN vip_entries e ON e.fill_seq=t.fill_seq AND e.order_id=o.id LEFT JOIN vip_rebates v ON v.id=e.id
 JOIN invite_risk a ON a.seq=(SELECT MAX(seq) FROM invite_risk WHERE uid=l.owner AND after_fill<t.fill_seq)
 JOIN invite_risk g ON g.seq=(SELECT MAX(seq) FROM invite_risk WHERE uid=m.uid AND after_fill<t.fill_seq)
 WHERE b.state IS NOT 'pending' AND (t.paid>0 OR b.state='applied')
), expected AS (
 SELECT *,CASE WHEN held>=500000000 THEN 20 WHEN held>=50000000 THEN 15 ELSE 10 END rate
 FROM net WHERE policy IS NOT NULL
)
SELECT
 (SELECT COUNT(*) FROM invite_awards)<>(SELECT COUNT(*) FROM expected)
 OR (SELECT COUNT(*) FROM invite_due)<>(SELECT COUNT(*) FROM invite_awards)
 OR EXISTS(SELECT 1 FROM invite_due d LEFT JOIN invite_awards r USING(fill_seq,order_id) WHERE r.seq IS NULL)
 OR EXISTS(SELECT 1 FROM expected x LEFT JOIN invite_awards r ON r.order_id=x.order_id AND r.fill_seq=x.fill_seq
  WHERE r.id IS NULL OR (r.owner,r.guest,r.member,r.policy,r.market,r.asset,r.basis,r.xlan,r.rate,r.share,r.at_ms,r.reason)
     IS NOT (x.owner,x.guest,x.member,x.policy,x.market,x.asset,x.basis,x.held,x.rate,x.share,x.at_ms,x.reason)
  OR r.friend<>CASE WHEN x.reason='ok' THEN (x.basis/100)*x.share+(x.basis%100)*x.share/100 ELSE 0 END
  OR r.inviter<>CASE WHEN x.reason='ok' THEN (x.basis/100)*(x.rate-x.share)+(x.basis%100)*(x.rate-x.share)/100 ELSE 0 END)
 OR EXISTS(SELECT 1 FROM invite_awards w
   LEFT JOIN movements a ON a.seq=w.inviter_move LEFT JOIN movements b ON b.seq=w.friend_move LEFT JOIN movements d ON d.seq=w.debit
   WHERE (w.inviter>0 AND (a.uid,a.wallet,a.asset,a.free_delta,a.held_delta,a.ref,a.reason) IS NOT
     (w.owner,'funding',w.asset,w.inviter,0,w.id,'邀请成交返佣'))
   OR (w.friend>0 AND (b.uid,b.wallet,b.asset,b.free_delta,b.held_delta,b.ref,b.reason) IS NOT
     (w.guest,'funding',w.asset,w.friend,0,w.id,'好友交易返费'))
   OR (w.inviter+w.friend>0 AND (d.uid,d.wallet,d.asset,d.free_delta,d.held_delta,d.ref,d.reason) IS NOT
     ('@reserve','commissions',w.asset,-w.inviter-w.friend,0,w.id,'平台划出邀请分成'))
   OR d.seq>=a.seq OR d.seq>=b.seq)
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN invite_awards w ON w.id=m.ref
   WHERE (m.reason IN('邀请成交返佣','好友交易返费','平台划出邀请分成') OR w.id IS NOT NULL)
   AND m.seq IS NOT w.inviter_move AND m.seq IS NOT w.friend_move AND m.seq IS NOT w.debit)
 OR (SELECT count(*) FROM audit WHERE action IN('set_invite_program','invite_create','invite_retire','invite_register'))<>
    (SELECT (SELECT count(*) FROM invite_programs)+(SELECT count(*) FROM invite_links)+(SELECT count(*) FROM invite_retired)+(SELECT count(*) FROM invite_members))
 OR EXISTS(SELECT 1 FROM invite_programs p LEFT JOIN users u ON u.id=p.actor
   WHERE u.role IS NOT 'admin' OR p.active<>p.seq%2 OR p.after_fill>COALESCE((SELECT MAX(seq) FROM fills),0)
   OR p.after_fill<(SELECT after_fill FROM invite_programs WHERE seq=p.seq-1)
   OR NOT EXISTS(SELECT 1 FROM audit WHERE action='set_invite_program' AND actor=p.actor AND target=CAST(p.seq AS TEXT)
        AND reason=CASE WHEN p.active THEN 'enable' ELSE 'pause' END))
 OR EXISTS(SELECT 1 FROM invite_links l LEFT JOIN invite_programs p ON p.seq=l.policy LEFT JOIN users u ON u.id=l.owner
   WHERE u.role IS NOT 'customer' OR p.active IS NOT 1
   OR NOT EXISTS(SELECT 1 FROM invite_risk WHERE uid=l.owner)
   OR NOT EXISTS(SELECT 1 FROM audit WHERE action='invite_create' AND actor=l.owner AND target=l.code))
 OR EXISTS(SELECT 1 FROM invite_retired t JOIN invite_links l ON l.code=t.code
   WHERE NOT EXISTS(SELECT 1 FROM audit WHERE action='invite_retire' AND actor=l.owner AND target=l.code))
 OR EXISTS(SELECT 1 FROM invite_members m JOIN invite_links l ON l.code=m.code
   LEFT JOIN users u ON u.id=m.uid LEFT JOIN invite_programs p ON p.seq=m.policy LEFT JOIN invite_retired t ON t.code=m.code
   WHERE u.role IS NOT 'customer' OR m.uid=l.owner OR m.seq>t.last_member OR p.active IS NOT 1 OR m.policy<l.policy
   OR m.after_fill<p.after_fill OR m.after_fill>COALESCE((SELECT MAX(seq) FROM fills),0)
   OR NOT EXISTS(SELECT 1 FROM device_audit WHERE uid=m.uid AND action='register')
   OR NOT EXISTS(SELECT 1 FROM invite_risk WHERE uid=m.uid AND after_fill=m.after_fill)
   OR NOT EXISTS(SELECT 1 FROM audit WHERE actor=m.uid AND action='invite_register' AND target=CAST(m.seq AS TEXT) AND reason=m.code))
 OR EXISTS(SELECT 1 FROM invite_risk a LEFT JOIN invite_conditions c ON c.uid=a.uid
   WHERE a.after_fill>c.after_fill OR a.after_fill<(SELECT b.after_fill FROM invite_risk b WHERE b.uid=a.uid AND b.seq<a.seq ORDER BY b.seq DESC LIMIT 1)
   OR (a.seq=(SELECT MAX(seq) FROM invite_risk WHERE uid=a.uid) AND (a.device,a.restricted) IS NOT (c.device,c.restricted)))
