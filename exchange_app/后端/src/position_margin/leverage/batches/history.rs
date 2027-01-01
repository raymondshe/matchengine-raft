use super::*;
pub(super) fn valid_key(key: &str, nonce: &str) -> bool {
    uuid::Uuid::parse_str(key).is_ok_and(|v| v.to_string() == key) && nonce == format!("lv-{key}")
}
fn read(raw: &str, owner: &str, key: &str, hash: &str) -> Result<Value> {
    let item: Value = serde_json::from_str(raw).map_err(|_| bad("批量调杠杆回执损坏"))?;
    ensure(
        item["owner"] == owner
            && item["kind"] == KIND
            && item["id"] == key
            && digest(raw.as_bytes()) == hash,
        "批量调杠杆回执与原请求不符",
    )?;
    Ok(item)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    uid: Option<String>,
    scope: Option<String>,
    symbol: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}
pub async fn history(State(a): State<App>, h: HeaderMap, Query(q): Query<Search>) -> Reply {
    let mut tx = a.db.begin().await?;
    let user = auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let uid = match scope {
        "mine" => {
            ensure(
                user.role == "customer" && q.uid.is_none(),
                "仅可查询本人调整记录",
            )?;
            Some(user.id.as_str())
        }
        "platform" => {
            user.admin()?;
            q.uid.as_deref()
        }
        _ => return Err(bad("查询范围无效")),
    };
    let size = q.limit.unwrap_or(10);
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=20).contains(&size)
            && before > 0
            && [uid, q.reference.as_deref()]
                .into_iter()
                .flatten()
                .all(|s| !s.is_empty() && s.len() <= 64),
        "请核对筛选和分页参数",
    )?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT b.id,b.uid,b.seq,b.result_hash,c.result FROM leverage_batches b JOIN commands c ON c.uid=b.uid AND c.nonce=b.nonce WHERE b.seq<",
    );
    sql.push_bind(before);
    if let Some(id) = uid {
        sql.push(" AND b.uid=").push_bind(id);
    }
    if let Some(s) = q.symbol.as_deref() {
        ensure(BASES.contains(&s), "合约无效")?;
        sql.push(" AND b.symbol=").push_bind(s);
    }
    if let Some(r) = q.reference.as_deref() {
        sql.push(" AND b.id IN(SELECT ")
            .push_bind(r)
            .push(" UNION ALL SELECT batch FROM leverage_batch_items WHERE reference=")
            .push_bind(r)
            .push(" OR contract=")
            .push_bind(r)
            .push(")");
    }
    sql.push(" ORDER BY b.seq DESC LIMIT ").push_bind(size + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = vec![];
    for row in rows.iter().take(size as usize) {
        let item = read(
            row.get("result"),
            row.get("uid"),
            row.get("id"),
            row.get("result_hash"),
        )?;
        ensure(
            item["seq"] == row.get::<i64, _>("seq").to_string().as_str(),
            "调杠杆批次顺序有误",
        )?;
        items.push(item);
    }
    let next = (rows.len() > size as usize).then(|| items[size as usize - 1]["seq"].clone());
    Ok(Json(
        json!({"owner":user.id,"scope":scope,"items":items,"next":next}),
    ))
}
// Race a delayed confirm under the same writer lock. An abandoned nonce
// cannot ever be delivered later, even after a device change or reboot.
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let key = text(&v, "id", 36)?;
    let nonce = crate::api::command_nonce(&h)?;
    ensure(valid_key(key, nonce), "调杠杆请求编号无效")?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(
        u.role == "customer" && v == json!({"id":key,"owner":u.id}),
        "仅可核对本人申请",
    )?;
    let dead = format!("abandoned/{KIND}/{key}");
    let item = match session.record {
        Some((k, _)) if k == dead => None,
        Some((_, body)) => {
            let hash: String = sqlx::query_scalar(
                "SELECT result_hash FROM leverage_batches WHERE id=? AND uid=? AND nonce=?",
            )
            .bind(key)
            .bind(&u.id)
            .bind(nonce)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| bad("原请求不是批量调杠杆"))?;
            Some(read(&body, &u.id, key, &hash)?)
        }
        None => {
            auth::rate(&a, format!("leverage-resolve:{}", u.id), 50)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"id":key,"owner":u.id,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
