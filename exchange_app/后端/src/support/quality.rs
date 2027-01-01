use super::*;
use axum::extract::Query;

pub(super) async fn require_ordinary(c: &mut SqliteConnection, t: &str) -> Result<()> {
    let protected: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM support_callbacks WHERE room=?)")
            .bind(t)
            .fetch_one(c)
            .await?;
    ensure(!protected, "回访由顾客确认结果，无法交回或代为结束")
}

const FIELDS:&str="q.ticket,q.responder,a.nick agentName,CAST(q.reply_seq AS TEXT) replySeq,
    q.status,q.stars,q.solved,q.requested,q.tag,q.note,q.created_ms ratedMs,q.room,q.contacted_ms contactedMs,q.closed_ms closedMs";
fn present(r: sqlx::sqlite::SqliteRow) -> Value {
    let mut v = row(r);
    for k in ["solved", "requested"] {
        v[k] = json!(v[k] == 1);
    }
    v
}

pub async fn context(
    c: &mut SqliteConnection,
    u: &User,
    t: &str,
    room: &Room,
) -> Result<Option<Value>> {
    let owner = u.role == "customer" && room.owner == u.id;
    if !owner && u.admin().is_err() {
        return Ok(None);
    }
    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM support_callbacks WHERE room=?")
            .bind(t)
            .fetch_optional(&mut *c)
            .await?;
    if source.is_none() && room.state != "closed" {
        return Ok(None);
    }
    let sql = format!(
        "SELECT {FIELDS} FROM support_quality q JOIN users a ON a.id=q.responder WHERE q.ticket=? AND q.owner=?"
    );
    if let Some(r) = sqlx::query(&sql)
        .bind(source.as_deref().unwrap_or(t))
        .bind(&room.owner)
        .fetch_optional(&mut *c)
        .await?
    {
        return Ok(Some(present(r)));
    }
    if !owner || source.is_some() {
        return Ok(None);
    }
    Ok(sqlx::query("SELECT e.ticket,e.responder,a.nick agentName,CAST(e.reply_seq AS TEXT) replySeq,'eligible' status
        FROM support_eligible e JOIN users a ON a.id=e.responder WHERE e.ticket=? AND e.owner=?")
        .bind(t).bind(&u.id).fetch_optional(c).await?.map(row))
}

fn receipt(kind: &str, t: &str, room: Option<&str>, ms: i64) -> Value {
    json!({"operation":kind,"ticket":t,"room":room,"atMs":ms})
}
fn exact(v: &Value, expected: Value) -> Result<()> {
    ensure(v == &expected, "请刷新会话后按当前内容提交")
}
pub async fn command(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    k: &str,
    nonce: &str,
) -> Result<Value> {
    let t = text(v, "ticket", 64)?;
    let ms = now_ms();
    let mut room = None;
    match k {
        "support_rate" => {
            ensure(u.role == "customer", "仅顾客可评价")?;
            let reply = text(v, "replySeq", 20)?;
            let stars = v["stars"]
                .as_i64()
                .filter(|n| (1..=5).contains(n))
                .ok_or_else(|| bad("请选择 1 至 5 星"))?;
            let solved = v["solved"]
                .as_bool()
                .ok_or_else(|| bad("请选择问题是否已解决"))?;
            let requested = v["requested"]
                .as_bool()
                .ok_or_else(|| bad("请选择是否需要回访"))?;
            ensure(!solved || !requested, "已解决的问题无需申请回访")?;
            let tag = v["tag"].as_str().unwrap_or("");
            ensure(
                matches!(tag, "" | "speed" | "answer" | "attitude" | "other"),
                "评价标签无效",
            )?;
            let note = v["note"].as_str().unwrap_or("").trim();
            ensure(
                note.chars().count() <= 300 && !note.contains('\0'),
                "评价留言最多 300 字",
            )?;
            exact(
                v,
                json!({"kind":k,"ticket":t,"replySeq":reply,"stars":stars,"solved":solved,"requested":requested,"tag":tag,"note":note}),
            )?;
            let n=sqlx::query("INSERT INTO support_ratings(ticket,owner,responder,reply_seq,stars,solved,requested,tag,note,created_ms,nonce)
                SELECT ticket,owner,responder,reply_seq,?,?,?,?,?,?,? FROM support_eligible e WHERE ticket=? AND owner=? AND CAST(reply_seq AS TEXT)=?
                 AND NOT EXISTS(SELECT 1 FROM support_ratings r WHERE r.ticket=e.ticket)")
                .bind(stars).bind(solved).bind(requested).bind(tag).bind(note).bind(ms).bind(nonce).bind(t).bind(&u.id).bind(reply).execute(&mut *c).await?;
            ensure(n.rows_affected() == 1, "会话不可评价或已评价，请刷新")?;
            audit(c, &u.id, k, t, "顾客评价").await?;
        }
        "support_return" => {
            u.admin()?;
            let body = text(v, "body", 1000)?;
            exact(v, json!({"kind":k,"ticket":t,"body":body}))?;
            let owner:String=sqlx::query_scalar("SELECT q.owner FROM support_quality q JOIN users x ON x.id=q.owner
                WHERE q.ticket=? AND q.status='waiting' AND x.role='customer' AND x.banned=0 AND q.created_ms<=?")
                .bind(t).bind(ms).fetch_optional(&mut *c).await?.ok_or_else(||bad("该请求已变更或顾客暂时无法接收回访"))?;
            let tid = id();
            // One separate admin-initiated room per request, even at the customer's ordinary ticket limit.
            sqlx::query("INSERT INTO tickets(id,uid,subject,agent,created,updated) VALUES(?,?,'客服回访',?,?,?)")
                .bind(&tid).bind(&owner).bind(&u.id).bind(now()).bind(now()).execute(&mut *c).await?;
            let seq = super::insert(c, &tid, &u.id, body).await?;
            sqlx::query("INSERT INTO support_callbacks(source,room,admin,first_seq,contacted_ms,nonce) VALUES(?,?,?,?,?,?)")
                .bind(t).bind(&tid).bind(&u.id).bind(seq).bind(ms).bind(nonce).execute(&mut *c).await?;
            audit(c, &u.id, k, t, "管理员发起站内回访").await?;
            room = Some(tid);
        }
        "support_confirm" => {
            ensure(u.role == "customer", "仅顾客可确认回访结果")?;
            let action = choice(v, "action", &["confirmed", "withdrawn"])?;
            let (actual,last):(Option<String>,Option<i64>)=sqlx::query_as("SELECT q.room,(SELECT max(seq) FROM messages WHERE ticket=q.room)
                FROM support_quality q WHERE q.ticket=? AND q.owner=? AND q.status IN ('waiting','contacted') AND COALESCE(q.contacted_ms,q.created_ms)<=?")
                .bind(t).bind(&u.id).bind(ms).fetch_optional(&mut *c).await?.ok_or_else(||bad("回访状态已变更，请刷新"))?;
            exact(
                v,
                json!({"kind":k,"ticket":t,"action":action,"room":actual,"last":last.map(|s|s.to_string())}),
            )?;
            sqlx::query("INSERT INTO support_confirmations(source,owner,action,last_seq,closed_ms,nonce) VALUES(?,?,?,?,?,?)")
                .bind(t).bind(&u.id).bind(action).bind(last).bind(ms).bind(nonce).execute(&mut *c).await?;
            if let Some(ref tid) = actual {
                let n=sqlx::query("UPDATE tickets SET state='closed',updated=? WHERE id=? AND state='open' AND uid=?")
                    .bind(now()).bind(tid).bind(&u.id).execute(&mut *c).await?;
                ensure(n.rows_affected() == 1, "回访会话已变更")?;
            }
            audit(
                c,
                &u.id,
                k,
                t,
                if action == "confirmed" {
                    "顾客确认已解决"
                } else {
                    "顾客撤回回访请求"
                },
            )
            .await?;
            room = actual;
        }
        _ => return Err(bad("回访操作无效")),
    }
    Ok(receipt(k, t, room.as_deref(), ms))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    lane: Option<String>,
    responder: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}
pub async fn desk(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    u.admin()?;
    let Query(f) = params.map_err(|_| bad("请检查评价筛选条件"))?;
    let responder = f.responder.as_deref().unwrap_or("");
    let before = f.before.unwrap_or(i64::MAX);
    let limit = f.limit.unwrap_or(20);
    ensure(
        responder.len() <= 64 && before > 0 && (1..=50).contains(&limit),
        "请检查评价分页参数",
    )?;
    let clause = match f.lane.as_deref().unwrap_or("all") {
        "all" => "1",
        "low" => "q.stars<=2",
        "unsolved" => "q.solved=0",
        "waiting" | "contacted" | "confirmed" | "withdrawn" | "rated" => "q.status=?",
        _ => return Err(bad("评价队列无效")),
    };
    let summary=row(sqlx::query("SELECT count(*) ratings,COALESCE(sum(stars),0) starSum,
        count(*) FILTER(WHERE solved=1) solved,count(*) FILTER(WHERE stars<=2) low,
        count(*) FILTER(WHERE requested=1) requested,count(*) FILTER(WHERE status='waiting') waiting,
        count(*) FILTER(WHERE status='contacted') contacted,count(*) FILTER(WHERE status='confirmed') confirmed,
        count(*) FILTER(WHERE status='withdrawn') withdrawn FROM support_quality WHERE (?='' OR responder=?)")
        .bind(responder).bind(responder).fetch_one(&mut *tx).await?);
    let sql=format!("SELECT {FIELDS},CAST(q.seq AS TEXT) cursor,q.owner,x.nick customer,t.subject,d.nick contactedBy
       FROM support_quality q JOIN users x ON x.id=q.owner JOIN users a ON a.id=q.responder
       JOIN tickets t ON t.id=q.ticket LEFT JOIN users d ON d.id=q.admin
       WHERE q.seq<? AND (?='' OR q.responder=?) AND {clause} ORDER BY q.seq DESC LIMIT ?");
    let mut query = sqlx::query(&sql)
        .bind(before)
        .bind(responder)
        .bind(responder);
    if clause == "q.status=?" {
        query = query.bind(f.lane.as_deref());
    }
    let mut items: Vec<_> = query
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(present)
        .collect();
    let next = if items.len() > limit as usize {
        items.pop();
        items.last().map(|v| v["cursor"].clone())
    } else {
        None
    };
    Ok(Json(
        json!({"owner":u.id,"items":items,"summary":summary,"next":next}),
    ))
}

// Reconstruct the original signed-in requests rather than trusting the dashboard projection.
fn verifies(r: &Value, prefix: &str, body: Value, room: Option<&str>, ms: &str) -> bool {
    let Some(at) = r[ms].as_i64() else {
        return false;
    };
    let expected = receipt(
        body["kind"].as_str().unwrap_or(""),
        r["ticket"].as_str().unwrap_or(""),
        room,
        at,
    );
    r[format!("{prefix}_hash")] == digest(body.to_string().as_bytes())
        && r[format!("{prefix}_result")] == expected.to_string().as_str()
}
pub(super) async fn differences(c: &mut SqliteConnection) -> Result<(i64, i64, i64)> {
    let actions:i64=sqlx::query_scalar("SELECT count(*) FROM audit WHERE action IN ('support_rate','support_return','support_confirm')").fetch_one(&mut *c).await?;
    let present:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('support_ratings','support_callbacks','support_confirmations')").fetch_one(&mut *c).await?;
    if present == 0 {
        return Ok((0, 0, actions));
    }
    ensure(present == 3, "客服评价数据表不完整")?;
    let (count,calls,ends):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM support_ratings),(SELECT count(*) FROM support_callbacks),(SELECT count(*) FROM support_confirmations)").fetch_one(&mut *c).await?;
    let mut bad_rows = (actions - count - calls - ends).abs();
    for table in [
        "support_ratings",
        "support_callbacks",
        "support_confirmations",
    ] {
        bad_rows +=
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pragma_foreign_key_check(?)")
                .bind(table)
                .fetch_one(&mut *c)
                .await?;
    }
    let mut after = 0i64;
    loop {
        let rows=sqlx::query("SELECT q.*,m.body,CAST(q.reply_seq AS TEXT) reply,
         a.fingerprint rate_hash,a.result rate_result,b.fingerprint call_hash,b.result call_result,f.fingerprint end_hash,f.result end_result,
         CASE WHEN e.ticket IS NULL OR (q.requested=0 AND q.status<>'rated') OR (q.solved=1 AND q.requested=1)
          OR (q.room IS NOT NULL AND (t.uid IS NOT q.owner OR t.agent IS NOT q.admin OR d.role IS NOT 'admin' OR t.linked<>''
             OR (t.state='closed')<>(q.closed_ms IS NOT NULL) OR q.contacted_ms<q.created_ms OR m.sender IS NOT q.admin
             OR q.first_seq IS NOT (SELECT min(seq) FROM messages WHERE ticket=q.room)))
          OR (q.closed_ms IS NOT NULL AND (z.owner IS NOT q.owner OR q.closed_ms<COALESCE(q.contacted_ms,q.created_ms)
             OR q.last_seq IS NOT (SELECT max(seq) FROM messages WHERE ticket=q.room)))
          THEN 1 ELSE 0 END invalid
         FROM support_quality q LEFT JOIN support_eligible e ON e.ticket=q.ticket AND e.owner=q.owner AND e.reply_seq=q.reply_seq AND e.responder=q.responder
         LEFT JOIN support_callbacks y ON y.source=q.ticket LEFT JOIN support_confirmations z ON z.source=q.ticket
         LEFT JOIN tickets t ON t.id=q.room LEFT JOIN users d ON d.id=q.admin LEFT JOIN messages m ON m.seq=q.first_seq
         LEFT JOIN commands a ON a.uid=q.owner AND a.nonce=q.nonce LEFT JOIN commands b ON b.uid=q.admin AND b.nonce=y.nonce
         LEFT JOIN commands f ON f.uid=q.owner AND f.nonce=z.nonce WHERE q.seq>? ORDER BY q.seq LIMIT 256")
         .bind(after).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for item in rows {
            after = item.get("seq");
            let r = row(item);
            let room = r["room"].as_str();
            let rate = json!({"kind":"support_rate","ticket":r["ticket"],"replySeq":r["reply"],"stars":r["stars"],"solved":r["solved"]==1,"requested":r["requested"]==1,"tag":r["tag"],"note":r["note"]});
            let mut ok = r["invalid"] == 0 && verifies(&r, "rate", rate, None, "created_ms");
            if room.is_some() {
                ok &= verifies(
                    &r,
                    "call",
                    json!({"kind":"support_return","ticket":r["ticket"],"body":r["body"]}),
                    room,
                    "contacted_ms",
                );
            }
            if !r["closed_ms"].is_null() {
                ok &= verifies(
                    &r,
                    "end",
                    json!({"kind":"support_confirm","ticket":r["ticket"],"action":r["status"],"room":room,"last":r["last_seq"].as_i64().map(|n|n.to_string())}),
                    room,
                    "closed_ms",
                );
            }
            bad_rows += i64::from(!ok);
        }
    }
    Ok((count, calls, bad_rows))
}
