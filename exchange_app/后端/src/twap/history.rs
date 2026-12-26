use super::*;

impl Plan {
    fn card(&self) -> Value {
        json!({"asset":self.s.symbol,"amount":fmt(self.q),"state":self.p.state,"wallet":self.s.wallet(),
 "side":self.s.side,"venue":self.s.venue(),"intent":self.s.intent(),"price":self.s.price,"parts":self.s.parts,
 "created":self.created/1000,"filled":fmt(self.p.filled),"done":self.p.done,"average":average(&self.p.weighted,self.p.filled)})
    }
    fn info(&self) -> Result<Value> {
        let p = &self.p;
        Ok(
            json!({"id":self.id,"seq":self.seq.to_string(),"owner":self.owner,"createdMs":self.created,"terms":self.terms,
 "state":p.state,"revision":p.revision,"updatedMs":p.updated_ms,"nextMs":p.next_ms,"done":p.done,
 "filled":fmt(p.filled),"remaining":fmt(self.q-p.filled),"attempts":p.attempts,"missed":fmt(p.missed),
 "average":average(&p.weighted,p.filled),"amount":fmt_wide(wide(&p.cash)?),"reason":p.reason,
 "scheduled":if p.active(){Some(fmt(p.due(&self.s,self.q)))}else{None}}),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    market: Option<String>,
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
            _ => return Err(denied("只能查询本人的分时委托")),
        };
        let n = self.limit.unwrap_or(20);
        ensure(
            (1..=60).contains(&n)
                && self.before.is_none_or(|x| x > 0)
                && owner.len() <= 64
                && self.id.as_ref().is_none_or(|id| id.len() == 36)
                && self
                    .market
                    .as_deref()
                    .is_none_or(|v| matches!(v, "spot" | "margin" | "futures"))
                && self.symbol.as_deref().is_none_or(|v| BASES.contains(&v)),
            "请检查策略查询范围",
        )?;
        Ok((owner, scope, n))
    }
}
pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (owner, scope, n) = q.access(&u)?;
    let active = match q.active {
        Some(true) => " AND state IN('running','paused')",
        Some(false) => " AND state NOT IN('running','paused')",
        None => "",
    };
    let field = if owner.is_empty() { "" } else { " AND uid=?2" };
    let sql=format!("SELECT * FROM twap_plans WHERE seq<?1{field}{active} AND (?3 IS NULL OR id=?3) AND (?4 IS NULL OR symbol=?4)
 AND (?5 IS NULL OR wallet=?5 OR (?5='margin' AND wallet LIKE 'margin:%')) ORDER BY seq DESC LIMIT ?6");
    let rows = sqlx::query(&sql)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind(&owner)
        .bind(&q.id)
        .bind(&q.symbol)
        .bind(&q.market)
        .bind((n + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .into_iter()
        .take(n)
        .map(|r| Plan::read(r)?.info())
        .collect::<Result<Vec<Value>>>()?;
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":items,"next":next,"serverMs":now_ms(),"minimumSeconds":if a.sandbox{20}else{300}}),
    ))
}
pub async fn events(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (owner, scope, n) = q.access(&u)?;
    let id = q.id.as_deref().ok_or_else(|| bad("请指定分时委托"))?;
    let p = Plan::read(
        sqlx::query("SELECT * FROM twap_plans WHERE id=? AND (?2='' OR uid=?2)")
            .bind(id)
            .bind(&owner)
            .fetch_one(&mut *tx)
            .await?,
    )?;
    let rows=sqlx::query("SELECT seq,data,revision FROM twap_events WHERE plan=? AND seq<? ORDER BY seq DESC LIMIT ?")
 .bind(id).bind(q.before.unwrap_or(i64::MAX)).bind((n+1) as i64).fetch_all(&mut *tx).await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    let mut items = Vec::new();
    for r in rows.iter().take(n) {
        let e: Event = serde_json::from_str(r.get("data")).map_err(|_| bad("分时执行记录异常"))?;
        items.push(json!({"seq":r.get::<i64,_>("seq").to_string(),"action":e.action,"revision":r.get::<i64,_>("revision"),"atMs":e.at_ms,"dueMs":e.due_ms,
 "first":e.first,"count":e.count,"quantity":fmt(e.quantity),"filled":fmt(e.filled),"amount":fmt_wide(wide(&e.cash)?),
 "average":average(&e.weighted,e.filled),"order":e.order,"note":e.note}));
    }
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"plan":p.info()?,"items":items,"next":next,"serverMs":now_ms()}),
    ))
}
pub async fn card(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<Option<Value>> {
    let r = sqlx::query("SELECT * FROM twap_plans WHERE uid=? AND id=?")
        .bind(owner)
        .bind(id)
        .fetch_optional(c)
        .await?;
    r.map(Plan::read).transpose().map(|p| p.map(|i| i.card()))
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        v["kind"] == KIND || v["kind"] == "twap_control",
        "仅可核对交易分时委托申请",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅顾客本人可以核对申请")?;
    let dead = format!("twap-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("twap-resolve:{}", s.user.id), 40)?;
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
