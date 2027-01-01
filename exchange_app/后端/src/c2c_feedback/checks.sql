WITH history AS (
 SELECT e.*,lag(seq,1,0) OVER(PARTITION BY feedback ORDER BY seq) prev,
 max(CASE WHEN action='write' THEN seq END) OVER(PARTITION BY feedback ORDER BY seq ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) prior_content
 FROM c2c_feedback_events e),
lasts AS (
 SELECT feedback,max(seq) head,max(CASE WHEN action='write' THEN seq END) content,
 max(CASE WHEN action IN('write','delete','remove') THEN seq END) publication FROM history GROUP BY feedback),
actual AS (
 SELECT subject,sum(state='visible' AND rating='positive') pos,sum(state='visible' AND rating='negative') neg
 FROM c2c_feedback GROUP BY subject)
SELECT f.id,'feedback_order_or_head' FROM c2c_feedback f
 LEFT JOIN p2p_orders o ON o.id=f.order_id LEFT JOIN lasts l ON l.feedback=f.id
 LEFT JOIN history w ON w.seq=l.content LEFT JOIN history s ON s.seq=l.publication
 WHERE NOT ((o.buyer=f.author AND o.seller=f.subject) OR (o.seller=f.author AND o.buyer=f.subject)) OR o.id IS NULL
 OR (o.state<>'filled' AND NOT EXISTS(SELECT 1 FROM c2c_reviews r WHERE r.order_id=f.order_id AND r.phase='escrow'))
 OR f.head IS NOT l.head OR f.content IS NOT l.content OR f.rating IS NOT json_extract(w.data,'$.rating')
 OR f.state IS NOT CASE s.action WHEN 'write' THEN 'visible' WHEN 'delete' THEN 'deleted' WHEN 'remove' THEN 'removed' END
 OR f.reply IS NOT (SELECT CASE WHEN json_extract(e.data,'$.text')<>'' THEN seq END FROM c2c_feedback_events e
    WHERE e.feedback=f.id AND e.seq>l.publication AND e.action='reply' ORDER BY seq DESC LIMIT 1)
 OR f.appeal IS NOT (SELECT max(seq) FROM c2c_feedback_events e WHERE e.feedback=f.id AND e.action='appeal' AND e.seq>coalesce(
    (SELECT max(seq) FROM c2c_feedback_events z WHERE z.feedback=f.id AND z.action IN('write','delete')),0))
UNION ALL SELECT e.feedback,'feedback_event' FROM history e JOIN c2c_feedback f ON f.id=e.feedback
 WHERE e.prev<>e.previous OR e.prior_content IS NOT e.source OR (e.action IN('write','delete') AND e.actor<>f.author)
 OR (e.action IN('reply','appeal') AND e.actor<>f.subject)
 OR (e.action IN('keep','remove') AND (e.actor IN(f.subject,f.author) OR NOT EXISTS(SELECT 1 FROM users WHERE id=e.actor AND role IN('admin','support'))))
 OR (e.action='write' AND (json_extract(data,'$.rating') NOT IN('positive','negative') OR json_type(data,'$.tags') IS NOT 'array'
 OR json_type(data,'$.anonymous') NOT IN('true','false') OR json_type(data,'$.text') IS NOT 'text'))
UNION ALL SELECT a.feedback,'feedback_appeal' FROM c2c_feedback_cases a LEFT JOIN c2c_feedback_events e ON e.seq=a.appeal
 LEFT JOIN tickets t ON t.id=a.ticket LEFT JOIN c2c_feedback_events d ON d.seq=a.closed
 WHERE e.action IS NOT 'appeal' OR e.feedback IS NOT a.feedback OR e.actor IS NOT a.subject OR t.uid IS NOT a.subject OR a.ticket IS NOT e.ticket
 OR a.closed IS NOT (SELECT min(z.seq) FROM c2c_feedback_events z WHERE z.feedback=a.feedback AND z.seq>a.appeal AND z.action IN('write','delete','keep','remove'))
 OR a.state IS NOT CASE WHEN a.closed IS NULL THEN 'open' WHEN d.action='keep' THEN 'kept' WHEN d.action='remove' THEN 'removed' ELSE 'superseded' END
 OR (d.action IN('keep','remove') AND json_extract(d.data,'$.appeal') IS NOT CAST(a.appeal AS TEXT))
UNION ALL SELECT e.feedback,'feedback_appeal_missing' FROM c2c_feedback_events e WHERE e.action='appeal' AND NOT EXISTS(SELECT 1 FROM c2c_feedback_cases a WHERE a.appeal=e.seq)
UNION ALL SELECT a.subject,'feedback_score' FROM actual a LEFT JOIN c2c_feedback_totals t ON t.subject=a.subject WHERE a.pos IS NOT t.positive OR a.neg IS NOT t.negative
UNION ALL SELECT t.subject,'feedback_score_owner' FROM c2c_feedback_totals t WHERE NOT EXISTS(SELECT 1 FROM actual a WHERE a.subject=t.subject)
UNION ALL SELECT coalesce(json_extract(c.result,'$.feedback'),''),'feedback_missing_event' FROM commands c WHERE json_extract(c.result,'$.type')='c2cFeedback'
 AND NOT EXISTS(SELECT 1 FROM c2c_feedback_events e WHERE e.actor=c.uid AND e.nonce=c.nonce)
UNION ALL SELECT a.feedback,'feedback_evidence' FROM c2c_feedback_files i JOIN c2c_feedback_cases a ON a.appeal=i.appeal
 WHERE i.sender<>a.subject OR (SELECT count(*) FROM c2c_feedback_files WHERE appeal=a.appeal)>6
UNION ALL SELECT a.feedback,'feedback_evidence_review' FROM c2c_feedback_cases a JOIN c2c_feedback_events d ON d.seq=a.closed
 WHERE d.action IN('keep','remove') AND coalesce(json_extract(d.data,'$.evidenceHead'),'0') IS NOT CAST((SELECT coalesce(max(seq),0) FROM c2c_feedback_files WHERE appeal=a.appeal) AS TEXT)
