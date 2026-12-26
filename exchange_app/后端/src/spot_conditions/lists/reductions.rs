use super::*;
use crate::order_amendments;
use axum::extract::Path;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('spot_list_reductions','spot_list_cancel_approvals')").fetch_one(&mut *c).await?;
    ensure(n == 0 || n == 2, "组合减量凭证结构不完整")?;
    if n == 0 {
        let used: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind')='reduce_spot_list')").fetch_one(&mut *c).await?;
        ensure(!used, "已受理的组合减量缺少记录")?;
    }
    sqlx::raw_sql(include_str!("../../../spot_list_reductions.sql"))
        .execute(&mut *c)
        .await?;
    // A backup can contain the tables yet have lost a newer pending instruction.
    // Compare the acknowledged decimal text exactly, without converting through floating point.
    let incomplete: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands x LEFT JOIN spot_list_reductions s ON s.owner=x.uid AND s.nonce=x.nonce
        WHERE json_extract(x.result,'$.kind')='reduce_spot_list' AND (s.seq IS NULL OR CAST(s.seq AS TEXT) IS NOT json_extract(x.result,'$.revision')
        OR s.working_id IS NOT json_extract(x.result,'$.id') OR s.leg IS NOT json_extract(x.result,'$.leg')
        OR rtrim(rtrim(printf('%d.%08d',s.next_size/100000000,s.next_size%100000000),'0'),'.') IS NOT json_extract(x.result,'$.remaining')))
        OR EXISTS(SELECT 1 FROM spot_list_reductions s LEFT JOIN commands x ON x.uid=s.owner AND x.nonce=s.nonce
            WHERE json_extract(x.result,'$.kind') IS NOT 'reduce_spot_list')").fetch_one(c).await?;
    ensure(!incomplete, "已受理的组合减量与现存数量凭证不符")
}

pub(super) fn terms(r: &SqliteRow) -> Value {
    let quantity: i64 = r.get("quantity");
    let remaining: i64 = r.get("remaining");
    let prevented: i64 = r.get("stp_prevented");
    let held = r.get::<Option<i64>, _>("secured");
    json!({"revision":r.get::<i64,_>("list_revision").to_string(),"orderRevision":r.get::<i64,_>("amend_seq").to_string(),
        "symbol":r.get::<&str,_>("symbol"),"wallet":r.get::<&str,_>("wallet"),"side":r.get::<&str,_>("working_side"),
        "price":fmt(r.get("price")),"quantity":fmt(quantity),"remaining":fmt(remaining),"prevented":fmt(prevented),"filled":fmt(quantity-remaining-prevented),
        "reserve":fmt(r.get("reserve")),"borrowed":fmt(r.get("borrow_reserve")),"repayOnCancel":r.get::<bool,_>("repay_on_cancel"),
        "lastFill":r.get::<Option<i64>,_>("last_working_fill").map(|seq|seq.to_string()),"lockedProceeds":held.map(fmt),
        "sizing":if held.is_some(){"proceeds"}else{r.get::<&str,_>("sizing")},
        "pendingQuantity":r.get::<Option<i64>,_>("reduced_pending").or(r.get("specified")).map(fmt)})
}

const READ: &str = "SELECT s.*,l.wallet,l.symbol,o.side,m.free_delta released,e.amount repaid
 FROM spot_list_reductions s JOIN spot_order_lists l USING(working_id) JOIN orders o ON o.id=s.working_id
 LEFT JOIN movements m ON m.seq=s.movement LEFT JOIN margin_loan_events e ON e.reference=s.repayment";
fn receipt(r: &SqliteRow) -> Result<Value> {
    let before: Value =
        serde_json::from_str(r.get("before_terms")).map_err(|_| bad("组合减量原始条件损坏"))?;
    let released = r.get::<Option<i64>, _>("released").unwrap_or(0);
    let repaid = r.get::<Option<i64>, _>("repaid").unwrap_or(0);
    let symbol = r.get::<&str, _>("symbol");
    Ok(
        json!({"kind":"reduce_spot_list","owner":r.get::<&str,_>("owner"),"id":r.get::<&str,_>("working_id"),"wallet":r.get::<&str,_>("wallet"),
        "symbol":symbol,"leg":r.get::<&str,_>("leg"),"before":before,"remaining":fmt(r.get("next_size")),"revision":r.get::<i64,_>("seq").to_string(),
        "createdMs":r.get::<i64,_>("created_ms"),"amendment":r.get::<Option<i64>,_>("amendment").map(|n|n.to_string()),
        "movement":r.get::<Option<i64>,_>("movement").map(|n|n.to_string()),"repayment":r.get::<Option<&str>,_>("repayment"),
        "asset":if r.get::<&str,_>("side")=="buy"{"USDT"}else{symbol},"released":fmt(released),"repaid":fmt(repaid),"available":fmt(released-repaid)}),
    )
}

pub async fn apply(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "请使用交易账户")?;
    ensure(
        v.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| matches!(k.as_str(), "kind" | "id" | "leg" | "expected" | "remaining"))
        }),
        "组合减量仅接受原委托及新数量",
    )?;
    let id = text(v, "id", 64)?;
    let leg = choice(v, "leg", &["working", "pending"])?;
    let new_size = number(v, "remaining")?;
    let sql = format!("{} WHERE l.working_id=? AND l.owner=?", super::read_query());
    let r = sqlx::query(&sql)
        .bind(id)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可调整的本人组合委托".into()))?;
    let before = terms(&r);
    if r.get::<&str, _>("state") != "waiting"
        || r.get::<&str, _>("working_state") != "open"
        || v["expected"] != before
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "主单已成交、结束或数量已变化，请重新核对".into(),
        ));
    }
    let (amendment, movement, repayment) = if leg == "working" {
        ensure(
            new_size < r.get::<i64, _>("remaining"),
            "请输入小于主单当前余量的正数",
        )?;
        let body = json!({"id":id,"venue":"spot","wallet":r.get::<&str,_>("wallet"),"symbol":r.get::<&str,_>("symbol"),
            "price":before["price"],"remaining":fmt(new_size),"expected":{"revision":before["orderRevision"],"price":before["price"],"quantity":before["quantity"],"remaining":before["remaining"]}});
        let (ack, movement, repayment) =
            order_amendments::amend(app, c, u, &body, order_amendments::Target::WaitingList)
                .await?;
        let seq = text(&ack, "revision", 20)?
            .parse::<i64>()
            .map_err(|_| bad("缺少主单减量凭证"))?;
        (Some(seq), movement, repayment)
    } else {
        let previous = r
            .get::<Option<i64>, _>("reduced_pending")
            .or(r.get("specified"))
            .ok_or_else(|| bad("按成交所得计算的后续数量须在主单全成后调整"))?;
        ensure(new_size < previous, "请输入小于当前后续数量的正数")?;
        let body = json!({"takeProfit":super::json_field(&r,"take_leg")?,"stopLoss":super::json_field(&r,"stop_leg")?});
        super::legs(&body, r.get("symbol"), Some(new_size), Some(r.get("price")))?;
        (None, None, None)
    };
    let seq=sqlx::query("INSERT INTO spot_list_reductions(working_id,owner,nonce,leg,previous,before_terms,next_size,amendment,movement,repayment,created_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
        .bind(id).bind(&u.id).bind(nonce).bind(leg).bind(r.get::<i64,_>("list_revision")).bind(before.to_string()).bind(new_size)
        .bind(amendment).bind(movement).bind(repayment).bind(now_ms()).execute(&mut *c).await?.last_insert_rowid();
    receipt(
        &sqlx::query(&format!("{READ} WHERE s.seq=?"))
            .bind(seq)
            .fetch_one(c)
            .await?,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    scope: Option<String>,
    before: Option<i64>,
    revision: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let user = auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    ensure(matches!(scope, "mine" | "platform"), "组合减量查询范围无效")?;
    if scope == "platform" {
        user.admin()?;
    }
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|x| x > 0),
        "组合减量分页无效",
    )?;
    let owner: String = sqlx::query_scalar(
        "SELECT owner FROM spot_order_lists WHERE working_id=? AND (owner=? OR ?)",
    )
    .bind(&id)
    .bind(&user.id)
    .bind(scope == "platform")
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的组合委托".into()))?;
    let mut rows = if let Some(revision) = q.revision {
        ensure(
            revision > 0 && q.before.is_none(),
            "组合减量回执编号或分页无效",
        )?;
        let row = sqlx::query(&format!("{READ} WHERE s.working_id=? AND s.seq=?"))
            .bind(&id)
            .bind(revision)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的这笔组合减量".into()))?;
        vec![row]
    } else {
        sqlx::query(&format!(
            "{READ} WHERE s.working_id=? AND s.seq<? ORDER BY s.seq DESC LIMIT ?"
        ))
        .bind(&id)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?
    };
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    rows.truncate(limit);
    let items = rows.iter().map(receipt).collect::<Result<Vec<_>>>()?;
    tx.commit().await?;
    Ok(Json(
        json!({"id":id,"owner":owner,"scope":scope,"items":items,"next":next}),
    ))
}

pub(super) async fn check(
    c: &mut SqliteConnection,
    errors: &mut u64,
    issues: &mut Vec<Value>,
) -> Result<()> {
    use futures_util::TryStreamExt;
    let mut rows=sqlx::query("SELECT s.*,l.wallet,l.symbol,l.specified,o.price,o.side,m.free_delta released,e.amount repaid,
        m.uid m_owner,m.wallet m_wallet,m.asset m_asset,m.held_delta,m.ref m_ref,m.reason m_reason,
        e.uid e_owner,e.order_id e_order,e.source e_source,e.asset e_asset,
        cmd.result acknowledgement,initial.result placement, l.owner list_owner, o.quantity live_qty,
        a.original,a.result_order,a.method,a.old_total,a.old_left,a.requested_left,a.new_price,a.reserve_before,a.reserve_after,
        (SELECT seq FROM spot_list_reductions WHERE working_id=s.working_id AND seq<s.seq ORDER BY seq DESC LIMIT 1) previous_seq,
        (SELECT a1.old_total-a1.old_left+a1.requested_left FROM spot_list_reductions w JOIN order_amendments a1 ON a1.seq=w.amendment WHERE w.working_id=s.working_id AND w.leg='working' AND w.seq<s.seq ORDER BY w.seq DESC LIMIT 1) prior_working,
        (SELECT next_size FROM spot_list_reductions WHERE working_id=s.working_id AND leg='pending' AND seq<s.seq ORDER BY seq DESC LIMIT 1) prior_pending,
        NOT EXISTS(SELECT 1 FROM spot_list_reductions w WHERE w.working_id=s.working_id AND w.leg='working' AND w.seq>s.seq) last_size,
        CASE o.side WHEN 'buy' THEN (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=o.id AND seq<=CAST(json_extract(s.before_terms,'$.lastFill') AS INTEGER))
         ELSE (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE sell=o.id AND seq<=CAST(json_extract(s.before_terms,'$.lastFill') AS INTEGER)) END filled_before,
        (SELECT COALESCE(SUM(locked),0) FROM spot_proceeds_fills WHERE working_id=o.id AND fill<=CAST(json_extract(s.before_terms,'$.lastFill') AS INTEGER)) secured_before
       FROM spot_list_reductions s JOIN spot_order_lists l USING(working_id) JOIN orders o ON o.id=s.working_id
       LEFT JOIN order_amendments a ON a.seq=s.amendment LEFT JOIN movements m ON m.seq=s.movement LEFT JOIN margin_loan_events e ON e.reference=s.repayment
       LEFT JOIN commands cmd ON cmd.uid=s.owner AND cmd.nonce=s.nonce LEFT JOIN spot_list_requests orig USING(working_id)
       LEFT JOIN commands initial ON initial.uid=orig.owner AND initial.nonce=orig.nonce").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let item = receipt(&r)?;
        let before = &item["before"];
        let ack = r
            .get::<Option<&str>, _>("acknowledgement")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let placement = r
            .get::<Option<&str>, _>("placement")
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        let prior_working = r
            .get::<Option<i64>, _>("prior_working")
            .map(fmt)
            .map(Value::String)
            .unwrap_or_else(|| placement["followUp"]["working"]["quantity"].clone());
        let expected_pending = r
            .get::<Option<i64>, _>("prior_pending")
            .or(r.get("specified"));
        let working = item["leg"] == "working";
        let next: i64 = r.get("next_size");
        let id = r.get::<&str, _>("working_id");
        let owner = r.get::<&str, _>("owner");
        let size = before["remaining"].as_str().and_then(|v| fixed(v).ok());
        let total = before["quantity"].as_str().and_then(|v| fixed(v).ok());
        let released = r.get::<Option<i64>, _>("released").unwrap_or(0);
        let repaid = r.get::<Option<i64>, _>("repaid").unwrap_or(0);
        let current = if working {
            total
                .zip(size)
                .and_then(|(q, left)| q.checked_sub(left)?.checked_add(next))
        } else {
            total
        };
        let good = ack.as_ref() == Some(&item)
            && owner == r.get::<&str, _>("list_owner")
            && before["quantity"] == prior_working
            && before["price"] == fmt(r.get("price"))
            && before["symbol"] == item["symbol"]
            && before["wallet"] == item["wallet"]
            && before["side"] == r.get::<&str, _>("side")
            && before["revision"] == r.get::<i64, _>("previous").to_string().as_str()
            && r.get::<Option<i64>, _>("previous_seq").unwrap_or(0) == r.get::<i64, _>("previous")
            && before["sizing"] == placement["followUp"]["sizing"]
            && before["pendingQuantity"] == json!(expected_pending.map(fmt))
            && before["filled"] == fmt(r.get("filled_before"))
            && (before["lockedProceeds"].is_null()
                || before["lockedProceeds"] == fmt(r.get("secured_before")))
            && (!r.get::<bool, _>("last_size") || current == Some(r.get("live_qty")))
            && (0..=released).contains(&repaid)
            && (released == 0
                || (r.get::<Option<&str>, _>("m_owner") == Some(owner)
                    && r.get::<Option<&str>, _>("m_ref") == Some(id)
                    && r.get::<Option<&str>, _>("m_reason") == Some("改单退回多余冻结")
                    && r.get::<Option<i64>, _>("held_delta") == Some(-released)
                    && item["wallet"] == r.get::<&str, _>("m_wallet")
                    && item["asset"] == r.get::<&str, _>("m_asset")))
            && (repaid == 0
                || (r.get::<Option<&str>, _>("e_owner") == Some(owner)
                    && r.get::<Option<&str>, _>("e_order") == Some(id)
                    && r.get::<Option<&str>, _>("e_source") == Some("amend")
                    && item["asset"] == r.get::<&str, _>("e_asset")))
            && if working {
                r.get::<Option<&str>, _>("original") == Some(id)
                    && r.get::<Option<&str>, _>("result_order") == Some(id)
                    && r.get::<Option<&str>, _>("method") == Some("keep")
                    && r.get::<Option<i64>, _>("old_left") == size
                    && r.get::<Option<i64>, _>("old_total") == total
                    && size.is_some_and(|n| next < n)
                    && r.get::<Option<i64>, _>("requested_left") == Some(next)
                    && r.get::<Option<i64>, _>("new_price") == Some(r.get("price"))
                    && r.get::<i64, _>("reserve_before") - r.get::<i64, _>("reserve_after")
                        == released
            } else {
                expected_pending.is_some_and(|n| next < n) && released == 0 && repaid == 0
            };
        if !good {
            *errors += 1;
            if issues.len() < 30 {
                issues
                    .push(json!({"id":id,"issue":"主单或待启用条件减量、原顺位或资金回执不一致"}));
            }
        }
    }
    drop(rows);
    let missing:i64=sqlx::query_scalar("SELECT count(*) FROM commands x WHERE json_extract(x.result,'$.kind')='reduce_spot_list' AND NOT EXISTS(SELECT 1 FROM spot_list_reductions r WHERE r.owner=x.uid AND r.nonce=x.nonce)").fetch_one(c).await?;
    if missing > 0 {
        *errors += missing as u64;
        if issues.len() < 30 {
            issues.push(json!({"issue":"组合减量受理回执缺少原始记录"}));
        }
    }
    Ok(())
}
