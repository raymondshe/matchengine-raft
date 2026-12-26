use super::*;
use futures_util::TryStreamExt;

pub(super) const EVENT:&str="SELECT f.*,e.seq event_id,e.action,e.actor,e.at_ms,e.reason,e.channel event_channel,e.received_ref,e.received_at,e.evidence buyer_evidence,
 s.digest seller_digest,b.digest buyer_digest FROM c2c_fiat_refund_events e JOIN c2c_fiat_refunds f ON f.seq=e.refund
 LEFT JOIN c2c_evidence s ON s.seq=f.evidence LEFT JOIN c2c_evidence b ON b.seq=e.evidence";
pub(super) fn ack(r: &SqliteRow) -> Value {
    let action = r.get::<&str, _>("action");
    let commitment = json!([
        r.get::<i64, _>("seq"),
        r.get::<i64, _>("review"),
        r.get::<i64, _>("revision"),
        r.get::<&str, _>("order_id"),
        r.get::<&str, _>("seller"),
        r.get::<&str, _>("buyer"),
        r.get::<&str, _>("channel"),
        r.get::<&str, _>("purpose"),
        r.get::<&str, _>("paid_ref"),
        r.get::<&str, _>("sent_ref"),
        r.get::<i64, _>("paid_amount"),
        r.get::<i64, _>("amount"),
        r.get::<i64, _>("sent_at"),
        r.get::<i64, _>("evidence"),
        r.get::<Option<&str>, _>("seller_digest"),
        r.get::<Option<i64>, _>("incoming_revision"),
        r.get::<i64, _>("event_id"),
        action,
        r.get::<&str, _>("actor"),
        r.get::<i64, _>("at_ms"),
        r.get::<Option<&str>, _>("reason"),
        r.get::<Option<&str>, _>("event_channel"),
        r.get::<Option<&str>, _>("received_ref"),
        r.get::<Option<i64>, _>("received_at"),
        r.get::<Option<i64>, _>("buyer_evidence"),
        r.get::<Option<&str>, _>("buyer_digest")
    ]);
    json!({"owner":r.get::<&str,_>("actor"),"id":r.get::<&str,_>("order_id"),"review":r.get::<i64,_>("review").to_string(),"revision":r.get::<i64,_>("revision"),
        "event":r.get::<i64,_>("event_id").to_string(),"action":action,"amount":fmt(r.get("amount")),"commitment":digest(commitment.to_string().as_bytes())})
}
pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let present:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_fiat_refunds','c2c_fiat_refund_events','c2c_fiat_refund_claims','c2c_incoming')").fetch_one(&mut *c).await?;
    if present != 4 {
        let operations: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_operations')",
        )
        .fetch_one(&mut *c)
        .await?;
        let missing=operations && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_operations WHERE status='posted' AND action IN('refund_report','refund_contest','refund_confirm','refund_withdraw','refund_dismiss'))").fetch_one(&mut *c).await?;
        if missing {
            emit(json!({"checks":["fiat_refund_history_missing"]}))
        }
        return Ok((0, 0, i64::from(missing)));
    }
    let (count,verified):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE state IN('confirmed','applied')) FROM c2c_fiat_refunds").fetch_one(&mut *c).await?;
    let mut differences = 0;
    let mut flag = |seq: i64, check: &str| {
        differences += 1;
        emit(json!({"refund":seq.to_string(),"checks":[check]}))
    };
    let paired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_shortfall_refund_sources')").fetch_one(&mut *c).await?;
    let additional = if paired {
        " AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_refund_sources s WHERE s.review=f.review AND s.revision=f.revision AND s.kind='additional')"
    } else {
        ""
    };
    let overpayments: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_overpayments')",
    )
    .fetch_one(&mut *c)
    .await?;
    let later_refund = if overpayments {
        " AND NOT EXISTS(SELECT 1 FROM c2c_overpayments x JOIN c2c_reviews z ON z.seq=x.review WHERE x.order_id=f.order_id AND x.revision=i.revision AND z.state='closed' AND z.seq<f.review)"
    } else {
        ""
    };
    let declaration_sql=format!("SELECT f.seq FROM c2c_fiat_refunds f
        LEFT JOIN c2c_reviews r ON r.seq=f.review LEFT JOIN p2p_orders o ON o.id=f.order_id
        LEFT JOIN c2c_evidence p ON p.seq=f.evidence LEFT JOIN c2c_incoming i ON i.order_id=f.order_id AND i.revision=f.incoming_revision
        LEFT JOIN c2c_fiat_refund_events b ON b.refund=f.seq AND b.action='confirm'
        LEFT JOIN c2c_evidence q ON q.seq=b.evidence LEFT JOIN c2c_fiat_refund_events a ON a.refund=f.seq AND a.action='apply'
        LEFT JOIN c2c_order_events t ON t.seq=a.settlement_event
        WHERE r.order_id IS NOT f.order_id OR o.buyer IS NOT f.buyer OR o.seller IS NOT f.seller
        OR f.channel IS NOT CASE o.method WHEN '银行卡' THEN 'bank' WHEN '支付宝' THEN 'alipay' WHEN '微信' THEN 'wechat' WHEN '微信支付' THEN 'wechat' ELSE o.method END
        OR p.sender IS NOT f.seller OR p.review_seq IS NOT f.review OR f.sent_at<o.created
        OR (f.revision>1 AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refunds prior WHERE prior.review=f.review AND prior.revision=f.revision-1))
        OR (f.purpose='excess' AND (r.phase<>'after_sale' OR o.state<>'filled' OR f.paid_amount-f.amount<>o.fiat))
        OR (f.purpose='full' AND r.phase='after_sale' AND o.state='filled'{additional})
        OR (f.purpose='additional' AND (r.phase<>'after_sale' OR o.state<>'filled' OR (i.amount IS NOT o.fiat{later_refund}) OR i.reference=f.paid_ref))
        OR (f.incoming_revision IS NOT NULL AND (i.seller IS NOT f.seller OR i.channel IS NOT f.channel OR i.received>f.sent_at
            OR (f.purpose<>'additional' AND (f.paid_ref IS NOT i.reference OR f.paid_amount IS NOT i.amount))))
        OR NOT EXISTS(SELECT 1 FROM c2c_fiat_refund_events e WHERE e.refund=f.seq AND action='report' AND e.actor=f.seller)
        OR f.state IS NOT (SELECT CASE action WHEN 'report' THEN 'reported' WHEN 'contest' THEN 'contested' WHEN 'confirm' THEN 'confirmed' WHEN 'withdraw' THEN 'withdrawn' WHEN 'dismiss' THEN 'dismissed' WHEN 'apply' THEN 'applied' END FROM c2c_fiat_refund_events WHERE refund=f.seq ORDER BY seq DESC LIMIT 1)
        OR (b.seq IS NOT NULL AND (b.actor IS NOT f.buyer OR q.sender IS NOT f.buyer OR q.review_seq IS NOT f.review OR p.digest=q.digest OR b.channel IS NOT f.channel OR b.received_at<f.sent_at))
        OR (f.state IN('reported','contested','confirmed') AND r.state<>'open')
        OR (f.state='applied' AND (b.seq IS NULL OR a.seq IS NULL OR r.state<>'closed' OR r.closed_by IS NOT a.actor OR
           (r.phase='escrow' AND (t.order_id IS NOT f.order_id OR t.action IS NOT 'resolve_refund' OR t.state IS NOT 'refunded' OR t.actor IS NOT a.actor OR r.result IS NOT 'resolve_refund'))
           OR (r.phase='after_sale' AND a.settlement_event IS NOT NULL)))");
    let mut declarations = sqlx::query(&declaration_sql).fetch(&mut *c);
    while let Some(r) = declarations.try_next().await? {
        flag(r.get("seq"), "fiat_refund_declaration")
    }
    drop(declarations);
    let sql=format!("SELECT x.*,cmd.result stored,op.action op_action,op.target,op.status posted FROM ({EVENT}) x
        JOIN c2c_fiat_refund_events v ON v.seq=x.event_id LEFT JOIN commands cmd ON cmd.uid=v.actor AND cmd.nonce=v.nonce
        LEFT JOIN c2c_operations op ON op.uid=v.actor AND op.nonce=v.nonce WHERE x.action<>'apply'");
    let mut events = sqlx::query(&sql).fetch(&mut *c);
    while let Some(r) = events.try_next().await? {
        let action = r.get::<&str, _>("action");
        let result = r
            .get::<Option<&str>, _>("stored")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if result != Some(ack(&r))
            || r.get::<Option<&str>, _>("op_action") != Some(&format!("refund_{action}"))
            || r.get::<Option<&str>, _>("target") != Some(r.get("order_id"))
            || r.get::<Option<&str>, _>("posted") != Some("posted")
        {
            flag(r.get("seq"), "fiat_refund_receipt")
        }
    }
    drop(events);
    let mut missing=sqlx::query("SELECT op.at_ms seq FROM c2c_operations op WHERE op.status='posted' AND op.action IN('refund_report','refund_contest','refund_confirm','refund_withdraw','refund_dismiss')
        AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refund_events e WHERE e.actor=op.uid AND e.nonce=op.nonce)
        UNION ALL SELECT f.seq FROM c2c_fiat_refund_claims k JOIN c2c_fiat_refunds f ON f.seq=k.refund JOIN merchant_claims m ON m.id=k.claim
        WHERE f.review<>m.review_seq OR f.order_id<>m.order_id OR (m.state='approved' AND k.state IS NOT CASE f.state WHEN 'applied' THEN 'confirmed' ELSE f.state END)
        UNION ALL SELECT f.seq FROM c2c_fiat_refunds f JOIN merchant_claims m ON m.review_seq=f.review AND m.state='approved'
        WHERE f.revision=(SELECT MAX(last.revision) FROM c2c_fiat_refunds last WHERE last.review=f.review)
          AND NOT EXISTS(SELECT 1 FROM c2c_fiat_refund_claims k WHERE k.claim=m.id AND k.refund=f.seq)").fetch(&mut *c);
    while let Some(r) = missing.try_next().await? {
        flag(r.get("seq"), "fiat_refund_link")
    }
    drop(missing);
    let mut images=sqlx::query("SELECT e.seq,e.digest,e.jpeg FROM (SELECT evidence id FROM c2c_fiat_refunds UNION SELECT evidence FROM c2c_fiat_refund_events WHERE action='confirm') ids JOIN c2c_evidence e ON e.seq=ids.id").fetch(&mut *c);
    while let Some(image) = images.try_next().await? {
        if image.get::<&str, _>("digest") != digest(image.get::<&[u8], _>("jpeg")) {
            flag(image.get("seq"), "fiat_refund_evidence")
        }
    }
    Ok((count, verified, differences))
}
