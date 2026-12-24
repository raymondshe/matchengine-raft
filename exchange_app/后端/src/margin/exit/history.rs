use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    symbol: Option<String>,
    scope: Option<String>,
    uid: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "platform" => {
            u.admin()?;
            true
        }
        "mine" => {
            ensure(q.uid.is_none(), "只能查询本人记录")?;
            false
        }
        _ => return Err(bad("请检查结算查询范围")),
    };
    let size = q.limit.unwrap_or(20);
    ensure(
        (1..=50).contains(&size) && q.before.is_none_or(|n| n > 0),
        "分页参数无效",
    )?;
    if let Some(s) = &q.symbol {
        Market::get(s)?;
    }
    let owner = if platform { q.uid } else { Some(u.id.clone()) };
    let mut sql =
        sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT seq,receipt FROM margin_exits WHERE seq<");
    sql.push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(ref uid) = owner {
        ensure(!uid.is_empty() && uid.len() <= 64, "请核对账户编号")?;
        sql.push(" AND uid=").push_bind(uid);
    }
    if let Some(ref s) = q.symbol {
        sql.push(" AND symbol=").push_bind(s);
    }
    if let Some(ref key) = q.reference {
        ensure(!key.is_empty() && key.len() <= 64, "请核对业务编号")?;
        sql.push(" AND (id=")
            .push_bind(key)
            .push(" OR order_id=")
            .push_bind(key)
            .push(" OR base_loan=")
            .push_bind(key)
            .push(" OR quote_loan=")
            .push_bind(key)
            .push(")");
    }
    sql.push(" ORDER BY seq DESC LIMIT ")
        .push_bind(size as i64 + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for r in rows.iter().take(size) {
        let mut value: Value =
            serde_json::from_str(r.get("receipt")).map_err(|_| bad("逐仓回执内容损坏"))?;
        value["seq"] = json!(r.get::<i64, _>("seq").to_string());
        items.push(value);
    }
    let next = (rows.len() > size).then(|| items[size - 1]["seq"].clone());
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}

pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let s: Option<String> =
        sqlx::query_scalar("SELECT receipt FROM margin_exits WHERE uid=? AND id=?")
            .bind(uid)
            .bind(key)
            .fetch_optional(c)
            .await?;
    let Some(raw) = s else { return Ok(None) };
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("逐仓凭证无效"))?;
    let paid = if r.legs[0].paid != "0" {
        &r.legs[0]
    } else {
        &r.legs[1]
    };
    // Omit collateral, balance snapshots, identity, signing evidence and other pairs.
    Ok(Some(
        json!({"id":r.id,"symbol":r.symbol,"created":r.created_ms/1000,"createdMs":r.created_ms,
        "amount":paid.paid,"asset":paid.asset,"state":if r.mode=="close"{"closed"}else{"repaid"},
        "settle":r.settle,"sweep":r.sweep,"trade":r.trade,
        "legs":r.legs.iter().map(|x|json!({"asset":x.asset,"principal":x.principal,"interest":x.interest,"paid":x.paid,
            "repayment":x.repayment,"transferred":x.transferred,"credit":x.credit})).collect::<Vec<_>>() }),
    ))
}

// An unacknowledged request may still be in flight. Commit its tombstone or
// return its original receipt while holding the very same writer as confirm().
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(v["kind"] == KIND, "仅可核对逐仓结算申请")?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(u.role == "customer", "仅核对本人申请")?;
    let dead = format!("margin-exit-abandoned/{hash}");
    let item = match session.record {
        Some((k, _)) if k == dead => None,
        Some((k, b)) => Some(crate::api::stored_result(&k, &b, &hash)?),
        None => {
            auth::rate(&app, format!("margin-exit-resolution:{}", u.id), 60)?;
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
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
