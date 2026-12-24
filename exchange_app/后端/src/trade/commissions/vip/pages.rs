use super::*;

const SELECT:&str="SELECT v.*,o.venue,o.symbol,o.wallet,o.side,o.intent,f.taker_side,f.created*1000+f.subsecond_ms matched,
 r.id final,r.asset,r.basis,r.refund,r.at_ms settled,r.payout,r.debit,x.refund offset_xlan,x.id xlan_id,
 b.state bnb_state FROM vip_entries v JOIN orders o ON o.id=v.order_id AND o.uid=v.uid JOIN fills f ON f.seq=v.fill_seq
 LEFT JOIN vip_rebates r ON r.id=v.id LEFT JOIN bnb_fee_fills b ON b.fill_seq=v.fill_seq AND b.order_id=v.order_id
 LEFT JOIN xlan_settlements x ON x.fill_seq=v.fill_seq AND x.order_id=v.order_id";

fn describe(r: &SqliteRow, private: bool, admin: bool) -> Result<Value> {
    let n = r.get::<i64, _>("tier") as usize;
    let percent = LEVELS.get(n).ok_or_else(|| bad("VIP 等级异常"))?.3;
    let refund = r.get::<Option<i64>, _>("refund");
    let state = match refund {
        None => "pending",
        Some(0) if n == 0 => "counted",
        Some(0) => "dust",
        _ => "credited",
    };
    let mut item = json!({"id":r.get::<&str,_>("id"),"state":state,"level":n,"percent":percent,"created":r.get::<i64,_>("matched")/1000,
        "atMs":r.get::<i64,_>("at_ms"),"matchedMs":r.get::<i64,_>("matched"),"settledMs":r.get::<Option<i64>,_>("settled"),
        "revision":r.get::<i64,_>("policy").to_string(),"symbol":r.get::<&str,_>("symbol"),
        "venue":r.get::<&str,_>("venue"),"wallet":r.get::<&str,_>("wallet"),"side":r.get::<&str,_>("side"),
        "intent":r.get::<&str,_>("intent"),"maker":r.get::<&str,_>("taker_side")!=r.get::<&str,_>("side"),
        "order":r.get::<&str,_>("order_id"),"fill":r.get::<i64,_>("fill_seq").to_string(),
        "volume":fmt(r.get("volume")),"asset":r.get::<Option<&str>,_>("asset"),"basis":r.get::<Option<i64>,_>("basis").map(fmt),
        "amount":refund.map(fmt),"movement":r.get::<Option<i64>,_>("payout").map(|n|n.to_string()),
        "bnb":r.get::<Option<&str>,_>("bnb_state"),"xlanOffset":fmt(r.get::<Option<i64>,_>("offset_xlan").unwrap_or(0))});
    if private {
        item["seq"] = json!(r.get::<i64, _>("seq").to_string());
        item["spot"] = json!(fmt_wide(wide(r, "spot_window")?));
        item["perp"] = json!(fmt_wide(wide(r, "perp_window")?));
        item["xlan"] = json!(fmt(r.get("xlan")));
        item["xlanReceipt"] = json!(r.get::<Option<&str>, _>("xlan_id"));
    }
    if admin {
        item["uid"] = json!(r.get::<&str, _>("uid"));
        item["debit"] = json!(r.get::<Option<i64>, _>("debit").map(|n| n.to_string()));
    }
    Ok(item)
}
pub async fn receipt(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&format!(
        "{SELECT} WHERE v.uid=? AND v.id=? AND r.id IS NOT NULL"
    ))
    .bind(owner)
    .bind(id)
    .fetch_optional(c)
    .await?;
    row.as_ref().map(|r| describe(r, false, false)).transpose()
}
pub fn attach(r: &SqliteRow, fee: &mut Value) {
    if let Some(id) = r.get::<Option<&str>, _>("vip_id") {
        fee["vip"] = json!({"id":id,"level":r.get::<i64,_>("vip_level"),"amount":r.get::<Option<i64>,_>("vip_refund").map(fmt),
            "asset":r.get::<Option<&str>,_>("vip_asset")});
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    before: Option<i64>,
    limit: Option<usize>,
    scope: Option<String>,
    uid: Option<String>,
    reference: Option<String>,
    market: Option<String>,
    credits: Option<bool>,
}
async fn summary(c: &mut SqliteConnection, owner: Option<&str>, at: i64) -> Result<Value> {
    let (totals, count): (Vec<(String, i64, i64)>, i64) = if let Some(uid) = owner {
        (sqlx::query_as("SELECT asset,SUM(refund/1000000000),SUM(refund%1000000000) FROM vip_entries v JOIN vip_rebates r ON v.id=r.id WHERE v.uid=? AND refund>0 GROUP BY asset ORDER BY asset")
            .bind(uid).fetch_all(&mut *c).await?,sqlx::query_scalar("SELECT COUNT(*) FROM vip_entries WHERE uid=?").bind(uid).fetch_one(&mut *c).await?)
    } else {
        (sqlx::query_as("SELECT asset,SUM(refund/1000000000),SUM(refund%1000000000) FROM vip_rebates WHERE refund>0 GROUP BY asset ORDER BY asset").fetch_all(&mut *c).await?,
        sqlx::query_scalar("SELECT COUNT(*) FROM vip_entries").fetch_one(&mut *c).await?)
    };
    let mut result = Vec::new();
    for (a, hi, lo) in totals {
        let n = i128::from(hi) * 1_000_000_000 + i128::from(lo);
        result.push(json!({"asset":a,"amount":fmt_wide(n)}));
    }
    let mut data = json!({"count":count.to_string(),"totals":result});
    if let Some(uid) = owner {
        let s = Snapshot::read(c, uid, at).await?;
        let next:Option<(i64,i64,String)>=sqlx::query_as("SELECT v.at_ms,v.volume,o.venue FROM vip_entries v JOIN orders o ON o.id=v.order_id WHERE v.uid=? AND v.at_ms>? ORDER BY v.at_ms,v.fill_seq LIMIT 1")
           .bind(uid).bind(s.at-WINDOW).fetch_optional(&mut *c).await?;
        data["progress"] = json!({"asOfMs":s.at,"level":tier(s.volume,s.held),"spot":fmt_wide(s.volume[0]),"perp":fmt_wide(s.volume[1]),
            "xlan":fmt(s.held),"expires":next.map(|(ms,n,market)|json!({"atMs":ms+WINDOW,"venue":market,"volume":fmt(n)}))});
    }
    Ok(data)
}
pub async fn page(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let admin = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(
                u.role == "customer" && q.uid.is_none(),
                "仅可查询本人 VIP 权益",
            )?;
            false
        }
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("VIP 查询范围无效")),
    };
    auth::rate(&a, format!("vip-page:{}", u.id), 120)?;
    let owner = if admin {
        q.uid.as_deref()
    } else {
        Some(u.id.as_str())
    };
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0 && q.limit.unwrap_or(20) == 20, "翻页位置无效")?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(SELECT);
    sql.push(" WHERE v.seq<").push_bind(before);
    if let Some(uid) = owner {
        ensure(!uid.is_empty() && uid.len() <= 64, "账户编号无效")?;
        sql.push(" AND v.uid=").push_bind(uid);
    }
    if let Some(key) = q.reference.as_deref() {
        ensure(!key.is_empty() && key.len() <= 64, "业务编号无效")?;
        sql.push(" AND (v.id=")
            .push_bind(key)
            .push(" OR v.order_id=")
            .push_bind(key)
            .push(")");
    }
    match q.market.as_deref() {
        None => {}
        Some("spot") => {
            sql.push(" AND o.wallet='spot'");
        }
        Some("margin") => {
            sql.push(" AND o.wallet LIKE 'margin:%'");
        }
        Some("perp") => {
            sql.push(" AND o.venue='perp'");
        }
        _ => return Err(bad("市场无效")),
    }
    if q.credits == Some(true) {
        sql.push(" AND r.refund>0");
    }
    sql.push(" ORDER BY v.seq DESC LIMIT 21");
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let items = rows
        .iter()
        .take(20)
        .map(|r| describe(r, true, admin))
        .collect::<Result<Vec<_>>>()?;
    let now = now_ms();
    let mut page = json!({"scope":if admin{"platform"}else{"mine"},"owner":u.id,"subject":owner,"levels":levels(),"windowMs":WINDOW,"serverMs":now,
        "policy":current_policy(&mut tx).await?,"summary":summary(&mut tx,owner,now).await?,
        "items":items,"next":(rows.len()>20).then(||items[19]["seq"].clone())});
    if admin {
        let policies = sqlx::query("SELECT * FROM vip_policies ORDER BY seq DESC LIMIT 20")
            .fetch_all(&mut *tx)
            .await?;
        page["changes"] = json!(
            policies
                .iter()
                .map(|r| {
                    let mut p = policy(Some(r));
                    p["actor"] = json!(r.get::<&str, _>("actor"));
                    p
                })
                .collect::<Vec<_>>()
        );
        page["authenticatorRequired"] = json!(auth::authenticator::enabled(&mut tx, &u.id).await?);
    }
    Ok(Json(page))
}
// The order sheet needs only this signed-in user's current tier. Keep it
// independent from the historical rebate list, especially for active traders.
pub async fn level(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "仅可查看本人等级")?;
    auth::rate(&a, format!("vip-level:{}", u.id), 180)?;
    let p = current_policy(&mut tx).await?;
    let now = now_ms();
    if p["active"] != true {
        return Ok(Json(
            json!({"owner":u.id,"policy":p,"progress":null,"serverMs":now}),
        ));
    }
    let s = Snapshot::read(&mut tx, &u.id, now).await?;
    let i = tier(s.volume, s.held);
    Ok(Json(
        json!({"owner":u.id,"policy":p,"serverMs":now,"progress":{"asOfMs":s.at,"spot":fmt_wide(s.volume[0]),"perp":fmt_wide(s.volume[1]),"xlan":fmt(s.held),"level":i,"percent":LEVELS[i].3}}),
    ))
}
