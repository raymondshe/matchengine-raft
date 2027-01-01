use super::*;
type Reply = Result<Json<Value>>;
const SELECT: &str = "SELECT e.*,p.mode,p.cap,p.keep_free,p.id AS authorization FROM perp_guard_events e JOIN perp_guard_rules p ON p.seq=e.rule";
const RULES:&str="SELECT e.*,EXISTS(SELECT 1 FROM perp_guard_watch w WHERE w.rule=e.seq) active,c.state AS lot_state,
 COALESCE((SELECT x.used+x.amount FROM perp_guard_events x WHERE x.contract=e.contract AND x.uid=e.uid ORDER BY x.seq DESC LIMIT 1),0) spent
 FROM perp_guard_rules e JOIN contracts c ON c.id=e.contract";

fn rule(r: &SqliteRow) -> Value {
    json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("id"),"contract":r.get::<&str,_>("contract"),"owner":r.get::<&str,_>("uid"),
      "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"mode":r.get::<&str,_>("mode"),"cap":fmt(r.get("cap")),
      "keepFree":fmt(r.get("keep_free")),"spent":fmt(r.get("spent")),"usedAtChange":fmt(r.get("used")),
      "margin":fmt(r.get("margin")),"quantity":fmt(r.get("quantity")),"entry":fmt(r.get("entry")),"leverage":r.get::<Option<i64>,_>("leverage"),
      "createdMs":r.get::<i64,_>("created_ms"),"revokedMs":r.get::<Option<i64>,_>("revoked_ms"),
      "active":r.get::<bool,_>("active"),"lotState":r.get::<&str,_>("lot_state")})
}
fn event(r: &SqliteRow, support: bool) -> Value {
    let long = r.get::<&str, _>("side") == "long";
    let margin: i64 = r.get("margin");
    let peer: i64 = r.get("peer_margin");
    let mark: i64 = r.get("mark");
    let mut terms = Terms {
        quantity: r.get("quantity"),
        entry: r.get("entry"),
        long_margin: if long { margin } else { peer },
        short_margin: if long { peer } else { margin },
    };
    let (equity, maintenance, _) = own(terms, long, mark);
    let trigger = |t: Terms| {
        let (lo, hi) = t.bounds();
        (if long { lo } else { hi }).map(fmt)
    };
    let before = trigger(terms);
    let amount: i64 = r.get("amount");
    if long {
        terms.long_margin += amount
    } else {
        terms.short_margin += amount
    }
    let cap: i64 = r.get("cap");
    let used: i64 = r.get("used");
    let at: i64 = r.get("observed_ms");
    let created: i64 = r.get("created_ms");
    let mut value = json!({"id":r.get::<&str,_>("id"),"seq":r.get::<i64,_>("seq").to_string(),"contract":r.get::<&str,_>("contract"),
       "owner":r.get::<&str,_>("uid"),"symbol":r.get::<&str,_>("symbol"),"asset":"USDT","side":r.get::<&str,_>("side"),
       "mode":r.get::<&str,_>("mode"),"state":r.get::<&str,_>("state"),"amount":fmt(amount),
       "mark":fmt(mark),"markAt":at,"entry":fmt(terms.entry),"quantity":fmt(terms.quantity),"leverage":r.get::<Option<i64>,_>("leverage"),
       "marginBefore":fmt(margin),"marginAfter":fmt(margin+amount),"triggerBefore":before,"triggerAfter":trigger(terms),
       "equity":fmt_wide(equity),"maintenance":fmt_wide(maintenance),"ratioPercent":ratio(equity,maintenance),
       "created":created/1000,"createdMs":created,"authorization":r.get::<&str,_>("authorization"),
       "movement":r.get::<Option<i64>,_>("movement").map(|s|s.to_string())});
    if !support {
        let free: i64 = r.get("free");
        value["freeBefore"] = json!(fmt(free));
        value["freeAfter"] = json!(fmt(free - amount));
        value["cap"] = json!(fmt(cap));
        value["keepFree"] = json!(fmt(r.get("keep_free")));
        value["spent"] = json!(fmt(used + amount));
        value["remaining"] = json!(fmt((cap - used - amount).max(0)));
        value["read"] = json!(r.get::<Option<i64>, _>("read_ms").is_some());
    }
    value
}
pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let r = sqlx::query(&format!("{SELECT} WHERE e.uid=? AND e.id=?"))
        .bind(uid)
        .bind(key)
        .fetch_optional(c)
        .await?;
    Ok(r.map(|r| event(&r, true)))
}
pub async fn unread(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM perp_guard_events WHERE uid=? AND read_ms IS NULL)",
    )
    .bind(uid)
    .fetch_one(c)
    .await?)
}
pub async fn read(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let key = text(v, "id", 36)?;
    let seq=sqlx::query_scalar::<_,i64>("UPDATE perp_guard_events SET read_ms=COALESCE(read_ms,MAX(created_ms,?)) WHERE uid=? AND id=? RETURNING seq")
        .bind(now_ms()).bind(&u.id).bind(key).fetch_optional(c).await?.ok_or_else(||bad("请选择本人的合约风险通知"))?;
    Ok(json!({"owner":u.id,"id":key,"seq":seq.to_string()}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    contract: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    active: Option<bool>,
    unread: Option<bool>,
    symbol: Option<String>,
}
async fn page(app: App, h: HeaderMap, q: Page, settings: bool) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let all = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(
                q.uid.is_none() && u.role == "customer",
                "仅限本人的合约记录",
            )?;
            false
        }
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("查询范围无效")),
    };
    let before = q.before.unwrap_or(i64::MAX);
    let limit = q.limit.unwrap_or(20);
    ensure(
        before > 0
            && (1..=80).contains(&limit)
            && (settings || q.active.is_none())
            && (!settings || q.unread.is_none()),
        "请核对筛选条件",
    )?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(if settings { RULES } else { SELECT });
    sql.push(" WHERE e.seq<").push_bind(before);
    if q.active == Some(true) {
        sql.push(" AND EXISTS(SELECT 1 FROM perp_guard_watch w WHERE w.rule=e.seq)");
    }
    if q.unread == Some(true) {
        sql.push(" AND e.read_ms IS NULL");
    }
    let owner = if all { q.uid } else { Some(u.id.clone()) };
    for (field, value) in [
        ("uid", owner),
        ("id", q.id),
        ("contract", q.contract),
        ("symbol", q.symbol),
    ] {
        if let Some(s) = value {
            ensure(!s.is_empty() && s.len() <= 64, "筛选编号无效")?;
            sql.push(" AND e.").push(field).push("=").push_bind(s);
        }
    }
    let rows = sql
        .push(" ORDER BY e.seq DESC LIMIT ")
        .push_bind((limit + 1) as i64)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(limit)
        .map(|r| if settings { rule(r) } else { event(r, false) })
        .collect::<Vec<_>>();
    let not_read = !all && unread(&mut tx, &u.id).await?;
    Ok(Json(
        json!({"items":items,"owner":u.id,"scope":if all{"platform"}else{"mine"},"next":next,"unread":not_read}),
    ))
}
pub async fn history(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    page(app, h, q, false).await
}
pub async fn settings(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    page(app, h, q, true).await
}
