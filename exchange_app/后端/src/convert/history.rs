use super::*;
pub(super) fn fill_ack(r: &SqliteRow) -> Value {
    json!({"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("owner"),"mode":r.get::<&str,_>("mode"),"state":"filled","quote":r.get::<Option<String>,_>("quote_id"),"plan":r.get::<Option<String>,_>("plan"),"pair":Pair::row(r),"pay":fmt(r.get("pay")),"receive":fmt(r.get("receive")),"atMs":r.get::<i64,_>("booked_ms")})
}
pub(crate) fn evidence(r: &SqliteRow) -> Value {
    let mut item = fill_ack(r);
    let object = item.as_object_mut().unwrap();
    object.extend(json!({"unit":r.get::<&str,_>("unit"),"requested":fmt(r.get("requested")),"fromPrice":fmt(r.get("from_price")),"toPrice":fmt(r.get("to_price")),"spreadBps":r.get::<i64,_>("spread_bps"),"fromMarkMs":r.get::<i64,_>("from_mark_ms"),"toMarkMs":r.get::<i64,_>("to_mark_ms"),"quotedMs":r.get::<i64,_>("quoted_ms"),"expiresMs":r.get::<i64,_>("expires_ms"),"slotMs":r.get::<i64,_>("slot_ms")}).as_object().unwrap().clone());
    item
}
pub(super) fn plan(r: &SqliteRow) -> Value {
    json!({"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("owner"),"mode":r.get::<&str,_>("mode"),"state":r.get::<&str,_>("state"),"revision":r.get::<i64,_>("revision").to_string(),"pair":Pair::row(r),
        "quantity":fmt(r.get("quantity")),"minimum":fmt(r.get("minimum")),"cadence":r.get::<&str,_>("cadence"),"reason":r.get::<&str,_>("reason"),"createdMs":r.get::<i64,_>("created_ms"),"expiresMs":r.get::<i64,_>("expires_ms"),"dueMs":r.get::<i64,_>("due_ms"),"cycle":r.get::<i64,_>("cycle"),"first":if r.get::<i64,_>("first_cycle")==0{"now"}else{"next"}})
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    plan: Option<String>,
}
impl Page {
    fn bounds(&self) -> Result<(i64, usize)> {
        let prior = self.before.unwrap_or(i64::MAX);
        let n = self.limit.unwrap_or(20);
        ensure(prior > 0 && (1..=50).contains(&n), "闪兑分页无效")?;
        Ok((prior, n))
    }
    fn platform(&self, u: &User) -> Result<bool> {
        match self.scope.as_deref().unwrap_or("mine") {
            "mine" => Ok(false),
            "platform" => {
                u.admin()?;
                Ok(true)
            }
            _ => Err(bad("闪兑记录范围无效")),
        }
    }
}
fn next(rows: &[SqliteRow], limit: usize) -> Option<String> {
    (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string())
}
pub async fn plans(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = q.bounds()?;
    ensure(
        q.plan
            .as_deref()
            .is_none_or(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()),
        "计划编号无效",
    )?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = q.platform(&u)?;
    let mut sql = String::from("SELECT * FROM convert_plans WHERE seq<?1");
    if !platform {
        sql.push_str(" AND owner=?3")
    }
    if q.plan.is_some() {
        sql.push_str(if platform { " AND id=?3" } else { " AND id=?4" });
    }
    sql.push_str(" ORDER BY seq DESC LIMIT ?2");
    let mut stmt = sqlx::query(&sql).bind(before).bind((limit + 1) as i64);
    if !platform {
        stmt = stmt.bind(&u.id)
    }
    if let Some(id) = &q.plan {
        stmt = stmt.bind(id);
    }
    let rows = stmt.fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":rows.iter().take(limit).map(plan).collect::<Vec<_>>(),"next":next(&rows,limit)}),
    ))
}
pub async fn events(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = q.bounds()?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = q.platform(&u)?;
    let mut filter = String::new();
    if !platform {
        filter.push_str(" AND owner=?")
    }
    if q.plan.is_some() {
        filter.push_str(" AND plan=?")
    }
    let sql=format!("WITH page AS MATERIALIZED(SELECT * FROM convert_events WHERE seq<? {filter} ORDER BY seq DESC LIMIT ?)
        SELECT e.*,COALESCE(f.mode,p.mode) mode,COALESCE(f.source,p.source) source,COALESCE(f.target,p.target) target,COALESCE(f.pay,p.quantity) pay,f.receive,(SELECT batch FROM small_legs WHERE fill=f.id) as small_batch
        FROM page e LEFT JOIN convert_fills f ON f.id=e.fill LEFT JOIN convert_plans p ON p.id=e.plan ORDER BY e.seq DESC");
    let mut stmt = sqlx::query(&sql).bind(before);
    if !platform {
        stmt = stmt.bind(&u.id)
    }
    if let Some(pid) = &q.plan {
        ensure(uuid::Uuid::parse_str(pid).is_ok(), "计划编号无效")?;
        stmt = stmt.bind(pid)
    }
    let rows = stmt.bind((limit + 1) as i64).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let items:Vec<_>=rows.iter().take(limit).map(|r|json!({"seq":r.get::<i64,_>("seq").to_string(),"owner":r.get::<&str,_>("owner"),"plan":r.get::<Option<String>,_>("plan"),"fill":r.get::<Option<String>,_>("fill"),"smallBatch":r.get::<Option<String>,_>("small_batch"),"mode":r.get::<&str,_>("mode"),"action":r.get::<&str,_>("action"),"reason":r.get::<&str,_>("reason"),"atMs":r.get::<i64,_>("at_ms"),"slotMs":r.get::<i64,_>("slot_ms"),"missed":r.get::<i64,_>("missed"),"from":r.get::<&str,_>("source"),"to":r.get::<&str,_>("target"),"pay":fmt(r.get("pay")),"receive":r.get::<Option<i64>,_>("receive").map(fmt)})).collect();
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":items,"next":next(&rows,limit)}),
    ))
}
pub async fn receipt(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let staff = u.admin().is_ok();
    let r = sqlx::query("SELECT * FROM convert_fills WHERE id=? AND (owner=? OR ?)")
        .bind(&id)
        .bind(&u.id)
        .bind(staff)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "未找到本账户的闪兑成交".into()))?;
    let mut fill = evidence(&r);
    if let Some(batch) =
        sqlx::query_scalar::<_, String>("SELECT batch FROM small_legs WHERE fill=?")
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?
    {
        fill["smallBatch"] = json!(batch);
    }
    if staff {
        fill["dealer"] = json!(r.get::<&str, _>("dealer"))
    }
    let legs=sqlx::query("SELECT seq,uid,wallet,asset,reason,free_delta,held_delta,free_after,held_after FROM movements WHERE ref=? AND reason IN('闪兑支付','闪兑到账','闪兑库存收入','闪兑库存支出','闪兑限价冻结','闪兑限价退回','闪兑库存划出','闪兑库存划入') AND (uid=? OR ?) ORDER BY seq").bind(&id).bind(&u.id).bind(staff).fetch_all(&mut *tx).await?;
    let postings:Vec<_>=legs.iter().map(|r|json!({"seq":r.get::<i64,_>("seq").to_string(),"owner":r.get::<&str,_>("uid"),"wallet":r.get::<&str,_>("wallet"),"asset":r.get::<&str,_>("asset"),"reason":r.get::<&str,_>("reason"),"free":fmt(r.get("free_delta")),"held":fmt(r.get("held_delta")),"freeAfter":fmt(r.get("free_after")),"heldAfter":fmt(r.get("held_after"))})).collect();
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"fill":fill,"movements":postings})))
}
pub async fn inventory(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let (before, limit) = q.bounds()?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    let balances=sqlx::query("SELECT wallet,asset,free FROM wallets WHERE uid=? AND wallet IN('funding','convert_inventory') ORDER BY wallet,asset").bind(&u.id).fetch_all(&mut *tx).await?;
    let rows = sqlx::query(
        "SELECT * FROM convert_inventory_moves WHERE owner=? AND seq<? ORDER BY seq DESC LIMIT ?",
    )
    .bind(&u.id)
    .bind(before)
    .bind((limit + 1) as i64)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"spreadBps":SPREAD,"balances":balances.iter().map(|r|json!({"wallet":r.get::<&str,_>("wallet"),"asset":r.get::<&str,_>("asset"),"free":fmt(r.get("free"))})).collect::<Vec<_>>(),
        "items":rows.iter().take(limit).map(|r|json!({"id":r.get::<&str,_>("id"),"asset":r.get::<&str,_>("asset"),"quantity":fmt(r.get("quantity")),"direction":r.get::<&str,_>("direction"),"atMs":r.get::<i64,_>("at_ms")})).collect::<Vec<_>>(),"next":next(&rows,limit)}),
    ))
}
fn intent(v: &Value) -> Result<String> {
    choice(
        v,
        "kind",
        &[
            "convert_accept",
            "convert_small",
            "convert_plan",
            "convert_cancel",
            "convert_resume",
            "convert_inventory",
        ],
    )?;
    Ok(digest(v.to_string().as_bytes()))
}
fn status(
    record: Option<(String, String)>,
    fingerprint: &str,
) -> Result<(&'static str, Option<Value>)> {
    match record {
        None => Ok(("missing", None)),
        Some((old, _)) if old.strip_prefix("convert-abandoned/") == Some(fingerprint) => {
            Ok(("abandoned", None))
        }
        Some((old, body)) => Ok((
            "posted",
            Some(crate::api::stored_result(&old, &body, fingerprint)?),
        )),
    }
}
pub async fn lookup(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    let sig = intent(&v)?;
    let (owner, record) = auth::user_command(&a, &h, nonce).await?;
    let (state, item) = status(record, &sig)?;
    Ok(Json(
        json!({"owner":owner,"operation":nonce,"status":state,"item":item}),
    ))
}
pub async fn abandon(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    let sig = intent(&v)?;
    let (owner, record) = auth::user_command(&a, &h, nonce).await?;
    if record.is_some() {
        let (state, item) = status(record, &sig)?;
        return Ok(Json(
            json!({"owner":owner,"operation":nonce,"status":state,"item":item}),
        ));
    }
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    let (mut state, item) = status(s.record, &sig)?;
    if state == "missing" {
        if v["kind"] == "convert_inventory" {
            s.user.admin()?
        }
        auth::rate(&a, format!("convert-abandon:{}", s.user.id), 48)?;
        sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
            .bind(&s.user.id)
            .bind(nonce)
            .bind(format!("convert-abandoned/{sig}"))
            .execute(&mut *tx)
            .await?;
        state = "abandoned";
    }
    tx.commit().await?;
    Ok(Json(
        json!({"owner":s.user.id,"operation":nonce,"status":state,"item":item}),
    ))
}
