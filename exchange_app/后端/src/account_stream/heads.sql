WITH who(uid) AS (SELECT value FROM json_each(?1))
SELECT who.uid,s.token,d.device_hash,
 COALESCE((SELECT MAX(revision) FROM account_order_events e WHERE e.uid=who.uid),0) AS orders,
 COALESCE((SELECT MAX(seq) FROM movements m WHERE m.uid=who.uid),0) AS movements,
 COALESCE((SELECT MAX(seq) FROM account_ticks t WHERE t.uid=who.uid),0) AS fills,
 COALESCE((SELECT SUM(revision) FROM notice_state WHERE uid=who.uid),0) AS notices,
 COALESCE((SELECT revision FROM c2c_activity_heads a WHERE a.uid=who.uid),0) AS c2c,
 (COALESCE((SELECT revision FROM margin_call_heads a WHERE a.uid=who.uid),0)+
  COALESCE((SELECT revision FROM perp_guard_heads g WHERE g.uid=who.uid),0)) AS risk
FROM who LEFT JOIN users u ON u.id=who.uid AND u.banned=0
LEFT JOIN account_devices d ON d.uid=u.id
LEFT JOIN sessions s ON s.token=d.session_hash AND s.uid=u.id AND s.expires>?2
