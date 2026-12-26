use super::*;
use futures_util::TryStreamExt;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    market: Option<String>,
    id: Option<String>,
    symbol: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    active: Option<bool>,
}
impl Filter {
    fn access(&self, u: &User) -> Result<(String, &str, usize)> {
        let scope = self.scope.as_deref().unwrap_or("mine");
        let owner = match scope {
            "platform" => {
                u.admin()?;
                self.uid.clone().unwrap_or_default()
            }
            "mine" if u.role == "customer" && self.uid.as_ref().is_none_or(|v| v == &u.id) => {
                u.id.clone()
            }
            _ => return Err(denied("只能查看本人的分批委托")),
        };
        let n = self.limit.unwrap_or(20);
        ensure(
            (1..=40).contains(&n)
                && self.before.is_none_or(|x| x > 0)
                && owner.len() <= 64
                && self.id.as_ref().is_none_or(|v| v.len() == 36)
                && self.symbol.as_deref().is_none_or(|v| BASES.contains(&v))
                && self
                    .market
                    .as_deref()
                    .is_none_or(|v| matches!(v, "spot" | "futures" | "margin")),
            "请检查分批查询条件",
        )?;
        Ok((owner, scope, n))
    }
}
fn summary(row: &SqliteRow) -> Result<Value> {
    let request: Value =
        serde_json::from_str(row.get("request")).map_err(|_| bad("分批委托记录损坏"))?;
    let t = &request["terms"];
    Ok(
        json!({"id":row.get::<&str,_>("id"),"owner":row.get::<&str,_>("uid"),"seq":row.get::<i64,_>("seq").to_string(),"createdMs":row.get::<i64,_>("created_ms"),
 "spec":t["spec"],"wallet":row.get::<&str,_>("wallet"),"state":row.get::<&str,_>("state"),"open":row.get::<i64,_>("active"),"filled":fmt(row.get("filled")),
 "resting":fmt(row.get("resting")),"limitAverage":t["snapshot"]["layout"]["average"]}),
    )
}
pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let (uid, scope, n) = q.access(&u)?;
    let mut stmt = String::from("SELECT * FROM scaled_summary WHERE seq<?");
    let mut args = Vec::new();
    for (col, key) in [
        ("uid", Some(uid.as_str())),
        ("symbol", q.symbol.as_deref()),
        ("id", q.id.as_deref()),
    ] {
        if let Some(v) = key.filter(|v| !v.is_empty()) {
            stmt.push_str(&format!(" AND {col}=?"));
            args.push(v)
        }
    }
    if let Some(m) = q.market.as_deref() {
        if m == "margin" {
            stmt.push_str(" AND wallet LIKE 'margin:%'")
        } else {
            stmt.push_str(" AND wallet=?");
            args.push(m)
        }
    }
    if let Some(active) = q.active {
        stmt.push_str(if active {
            " AND active>0"
        } else {
            " AND active=0"
        })
    }
    stmt.push_str(" ORDER BY seq DESC LIMIT ?");
    let mut request = sqlx::query(&stmt).bind(q.before.unwrap_or(i64::MAX));
    for v in args {
        request = request.bind(v)
    }
    let rows = request.bind((n + 1) as i64).fetch_all(&mut *c).await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(n)
        .map(summary)
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":items,"next":next,"serverMs":now_ms()}),
    ))
}
pub async fn card(c: &mut SqliteConnection, owner: &str, key: &str) -> Result<Option<Value>> {
    let Some(r) = sqlx::query("SELECT * FROM scaled_summary WHERE uid=? AND id=?")
        .bind(owner)
        .bind(key)
        .fetch_optional(c)
        .await?
    else {
        return Ok(None);
    };
    let p = summary(&r)?;
    let s = &p["spec"];
    Ok(Some(
        json!({"asset":s["symbol"],"wallet":p["wallet"],"side":s["side"],"amount":s["quantity"],"lower":s["lower"],"upper":s["upper"],"parts":s["parts"],
 "state":p["state"],"open":p["open"],"filled":p["filled"],"intent":if s["contract"].is_string(){"close"}else{"open"},"created":r.get::<i64,_>("created_ms")/1000}),
    ))
}
pub async fn detail(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let (uid, scope, _) = q.access(&u)?;
    let id = q.id.as_deref().ok_or_else(|| bad("请选择分批委托"))?;
    let row = sqlx::query("SELECT * FROM scaled_summary WHERE id=?1 AND (?2='' OR uid=?2)")
        .bind(id)
        .bind(&uid)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("没有对应的分批委托"))?;
    let mut p = summary(&row)?;
    let t: Value = serde_json::from_str(row.get("request")).map_err(|_| bad("分批委托凭据损坏"))?;
    p["snapshot"] = t["terms"]["snapshot"].clone();
    let mut amounts = std::collections::HashMap::<i64, (i64, i128, i64)>::new();
    let mut fills=sqlx::query_as::<_,(i64,i64,i64)>("SELECT l.level,f.price,f.quantity FROM scaled_legs l CROSS JOIN fills f ON f.buy=l.child WHERE l.batch=?1
 UNION ALL SELECT l.level,f.price,f.quantity FROM scaled_legs l CROSS JOIN fills f ON f.sell=l.child WHERE l.batch=?1").bind(id).fetch(&mut *c);
    while let Some((k, price, n)) = fills.try_next().await? {
        let v = amounts.entry(k).or_default();
        v.0 += n;
        v.1 += i128::from(notional(n, price)?);
        v.2 += 1;
    }
    drop(fills);
    let rows=sqlx::query("SELECT l.*,o.*,COALESCE(f.paid,'0') fee_paid,COALESCE(f.waived,'0') fee_waived,COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid,COALESCE(f.revision,0) fee_revision,COALESCE(x.maker_ppm,0) fee_maker,COALESCE(x.taker_ppm,0) fee_taker
 FROM scaled_legs l JOIN orders o ON o.id=l.child LEFT JOIN trade_order_fees f ON f.order_id=o.id LEFT JOIN trade_fee_schedules x ON x.seq=f.revision LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=o.id WHERE l.batch=? ORDER BY l.level")
 .bind(id).fetch_all(&mut *c).await?;
    let mut items = Vec::new();
    let (mut cash, mut locked, mut borrowed, mut done) = (0i128, 0i128, 0i128, 0i64);
    for r in rows {
        let k = r.get::<i64, _>("level");
        let (filled, quote, count) = amounts.remove(&k).unwrap_or_default();
        let (qty, left, stp) = (
            r.get::<i64, _>("quantity"),
            r.get::<i64, _>("remaining"),
            r.get::<i64, _>("stp_prevented"),
        );
        ensure(qty == filled + left + stp, "分档成交与委托数量不符")?;
        let commission = commissions::order_summary(&r)?;
        let held = r.get::<i64, _>("reserve");
        let loan = r.get::<i64, _>("borrowed");
        cash += quote;
        locked += i128::from(held);
        borrowed += i128::from(loan);
        done += filled;
        items.push(json!({"level":k,"id":r.get::<&str,_>("child"),"state":r.get::<&str,_>("state"),"price":fmt(r.get("price")),"quantity":fmt(qty),
  "held":fmt(held),"borrowed":fmt(loan),"filled":fmt(filled),"average":average(quote,filled),"cash":fmt_wide(quote),"fills":count,"remaining":fmt(left),"prevented":fmt(stp),"commission":commission}));
    }
    ensure(
        items.len() == row.get::<i64, _>("parts") as usize,
        "分档记录不完整",
    )?;
    let cancel =
        sqlx::query("SELECT count,quantity,created_ms FROM scaled_cancellations WHERE batch=?")
            .bind(id)
            .fetch_optional(&mut *c)
            .await?;
    p["cancel"]=json!(cancel.map(|r|json!({"count":r.get::<i64,_>("count"),"quantity":fmt(r.get("quantity")),"atMs":r.get::<i64,_>("created_ms")})));
    p["execution"] = json!({"cash":fmt_wide(cash),"average":average(cash,done),"held":fmt_wide(locked),"borrowed":fmt_wide(borrowed)});
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"batch":p,"items":items,"next":null,"serverMs":now_ms()}),
    ))
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        v["kind"] == KIND || v["kind"] == CANCEL,
        "仅可核对分批委托申请",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅顾客本人可以核对申请")?;
    let dead = format!("scaled-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("scaled-resolve:{}", s.user.id), 40)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&s.user.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":s.user.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
