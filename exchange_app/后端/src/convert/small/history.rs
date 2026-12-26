use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    target: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn records(
    State(a): State<App>,
    h: HeaderMap,
    input: std::result::Result<Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Reply {
    let Query(q) = input.map_err(|_| bad("请核对兑换记录的查询条件"))?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let owner = match scope {
        "platform" => {
            u.admin()?;
            q.uid
        }
        "mine" => {
            ensure(
                u.role == "customer" && q.uid.is_none(),
                "仅可查看本人的小额兑换记录",
            )?;
            Some(u.id.clone())
        }
        _ => return Err(bad("记录范围无效")),
    };
    auth::rate(&a, format!("small-history:{}", u.id), 120)?;
    let size = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure((1..=50).contains(&size) && before > 0, "分页参数无效")?;
    let mut sql =
        sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT seq,receipt FROM small_batches WHERE seq<");
    sql.push_bind(before);
    if let Some(uid) = owner {
        ensure(!uid.is_empty() && uid.len() <= 64, "顾客编号无效")?;
        sql.push(" AND owner=").push_bind(uid);
    }
    if let Some(target) = q.target {
        ensure(TARGETS.contains(&target.as_str()), "目标币种无效")?;
        sql.push(" AND target=").push_bind(target);
    }
    if let Some(key) = q.reference {
        ensure(!key.is_empty() && key.len() <= 64, "兑换编号无效")?;
        sql.push(" AND (id=")
            .push_bind(key.clone())
            .push(" OR id=(SELECT batch FROM small_legs WHERE fill=")
            .push_bind(key)
            .push("))");
    }
    sql.push(" ORDER BY seq DESC LIMIT ")
        .push_bind(size as i64 + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = vec![];
    for r in rows.iter().take(size) {
        items.push(
            serde_json::from_str::<Value>(r.get("receipt")).map_err(|_| bad("小额兑换回执损坏"))?,
        );
    }
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"scope":scope,"owner":u.id,"items":items,"next":next}),
    ))
}

pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT receipt FROM small_batches WHERE owner=? AND id=?")
            .bind(owner)
            .bind(id)
            .fetch_optional(c)
            .await?;
    let Some(s) = row else { return Ok(None) };
    let t: Value = serde_json::from_str(&s).map_err(|_| bad("小额兑换回执无效"))?;
    let items=t["items"].as_array().ok_or_else(||bad("缺少兑换明细"))?.iter().map(|v|json!({
  "asset":v["asset"],"pay":v["pay"],"receive":v["receive"],"fee":v["fee"],"fill":v["fill"]
 })).collect::<Vec<_>>();
    Ok(Some(
        json!({"asset":t["target"],"amount":t["receive"],"state":"converted","created":t["atMs"].as_i64().unwrap_or(0)/1000,
 "payWallet":t["wallet"],"receiveWallet":"spot","items":items,"fee":t["fee"]}),
    ))
}
