use super::*;

fn snapshot(r: &SqliteRow) -> Value {
    let p = portfolio(r);
    let mark = r.get("mark");
    let (assets, debt) = p.values(mark);
    json!({"id":r.get::<&str,_>("id"),"seq":r.get::<i64,_>("seq").to_string(),"cycle":r.get::<i64,_>("cycle").to_string(),
        "owner":r.get::<&str,_>("uid"),"symbol":r.get::<&str,_>("symbol"),"severity":r.get::<&str,_>("event"),"thresholdPercent":r.get::<i64,_>("threshold"),
        "repeatHours":r.get::<i64,_>("hours"),"ruleRevision":r.get::<Option<i64>,_>("revision").unwrap_or(0).to_string(),
        "markPrice":fmt(mark),"markTime":r.get::<i64,_>("observed_ms"),"createdMs":r.get::<i64,_>("created_ms"),
        "assetValue":fmt_wide(assets/i128::from(SCALE)),"debtValue":fmt_wide(debt/i128::from(SCALE)),"ratio":levels::ratio(assets,debt),
        "noticeBoundary":p.boundary(r.get("threshold")),"liquidationBoundary":p.boundary(levels::LIQUIDATION)})
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let row=sqlx::query("SELECT n.*,s.revision FROM margin_call_notices n LEFT JOIN margin_call_rules s ON s.seq=n.rule WHERE n.uid=? AND n.id=?")
        .bind(owner).bind(id).fetch_optional(c).await?;
    Ok(row.map(|r|{let n=snapshot(&r);
        json!({"state":n["severity"],"wallet":format!("margin:{}",r.get::<&str,_>("symbol")),"asset":"USDT","amount":n["markPrice"],
            "created":r.get::<i64,_>("created_ms")/1000,"marginCall":n})}))
}
const UNSEEN: &str = "n.seq>COALESCE((SELECT through_event FROM margin_call_reads WHERE uid=n.uid),0) AND NOT EXISTS(SELECT 1 FROM margin_call_seen WHERE event=n.seq)";
pub async fn unread(c: &mut SqliteConnection, uid: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM margin_call_notices n WHERE n.uid=?1
        AND n.seq>COALESCE((SELECT through_event FROM margin_call_reads WHERE uid=?1),0)
        AND NOT EXISTS(SELECT 1 FROM margin_call_seen WHERE event=n.seq))",
    )
    .bind(uid)
    .fetch_one(c)
    .await?)
}
pub async fn mark_read(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    ensure(
        v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "kind" | "id" | "through"))
        }),
        "预警已读请求无效",
    )?;
    let id = v["id"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or_else(|| bad("预警通知编号无效"))?;
    let through = v["through"]
        .as_bool()
        .ok_or_else(|| bad("请选择已读范围"))?;
    let seq: i64 = sqlx::query_scalar("SELECT seq FROM margin_call_notices WHERE id=? AND uid=?")
        .bind(id)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查看的风险通知".into()))?;
    if through {
        sqlx::query("INSERT INTO margin_call_reads(uid,through_event) VALUES(?,?) ON CONFLICT(uid) DO UPDATE SET through_event=MAX(through_event,excluded.through_event)")
            .bind(&u.id).bind(seq).execute(c).await?;
    } else {
        sqlx::query("INSERT OR IGNORE INTO margin_call_seen(event) VALUES(?)")
            .bind(seq)
            .execute(c)
            .await?;
    }
    Ok(json!({"owner":u.id,"id":id,"seq":seq.to_string(),"through":through}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    symbol: Option<String>,
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    id: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<List>,
) -> Result<Json<Value>> {
    let mut tx = app.trade_reads.begin().await?;
    let user = crate::auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => false,
        "platform" => {
            user.admin()?;
            true
        }
        _ => return Err(bad("风险通知范围无效")),
    };
    let symbol = q
        .symbol
        .as_deref()
        .map(Market::get)
        .transpose()?
        .map(|m| m.symbol);
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit)
            && q.before.unwrap_or(1) > 0
            && (q.before.is_none() || q.id.is_none()),
        "通知翻页条件无效",
    )?;
    let mut b=sqlx::QueryBuilder::new(format!("SELECT n.*,s.revision,c.closed_ms,c.outcome,d.state,d.attempts,d.transport,d.delivered_ms,
       NOT({UNSEEN}) is_read FROM margin_call_notices n JOIN margin_call_cycles c ON c.seq=n.cycle JOIN margin_call_delivery d ON d.seq=n.seq
       LEFT JOIN margin_call_rules s ON s.seq=n.rule WHERE 1=1"));
    if !platform {
        b.push(" AND n.uid=").push_bind(&user.id);
    }
    if let Some(s) = symbol {
        b.push(" AND n.symbol=").push_bind(s);
    }
    if let Some(before) = q.before {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM margin_call_notices WHERE seq=? AND (? OR uid=?) AND (? IS NULL OR symbol=?))")
            .bind(before).bind(platform).bind(&user.id).bind(symbol).bind(symbol).fetch_one(&mut *tx).await?;
        ensure(valid, "风险通知翻页位置无效")?;
        b.push(" AND n.seq<").push_bind(before);
    }
    if let Some(id) = q.id.as_ref() {
        ensure(uuid::Uuid::parse_str(id).is_ok(), "风险通知编号无效")?;
        b.push(" AND n.id=").push_bind(id);
    }
    b.push(" ORDER BY n.seq DESC LIMIT ")
        .push_bind(limit as i64 + 1);
    let rows = b.build().fetch_all(&mut *tx).await?;
    if q.id.is_some() && rows.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "没有可查看的风险通知".into()));
    }
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items:Vec<_>=rows.iter().take(limit).map(|r|{
        let mut n=snapshot(r);n["closedMs"]=json!(r.get::<Option<i64>,_>("closed_ms"));n["outcome"]=json!(r.get::<Option<&str>,_>("outcome"));
        n["read"]=json!(r.get::<bool,_>("is_read"));n["mail"]=json!({"state":r.get::<&str,_>("state"),"transport":r.get::<Option<&str>,_>("transport"),
            "attempts":r.get::<i64,_>("attempts"),"deliveredMs":r.get::<Option<i64>,_>("delivered_ms")});n
    }).collect();
    let has_unread = if platform {
        false
    } else {
        unread(&mut tx, &user.id).await?
    };
    Ok(Json(
        json!({"owner":if platform{None}else{Some(user.id)},"scope":if platform{"platform"}else{"mine"},"symbol":symbol,"items":items,"next":next,"unread":has_unread}),
    ))
}
