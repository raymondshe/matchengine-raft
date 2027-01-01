use super::*;
use ring::digest::{SHA256, digest};
pub(super) const EVENT: &str =
    "SELECT e.*,d.digest FROM c2c_shortfall_events e LEFT JOIN c2c_evidence d ON d.seq=e.evidence";
pub(super) fn ack(e: &SqliteRow) -> Value {
    let commitment = json!([
        e.get::<i64, _>("seq"),
        e.get::<i64, _>("review"),
        e.get::<i64, _>("revision"),
        e.get::<i64, _>("round"),
        e.get::<&str, _>("order_id"),
        e.get::<&str, _>("actor"),
        e.get::<&str, _>("channel"),
        e.get::<&str, _>("action"),
        e.get::<Option<i64>, _>("amount"),
        e.get::<Option<&str>, _>("reference"),
        e.get::<Option<i64>, _>("happened"),
        e.get::<Option<i64>, _>("evidence"),
        e.get::<Option<&str>, _>("digest"),
        e.get::<Option<&str>, _>("reason"),
        e.get::<Option<i64>, _>("prior_full"),
        e.get::<i64, _>("at_ms")
    ]);
    json!({"id":e.get::<&str,_>("order_id"),"review":e.get::<i64,_>("review").to_string(),"owner":e.get::<&str,_>("actor"),"event":e.get::<i64,_>("seq").to_string(),"round":e.get::<i64,_>("round"),"revision":e.get::<i64,_>("revision"),"state":state(e.get("action")),"commitment":hex::encode(digest(&SHA256,commitment.to_string().as_bytes()).as_ref())})
}
fn item(r: &SqliteRow, u: &User, inspect: bool) -> Value {
    let own = inspect || r.get::<&str, _>("actor") == u.id;
    let reference = r.get::<Option<&str>, _>("reference").map(|s| {
        if own {
            s.to_owned()
        } else {
            format!("…{}", &s[s.len().saturating_sub(4).max(1)..])
        }
    });
    json!({"event":r.get::<i64,_>("seq").to_string(),"revision":r.get::<i64,_>("revision"),"round":r.get::<i64,_>("round"),"state":state(r.get("action")),"amount":r.get::<Option<i64>,_>("amount").map(fmt),"reference":reference,"happened":r.get::<Option<i64>,_>("happened"),"atMs":r.get::<i64,_>("at_ms"),"reason":r.get::<Option<&str>,_>("reason"),"evidence":if own{r.get::<Option<i64>,_>("evidence").map(|v|v.to_string())}else{None},"correctsFull":r.get::<Option<i64>,_>("prior_full").is_some()})
}
pub async fn summary(
    c: &mut SqliteConnection,
    row: &SqliteRow,
    u: &User,
    inspect: bool,
) -> Result<Value> {
    if !eligible(row) || (u.staff() && !inspect) {
        return Ok(Value::Null);
    }
    let review: i64 = row.get("seq");
    let order = row.get::<&str, _>("order_id");
    let fiat: i64 = row.get("fiat");
    let current = latest(c, review).await?;
    let original_full: Option<(i64, String)> = sqlx::query_as(
        "SELECT revision,reference FROM c2c_incoming WHERE order_id=? AND voided_ms IS NULL",
    )
    .bind(order)
    .fetch_optional(&mut *c)
    .await?;
    let resolved:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_shortfall_events WHERE order_id=? AND action='confirm' AND review<>?)").bind(order).bind(review).fetch_one(&mut *c).await?;
    let restricted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id IN (?,?) AND (banned=1 OR frozen=1))",
    )
    .bind(row.get::<&str, _>("buyer"))
    .bind(row.get::<&str, _>("seller"))
    .fetch_one(&mut *c)
    .await?;
    let refund = c2c_refunds::in_progress(c, order).await?;
    let mut out = json!({"order":order,"review":review.to_string(),"phase":row.get::<&str,_>("phase"),"open":row.get::<&str,_>("state")=="open","channel":c2c_incoming::channel(row.get("method")),"fiat":fmt(fiat),"earliest":row.get::<i64,_>("order_created"),"check":current.as_ref().map(check),"original":null,"sent":null,"confirmed":null,"latest":null,"outstanding":null,"refundActive":refund,"restricted":restricted,"alreadySettled":resolved,
      "priorFull":original_full.map(|(revision,r)|json!({"revision":revision,"reference":if inspect||u.id==row.get::<&str,_>("seller"){Some(r)}else{None}}))});
    if let Some(head) = current {
        let round = head.get("round");
        let initial = round_event(c, review, round, "report")
            .await?
            .ok_or_else(|| bad("少付款原始收款记录缺失"))?;
        out["outstanding"] = json!(fmt(fiat - initial.get::<i64, _>("amount")));
        out["original"] = item(&initial, u, inspect);
        out["latest"] = item(&head, u, inspect);
        for (kind, key) in [("sent", "sent"), ("confirm", "confirmed")] {
            if let Some(event) = round_event(c, review, round, kind).await? {
                out[key] = item(&event, u, inspect);
            }
        }
    }
    Ok(out)
}
pub async fn receipt(c: &mut SqliteConnection, order: &str, u: &User) -> Result<Option<Value>> {
    let review: Option<i64> = sqlx::query_scalar(
        "SELECT review FROM c2c_shortfall_events WHERE order_id=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(order)
    .fetch_optional(&mut *c)
    .await?;
    let Some(seq) = review else { return Ok(None) };
    let r = c2c_reviews::accessible(c, u, seq).await?;
    let inspect = c2c_reviews::can_inspect(c, u, seq).await?;
    let info = summary(c, &r, u, inspect).await?;
    Ok((!info.is_null()).then_some(info))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    before: Option<i64>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Path(review): Path<i64>,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let r = c2c_reviews::accessible(&mut c, &u, review).await?;
    let inspect = c2c_reviews::can_inspect(&mut c, &u, review).await?;
    if u.staff() && !inspect {
        return Err(denied("请由本案接待人员查看补款记录"));
    }
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "分页位置无效")?;
    let rows=sqlx::query("SELECT * FROM c2c_shortfall_events WHERE review=? AND revision<? ORDER BY revision DESC LIMIT 21").bind(review).bind(before).fetch_all(&mut *c).await?;
    Ok(Json(
        json!({"owner":u.id,"review":review.to_string(),"order":r.get::<&str,_>("order_id"),"items":rows.iter().take(20).map(|x|item(x,&u,inspect)).collect::<Vec<_>>(),"next":(rows.len()>20).then(||rows[19].get::<i64,_>("revision"))}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payment {
    revision: i64,
}
async fn payee(
    c: &mut SqliteConnection,
    h: &HeaderMap,
    review: i64,
    revision: i64,
) -> Result<(Value, Option<String>)> {
    let u = auth::user(c, h).await?;
    u.active()?;
    let r=sqlx::query("SELECT o.id,o.buyer,o.seller,o.payinfo,o.fiat,o.method,h.round,h.revision,i.amount,p.method payee,p.revision saved,v.qr
      FROM c2c_reviews r JOIN c2c_shortfall_heads h ON h.review=r.seq AND h.action='accept' JOIN p2p_orders o ON o.id=r.order_id
      JOIN c2c_shortfall_events i ON i.review=h.review AND i.revision=h.round
      LEFT JOIN c2c_order_payees p ON p.order_id=o.id LEFT JOIN c2c_payee_versions v ON v.method=p.method AND v.revision=p.revision
      WHERE r.seq=? AND r.state='open' AND h.revision=? AND o.buyer=?").bind(review).bind(revision).bind(&u.id).fetch_optional(&mut *c).await?.ok_or_else(||bad("当前没有本人已确认且待补付的账单"))?;
    let order = r.get::<&str, _>("id");
    active_parties(c, &u.id, r.get("seller")).await?;
    ensure(
        !c2c_refunds::in_progress(c, order).await?,
        "本案已进入原路退款核对",
    )?;
    let qr = r.get::<Option<String>, _>("qr").filter(|s| !s.is_empty());
    let saved = crate::c2c_payees::settlement::report(c, order, true, true).await?;
    let out = json!({"owner":u.id,"review":review.to_string(),"revision":revision,"order":order,"channel":c2c_incoming::channel(r.get("method")),"amount":fmt(r.get::<i64,_>("fiat")-r.get::<i64,_>("amount")),"instructions":r.get::<&str,_>("payinfo"),"payee":saved,"qr":null,"serverNow":now_ms()});
    Ok((out, qr))
}
pub async fn payment(
    State(app): State<App>,
    h: HeaderMap,
    Path(review): Path<i64>,
    Query(q): Query<Payment>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let (mut out, qr) = payee(&mut tx, &h, review, q.revision).await?;
    tx.commit().await?;
    if let Some(raw) = qr {
        let png = crate::c2c_payees::qr::picture(raw).await?;
        let mut tx = app.db.begin().await?;
        let (checked, _) = payee(&mut tx, &h, review, q.revision).await?;
        ensure(checked["owner"] == out["owner"], "受信设备已变更")?;
        out["serverNow"] = checked["serverNow"].clone();
        out["qr"] = json!({"mime":"image/png","base64":png});
    }
    Ok(Json(out))
}
