use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    uid: Option<String>,
    reference: Option<String>,
    symbol: Option<String>,
    asset: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(q.uid.is_none() && u.role == "customer", "只能查询本人还款")?;
            false
        }
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("请检查还款查询范围")),
    };
    auth::rate(&a, format!("repay-history:{}", u.id), 120)?;
    let size = q.limit.unwrap_or(20);
    ensure(
        (1..=20).contains(&size) && q.before.is_none_or(|n| n > 0),
        "分页参数无效",
    )?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT b.id,b.uid,b.seq,b.receipt FROM margin_repay_batches b WHERE b.seq<",
    );
    sql.push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(uid) = if platform {
        q.uid.as_ref()
    } else {
        Some(&u.id)
    } {
        ensure(!uid.is_empty() && uid.len() <= 64, "请核对账户编号")?;
        sql.push(" AND b.uid=").push_bind(uid);
    }
    if let Some(key) = &q.reference {
        ensure(!key.is_empty() && key.len() <= 64, "请核对业务编号")?;
        sql.push(" AND (b.id=")
            .push_bind(key)
            .push(" OR b.id=(SELECT batch FROM margin_repay_lines WHERE repayment=")
            .push_bind(key)
            .push("))");
    }
    if q.symbol.is_some() || q.asset.is_some() {
        sql.push(" AND EXISTS(SELECT 1 FROM margin_repay_lines l WHERE l.batch=b.id");
        if let Some(s) = &q.symbol {
            Market::get(s)?;
            sql.push(" AND l.symbol=").push_bind(s);
        }
        if let Some(asset) = &q.asset {
            ensure(
                asset == "USDT" || BASES.contains(&asset.as_str()),
                "无效的还款币种",
            )?;
            sql.push(" AND l.asset=").push_bind(asset);
        }
        sql.push(")");
    }
    sql.push(" ORDER BY b.seq DESC LIMIT ")
        .push_bind(size as i64 + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = vec![];
    for row in rows.iter().take(size) {
        let r: Receipt =
            serde_json::from_str(row.get("receipt")).map_err(|_| bad("多账户还款记录无效"))?;
        ensure(
            r.id == row.get::<&str, _>("id")
                && r.owner == row.get::<&str, _>("uid")
                && r.seq == row.get::<i64, _>("seq").to_string(),
            "多账户还款归属无效",
        )?;
        items.push(r);
    }
    let next = (rows.len() > size).then(|| &items[size - 1].seq);
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}
pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT receipt FROM margin_repay_batches WHERE uid=? AND id=?")
            .bind(uid)
            .bind(key)
            .fetch_optional(c)
            .await?;
    let Some(raw) = raw else { return Ok(None) };
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("还款凭证无效"))?;
    ensure(r.id == key && r.owner == uid, "还款归属异常")?;
    // Only the paid amounts belong in a case, never other debts or balances.
    let items=r.items.iter().map(|p|json!({"symbol":p.symbol,"asset":p.asset,"paid":p.paid,"principal":p.principal,"interest":p.interest,"repayment":p.repayment,
   "cleared":p.clear(),"movement":p.movement})).collect::<Vec<_>>();
    Ok(Some(
        json!({"id":r.id,"asset":"MULTI","amount":items.len().to_string(),"created":r.at_ms/1000,
  "state":if r.cleared==items.len(){"cleared"}else{"paid"},"cleared":r.cleared,"items":items}),
    ))
}
// An unacknowledged request may still be in flight. Commit its tombstone or
// return its original receipt while holding the very same writer as confirm().
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(v["kind"] == KIND, "仅可核对多账户还款申请")?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(
        u.role == "customer" && v["terms"]["owner"] == u.id,
        "仅核对本人申请",
    )?;
    let dead = format!("margin-repay-abandoned/{hash}");
    let item = match session.record {
        Some((k, _)) if k == dead => None,
        Some((k, b)) => Some(crate::api::stored_result(&k, &b, &hash)?),
        None => {
            auth::rate(&app, format!("margin-repay-resolution:{}", u.id), 60)?;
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
