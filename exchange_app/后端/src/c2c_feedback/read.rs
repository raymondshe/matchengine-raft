use super::*;

pub async fn score(c: &mut SqliteConnection, subject: &str) -> Result<Value> {
    let (positive, negative) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT positive,negative FROM c2c_feedback_totals WHERE subject=?",
    )
    .bind(subject)
    .fetch_optional(c)
    .await?
    .unwrap_or((0, 0));
    Ok(json!({"positive":positive,"negative":negative}))
}
const READ:&str="SELECT f.id,f.seq,f.head,f.state,f.appeal,w.data body,u.nick, strftime('%Y-%m-%d',w.at/1000,'unixepoch','+8 hours') day,
 json_extract(p.data,'$.text') reply,ca.state appeal_state,ca.ticket, json_extract(d.data,'$.reason') decision
 FROM c2c_feedback f JOIN c2c_feedback_events w ON w.seq=f.content JOIN users u ON u.id=f.author
 LEFT JOIN c2c_feedback_events p ON p.seq=f.reply LEFT JOIN c2c_feedback_cases ca ON ca.appeal=f.appeal
 LEFT JOIN c2c_feedback_events d ON d.seq=ca.closed";
fn item(r: &SqliteRow, private: bool) -> Result<Value> {
    let terms: Value = serde_json::from_str(r.get("body")).map_err(|_| bad("无法读取评价版本"))?;
    let anonymous = terms["anonymous"] == true;
    let mut out = json!({"id":r.get::<&str,_>("id"),"rating":terms["rating"],"text":terms["text"],"tags":terms["tags"],
        "anonymous":anonymous,"nickname":if anonymous{None}else{Some(r.get::<&str,_>("nick"))},
        "day":r.get::<&str,_>("day"),"reply":r.get::<Option<&str>,_>("reply")});
    if private {
        out["expected"] = json!(r.get::<i64, _>("head").to_string());
        out["state"] = json!(r.get::<&str, _>("state"));
        out["appealState"] = json!(r.get::<Option<&str>, _>("appeal_state"));
        out["decision"] = json!(r.get::<Option<&str>, _>("decision"));
    }
    Ok(out)
}
pub async fn order(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let (other, eligible) = parties(&mut c, &id, &u.id).await?;
    let row = sqlx::query(&format!("{READ} WHERE f.order_id=? AND f.author=?"))
        .bind(&id)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?;
    let mine = row.as_ref().map(|r| item(r, true)).transpose()?;
    Ok(Json(
        json!({"owner":u.id,"order":id,"counterparty":other,"eligible":eligible,"mine":mine}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    rating: Option<String>,
    before: Option<String>,
    limit: Option<i64>,
}
async fn list(c: &mut SqliteConnection, subject: &str, q: Page, mine: bool) -> Result<Json<Value>> {
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=50).contains(&limit) && uuid::Uuid::parse_str(subject).is_ok(),
        "评价对象或分页范围无效",
    )?;
    let mut sql = format!("{READ} WHERE f.subject=? AND f.state='visible' AND f.seq<?");
    let before = match &q.before {
        None => i64::MAX,
        Some(id) => sqlx::query_scalar("SELECT seq FROM c2c_feedback WHERE id=? AND subject=?")
            .bind(id)
            .bind(subject)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("评价分页与当前交易对手不符"))?,
    };
    if let Some(r) = &q.rating {
        ensure(
            matches!(r.as_str(), "positive" | "negative"),
            "评价筛选无效",
        )?;
        sql.push_str(" AND f.rating=?");
    }
    sql.push_str(" ORDER BY f.seq DESC LIMIT ?");
    let mut request = sqlx::query(&sql).bind(subject).bind(before);
    if let Some(r) = &q.rating {
        request = request.bind(r)
    }
    let rows = request.bind(limit + 1).fetch_all(&mut *c).await?;
    let next = (rows.len() > limit as usize).then(|| rows[limit as usize - 1].get::<&str, _>("id"));
    let items = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            let mut entry = item(r, mine)?;
            if mine {
                entry["ticket"] = json!(r.get::<Option<&str>, _>("ticket"));
            }
            Ok(entry)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(
        json!({"subject":subject,"owner":mine.then_some(subject),"score":score(c,subject).await?,"rating":q.rating,"items":items,"next":next}),
    ))
}
pub async fn public(
    State(a): State<App>,
    Path(subject): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    list(&mut c, &subject, q, false).await
}
pub async fn received(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    list(&mut c, &u.id, q, true).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    scope: Option<String>,
    state: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}
pub async fn cases(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Queue>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let desk = scope == "desk";
    ensure(desk || scope == "mine", "复核范围无效")?;
    if desk && !u.staff() {
        return Err(denied("需要工作人员权限"));
    }
    let status = q
        .state
        .as_deref()
        .unwrap_or(if desk { "open" } else { "all" });
    let limit = q.limit.unwrap_or(20);
    ensure(
        matches!(status, "all" | "open" | "kept" | "removed" | "superseded")
            && (1..=50).contains(&limit)
            && q.before.is_none_or(|v| v > 0),
        "复核筛选或分页无效",
    )?;
    let mut sql=String::from("SELECT ca.*,f.head,f.order_id,f.author,w.data content,e.data request,t.agent,t.state room,
       d.data decision FROM c2c_feedback_cases ca JOIN c2c_feedback_events e ON e.seq=ca.appeal
       JOIN c2c_feedback f ON f.id=ca.feedback JOIN c2c_feedback_events w ON w.seq=e.source
       JOIN tickets t ON t.id=ca.ticket LEFT JOIN c2c_feedback_events d ON d.seq=ca.closed WHERE ca.appeal<?");
    if !desk {
        sql.push_str(" AND ca.subject=?")
    }
    if status != "all" {
        sql.push_str(" AND ca.state=?")
    }
    sql.push_str(" ORDER BY ca.appeal DESC LIMIT ?");
    let mut query = sqlx::query(&sql).bind(q.before.unwrap_or(i64::MAX));
    if !desk {
        query = query.bind(&u.id)
    }
    if status != "all" {
        query = query.bind(status)
    }
    let rows = query.bind(limit + 1).fetch_all(&mut *c).await?;
    let next = (rows.len() > limit as usize)
        .then(|| rows[limit as usize - 1].get::<i64, _>("appeal").to_string());
    let mut items = Vec::new();
    for r in rows.iter().take(limit as usize) {
        let body: Value =
            serde_json::from_str(r.get("content")).map_err(|_| bad("评价版本无效"))?;
        let request: Value =
            serde_json::from_str(r.get("request")).map_err(|_| bad("申请资料无效"))?;
        let verdict = r
            .get::<Option<&str>, _>("decision")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let can_inspect =
            desk && (u.role == "admin" || r.get::<Option<&str>, _>("agent") == Some(&u.id));
        let independent = u.id != r.get::<&str, _>("subject") && u.id != r.get::<&str, _>("author");
        let mut row = json!({"appeal":r.get::<i64,_>("appeal").to_string(),"feedback":r.get::<&str,_>("feedback"),
            "state":r.get::<&str,_>("state"),"ticket":r.get::<&str,_>("ticket"),"rating":body["rating"],"text":body["text"],"tags":body["tags"],
            "anonymous":body["anonymous"],"reason":if !desk||can_inspect{request.get("reason")}else{None},
            "decision":verdict.as_ref().and_then(|v|v.get("reason")),"canDecide":can_inspect && independent && r.get::<&str,_>("state")=="open"});
        if !desk || can_inspect {
            let evidence: Vec<String> = sqlx::query_scalar(
                "SELECT cast(seq AS TEXT) FROM c2c_feedback_files WHERE appeal=? ORDER BY seq",
            )
            .bind(r.get::<i64, _>("appeal"))
            .fetch_all(&mut *c)
            .await?;
            row["evidenceHead"] = json!(evidence.last().map_or("0", String::as_str));
            row["evidence"] = json!(evidence);
        } else {
            row["decision"] = Value::Null;
            row["text"] = Value::Null;
            row["tags"] = Value::Null;
        }
        if can_inspect {
            row["order"] = json!(r.get::<&str, _>("order_id"));
            row["expected"] = json!(r.get::<i64, _>("head").to_string());
        }
        items.push(row);
    }
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"state":status,"items":items,"next":next}),
    ))
}
