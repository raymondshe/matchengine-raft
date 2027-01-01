use super::*;
use sqlx::{Connection, sqlite::SqliteConnectOptions};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
impl Page {
    fn bounds(&self, u: &User) -> Result<(bool, i64, usize)> {
        let platform = match self.scope.as_deref().unwrap_or("mine") {
            "mine" => false,
            "platform" => {
                u.admin()?;
                true
            }
            _ => return Err(bad("撤单记录范围无效")),
        };
        let before = self.before.unwrap_or(i64::MAX);
        let limit = self.limit.unwrap_or(20);
        ensure(
            before > 0 && (1..=100).contains(&limit),
            "撤单分页位置或大小无效",
        )?;
        Ok((platform, before, limit))
    }
}
async fn batch(c: &mut SqliteConnection, id: &str, uid: &str, platform: bool) -> Result<SqliteRow> {
    sqlx::query("SELECT * FROM order_cancel_batches WHERE id=? AND (uid=? OR ?)")
        .bind(id)
        .bind(uid)
        .bind(platform)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查看的批量撤单记录".into()))
}
async fn recorded(c: &mut SqliteConnection, b: &SqliteRow) -> Result<Option<Value>> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT result FROM commands WHERE uid=? AND nonce=?")
            .bind(b.get::<&str, _>("uid"))
            .bind(b.get::<&str, _>("nonce"))
            .fetch_optional(c)
            .await?;
    Ok(raw.and_then(|value| serde_json::from_str(&value).ok()))
}

// A page of a large batch should only read its own items. The immutable command
// receipt was committed with the book and ledger; the audit independently recomputes it.
async fn confirmed_totals(c: &mut SqliteConnection, b: &SqliteRow) -> Result<Value> {
    let incomplete = || unavailable("批量撤单原始回执不完整，请联系平台核对");
    let mut receipt = recorded(c, b).await?.ok_or_else(incomplete)?;
    let result = receipt
        .as_object_mut()
        .and_then(|object| object.remove("result"))
        .filter(Value::is_object)
        .ok_or_else(incomplete)?;
    if receipt != summary(b) {
        return Err(incomplete());
    }
    Ok(result)
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (all, before, size) = q.bounds(&u)?;
    if q.before.is_some() {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM order_cancel_batches WHERE seq=? AND (uid=? OR ?))",
        )
        .bind(before)
        .bind(&u.id)
        .bind(all)
        .fetch_one(&mut *tx)
        .await?;
        ensure(ok, "分页位置不属于当前账户")?;
    }
    let query = if all {
        "SELECT * FROM order_cancel_batches WHERE seq<?1 ORDER BY seq DESC LIMIT ?2"
    } else {
        "SELECT * FROM order_cancel_batches WHERE uid=?3 AND seq<?1 ORDER BY seq DESC LIMIT ?2"
    };
    let mut read = sqlx::query(query).bind(before).bind((size + 1) as i64);
    if !all {
        read = read.bind(&u.id);
    }
    let rows = read.fetch_all(&mut *tx).await?;
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows.iter().take(size).map(summary).collect();
    Ok(Json(
        json!({"owner":u.id,"scope":if all{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}
pub async fn detail(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (all, before, size) = q.bounds(&u)?;
    let b = batch(&mut tx, &id, &u.id, all).await?;
    let seq: i64 = b.get("seq");
    if q.before.is_some() {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM order_cancel_items WHERE seq=? AND batch=?)",
        )
        .bind(before)
        .bind(seq)
        .fetch_one(&mut *tx)
        .await?;
        ensure(ok, "分页位置不属于本次撤单")?;
    }
    let rows = sqlx::query(
        "SELECT i.*,h.secured proceeds_hold,h.release_move FROM order_cancel_items i LEFT JOIN spot_list_proceeds h
         ON i.kind='order' AND h.working_id=i.subject AND h.release_move IS NOT NULL WHERE i.batch=? AND i.seq<? ORDER BY i.seq DESC LIMIT ?",
    )
    .bind(seq)
    .bind(before)
    .bind((size + 1) as i64)
    .fetch_all(&mut *tx)
    .await?;
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    let items:Vec<_>=rows.iter().take(size).map(|r|{
        let mut item=json!({"kind":r.get::<&str,_>("kind"),"id":r.get::<&str,_>("subject"),"order":r.get::<Option<&str>,_>("order_id"),
            "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"asset":r.get::<&str,_>("asset"),
            "quantity":r.get::<Option<i64>,_>("quantity").map(fmt),"filled":fmt(r.get("filled")),
            "released":fmt(r.get::<i64,_>("order_hold")+r.get::<i64,_>("plan_hold")),"repaid":fmt(r.get("repaid")),
            "loanReceipt":r.get::<Option<&str>,_>("repay_reference")});
        if let Some(held) = r.get::<Option<i64>,_>("proceeds_hold") {
            item["proceedsReturn"]=json!({"asset":r.get::<&str,_>("symbol"),"amount":fmt(held),"movement":r.get::<i64,_>("release_move").to_string()});
        }
        item
    }).collect();
    Ok(Json(
        json!({"viewer":u.id,"batch":summary(&b),"result":confirmed_totals(&mut tx,&b).await?,"items":items,"next":next}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    id: String,
    abandon: bool,
}
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Lookup>,
) -> Result<Json<Value>> {
    let key = crate::api::command_nonce(&h)?;
    ensure(
        uuid::Uuid::parse_str(&q.id).is_ok_and(|id| id.to_string() == q.id),
        "撤单批次编号无效",
    )?;
    let mut tx = if q.abandon {
        app.writer.begin_with("BEGIN IMMEDIATE").await?
    } else {
        app.db.begin().await?
    };
    let u = auth::user(&mut tx, &h).await?;
    let record = sqlx::query(
        "SELECT * FROM order_cancel_batches WHERE uid=?1 AND nonce=?2
            UNION ALL SELECT * FROM order_cancel_batches WHERE id=?3 AND uid=?1 LIMIT 1",
    )
    .bind(&u.id)
    .bind(key)
    .bind(&q.id)
    .fetch_optional(&mut *tx)
    .await?;
    let status;
    let mut item = Value::Null;
    if let Some(r) = record {
        ensure(
            r.get::<&str, _>("id") == q.id && r.get::<&str, _>("nonce") == key,
            "操作编号与撤单批次不符",
        )?;
        item = summary(&r);
        item["result"] = confirmed_totals(&mut tx, &r).await?;
        status = "posted";
    } else {
        let finger: Option<String> =
            sqlx::query_scalar("SELECT fingerprint FROM commands WHERE uid=? AND nonce=?")
                .bind(&u.id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let marker = format!("cancel-orders-abandoned/{}", q.id);
        status = match finger {
            Some(v) if v == marker => "abandoned",
            Some(_) => return Err(bad("操作编号已用于其他请求")),
            None if q.abandon => {
                auth::rate(&app, format!("cancel-orders-abandon:{}", u.id), 24)?;
                sqlx::query("INSERT INTO commands VALUES(?,?,?,'null')")
                    .bind(&u.id)
                    .bind(key)
                    .bind(&marker)
                    .execute(&mut *tx)
                    .await?;
                "abandoned"
            }
            None => "missing",
        };
    }
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"id":q.id,"operation":key,"status":status,"batch":item}),
    ))
}

async fn reconcile(c: &mut SqliteConnection, b: &SqliteRow) -> Result<Value> {
    let seq: i64 = b.get("seq");
    let id: &str = b.get("id");
    let owner: &str = b.get("uid");
    let wallet: &str = b.get("wallet");
    let ledger:i64=sqlx::query_scalar("WITH due AS (SELECT asset,SUM(order_hold+plan_hold) amount FROM order_cancel_items WHERE batch=?1 GROUP BY asset HAVING amount>0),
        journal AS (SELECT asset,SUM(free_delta) free,SUM(held_delta) held,count(*) entries,MIN(uid=?3 AND wallet=?4) owned
        FROM movements WHERE ref=?2 AND reason='批量撤单解冻' GROUP BY asset),
        coins AS (SELECT asset FROM due UNION SELECT asset FROM journal)
        SELECT count(*) FROM coins LEFT JOIN due USING(asset) LEFT JOIN journal USING(asset) WHERE free IS NOT amount
        OR held IS NOT -amount OR entries IS NOT 1 OR owned IS NOT 1").bind(seq).bind(id).bind(owner).bind(wallet).fetch_one(&mut *c).await?;
    let records:i64=sqlx::query_scalar("SELECT COUNT(*) FROM order_cancel_items i LEFT JOIN orders o ON o.id=i.order_id
        LEFT JOIN margin_loan_events m ON m.reference=i.repay_reference
        LEFT JOIN spot_plans s ON i.kind='spot_condition' AND s.id=i.subject
        LEFT JOIN exit_plans p ON i.kind IN ('fixed','trailing') AND p.id=i.subject
        WHERE i.batch=?1 AND ((i.order_id IS NOT NULL AND (o.uid IS NOT ?2 OR o.wallet IS NOT ?3 OR o.symbol IS NOT i.symbol
        OR o.side IS NOT i.side OR o.state IS NOT 'cancelled' OR o.reserve IS NOT 0 OR o.remaining IS NOT i.quantity OR i.filled IS NOT o.quantity-o.remaining-o.stp_prevented))
        OR (i.kind='order' AND i.subject IS NOT i.order_id) OR (i.kind='spot_condition' AND
          (s.state IS NOT 'cancelled' OR s.uid IS NOT ?2 OR s.wallet IS NOT ?3 OR s.reserve IS NOT 0 OR s.symbol IS NOT i.symbol OR
           (i.order_id IS NOT NULL AND i.order_id IS NOT s.maker_id AND i.order_id IS NOT s.child_id)))
        OR (i.kind IN ('fixed','trailing') AND (p.uid IS NOT ?2 OR p.strategy IS NOT i.kind OR p.symbol IS NOT i.symbol OR
           p.state IS NOT CASE WHEN i.order_id IS NULL THEN 'cancelled' ELSE 'triggered' END OR p.order_id IS NOT i.order_id))
        OR (i.repaid>0 AND (m.uid IS NOT ?2 OR m.order_id IS NOT i.order_id OR m.asset IS NOT i.asset OR m.amount IS NOT i.repaid OR m.action IS NOT 'repay' OR m.source IS NOT 'cancel'))
        OR (i.asset IS NOT CASE WHEN ?3='futures' OR i.side='buy' THEN 'USDT' ELSE i.symbol END)
        OR (?4<>'all' AND i.symbol<>?4) OR (?5<>'all' AND i.side<>?5) OR (?6='orders' AND i.kind<>'order') OR (?6='conditions' AND i.kind='order'))")
        .bind(seq).bind(owner).bind(wallet).bind(b.get::<&str,_>("symbol")).bind(b.get::<&str,_>("side")).bind(b.get::<&str,_>("category")).fetch_one(&mut *c).await?;
    let original = recorded(c, b).await?;
    let totals = totals(c, seq).await?;
    let mut expected = summary(b);
    expected["result"] = totals;
    let command = i64::from(
        original.as_ref() != Some(&expected)
            || expected["result"]["count"].as_i64().unwrap_or(0) > b.get::<i64, _>("reviewed"),
    );
    Ok(
        json!({"id":id,"ledger":ledger,"records":records,"command":command,"mismatches":ledger+records+command}),
    )
}
pub async fn audit(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    let r = batch(&mut tx, &id, &u.id, true).await?;
    Ok(Json(reconcile(&mut tx, &r).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .read_only(true),
    )
    .await?;
    let mut tx = c.begin().await?;
    let mut last = 0;
    let mut count = 0;
    let mut differences = 0;
    loop {
        let rows =
            sqlx::query("SELECT * FROM order_cancel_batches WHERE seq>? ORDER BY seq LIMIT 64")
                .bind(last)
                .fetch_all(&mut *tx)
                .await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            last = r.get("seq");
            count += 1;
            let report = reconcile(&mut tx, &r).await?;
            let diff = report["mismatches"].as_i64().unwrap_or(0);
            differences += diff;
            if diff > 0 {
                println!("{report}");
            }
        }
    }
    let guards = crate::disconnect::inspect(&mut tx).await?;
    differences += guards["mismatches"].as_i64().unwrap_or(1);
    tx.commit().await?;
    println!(
        "{}",
        json!({"batches":count,"disconnect":guards,"mismatches":differences})
    );
    ensure(differences == 0, "批量撤单账本存在差异")
}
