use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    asset: Option<String>,
    pool: Option<String>,
    reference: Option<String>,
    uid: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
impl Filter {
    fn check(&self, u: &User, activity: bool) -> Result<(bool, usize)> {
        let admin = match self.scope.as_deref().unwrap_or("mine") {
            "platform" => {
                u.admin()?;
                true
            }
            "mine" => {
                ensure(
                    u.role == "customer" && self.uid.is_none(),
                    "只能查看本人记录",
                )?;
                false
            }
            _ => return Err(bad("请选择查询范围")),
        };
        let n = self.limit.unwrap_or(20);
        ensure(
            (1..=50).contains(&n)
                && self.before.is_none_or(|b| b > 0)
                && self
                    .asset
                    .as_ref()
                    .is_none_or(|k| COINS.contains(&k.as_str()))
                && (activity || (self.reference.is_none() && self.uid.is_none())),
            "请核对币种和分页参数",
        )?;
        for s in [&self.pool, &self.uid, &self.reference]
            .into_iter()
            .flatten()
        {
            ensure(!s.is_empty() && s.len() <= 64, "请输入完整编号")?;
        }
        Ok((admin, n))
    }
    fn select(
        &self,
        admin: bool,
        owner: &str,
        n: usize,
        activity: bool,
    ) -> sqlx::QueryBuilder<'static, sqlx::Sqlite> {
        let mut s = sqlx::QueryBuilder::new(if activity {
            "SELECT e.*,p.asset,p.end_ms FROM launch_events e JOIN launch_pools p ON p.id=e.pool WHERE e.seq<"
        } else {
            "SELECT p.* FROM launch_pools p WHERE p.seq<"
        });
        s.push_bind(self.before.unwrap_or(i64::MAX));
        if let Some(asset) = &self.asset {
            s.push(" AND p.asset=").push_bind(asset.clone());
        }
        if let Some(id) = &self.pool {
            s.push(" AND p.id=").push_bind(id.clone());
        }
        if activity {
            if !admin {
                s.push(" AND e.uid=").push_bind(owner.to_owned());
            }
            if let Some(uid) = &self.uid {
                s.push(" AND e.uid=").push_bind(uid.clone());
            }
            if let Some(reference) = &self.reference {
                s.push(" AND e.id=").push_bind(reference.clone());
            }
        }
        s.push(if activity {
            " ORDER BY e.seq DESC LIMIT "
        } else {
            " ORDER BY p.seq DESC LIMIT "
        })
        .push_bind(n as i64 + 1);
        s
    }
}
fn page(u: &User, admin: bool, now: i64, items: Vec<Value>, more: bool) -> Value {
    let next = if more {
        items.last().map(|i| i["seq"].clone())
    } else {
        None
    };
    json!({"owner":u.id,"scope":if admin{"platform"}else{"mine"},"serverMs":now,"items":items,"next":next})
}
pub async fn pools(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (admin, n) = q.check(&u, false)?;
    auth::rate(&a, format!("launch-read:{}", u.id), 120)?;
    let rows = q
        .select(admin, &u.id, n, false)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let now = now_ms();
    let mut items = Vec::new();
    for row in rows.iter().take(n) {
        let p = Pool::row(row)?;
        let at = now.max(p.through).min(p.end);
        let total = p.value(at)?;
        let state = if p.completed.is_some() {
            "completed"
        } else if at >= p.end {
            "paying"
        } else if p.paused {
            "paused"
        } else {
            "open"
        };
        let mut item = json!({"id":p.id,"seq":row.get::<i64,_>("seq").to_string(),"asset":p.asset,"budget":fmt(p.budget),"cap":fmt(p.cap),
            "startMs":p.start,"endMs":p.end,"state":state,"atMs":at,"totalWeight":total.to_string(),"locked":fmt(p.locked),"participants":p.participants,
            "done":p.done,"paid":fmt(p.paid),"completedMs":p.completed,"returned":fmt(p.returned)});
        if admin {
            item["sponsor"] = json!(p.sponsor);
            item["policy"] = json!(p.policy);
        } else {
            let m = Member::load(&mut tx, &p.id, &u.id).await?;
            let w = m.value(at)?;
            item["mine"] = json!({"position":fmt(m.amount),"weight":w.to_string(),"estimate":fmt(share(p.budget,w,total)?),
                "member":(!m.id.is_empty()).then_some(&m.id),"joinedMs":(m.created>0).then_some(m.created),"settled":m.settled,
                "last":(!m.revision.is_empty()).then_some(m.revision)});
        }
        items.push(item);
    }
    let mut result = page(&u, admin, now, items, rows.len() > n);
    if admin {
        let mut balances = json!({});
        for asset in COINS {
            balances[asset] = json!(fmt(balance(&mut tx, &u.id, "funding", asset).await?.0));
        }
        result["balances"] = balances;
    } else {
        let (free, locked) = units(&mut tx, &u.id).await?;
        result["available"] = json!(fmt(free));
        result["locked"] = json!(fmt(locked));
    }
    Ok(Json(result))
}
pub async fn history(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (admin, n) = q.check(&u, true)?;
    auth::rate(&a, format!("launch-events:{}", u.id), 120)?;
    let rows = q
        .select(admin, &u.id, n, true)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let mut items = Vec::new();
    for r in rows.iter().take(n) {
        let e = settlement::Event {
            id: r.get("id"),
            owner: r.get("uid"),
            action: r.get("action"),
            at: r.get("at_ms"),
            delta: r.get("delta"),
            left: r.get("remaining"),
            weight: parse(r.get("weight"))?,
            paid: r.get("paid"),
        };
        let item = e.receipt(
            r.get("pool"),
            r.get("asset"),
            r.get("seq"),
            r.get("lock_move"),
            if admin { r.get("debit") } else { None },
            r.get("credit"),
        );
        items.push(item);
    }
    Ok(Json(page(&u, admin, now_ms(), items, rows.len() > n)))
}
pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let r=sqlx::query("SELECT e.*,p.asset FROM launch_events e JOIN launch_pools p ON p.id=e.pool WHERE e.uid=? AND e.id=? AND e.action IN('stake','redeem','settle')")
        .bind(uid).bind(key).fetch_optional(c).await?;
    let Some(row) = r else { return Ok(None) };
    let coin: &str = row.get("asset");
    let delta: i64 = row.get("delta");
    let paid: i64 = row.get("paid");
    let state: &str = row.get("action");
    Ok(Some(
        json!({"id":key,"state":state,"pool":row.get::<&str,_>("pool"),"created":row.get::<i64,_>("at_ms")/1000,
         "amount":fmt(if state=="settle"{paid}else{delta.abs()}),"asset":if state=="settle"{coin}else{"XLAN"},
         "rewardAsset":coin,"unlocked":fmt((-delta).max(0)),"lockMove":row.get::<Option<i64>,_>("lock_move").map(|i|i.to_string()),
         "credit":row.get::<Option<i64>,_>("credit").map(|i|i.to_string())}),
    ))
}
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    let command = choice(
        &v,
        "kind",
        &[
            "launch_publish",
            "launch_stake",
            "launch_redeem",
            "launch_pause",
            "launch_resume",
        ],
    )?;
    ensure(v.get("verification").is_none(), "核对时无需提交动态码")?;
    let expected = digest(v.to_string().as_bytes());
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    if admin_action(command.trim_start_matches("launch_")) {
        u.admin()?;
    } else {
        ensure(u.role == "customer", "仅可核对本人的申请")?;
    }
    let tag = format!("launch-abandoned/{expected}");
    let item = match session.record {
        Some((key, _)) if key == tag => None,
        Some((key, body)) => Some(crate::api::stored_result(&key, &body, &expected)?),
        None => {
            auth::rate(&a, format!("launch-resolution:{}", u.id), 48)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
