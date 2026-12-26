use super::*;
const SELECT: &str =
    "SELECT r.*,p.asset,p.amount,p.expires,x.original refund_original,x.prior refund_prior,x.cumulative refund_cumulative,o.amount refund_total,
        (SELECT cumulative FROM pay_refunds WHERE original=r.id ORDER BY seq DESC LIMIT 1) refunded
        FROM pay_receipts r JOIN pay_requests p ON p.id=r.id
        LEFT JOIN pay_refunds x ON x.id=r.id LEFT JOIN pay_requests o ON o.id=x.original";
fn item(r: &SqliteRow, owner: Option<&str>) -> Value {
    let sender = r.get::<&str, _>("sender");
    let recipient = r.get::<&str, _>("recipient");
    let mut out = json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("id"),"asset":r.get::<&str,_>("asset"),
        "amount":fmt(r.get("amount")),"sender":sender,"recipient":recipient,"created":r.get::<i64,_>("created"),"fee":"0"});
    if let Some(original) = r.get::<Option<String>, _>("refund_original") {
        let total: i64 = r.get("refund_total");
        let paid: i64 = r.get("refund_cumulative");
        out["refund"] = json!({"original":original,"prior":fmt(r.get("refund_prior")),"total":fmt(total),"cumulative":fmt(paid),"remaining":fmt(total-paid)});
    }
    let debit = r.get::<i64, _>("debit").to_string();
    let credit = r.get::<i64, _>("credit").to_string();
    if let Some(uid) = owner {
        let sent = uid == sender;
        out["state"] = json!(if sent { "sent" } else { "received" });
        out["movement"] = json!(if sent { debit } else { credit });
        out["owner"] = json!(uid);
    } else {
        out["debit"] = json!(debit);
        out["credit"] = json!(credit);
        out["authenticator"] = json!(r.get::<bool, _>("factor"));
        out["generation"] = json!(r.get::<i64, _>("generation"));
        out["policyRevision"] = json!(r.get::<i64, _>("policy_revision"));
    }
    out
}
pub(super) async fn stored(
    c: &mut SqliteConnection,
    u: &User,
    nonce: &str,
    fingerprint: &str,
) -> Result<Option<Value>> {
    let row = sqlx::query(&format!("{SELECT} WHERE r.sender=? AND r.nonce=?"))
        .bind(&u.id)
        .bind(nonce)
        .fetch_optional(&mut *c)
        .await?;
    if let Some(r) = row {
        ensure(
            r.get::<&str, _>("fingerprint") == fingerprint,
            "操作编号已用于其他付款",
        )?;
        Ok(Some(item(&r, Some(&u.id))))
    } else {
        let reserved:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pay_refund_closed WHERE uid=? AND nonce=? AND fingerprint<>?)")
            .bind(&u.id).bind(nonce).bind(fingerprint).fetch_one(c).await?;
        ensure(!reserved, "操作编号已用于其他退款")?;
        Ok(None)
    }
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    key: &str,
) -> Result<Option<Value>> {
    let select = if evidence::has_refund_schema(c).await? {
        SELECT
    } else {
        "SELECT r.*,p.asset,p.amount,p.expires,NULL AS refund_original FROM pay_receipts r JOIN pay_requests p ON p.id=r.id"
    };
    let r = sqlx::query(&format!(
        "{select} WHERE r.id=?1 AND (r.sender=?2 OR r.recipient=?2)"
    ))
    .bind(key)
    .bind(owner)
    .fetch_optional(c)
    .await?;
    Ok(r.map(|r| item(&r, Some(owner))))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    owner: Option<String>,
    id: Option<String>,
    original: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}
async fn page(c: &mut SqliteConnection, u: &User, q: &Page, staff: bool) -> Result<Value> {
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure((1..=100).contains(&limit) && before > 0, "收付分页范围无效")?;
    let who = if staff {
        q.owner.as_deref().unwrap_or("")
    } else {
        &u.id
    };
    let key = q.id.as_deref().unwrap_or("");
    let original = q.original.as_deref().unwrap_or("");
    ensure(
        original.is_empty() || (original.len() == 36 && key.is_empty()),
        "请按一笔原单查询退款",
    )?;
    ensure(who.len() <= 64 && key.len() <= 36, "请检查顾客或收付单号")?;
    let mut sql = format!("{SELECT} WHERE r.seq<?");
    if !who.is_empty() {
        sql.push_str(" AND (r.sender=? OR r.recipient=?)")
    }
    if !key.is_empty() {
        sql.push_str(" AND r.id=?")
    }
    if !original.is_empty() {
        sql.push_str(" AND x.original=?")
    }
    sql.push_str(" ORDER BY r.seq DESC LIMIT ?");
    let mut query = sqlx::query(&sql).bind(before);
    if !who.is_empty() {
        query = query.bind(who).bind(who)
    }
    if !key.is_empty() {
        query = query.bind(key)
    }
    if !original.is_empty() {
        query = query.bind(original)
    }
    let rows = query.bind(limit + 1).fetch_all(&mut *c).await?;
    let items: Vec<_> = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            // Only the live list includes running totals. Never change sealed support cards.
            let mut entry = item(r, (!staff).then_some(who));
            if let Some(paid) = r.get::<Option<i64>, _>("refunded") {
                entry["returned"] = json!(fmt(paid));
            }
            entry
        })
        .collect();
    let next = (rows.len() > items.len()).then(|| items[items.len() - 1]["seq"].clone());
    Ok(json!({"items":items,"next":next,"refundsEnabled":true,"serverNow":now()}))
}
pub async fn mine(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.owner.is_none(), "只能查询本人的站内收付")?;
    let mut out = page(&mut tx, &u, &q, false).await?;
    let t = now();
    let pending = sqlx::query(
        "SELECT p.* FROM pay_requests p WHERE p.recipient=? AND p.cancelled IS NULL AND p.expires>?
        AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=p.id) ORDER BY p.seq DESC LIMIT 10",
    )
    .bind(&u.id)
    .bind(t)
    .fetch_all(&mut *tx)
    .await?;
    let (_, whitelist, until) = policy(&mut tx, &u).await?;
    out["owner"] = json!(u.id);
    out["pending"] = json!(pending.iter().map(Terms::from_row).collect::<Vec<_>>());
    out["holdUntil"] = json!(until);
    out["whitelist"] = json!(whitelist);
    Ok(Json(out))
}
pub async fn admin(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    Ok(Json(page(&mut tx, &u, &q, true).await?))
}
