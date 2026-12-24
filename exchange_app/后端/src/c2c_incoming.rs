// Seller-supplied evidence from the receiving account. Only the existing release
// or dispute settlement can move USDT. No third-party statement is authenticated here.
use crate::{core::*, sandbox};
use axum::http::StatusCode;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub(crate) fn reference_key(raw: &str) -> Option<String> {
    let mut key = String::new();
    for c in raw.trim().chars() {
        let c = if ('！'..='～').contains(&c) {
            char::from_u32(u32::from(c) - 0xfee0)?
        } else {
            c
        };
        if !(c.is_ascii_alphanumeric() || "-_./:".contains(c)) {
            return None;
        }
        key.push(c.to_ascii_uppercase());
    }
    (key.len() <= 96 && key.bytes().any(|c| c.is_ascii_alphanumeric())).then_some(key)
}

fn comparison(buyer: Option<&str>, reference: &str) -> &'static str {
    match buyer.map(str::trim).filter(|s| !s.is_empty()) {
        None => "absent",
        Some(raw) if reference_key(raw).as_deref() == Some(reference) => "same",
        Some(_) => "different",
    }
}

pub fn channel(method: &str) -> Option<&'static str> {
    ["bank", "wechat", "alipay"]
        .into_iter()
        .find(|s| sandbox::name(s).ok() == Some(method))
}

pub fn writable(state: &str, paid_history: bool) -> bool {
    state == "paid" || (state == "disputed" && paid_history)
}
pub async fn change(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    let order = text(v, "id", 36)?;
    let expected = v["revision"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| bad("请刷新本单到账记录"))?;
    let row = sqlx::query("SELECT o.state,o.method,o.fiat,o.created,p.method payee,p.revision payee_rev,
        EXISTS(SELECT 1 FROM sandbox_intents s WHERE s.order_id=o.id) sandbox,
        EXISTS(SELECT 1 FROM c2c_order_events WHERE order_id=o.id AND (state='paid' OR previous='paid')) paid_history,
        (SELECT payer_reference FROM c2c_order_events WHERE order_id=o.id AND action='paid' AND payer_reference IS NOT NULL ORDER BY seq DESC LIMIT 1) buyer_ref
        FROM p2p_orders o LEFT JOIN c2c_order_payees p ON p.order_id=o.id WHERE o.id=? AND o.seller=?")
        .bind(order).bind(&u.id).fetch_optional(&mut *c).await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND,"没有可核对的本人卖单".into()))?;
    ensure(
        writable(row.get("state"), row.get("paid_history")) && !row.get::<bool, _>("sandbox"),
        "仅可核对买方已标记付款且仍在托管的普通订单",
    )?;
    ensure(
        !crate::c2c_refunds::in_progress(c, order).await?,
        "已有原路退款正在核对，原收款记录已锁定",
    )?;
    let rail = channel(row.get("method")).ok_or_else(|| bad("该历史订单没有约定单一收款通道"))?;
    let last: Option<(i64, Option<i64>)>=sqlx::query_as("SELECT revision,voided_ms FROM c2c_incoming WHERE order_id=? ORDER BY revision DESC LIMIT 1")
        .bind(order).fetch_optional(&mut *c).await?;
    if last.map_or(0, |r| r.0) != expected {
        return Err(Error(
            StatusCode::CONFLICT,
            "到账记录已变更，请刷新后重新核对".into(),
        ));
    }
    if v["kind"] == "c2c_void_incoming" {
        ensure(matches!(last, Some((_, None))), "本单没有可撤回的到账记录")?;
        ensure(
            !crate::merchant::has_pending(c, order).await?,
            "已有待复核的托管方案，请先核对或撤回方案",
        )?;
        let why = choice(v, "reason", &["wrong_entry", "wrong_order", "reversed"])?;
        let updated=sqlx::query("UPDATE c2c_incoming SET voided_ms=MAX(recorded_ms,?),void_reason=?,void_nonce=?
            WHERE order_id=? AND revision=? AND voided_ms IS NULL AND release_event IS NULL RETURNING *")
            .bind(now_ms()).bind(why).bind(nonce).bind(order).bind(expected).fetch_optional(&mut *c).await?
            .ok_or_else(||bad("到账记录已结算，请刷新订单回执"))?;
        return Ok(acknowledgement(&updated, true));
    }
    ensure(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_heads WHERE order_id=? AND action NOT IN('withdraw','dismiss'))").bind(order).fetch_one(&mut *c).await?,"请在本单少付款核对中分别登记两笔实际收款")?;
    ensure(
        !matches!(last, Some((_, None))),
        "本单已有到账记录，请先核对或撤回原记录",
    )?;
    ensure(
        v["channel"].as_str() == Some(rail) && v["checked"] == true,
        "请核实本单约定的收款账户及通道",
    )?;
    let amount = crate::c2c_pricing::settlement_amount(v, "amount")?;
    let fiat: i64 = row.get("fiat");
    let excess = amount - fiat;
    ensure(excess >= 0, "实收不足时请在本单少付款申诉中核对")?;
    if excess > 0 {
        ensure(
            !crate::merchant::has_pending(c, order).await?,
            "已有待复核的托管方案，请先核对或撤回方案",
        )?;
        let seen = &v["overpayment"];
        ensure(
            seen.is_object()
                && crate::c2c_pricing::settlement_amount(seen, "orderFiat")? == fiat
                && crate::c2c_pricing::settlement_amount(seen, "excess")? == excess,
            "请明确核对订单应付金额和本笔实际多付的差额",
        )?;
    } else {
        ensure(
            v["overpayment"].is_null(),
            "实际到账与订单相等，请按足额到账登记",
        )?;
    }
    let received = v["received"]
        .as_i64()
        .ok_or_else(|| bad("请填写实际到账时间"))?;
    let stamp = now_ms();
    ensure(
        (row.get::<i64, _>("created")..=stamp / 1000).contains(&received),
        "到账时间须介于下单和当前时间之间",
    )?;
    let key = reference_key(text(v, "reference", 96)?)
        .ok_or_else(|| bad("流水号可含数字、英文字母和 - _ . / :，最多 96 位"))?;
    let source = choice(v, "source", &["manual", "statement"])?;
    let cmp = comparison(row.get("buyer_ref"), &key);
    ensure(
        cmp != "different" || v["checkedDifference"] == true,
        "买卖双方流水号不同，请再次核对本人收款明细",
    )?;
    let duplicate: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_incoming WHERE seller=?1 AND channel=?2 AND reference=?3 AND (voided_ms IS NULL OR void_reason='reversed'))
        OR EXISTS(SELECT 1 FROM c2c_shortfall_credits e WHERE e.actor=?1 AND e.channel=?2 AND e.reference=?3) OR EXISTS(SELECT 1 FROM c2c_fiat_refunds WHERE seller=?1 AND channel=?2 AND (paid_ref=?3 OR sent_ref=?3) AND state NOT IN('withdrawn','dismissed'))")
        .bind(&u.id).bind(rail).bind(&key).fetch_one(&mut *c).await?;
    if duplicate {
        return Err(Error(
            StatusCode::CONFLICT,
            "该收款流水已登记或已冲正，请核对其他订单".into(),
        ));
    }
    let revision = expected
        .checked_add(1)
        .ok_or_else(|| bad("到账记录版本超出范围"))?;
    let saved=sqlx::query("INSERT INTO c2c_incoming(order_id,revision,seller,channel,reference,amount,received,recorded_ms,source,comparison,payee_id,payee_revision,record_nonce) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING *")
        .bind(order).bind(revision).bind(&u.id).bind(rail).bind(key).bind(amount).bind(received).bind(stamp).bind(source).bind(cmp)
        .bind(row.get::<Option<&str>,_>("payee")).bind(row.get::<Option<i64>,_>("payee_rev")).bind(nonce).fetch_one(&mut *c).await?;
    let mut ack = acknowledgement(&saved, false);
    if excess > 0 {
        sqlx::query(
            "INSERT INTO c2c_overpayments(order_id,revision,seller,fiat,excess) VALUES(?,?,?,?,?)",
        )
        .bind(order)
        .bind(revision)
        .bind(&u.id)
        .bind(fiat)
        .bind(excess)
        .execute(c)
        .await?;
        ack["overpayment"] = excess_terms(fiat, excess);
    }
    Ok(ack)
}

pub fn excess_terms(fiat: i64, excess: i64) -> Value {
    json!({"orderFiat":fmt(fiat),"excess":fmt(excess)})
}

// Commands and the order evidence are journaled independently in the same transaction.
// Retain a commitment in the operation receipt without duplicating the private reference.
fn acknowledgement(r: &SqliteRow, void: bool) -> Value {
    let content = json!([
        "c2c-incoming-v1",
        r.get::<&str, _>("order_id"),
        r.get::<i64, _>("revision"),
        r.get::<&str, _>("seller"),
        r.get::<&str, _>("channel"),
        r.get::<&str, _>("reference"),
        r.get::<i64, _>("amount"),
        r.get::<i64, _>("received"),
        r.get::<i64, _>("recorded_ms"),
        r.get::<&str, _>("source"),
        r.get::<&str, _>("comparison"),
        r.get::<Option<&str>, _>("payee_id"),
        r.get::<Option<i64>, _>("payee_revision"),
        r.get::<&str, _>("record_nonce")
    ]);
    let content = if void {
        json!([
            content,
            r.get::<Option<&str>, _>("void_nonce"),
            r.get::<Option<i64>, _>("voided_ms"),
            r.get::<Option<&str>, _>("void_reason")
        ])
    } else {
        content
    };
    json!({"id":r.get::<&str,_>("order_id"),"revision":r.get::<i64,_>("revision"),"status":if void{"voided"}else{"recorded"},"commitment":digest(content.to_string().as_bytes())})
}

fn item(r: &SqliteRow, full: bool) -> Value {
    let mut v = json!({"revision":r.get::<i64,_>("revision"),"channel":r.get::<&str,_>("channel"),"amount":fmt(r.get("amount")),
        "received":r.get::<i64,_>("received"),"recorded":r.get::<i64,_>("recorded_ms"),"voided":r.get::<Option<i64>,_>("voided_ms"),
        "reason":r.get::<Option<&str>,_>("void_reason"),"comparison":r.get::<&str,_>("comparison"),"source":r.get::<&str,_>("source"),
        "usedForRelease":r.get::<Option<i64>,_>("release_event").is_some(),"payeeRevision":r.get::<Option<i64>,_>("payee_revision")});
    if full {
        v["reference"] = json!(r.get::<&str, _>("reference"));
    }
    if let Some(excess) = r.get::<Option<i64>, _>("excess") {
        v["overpayment"] = excess_terms(r.get("fiat"), excess);
        v["overpayment"]["review"] =
            json!(r.get::<Option<i64>, _>("review").map(|n| n.to_string()));
        v["overpayment"]["reviewState"] = json!(r.get::<Option<&str>, _>("review_state"));
        v["overpayment"]["bondPaid"] =
            json!(r.get::<Option<&str>, _>("review_result") == Some("bond_paid"));
    }
    v
}

pub async fn report(
    c: &mut SqliteConnection,
    order: &str,
    method: &str,
    full: bool,
    before: Option<i64>,
    limit: usize,
) -> Result<Value> {
    const DETAIL: &str = "SELECT i.*,x.fiat,x.excess,x.review,r.state review_state,r.result review_result FROM c2c_incoming i LEFT JOIN c2c_overpayments x USING(order_id,revision) LEFT JOIN c2c_reviews r ON r.seq=x.review WHERE i.order_id=?";
    let latest = sqlx::query(&format!("{DETAIL} ORDER BY i.revision DESC LIMIT 1"))
        .bind(order)
        .fetch_optional(&mut *c)
        .await?;
    let revision = latest.as_ref().map_or(0, |r| r.get("revision"));
    if let Some(cursor) = before {
        ensure(cursor > 0 && cursor <= revision, "到账记录分页位置无效")?;
    }
    let mut rows = sqlx::query(&format!(
        "{DETAIL} AND i.revision<? ORDER BY i.revision DESC LIMIT ?"
    ))
    .bind(order)
    .bind(before.unwrap_or(i64::MAX))
    .bind((limit + 1) as i64)
    .fetch_all(c)
    .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("revision"));
    rows.truncate(limit);
    Ok(
        json!({"channel":channel(method),"revision":revision,"active":latest.filter(|r|r.get::<Option<i64>,_>("voided_ms").is_none()).map(|r|item(&r,full)),
        "history":rows.iter().map(|r|item(r,full)).collect::<Vec<_>>(),"next":next}),
    )
}

pub async fn mark_release(c: &mut SqliteConnection, order: &str, revision: i64) -> Result<()> {
    let n=sqlx::query("UPDATE c2c_incoming SET release_event=(SELECT seq FROM c2c_order_events WHERE order_id=? AND state='filled' AND action='release' ORDER BY seq DESC LIMIT 1)
        WHERE order_id=? AND revision=? AND voided_ms IS NULL AND release_event IS NULL").bind(order).bind(order).bind(revision).execute(c).await?.rows_affected();
    ensure(n == 1, "放币所用到账记录已变更")
}

pub async fn audit_excess(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_overpayments' AND type='table')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !present {
        return Ok((0, 0, 0));
    }
    let (recorded,open):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE r.state='open') FROM c2c_overpayments x LEFT JOIN c2c_reviews r ON r.seq=x.review").fetch_one(&mut *c).await?;
    let sources:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_incoming','c2c_fiat_refunds')").fetch_one(&mut *c).await?;
    if sources != 2 {
        if recorded > 0 {
            emit(json!({"checks":["overpayment_sources_missing"],"records":recorded}));
        }
        return Ok((recorded, open, recorded));
    }
    let bond_tables:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN('c2c_excess_bond_claims','c2c_excess_bond_paid')").fetch_one(&mut *c).await?;
    let bond_paid = if bond_tables == 2 {
        "EXISTS(SELECT 1 FROM c2c_excess_bond_paid b WHERE b.review=x.review)"
    } else {
        "0"
    };
    let mut errors = 0;
    let query=format!("SELECT x.order_id FROM c2c_overpayments x LEFT JOIN c2c_incoming i USING(order_id,revision)
      LEFT JOIN p2p_orders o ON o.id=x.order_id LEFT JOIN c2c_reviews r ON r.seq=x.review
      WHERE i.seller IS NOT x.seller OR x.fiat IS NOT o.fiat OR i.amount-o.fiat IS NOT x.excess
      OR (x.review IS NOT NULL)<>(o.state='filled' AND i.voided_ms IS NULL)
      OR (x.challenge IS NOT NULL)<>(i.release_event IS NOT NULL)
      OR (x.review IS NOT NULL AND (r.order_id IS NOT x.order_id OR r.phase IS NOT 'after_sale' OR r.issue IS NOT 'overpaid'
        OR r.opened_by IS NOT NULL OR r.origin_state IS NOT 'filled' OR (r.state='closed')<>(
          {bond_paid} +
          EXISTS(SELECT 1 FROM c2c_fiat_refunds f WHERE f.review=x.review AND f.purpose='excess' AND f.incoming_revision=x.revision AND f.state='applied' AND f.amount=x.excess))))
      UNION ALL SELECT r.order_id FROM c2c_reviews r WHERE r.phase='after_sale' AND r.issue='overpaid' AND r.opened_by IS NULL AND NOT EXISTS(
        SELECT 1 FROM c2c_overpayments x WHERE x.review=r.seq)");
    let mut invalid = sqlx::query(&query).fetch(&mut *c);
    while let Some(r) = invalid.try_next().await? {
        errors += 1;
        emit(json!({"order":r.get::<&str,_>("order_id"),"checks":["overpayment_settlement"]}));
    }
    drop(invalid);
    if bond_tables == 2 {
        errors += crate::c2c_excess_bonds::audit(c, emit).await?;
    } else {
        let missing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM commands WHERE json_type(result,'$.excessBondConsent')='object'",
        )
        .fetch_one(c)
        .await?;
        if missing > 0 {
            errors += missing;
            emit(json!({"checks":["overpayment_bond_consent_missing"],"receipts":missing}));
        }
    }
    Ok((recorded, open, errors))
}

pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    // Read-only restore verification also runs against archives from before this feature.
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_incoming')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !installed {
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM c2c_operations WHERE status='posted' AND action IN('record_incoming','void_incoming')").fetch_one(&mut *c).await?;
        if n > 0 {
            emit(json!({"checks":["incoming_history_missing"],"receipts":n}));
        }
        return Ok((0, 0, n));
    }
    let excess_installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_overpayments')",
    )
    .fetch_one(&mut *c)
    .await?;
    let (excess_fields, excess_join) = if excess_installed {
        (
            "x.fiat declared,x.excess",
            "LEFT JOIN c2c_overpayments x ON x.order_id=i.order_id AND x.revision=i.revision",
        )
    } else {
        ("NULL declared,NULL excess", "")
    };
    let audit_sql=format!("SELECT i.*,o.seller owner,o.method,o.fiat,o.created,p.method route,p.revision route_rev,{excess_fields},
        recorded.result record_ack,withdrawn.result void_ack,
        EXISTS(SELECT 1 FROM sandbox_intents s WHERE s.order_id=i.order_id) sandbox,
        (SELECT payer_reference FROM c2c_order_events WHERE order_id=i.order_id AND action='paid' AND payer_reference IS NOT NULL ORDER BY seq DESC LIMIT 1) buyer_ref,
        EXISTS(SELECT 1 FROM c2c_incoming later WHERE later.order_id=i.order_id AND later.revision>i.revision) has_later,
        (SELECT seq FROM c2c_order_events WHERE order_id=i.order_id AND state='filled' AND action='release' ORDER BY seq DESC LIMIT 1) self_release
        FROM c2c_incoming i {excess_join} LEFT JOIN p2p_orders o ON o.id=i.order_id LEFT JOIN c2c_order_payees p ON p.order_id=i.order_id
        LEFT JOIN c2c_operations ro ON ro.uid=i.seller AND ro.nonce=i.record_nonce AND ro.status='posted' AND ro.action='record_incoming' AND ro.order_id=i.order_id AND ro.target=i.order_id
        LEFT JOIN commands recorded ON recorded.uid=ro.uid AND recorded.nonce=ro.nonce
        LEFT JOIN c2c_operations vo ON vo.uid=i.seller AND vo.nonce=i.void_nonce AND vo.status='posted' AND vo.action='void_incoming' AND vo.order_id=i.order_id AND vo.target=i.order_id
        LEFT JOIN commands withdrawn ON withdrawn.uid=vo.uid AND withdrawn.nonce=vo.nonce ORDER BY i.order_id,i.revision");
    let mut rows = sqlx::query(&audit_sql).fetch(&mut *c);
    let (mut count, mut used, mut errors) = (0, 0, 0);
    let mut prev: Option<(String, i64, bool)> = None;
    while let Some(r) = rows.try_next().await? {
        let order = r.get::<&str, _>("order_id");
        let revision = r.get::<i64, _>("revision");
        let key = r.get::<&str, _>("reference");
        let void = r.get::<Option<i64>, _>("voided_ms");
        let recorded = r.get::<i64, _>("recorded_ms");
        let received = r.get::<i64, _>("received");
        let release = r.get::<Option<i64>, _>("release_event");
        let sequence = match prev.as_ref() {
            Some((oid, n, was_void)) if oid == order => {
                *was_void && n.checked_add(1) == Some(revision)
            }
            _ => revision == 1,
        };
        let fiat = r.get::<Option<i64>, _>("fiat");
        let excess = r.get::<Option<i64>, _>("excess");
        let declared = r.get::<Option<i64>, _>("declared");
        let ack_ok = |column: &str, void: bool| {
            let mut expected = acknowledgement(&r, void);
            if !void && let (Some(f), Some(e)) = (declared, excess) {
                expected["overpayment"] = excess_terms(f, e);
            }
            r.get::<Option<&str>, _>(column)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                == Some(expected)
        };
        let good = sequence
            && ack_ok("record_ack", false)
            && (void.is_none() || ack_ok("void_ack", true))
            && r.get::<Option<&str>, _>("owner") == Some(r.get("seller"))
            && !r.get::<bool, _>("sandbox")
            && r.get::<Option<&str>, _>("method").and_then(channel) == Some(r.get("channel"))
            && fiat.is_some_and(|f| match excess {
                Some(e) => {
                    declared == Some(f) && e > 0 && f.checked_add(e) == Some(r.get("amount"))
                }
                None => f == r.get::<i64, _>("amount"),
            })
            && r.get::<Option<i64>, _>("created")
                .is_some_and(|s| received >= s)
            && received <= recorded / 1000
            && reference_key(key).as_deref() == Some(key)
            && comparison(r.get("buyer_ref"), key) == r.get::<&str, _>("comparison")
            && r.get::<Option<&str>, _>("payee_id") == r.get::<Option<&str>, _>("route")
            && r.get::<Option<i64>, _>("payee_revision") == r.get::<Option<i64>, _>("route_rev")
            && release
                == if void.is_none() {
                    r.get("self_release")
                } else {
                    None
                }
            && (void.is_none()
                || r.get::<bool, _>("has_later")
                || r.get::<Option<i64>, _>("self_release").is_none());
        count += 1;
        used += i64::from(release.is_some());
        if !good {
            errors += 1;
            emit(json!({"order":order,"revision":revision,"checks":["incoming_payment"]}));
        }
        prev = Some((order.into(), revision, void.is_some()));
    }
    drop(rows);
    let mut orphans=sqlx::query("SELECT o.order_id FROM c2c_operations o WHERE o.status='posted' AND o.action IN('record_incoming','void_incoming')
        AND ((o.action='record_incoming' AND NOT EXISTS(SELECT 1 FROM c2c_incoming i WHERE i.seller=o.uid AND i.record_nonce=o.nonce))
          OR (o.action='void_incoming' AND NOT EXISTS(SELECT 1 FROM c2c_incoming i WHERE i.seller=o.uid AND i.void_nonce=o.nonce)))").fetch(c);
    while let Some(r) = orphans.try_next().await? {
        errors += 1;
        emit(
            json!({"order":r.get::<Option<&str>,_>("order_id"),"checks":["incoming_operation_orphan"]}),
        );
    }
    Ok((count, used, errors))
}
