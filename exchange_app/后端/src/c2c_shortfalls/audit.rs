use super::*;
use futures_util::TryStreamExt;

pub async fn inspect(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let installed:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_shortfall_events','c2c_shortfall_claims','c2c_shortfall_closures','c2c_shortfall_releases','c2c_shortfall_refund_sources')").fetch_one(&mut *c).await?;
    if installed == 0 {
        let operations: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_operations')",
        )
        .fetch_one(&mut *c)
        .await?;
        let missing=operations && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_operations WHERE action GLOB 'short_*' AND status='posted')").fetch_one(c).await?;
        if missing {
            emit(json!({"checks":["shortfall_history_missing"]}))
        }
        return Ok((0, 0, i64::from(missing)));
    }
    if installed != 5 {
        emit(json!({"checks":["shortfall_schema_missing"]}));
        return Ok((0, 0, 1));
    }
    // Another ledger may report a missing historical table. A platform that has
    // never recorded a short payment must still be able to return that report.
    let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM c2c_shortfall_events)")
        .fetch_one(&mut *c)
        .await?;
    if empty {
        let has_ops: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_operations')",
        )
        .fetch_one(&mut *c)
        .await?;
        let posted=has_ops && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_operations WHERE action GLOB 'short_*' AND status='posted')").fetch_one(&mut *c).await?;
        let inconsistent:bool=posted || sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_claims) OR EXISTS(SELECT 1 FROM c2c_shortfall_closures)
            OR EXISTS(SELECT 1 FROM c2c_shortfall_releases) OR EXISTS(SELECT 1 FROM c2c_shortfall_refund_sources)").fetch_one(&mut *c).await?;
        if inconsistent {
            emit(json!({"checks":["shortfall_history_missing"]}));
        }
        return Ok((0, 0, i64::from(inconsistent)));
    }
    let dependencies:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN
        ('c2c_evidence','p2p_orders','c2c_reviews','users','c2c_operations','commands','c2c_fiat_refunds','merchant_claims',
         'c2c_order_events','c2c_incoming','c2c_shortfall_heads','c2c_shortfall_credits','c2c_shortfall_pairs','c2c_shortfall_release_terms')")
        .fetch_one(&mut *c).await?;
    if dependencies != 14 {
        let (events, confirmed): (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER (WHERE action='confirm') FROM c2c_shortfall_events",
        )
        .fetch_one(&mut *c)
        .await?;
        emit(json!({"checks":["shortfall_dependency_missing"]}));
        return Ok((events, confirmed, 1));
    }
    let mut count = 0;
    let mut confirmed = 0;
    let mut errors = 0;
    let mut issue = |id: i64, kind: &str| {
        errors += 1;
        emit(json!({"shortfall":id.to_string(),"checks":[kind]}))
    };
    let sql="SELECT e.*,d.digest,d.sender proof_owner,d.review_seq proof_review,o.fiat,o.buyer,o.seller,o.method,o.created placed,r.order_id review_order,u.role,
      prev.action previous,prev.actor prev_actor,prev.round prev_round,orig.amount first,orig.reference first_ref,orig.evidence first_image,
      (SELECT max(n.revision) FROM c2c_shortfall_events n WHERE n.review=e.review AND n.round=e.round AND n.action='sent' AND n.revision<e.revision) prior_sent,
      x.action op,x.order_id op_order,x.status op_status,cmd.result FROM c2c_shortfall_events e
      LEFT JOIN p2p_orders o ON o.id=e.order_id LEFT JOIN c2c_reviews r ON r.seq=e.review LEFT JOIN users u ON u.id=e.actor
      LEFT JOIN c2c_shortfall_events prev ON prev.review=e.review AND prev.revision=e.revision-1
      LEFT JOIN c2c_shortfall_events orig ON orig.review=e.review AND orig.revision=e.round
      LEFT JOIN c2c_evidence d ON d.seq=e.evidence LEFT JOIN c2c_operations x ON x.uid=e.actor AND x.nonce=e.nonce
      LEFT JOIN commands cmd ON cmd.uid=e.actor AND cmd.nonce=e.nonce ORDER BY e.review,e.revision";
    let mut rows = sqlx::query(sql).fetch(&mut *c);
    while let Some(e) = rows.try_next().await? {
        count += 1;
        let id = e.get("seq");
        let action = e.get::<&str, _>("action");
        let actor = e.get::<&str, _>("actor");
        let order = e.get::<&str, _>("order_id");
        let first = e.get::<Option<i64>, _>("first");
        let amount = e.get::<Option<i64>, _>("amount");
        let rev = e.get::<i64, _>("revision");
        let prev = e.get::<Option<&str>, _>("previous");
        let sent = e.get::<Option<i64>, _>("prior_sent").is_some();
        let seller = e.get::<Option<&str>, _>("seller") == Some(actor);
        let buyer = e.get::<Option<&str>, _>("buyer") == Some(actor);
        let valid = match action {
            "report" => {
                seller
                    && matches!(prev, None | Some("dismiss" | "withdraw"))
                    && e.get::<i64, _>("round") == rev
                    && first.is_some_and(|n| n > 0 && n < e.get::<i64, _>("fiat"))
            }
            "accept" => buyer && (prev == Some("report") || (prev == Some("contest") && !sent)),
            "sent" => buyer && (prev == Some("accept") || (prev == Some("contest") && sent)),
            "confirm" => {
                seller
                    && sent
                    && matches!(prev, Some("sent" | "contest"))
                    && e.get::<Option<&str>, _>("reference")
                        != e.get::<Option<&str>, _>("first_ref")
                    && e.get::<Option<i64>, _>("evidence") != e.get::<Option<i64>, _>("first_image")
            }
            "contest" => {
                (buyer && matches!(prev, Some("report" | "accept")))
                    || (seller && prev == Some("sent"))
            }
            "withdraw" => seller && prev == Some("report"),
            "dismiss" => {
                e.get::<&str, _>("role") == "admin"
                    && matches!(prev, Some("report" | "accept" | "sent" | "contest"))
            }
            _ => false,
        };
        if action == "confirm" {
            confirmed += 1
        }
        if !valid
            || e.get::<Option<&str>, _>("review_order") != Some(order)
            || e.get::<Option<&str>, _>("method")
                .and_then(c2c_incoming::channel)
                != Some(e.get::<&str, _>("channel"))
            || (rev > 1 && prev.is_none())
            || (action != "report" && e.get::<Option<i64>, _>("prev_round") != Some(e.get("round")))
        {
            issue(id, "shortfall_state")
        }
        if let Some(q) = amount
            && (e.get::<Option<&str>, _>("proof_owner") != Some(actor)
                || e.get::<Option<i64>, _>("proof_review") != Some(e.get("review"))
                || q <= 0
                || q % 1_000_000 != 0
                || (action != "report" && Some(q) != first.map(|n| e.get::<i64, _>("fiat") - n))
                || e.get::<Option<&str>, _>("reference")
                    .and_then(c2c_incoming::reference_key)
                    .as_deref()
                    != e.get::<Option<&str>, _>("reference")
                || !e.get::<Option<i64>, _>("happened").is_some_and(|t| {
                    (e.get::<i64, _>("placed")..=e.get::<i64, _>("at_ms") / 1000).contains(&t)
                }))
        {
            issue(id, "shortfall_evidence")
        }
        let ack = e
            .get::<Option<&str>, _>("result")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if ack != Some(view::ack(&e))
            || e.get::<Option<&str>, _>("op") != Some(format!("short_{action}").as_str())
            || e.get::<Option<&str>, _>("op_order") != Some(order)
            || e.get::<Option<&str>, _>("op_status") != Some("posted")
        {
            issue(id, "shortfall_command")
        }
    }
    drop(rows);
    for (name, query) in [
        (
            "shortfall_missing_event",
            "SELECT x.at_ms FROM c2c_operations x WHERE x.action GLOB 'short_*' AND x.status='posted' AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_events e WHERE e.actor=x.uid AND e.nonce=x.nonce)",
        ),
        (
            "shortfall_duplicate_credit",
            "SELECT min(seq) FROM c2c_shortfall_credits GROUP BY actor,channel,reference HAVING count(*)<>1",
        ),
        (
            "shortfall_duplicate_completion",
            "SELECT min(seq) FROM c2c_shortfall_events WHERE action='confirm' GROUP BY order_id HAVING count(*)<>1",
        ),
        (
            "shortfall_payee_image",
            "SELECT e.seq FROM c2c_shortfall_events e JOIN c2c_evidence a ON a.seq=e.evidence JOIN c2c_evidence b ON b.seq=(SELECT x.evidence FROM c2c_shortfall_events x WHERE x.review=e.review AND x.round=e.round AND x.action='sent' AND x.revision<e.revision ORDER BY x.revision DESC LIMIT 1) JOIN c2c_shortfall_events i ON i.review=e.review AND i.revision=e.round JOIN c2c_evidence z ON z.seq=i.evidence WHERE e.action='confirm' AND (a.digest=b.digest OR a.digest=z.digest)",
        ),
        (
            "shortfall_closure",
            "SELECT h.review FROM c2c_shortfall_heads h JOIN c2c_reviews r ON r.seq=h.review LEFT JOIN c2c_shortfall_closures p ON p.review=h.review WHERE (r.state='closed')<>(p.review IS NOT NULL) OR p.review IS NOT NULL AND (p.revision<>h.revision OR p.actor IS NOT r.closed_by OR p.result IS NOT r.result OR h.action='confirm' AND p.result NOT IN('agreement','staff_closed','appeal_withdrawn','resolve_release','resolve_refund') OR h.action NOT IN('confirm','withdraw','dismiss') AND NOT(p.result='resolve_refund' AND EXISTS(SELECT 1 FROM c2c_fiat_refunds f JOIN c2c_shortfall_events i ON i.review=h.review AND i.revision=h.round WHERE f.review=h.review AND f.state='applied' AND f.amount=i.amount AND f.paid_ref=i.reference)))",
        ),
        (
            "shortfall_grant",
            "SELECT p.review FROM c2c_shortfall_releases p LEFT JOIN c2c_shortfall_release_terms t ON t.order_id=p.order_id LEFT JOIN p2p_orders o ON o.id=p.order_id WHERE t.review IS NOT p.review OR t.revision IS NOT p.revision OR o.state IS NOT 'filled' OR NOT EXISTS(SELECT 1 FROM c2c_order_events x WHERE x.order_id=p.order_id AND x.action='release' AND x.actor=o.seller) UNION ALL SELECT t.review FROM c2c_shortfall_release_terms t JOIN c2c_order_events x ON x.order_id=t.order_id AND x.action='release' LEFT JOIN c2c_shortfall_releases p ON p.order_id=t.order_id WHERE p.review IS NULL",
        ),
        (
            "shortfall_paired_refund",
            "SELECT s.review FROM c2c_shortfall_refund_sources s LEFT JOIN c2c_fiat_refunds f ON f.review=s.review AND f.revision=s.revision LEFT JOIN c2c_shortfall_pairs p ON p.review=s.source_review AND p.revision=s.source_revision LEFT JOIN c2c_reviews r ON r.seq=s.review WHERE p.order_id IS NOT f.order_id OR f.purpose IS NOT 'full' OR f.amount IS NOT f.paid_amount OR f.sent_at<p.received OR f.sent_ref IN(p.original_ref,p.supplement_ref) OR (s.kind='combined' AND (r.phase<>'escrow' OR f.amount<>p.original+p.supplement OR f.paid_ref<>p.original_ref)) OR (s.kind='additional' AND (r.phase<>'after_sale' OR f.paid_ref IN(p.original_ref,p.supplement_ref))) UNION ALL SELECT p.review FROM c2c_shortfall_pairs p JOIN p2p_orders o ON o.id=p.order_id WHERE o.state='refunded' AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_refund_sources s JOIN c2c_fiat_refunds f ON f.review=s.review AND f.revision=s.revision WHERE s.source_review=p.review AND s.source_revision=p.revision AND s.kind='combined' AND f.state='applied')",
        ),
        (
            "shortfall_wire_sequence",
            "SELECT e.seq FROM c2c_shortfall_events e JOIN c2c_shortfall_events i ON i.review=e.review AND i.revision=e.round WHERE e.action='sent' AND (e.reference=i.reference OR e.happened<i.happened) OR e.action='confirm' AND e.happened<(SELECT s.happened FROM c2c_shortfall_events s WHERE s.review=e.review AND s.round=e.round AND s.action='sent' AND s.revision<e.revision ORDER BY s.revision DESC LIMIT 1)",
        ),
        (
            "shortfall_corrected_receipt",
            "SELECT e.seq FROM c2c_shortfall_events e LEFT JOIN c2c_incoming i ON i.order_id=e.order_id AND i.revision=e.prior_full JOIN c2c_reviews r ON r.seq=e.review WHERE e.prior_full IS NOT NULL AND (r.phase<>'after_sale' OR i.reference IS NOT e.reference OR i.seller IS NOT e.actor OR i.channel IS NOT e.channel)",
        ),
        (
            "shortfall_bond",
            "SELECT s.review FROM c2c_shortfall_claims s JOIN merchant_claims m ON m.id=s.claim WHERE m.review_seq IS NOT s.review OR (m.state='approved' AND NOT EXISTS(SELECT 1 FROM c2c_shortfall_closures p WHERE p.review=s.review AND p.revision=s.revision))",
        ),
    ] {
        let mut r = sqlx::query_scalar::<_, i64>(query).fetch(&mut *c);
        while let Some(id) = r.try_next().await? {
            issue(id, name)
        }
    }
    Ok((count, confirmed, errors))
}
