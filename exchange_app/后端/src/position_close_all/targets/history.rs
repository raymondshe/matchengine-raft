use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    active: Option<bool>,
    before: Option<i64>,
    limit: Option<i64>,
}
const READ:&str="SELECT p.seq,p.uid,p.id,p.profit,p.loss,p.source,p.created_ms,p.expires_ms,p.state,p.reason,p.previous,p.finished_ms,p.batch,
 json_extract(p.initial,'$.frame') AS initial_frame,json_extract(p.decision,'$.frame') AS final_frame,json_extract(p.request,'$.terms.spec.days') AS days,
 json_extract(p.request,'$.terms.snapshot.fees') AS fees,
 b.state AS execution,b.released,b.orders,b.conditions,b.reason AS execution_note,
 (SELECT id FROM pnl_targets WHERE previous=p.id) AS replacement,
 (SELECT count(*) FROM close_legs WHERE batch=b.seq AND state!='waiting' AND requested>filled+moved+other_closed) AS residual
 FROM pnl_targets p LEFT JOIN close_batches b ON b.id=p.batch AND b.uid=p.uid";
fn info(r: &SqliteRow) -> Result<Value> {
    let money = |name: &str| r.get::<Option<i64>, _>(name).map(fmt);
    let parsed = |name: &str| -> Result<Option<Value>> {
        r.get::<Option<String>, _>(name)
            .map(|s| serde_json::from_str(&s).map_err(|_| bad(CHANGED)))
            .transpose()
    };
    Ok(
        json!({"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"source":r.get::<&str,_>("source"),"profit":money("profit"),"loss":money("loss"),"days":r.get::<i64,_>("days"),
    "state":r.get::<&str,_>("state"),"reason":r.get::<&str,_>("reason"),
    "createdMs":r.get::<i64,_>("created_ms"),"expiresMs":r.get::<i64,_>("expires_ms"),"finishedMs":r.get::<Option<i64>,_>("finished_ms"),
    "previous":r.get::<Option<String>,_>("previous"),"replacement":r.get::<Option<String>,_>("replacement"),
    "initial":parsed("initial_frame")?,"trigger":parsed("final_frame")?,"fees":parsed("fees")?,
    "batch":r.get::<Option<String>,_>("batch"),"execution":r.get::<Option<String>,_>("execution"),
    "release":money("released"),"orders":r.get::<Option<i64>,_>("orders"),"conditions":r.get::<Option<i64>,_>("conditions"),
    "executionNote":r.get::<Option<String>,_>("execution_note"),"residual":r.get::<i64,_>("residual")}),
    )
}
pub async fn card(c: &mut SqliteConnection, owner: &str, key: &str) -> Result<Option<Value>> {
    let q = format!("{READ} WHERE p.uid=? AND p.id=?");
    let Some(row) = sqlx::query(&q)
        .bind(owner)
        .bind(key)
        .fetch_optional(c)
        .await?
    else {
        return Ok(None);
    };
    let x = info(&row)?;
    Ok(Some(
        json!({"asset":"份","amount":"1","wallet":"futures","created":row.get::<i64,_>("created_ms")/1000,
    "source":x["source"],"profit":x["profit"],"loss":x["loss"],"state":x["state"],"reason":x["reason"],
    "expiry":x["expiresMs"],"observed":x["trigger"]["total"],"batch":x["batch"],"execution":x["execution"],"residual":x["residual"]}),
    ))
}
pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let owner = match scope {
        "mine" if u.role == "customer" && q.uid.is_none() => Some(u.id.as_str()),
        "platform" => {
            u.admin()?;
            q.uid.as_deref()
        }
        _ => return Err(denied("只能查看本人的盈亏全平计划")),
    };
    auth::rate(&a, format!("pnl-targets:{}", u.id), 150)?;
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=60).contains(&limit)
            && before > 0
            && owner.is_none_or(|x| !x.is_empty() && x.len() <= 64)
            && q.id.as_ref().is_none_or(|x| !x.is_empty() && x.len() <= 64),
        "检查账户、计划编号和页大小",
    )?;
    let own = if owner.is_some() {
        "p.uid=?1"
    } else {
        "?1 IS NULL"
    };
    let only = match q.active {
        Some(true) => "AND p.state='armed'",
        Some(false) => "AND p.state!='armed'",
        None => "",
    };
    let filters = format!("{own} AND (?2 IS NULL OR p.id=?2) {only}");
    if q.before.is_some() {
        let sql =
            format!("SELECT EXISTS(SELECT 1 FROM pnl_targets p WHERE {filters} AND p.seq=?3)");
        ensure(
            sqlx::query_scalar::<_, bool>(&sql)
                .bind(owner)
                .bind(&q.id)
                .bind(before)
                .fetch_one(&mut *c)
                .await?,
            "翻页记录已变化，请刷新",
        )?;
    }
    let sql = format!("{READ} WHERE {filters} AND p.seq<?3 ORDER BY p.seq DESC LIMIT ?4");
    let rows = sqlx::query(&sql)
        .bind(owner)
        .bind(&q.id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(&mut *c)
        .await?;
    let next = (rows.len() > limit as usize)
        .then(|| rows[limit as usize - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(limit as usize)
        .map(info)
        .collect::<Result<Vec<_>>>()?;
    let mut status = Value::Null;
    if let Some(uid) = owner {
        let active = plan(&mut c, uid).await?;
        let book = lots(&mut c, uid).await?;
        let tape = prices(&mut c, &book, "contract").await?;
        let at = now_ms();
        let live = |source: &str| -> Result<Option<Value>> {
            if !valid(&tape, source, at) {
                return Ok(None);
            }
            Ok(Some(measure(&book, &tape, source, at)?.1))
        };
        let missing = |src: &str| {
            tape.iter()
                .filter(|(_, m)| selected(m, src, at).is_none())
                .map(|(s, _)| s)
                .collect::<Vec<_>>()
        };
        status = json!({"active":active,"lots":book.len(),"mark":live("mark")?,"contract":live("contract")?,
       "missingMark":missing("mark"),"missingContract":missing("contract"),"pending":pending(&mut c,uid).await?});
    }
    Ok(Json(
        json!({"actor":u.id,"owner":owner,"scope":scope,"items":items,"status":status,"next":next,"serverMs":now_ms()}),
    ))
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        v["kind"] == CREATE || v["kind"] == CANCEL,
        "仅可核对盈亏全平操作",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut c = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *c, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅限本人核对")?;
    let dead = format!("pnl-target-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("pnl-resolve:{}", s.user.id), 40)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&s.user.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *c)
                .await?;
            None
        }
    };
    c.commit().await?;
    Ok(Json(
        json!({"owner":s.user.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
