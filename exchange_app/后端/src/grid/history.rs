use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    symbol: Option<String>,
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
            "mine" if u.role == "customer" && self.uid.as_ref().is_none_or(|id| id == &u.id) => {
                u.id.clone()
            }
            _ => return Err(denied("只能查询本人的现货网格")),
        };
        let n = self.limit.unwrap_or(20);
        ensure(
            (1..=40).contains(&n)
                && self.before.is_none_or(|x| x > 0)
                && owner.len() <= 64
                && self.id.as_ref().is_none_or(|id| id.len() == 36)
                && self.symbol.as_deref().is_none_or(|v| BASES.contains(&v)),
            "请检查策略查询范围",
        )?;
        Ok((owner, scope, n))
    }
}

async fn summary(c: &mut SqliteConnection, r: &SqliteRow, full: bool) -> Result<Value> {
    let id: &str = r.get("id");
    let t = engine::terms(r)?;
    let rows = sqlx::query("SELECT * FROM spot_grid_heads WHERE plan=? ORDER BY cell")
        .bind(id)
        .fetch_all(&mut *c)
        .await?;
    let mut count = 0;
    let mut turns = 0;
    let mut completed = 0;
    let mut cash = 0i128;
    let mut coins = 0i128;
    let mut heads = Vec::new();
    for h in &rows {
        let open = h.get::<&str, _>("state") == "open";
        let buy = h.get::<&str, _>("side") == "buy";
        let leg = h.get::<i64, _>("leg");
        let settled =
            h.get::<&str, _>("state") == "filled" && h.get::<i64, _>("stp_prevented") == 0;
        let held = i128::from(h.get::<i64, _>("reserve"));
        if open {
            count += 1;
            if buy { cash += held } else { coins += held }
        }
        completed += (leg - 1 + i64::from(settled)) / 2;
        turns += leg;
        if full {
            heads.push(json!({"cell":h.get::<i64,_>("cell"),"leg":leg,"order":h.get::<&str,_>("child"),"state":h.get::<&str,_>("state"),
 "side":h.get::<&str,_>("side"),"price":fmt(h.get("price")),"quantity":fmt(h.get("quantity")),"remaining":fmt(h.get("remaining")),
 "renew":r.get::<&str,_>("state")=="active"&&h.get::<bool,_>("renew"),"prevented":fmt(h.get("stp_prevented"))}));
        }
    }
    let mut plan = json!({"id":id,"seq":r.get::<i64,_>("seq").to_string(),"owner":r.get::<&str,_>("uid"),"state":r.get::<&str,_>("state"),
 "reason":r.get::<&str,_>("reason"),"createdMs":r.get::<i64,_>("created_ms"),"expiresMs":r.get::<i64,_>("expires_ms"),
 "endedMs":r.get::<Option<i64>,_>("ended_ms"),"cancelled":r.get::<i64,_>("cancelled"),"spec":t["spec"],"open":count,"orders":turns,
 "completed":completed,"heldQuote":fmt_wide(cash),"heldBase":fmt_wide(coins)});
    if full {
        plan["terms"] = t;
        plan["heads"] = json!(heads);
        if let Some((price, ms)) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT price,observed_ms FROM spot_grid_hits WHERE plan=?",
        )
        .bind(id)
        .fetch_optional(c)
        .await?
        {
            plan["hit"] = json!({"price":fmt(price),"atMs":ms});
        }
    }
    Ok(plan)
}
pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (owner, scope, n) = q.access(&u)?;
    let rows = sqlx::query(
        "SELECT * FROM spot_grids WHERE seq<?1 AND (?2='' OR uid=?2) AND (?3 IS NULL OR id=?3)
 AND (?4 IS NULL OR symbol=?4) AND (?5 IS NULL OR (state='active')=?5) ORDER BY seq DESC LIMIT ?6",
    )
    .bind(q.before.unwrap_or(i64::MAX))
    .bind(&owner)
    .bind(&q.id)
    .bind(&q.symbol)
    .bind(q.active)
    .bind((n + 1) as i64)
    .fetch_all(&mut *tx)
    .await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    let mut items = Vec::new();
    for r in rows.iter().take(n) {
        items.push(summary(&mut tx, r, false).await?);
    }
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":items,"next":next,"serverMs":now_ms()}),
    ))
}
pub async fn card(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<Option<Value>> {
    let Some(r) = sqlx::query("SELECT * FROM spot_grids WHERE uid=? AND id=?")
        .bind(owner)
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(None);
    };
    let p = summary(c, &r, false).await?;
    let s = &p["spec"];
    Ok(Some(
        json!({"asset":s["symbol"],"amount":fmt(r.get("quantity")),"state":p["state"],"wallet":"spot","venue":"spot","lower":s["lower"],"upper":s["upper"],
 "grids":s["grids"],"rounds":s["rounds"],"open":p["open"],"completed":p["completed"],"created":r.get::<i64,_>("created_ms")/1000}),
    ))
}

#[derive(Default)]
struct Totals {
    base: i128,
    quote: i128,
    bnb: i128,
}
impl Totals {
    fn json(&self) -> Value {
        json!({"base":fmt_wide(self.base),"quote":fmt_wide(self.quote),"bnbFee":fmt_wide(self.bnb)})
    }
    fn add(&mut self, x: &Totals) {
        self.base += x.base;
        self.quote += x.quote;
        self.bnb += x.bnb;
    }
}
fn wide(r: &SqliteRow, key: &str) -> Result<i128> {
    r.get::<&str, _>(key)
        .parse::<i128>()
        .ok()
        .filter(|n| *n >= 0 && *n <= i128::from(i64::MAX))
        .ok_or_else(|| bad("网格费用统计异常"))
}
// Reconstruct actual cash and asset flows from execution prices, not limit
// prices. Never add a fee in BNB to a USDT figure or count open legs as cycles.
async fn history(
    c: &mut SqliteConnection,
    id: &str,
    before: i64,
    limit: usize,
) -> Result<(Value, Vec<Value>, Option<String>)> {
    let orders=sqlx::query("SELECT l.*,o.side,o.state,o.quantity,o.remaining,o.stp_prevented,o.price,COALESCE(f.paid,'0') paid,COALESCE(bt.native_offset,'0') offset_paid,COALESCE(bt.bnb_paid,'0') bnb_paid
 FROM spot_grid_legs l JOIN orders o ON o.id=l.child LEFT JOIN trade_order_fees f ON f.order_id=o.id LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=o.id
 WHERE l.plan=? ORDER BY l.seq DESC").bind(id).fetch_all(&mut *c).await?;
    let mut amounts = std::collections::HashMap::<i64, (i128, i128)>::new();
    let mut fills=sqlx::query_as::<_,(i64,i64,i64)>("SELECT l.seq,f.price,f.quantity FROM spot_grid_legs l CROSS JOIN fills f ON f.buy=l.child WHERE l.plan=?1
 UNION ALL SELECT l.seq,f.price,f.quantity FROM spot_grid_legs l CROSS JOIN fills f ON f.sell=l.child WHERE l.plan=?1").bind(id).fetch(&mut *c);
    use futures_util::TryStreamExt;
    while let Some((seq, px, qty)) = fills.try_next().await? {
        let v = amounts.entry(seq).or_default();
        v.0 += i128::from(qty);
        v.1 += i128::from(notional(qty, px)?);
    }
    let (mut net, mut pairs) = (Totals::default(), Totals::default());
    let mut pending = std::collections::HashMap::new();
    let mut events = Vec::new();
    let mut next = None;
    for r in orders {
        let seq = r.get::<i64, _>("seq");
        let (size, cash) = amounts.remove(&seq).unwrap_or_default();
        let fee = wide(&r, "paid")? - wide(&r, "offset_paid")?;
        let bnb = wide(&r, "bnb_paid")?;
        let buy = r.get::<&str, _>("side") == "buy";
        let cell = r.get::<i64, _>("cell");
        let leg = r.get::<i64, _>("leg");
        let delta = Totals {
            base: if buy { size - fee } else { -size },
            quote: if buy { -cash } else { cash - fee },
            bnb,
        };
        net.add(&delta);
        if seq < before {
            if events.len() < limit {
                events.push(json!({"seq":seq.to_string(),"order":r.get::<&str,_>("child"),"atMs":r.get::<i64,_>("at_ms"),"cell":cell,"leg":leg,
 "side":r.get::<&str,_>("side"),"price":fmt(r.get("price")),"quantity":fmt(r.get("quantity")),"state":r.get::<&str,_>("state"),
 "filled":fmt_wide(size),"cash":fmt_wide(cash),"fee":fmt_wide(fee),"bnbFee":fmt_wide(bnb),"prevented":fmt(r.get("stp_prevented"))}));
            } else {
                next = events.last().map(|v| v["seq"].as_str().unwrap().to_owned())
            }
        }
        if r.get::<&str, _>("state") == "filled" && r.get::<i64, _>("stp_prevented") == 0 {
            if leg % 2 == 0 {
                pending.insert((cell, leg - 1), delta);
            } else if let Some(other) = pending.remove(&(cell, leg)) {
                pairs.add(&other);
                pairs.add(&delta);
            }
        }
    }
    Ok((
        json!({"paired":pairs.json(),"net":net.json()}),
        events,
        next,
    ))
}
pub async fn events(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (owner, scope, n) = q.access(&u)?;
    let id = q.id.as_deref().ok_or_else(|| bad("请指定网格"))?;
    let r = sqlx::query("SELECT * FROM spot_grids WHERE id=? AND (?2='' OR uid=?2)")
        .bind(id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| bad("没有可查询的网格"))?;
    let mut plan = summary(&mut tx, &r, true).await?;
    let (total, items, next) = history(&mut tx, id, q.before.unwrap_or(i64::MAX), n).await?;
    plan["totals"] = total;
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"plan":plan,"items":items,"next":next,"serverMs":now_ms()}),
    ))
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        v["kind"] == KIND || v["kind"] == "grid_stop",
        "仅可核对现货网格申请",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅顾客本人可以核对申请")?;
    let dead = format!("grid-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("grid-resolve:{}", s.user.id), 40)?;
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
