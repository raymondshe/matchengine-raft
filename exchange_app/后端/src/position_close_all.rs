use crate::{auth, core::*, perp_funding, position_exits::protected_market_price, trade};
use axum::{Json, extract::State, http::HeaderMap};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;

mod audit;
pub mod targets;
pub use audit::{audit, cli};
mod reports;
pub use reports::{detail, fills, history, receipt};

const QUOTE_MS: i64 = 60_000;
const EXECUTE_MS: i64 = 120_000;
const WORK_LIMIT: usize = 12;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limit {
    symbol: String,
    is_long: bool,
    price: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fee_revision: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Approval {
    revision: String,
    expires_ms: i64,
    limits: Vec<Limit>,
}
fn signed_data(app: &App, u: &User, h: &HeaderMap, approval: &Approval) -> Result<Vec<u8>> {
    serde_json::to_vec(&(
        "perp-close-all-v1",
        app.environment(),
        &u.id,
        auth::secret(h)?,
        approval,
    ))
    .map_err(|_| bad("无法读取平仓确认条件"))
}

async fn revision(c: &mut SqliteConnection, uid: &str) -> Result<String> {
    let versions:Vec<(String,i64)>=sqlx::query_as("SELECT symbol,revision FROM account_chart_versions WHERE uid=? AND wallet='futures' ORDER BY symbol")
        .bind(uid).fetch_all(&mut *c).await?;
    let latest: Option<i64> = sqlx::query_scalar("SELECT MAX(seq) FROM close_batches WHERE uid=?")
        .bind(uid)
        .fetch_one(&mut *c)
        .await?;
    // Invalidate open confirmations when a plan was created, replaced or
    // cancelled, even if the portfolio itself has stayed exactly the same.
    let latest_target: Option<(String, String)> =
        sqlx::query_as("SELECT id,state FROM pnl_targets WHERE uid=? ORDER BY seq DESC LIMIT 1")
            .bind(uid)
            .fetch_optional(c)
            .await?;
    let bytes = serde_json::to_vec(&(uid, versions, latest, latest_target))
        .map_err(|_| bad("读取持仓版本失败"))?;
    Ok(digest(&bytes))
}

pub async fn quote(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let running: Option<String> =
        sqlx::query_scalar("SELECT id FROM close_batches WHERE uid=? AND state='running'")
            .bind(&u.id)
            .fetch_optional(&mut *tx)
            .await?;
    let counts: (i64,i64,i64)=sqlx::query_as("SELECT COUNT(*),COALESCE(SUM(reserve),0),
        (SELECT count(*) FROM exit_plans WHERE state='armed' AND uid=?1)+(SELECT count(*) FROM perp_entry_exits WHERE state IN ('waiting','armed') AND uid=?1)+(SELECT COUNT(*) FROM perp_conditional_orders WHERE state IN ('armed','queued') AND uid=?1) FROM orders WHERE uid=?1 AND venue='perp' AND state='open'")
        .bind(&u.id).fetch_one(&mut *tx).await?;
    let groups=sqlx::query("WITH owned(symbol,quantity,is_long) AS (
        SELECT symbol,quantity,1 FROM contracts WHERE state='open' AND buyer=?1
        UNION ALL SELECT symbol,quantity,0 FROM contracts WHERE state='open' AND seller=?1)
        SELECT symbol,is_long,count(*) lots,SUM(quantity/100000000) units,SUM(quantity%100000000) atoms FROM owned GROUP BY symbol,is_long ORDER BY symbol,is_long DESC")
        .bind(&u.id).fetch_all(&mut *tx).await?;
    let mut positions = Vec::new();
    let mut limits = Vec::new();
    let time = now_ms();
    for row in &groups {
        let symbol = row.get::<&str, _>("symbol");
        let long = row.get::<bool, _>("is_long");
        let mark = trade::stored_mark(&mut tx, symbol).await?;
        let fees = trade::commissions::current(&mut tx, "perp", symbol).await?;
        let price = match mark {
            Some((p, at)) if p > 0 && trade::fresh_mark(at) => protected_market_price(p, long).ok(),
            _ => None,
        };
        if let Some(p) = price {
            limits.push(Limit {
                symbol: symbol.into(),
                is_long: long,
                price: fmt(p),
                fee_revision: (fees.revision != 0).then(|| fees.revision.to_string()),
            });
        }
        let quantity = i128::from(row.get::<i64, _>("units")) * i128::from(SCALE)
            + i128::from(row.get::<i64, _>("atoms"));
        positions.push(json!({"symbol":symbol,"side":if long{"long"}else{"short"},"lots":row.get::<i64,_>("lots"),
            "quantity":fmt_wide(quantity),"feeSchedule":fees.json(),"bound":price.map(fmt),"mark":mark.map(|(p,at)|json!({"price":fmt(p),"atMs":at}))}));
    }
    let reason = if u.active().is_err() {
        Some("账户资金操作受限")
    } else if running.is_some() {
        Some("已有全部平仓正在执行")
    } else if groups.is_empty() && counts.0 + counts.2 == 0 {
        Some("没有待处理的合约持仓或委托")
    } else if limits.len() != groups.len() {
        Some("部分合约标记价尚未更新，请刷新试算")
    } else {
        None
    };
    let active_target = targets::plan(&mut tx, &u.id).await?;
    let approval = Approval {
        revision: revision(&mut tx, &u.id).await?,
        expires_ms: time + QUOTE_MS,
        limits,
    };
    tx.commit().await?;
    let authorization = if reason.is_none() {
        let signature = hex::encode(
            hmac::sign(
                &app.market_cursor_key,
                &signed_data(&app, &u, &h, &approval)?,
            )
            .as_ref(),
        );
        Some(json!({"terms":approval,"signature":signature}))
    } else {
        None
    };
    Ok(Json(
        json!({"owner":u.id,"wallet":"futures","positions":positions,"orders":counts.0,"released":fmt(counts.1),
        "conditions":counts.2,"running":running,"reason":reason,"serverTime":time,"executionSeconds":EXECUTE_MS/1000,"authorization":authorization,"pnlTarget":active_target}),
    ))
}

pub async fn accept(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    nonce: &str,
    v: &Value,
) -> Result<Value> {
    u.active()?;
    let authorization = &v["authorization"];
    let terms: Approval = serde_json::from_value(authorization["terms"].clone())
        .map_err(|_| bad("请重新核对全部平仓"))?;
    let signature =
        hex::decode(text(authorization, "signature", 64)?).map_err(|_| bad("平仓确认无效"))?;
    hmac::verify(
        &app.market_cursor_key,
        &signed_data(app, u, h, &terms)?,
        &signature,
    )
    .map_err(|_| bad("平仓确认与账户、设备或价格条件不符"))?;
    let time = now_ms();
    ensure(time < terms.expires_ms, "试算已过期，请重新核对")?;
    ensure(
        terms.revision == revision(c, &u.id).await?,
        "持仓、委托或条件已变化，请重新核对全部平仓",
    )?;
    sqlx::query("UPDATE pnl_targets SET state='manual',reason='已提交手动市价全平',finished_ms=? WHERE uid=? AND state='armed'")
        .bind(time).bind(&u.id).execute(&mut *c).await?;
    begin_batch(c, u, nonce, &terms.limits, time, false).await
}

// Both entry points already verified their own authorization and the complete
// set of open lots inside this write transaction. Keep cancellation and release atomic.
async fn begin_batch(
    c: &mut SqliteConnection,
    u: &User,
    nonce: &str,
    limits: &[Limit],
    time: i64,
    triggered: bool,
) -> Result<Value> {
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(!existing, "已有全部平仓正在执行")?;
    crate::twap::stop(c, &u.id, Some("futures"), false, "已提交市价全平").await?;
    let batch_id = id();
    let seq=sqlx::query("INSERT INTO close_batches(id,uid,nonce,state,created_ms,until_ms,turn_ms) VALUES(?,?,?,'running',?,?,?)")
        .bind(&batch_id).bind(&u.id).bind(nonce).bind(time).bind(time+EXECUTE_MS).bind(time).execute(&mut *c).await?.last_insert_rowid();
    let mut lots = 0;
    for limit in limits {
        let fees = trade::commissions::current(c, "perp", &limit.symbol).await?;
        ensure(
            limit.fee_revision.as_deref().unwrap_or("0") == fees.revision.to_string(),
            "合约费率已变化，请重新试算全部平仓",
        )?;
        trade::commissions::Binding::Batch(seq, &limit.symbol)
            .save(c, fees)
            .await?;
        let mark = trade::fresh_stored_mark(c, &limit.symbol).await?.0;
        let bound = fixed(&limit.price)?;
        let (low, high) = trade::order_price_band(mark);
        ensure(
            // For an observed trigger the event still stands if prices gap.
            // Execution always enforces the original AND current limits.
            triggered
                || if limit.is_long {
                    bound <= high
                } else {
                    bound >= low
                },
            "最新行情已超出确认的保护价，请重新核对",
        )?;
        let holder = if limit.is_long { "buyer" } else { "seller" };
        let sql=format!("INSERT INTO close_legs(batch,root,contract,symbol,is_long,requested,bound)
            SELECT ?,id,id,symbol,?,quantity,? FROM contracts WHERE {holder}=? AND symbol=? AND state='open' ORDER BY rowid");
        lots += sqlx::query(&sql)
            .bind(seq)
            .bind(limit.is_long)
            .bind(bound)
            .bind(&u.id)
            .bind(&limit.symbol)
            .execute(&mut *c)
            .await?
            .rows_affected();
    }
    let orders=sqlx::query("INSERT INTO close_cancellations(batch,kind,subject,symbol,side,quantity,reserve)
        SELECT ?,'order',id,symbol,side,remaining,reserve FROM orders WHERE uid=? AND venue='perp' AND state='open' ORDER BY seq")
        .bind(seq).bind(&u.id).execute(&mut *c).await?.rows_affected();
    let conditions=sqlx::query("INSERT INTO close_cancellations(batch,kind,subject,symbol,side,quantity,reserve)
        SELECT ?,strategy,id,symbol,CASE WHEN is_long THEN 'sell' ELSE 'buy' END,quantity,0 FROM exit_plans WHERE uid=? AND state='armed' ORDER BY seq")
        .bind(seq).bind(&u.id).execute(&mut *c).await?.rows_affected();
    let conditions=conditions+sqlx::query("INSERT INTO close_cancellations(batch,kind,subject,symbol,side,quantity,reserve)
        SELECT ?,'entry_exit',order_id,symbol,CASE WHEN is_long THEN 'sell' ELSE 'buy' END,quantity,0 FROM perp_entry_exits WHERE uid=? AND state IN ('waiting','armed')")
        .bind(seq).bind(&u.id).execute(&mut *c).await?.rows_affected();
    let conditions=conditions+sqlx::query("INSERT INTO close_cancellations(batch,kind,subject,symbol,side,quantity,reserve)
        SELECT ?,'conditional_open',id,symbol,side,quantity,0 FROM perp_conditional_orders WHERE uid=? AND state IN ('armed','queued')")
        .bind(seq).bind(&u.id).execute(&mut *c).await?.rows_affected();
    ensure(lots + orders + conditions > 0, "当前没有合约持仓或委托")?;
    let released: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(reserve),0) FROM close_cancellations WHERE batch=? AND kind='order'",
    )
    .bind(seq)
    .fetch_one(&mut *c)
    .await?;
    // Per-order quantities and reserves are preserved above. One USDT journal entry
    // releases their total, in the same transaction as the book and condition removals.
    change(
        c,
        &u.id,
        "futures",
        "USDT",
        (released, -released),
        &batch_id,
        "全部平仓撤单解冻",
    )
    .await?;
    sqlx::query("UPDATE perp_conditional_orders SET state='cancelled',reason='市价全部平仓撤销条件',updated_ms=? WHERE uid=? AND state IN ('armed','queued')").bind(time).bind(&u.id).execute(&mut *c).await?;
    sqlx::query("UPDATE perp_entry_exits SET state='cancelled',take_live=0,stop_live=0,reason='市价全部平仓撤销条件' WHERE uid=? AND state IN ('armed','waiting')").bind(&u.id).execute(&mut *c).await?;
    sqlx::query("UPDATE orders SET state='cancelled',reserve=0 WHERE uid=? AND venue='perp' AND state='open'").bind(&u.id).execute(&mut *c).await?;
    sqlx::query("UPDATE exit_plans SET state='cancelled',reason='市价全部平仓撤销条件',updated_ms=? WHERE uid=? AND state='armed'").bind(time).bind(&u.id).execute(&mut *c).await?;

    let state = if lots == 0 { "done" } else { "running" };
    sqlx::query("UPDATE close_batches SET orders=?,conditions=?,released=?,state=?,finished_ms=? WHERE seq=?")
        .bind(orders as i64).bind(conditions as i64).bind(released).bind(state).bind((lots==0).then_some(time)).bind(seq).execute(c).await?;
    Ok(json!({"id":batch_id,"owner":u.id,"state":state,"createdMs":time}))
}

// A passive holder keeps the same economic exposure when matching re-pairs two
// bilateral lots. Transfer just its unattempted quantity into the successor lot.
pub async fn carry(
    c: &mut SqliteConnection,
    from: &str,
    to: &str,
    long: bool,
    quantity: i64,
) -> Result<()> {
    let next = sqlx::query(
        "INSERT INTO close_legs(batch,root,contract,symbol,is_long,requested,bound)
        SELECT batch,root,?,symbol,is_long,min(?,requested-moved),bound FROM close_legs
        WHERE contract=? AND is_long=? AND state='waiting' AND requested>moved RETURNING requested",
    )
    .bind(to)
    .bind(quantity)
    .bind(from)
    .bind(long)
    .fetch_optional(&mut *c)
    .await?;
    if let Some(row) = next {
        sqlx::query("UPDATE close_legs SET moved=moved+? WHERE contract=? AND is_long=? AND state='waiting'")
            .bind(row.get::<i64,_>("requested")).bind(from).bind(long).execute(c).await?;
    }
    Ok(())
}

pub async fn stop(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let identifier = text(v, "id", 64)?;
    let row = sqlx::query(
        "UPDATE close_batches SET state='stopped',reason='用户停止余下平仓',finished_ms=?
        WHERE uid=? AND id=? AND state='running' RETURNING id",
    )
    .bind(now_ms())
    .bind(&u.id)
    .bind(identifier)
    .fetch_optional(c)
    .await?;
    ensure(row.is_some(), "没有该账户可停止的平仓任务")?;
    Ok(json!({"id":identifier,"owner":u.id,"state":"stopped"}))
}

async fn execute_leg(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    leg: &SqliteRow,
) -> Result<bool> {
    let contract = leg.get::<&str, _>("contract");
    let symbol = leg.get::<&str, _>("symbol");
    let long = leg.get::<bool, _>("is_long");
    let remaining = leg.get::<i64, _>("requested") - leg.get::<i64, _>("moved");
    let size:Option<i64>=sqlx::query_scalar("SELECT quantity FROM contracts WHERE id=?1 AND state='open' AND ((buyer=?3 AND ?2) OR (seller=?3 AND NOT ?2))")
        .bind(contract).bind(long).bind(&u.id).fetch_optional(&mut *c).await?;
    let size = size.unwrap_or(0).min(remaining);
    let other_closed = remaining - size;
    let available = trade::closeable(c, contract, &u.id, size).await?;
    let mut order = None;
    let mut filled = 0;
    let mut reason = String::new();
    let state = if remaining == 0 {
        "carried"
    } else if size == 0 {
        "settled"
    } else if available == 0 {
        reason = "可平数量已被其他平仓委托占用".into();
        "unfilled"
    } else {
        let mut trial = c.begin().await?;
        let result=async {
                let mark=trade::fresh_stored_mark(&mut trial,symbol).await?.0;
                let guard=protected_market_price(mark,long)?;
                let approved=leg.get::<i64,_>("bound");
                let price=if long{guard.max(approved)}else{guard.min(approved)};
                let (low,high)=trade::order_price_band(mark);
                ensure((low..=high).contains(&price),"最新行情超出本批确认的保护价")?;
                let body=json!({"venue":"perp","symbol":symbol,"contract":contract,"intent":"close","side":if long{"sell"}else{"buy"},
                    "type":"market","price":fmt(price),"quantity":fmt(available)});
                let fees=trade::commissions::Binding::Batch(leg.get("batch"),symbol).read(&mut trial).await?;
                trade::submit_with_fees(app,&mut trial,u,&body,trade::Placement::ExternalOnly,Some(fees)).await
            }.await;
        match result {
            Ok(out) => {
                order = Some(text(&out, "id", 64)?.to_owned());
                filled = fixed(text(&out, "filled", 32)?)?;
                trial.commit().await?;
                if filled == size {
                    "filled"
                } else {
                    reason = if filled < available {
                        "保护价内深度不足，已撤回余量"
                    } else {
                        "部分数量已被其他平仓委托占用"
                    }
                    .into();
                    "partial"
                }
            }
            Err(e)
                if e.0.is_client_error() || e.0 == axum::http::StatusCode::SERVICE_UNAVAILABLE =>
            {
                trial.rollback().await?;
                reason = e.1;
                "unfilled"
            }
            Err(e) => {
                trial.rollback().await?;
                return Err(e);
            }
        }
    };
    sqlx::query("UPDATE close_legs SET state=?,child=?,filled=?,other_closed=?,reason=?,finished_ms=? WHERE seq=? AND state='waiting'")
        .bind(state).bind(order).bind(filled).bind(other_closed).bind(reason).bind(now_ms()).bind(leg.get::<i64,_>("seq")).execute(c).await?;
    Ok(filled > 0)
}
// The write transaction fixes the eligible book for this slice. With no resting
// counterorder, record the IOC outcome for intact lots together. Changed,
// reserved and at-risk lots still take the individual settlement path.
async fn empty_book_slice(c: &mut SqliteConnection, u: &User, leg: &SqliteRow) -> Result<u64> {
    let symbol = leg.get::<&str, _>("symbol");
    let long = leg.get::<bool, _>("is_long");
    let bound = leg.get::<i64, _>("bound");
    let Some((mark, at)) = trade::stored_mark(c, symbol).await? else {
        return Ok(0);
    };
    if mark <= 0 || !trade::fresh_mark(at) || protected_market_price(mark, long).is_err() {
        return Ok(0);
    }
    let (low, high) = trade::order_price_band(mark);
    let (lower, upper) = if long {
        (low.max(bound), high)
    } else {
        (low, high.min(bound))
    };
    if lower > upper {
        return Ok(0);
    }
    let book:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM orders o JOIN users m ON m.id=o.uid
        WHERE o.venue='perp' AND o.symbol=? AND o.side=? AND o.state='open' AND o.price BETWEEN ? AND ?
        AND o.uid<>? AND m.banned=0 AND m.frozen=0)")
        .bind(symbol).bind(if long{"buy"}else{"sell"}).bind(lower).bind(upper).bind(&u.id).fetch_one(&mut *c).await?;
    if book {
        return Ok(0);
    }
    let empty=sqlx::query("WITH candidates AS MATERIALIZED (
        SELECT seq,contract,symbol,is_long,bound,requested-moved quantity FROM close_legs
        WHERE batch=?1 AND state='waiting' ORDER BY seq LIMIT 128)
        UPDATE close_legs SET state='unfilled',reason='保护价内没有可成交的对手单',finished_ms=?7
        WHERE seq IN (SELECT l.seq FROM candidates l JOIN contracts p ON p.id=l.contract
        JOIN position_risk_bounds b ON b.id=p.id WHERE l.symbol=?2 AND l.is_long=?3 AND l.bound=?4 AND p.state='open'
        AND p.symbol=l.symbol AND (CASE WHEN l.is_long THEN p.buyer ELSE p.seller END)=?5 AND p.quantity=l.quantity
        AND b.ready=1 AND (b.long_price IS NULL OR b.long_price<?6) AND (b.short_price IS NULL OR b.short_price>?6)
        AND NOT EXISTS(SELECT 1 FROM orders o WHERE o.contract_id=p.id AND o.uid=?5 AND o.state='open' AND o.intent='close'))")
        .bind(leg.get::<i64,_>("batch")).bind(symbol).bind(long).bind(bound).bind(&u.id).bind(mark).bind(now_ms()).execute(c).await?;
    Ok(empty.rows_affected())
}
async fn work(app: &App, seq: i64, turn: i64) -> Result<bool> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let Some(batch) = sqlx::query(
        "SELECT uid,until_ms FROM close_batches WHERE seq=? AND state='running' AND turn_ms=?",
    )
    .bind(seq)
    .bind(turn)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(true);
    };
    let user = sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
        .bind(batch.get::<&str, _>("uid"))
        .fetch_one(&mut *tx)
        .await?;
    let u = auth::user_from_row(&user);
    let until = batch.get::<i64, _>("until_ms");
    if u.active().is_err() || now_ms() >= until {
        let reason = if u.frozen || u.banned {
            "账户资金操作受限"
        } else {
            "本批即时执行时限已过"
        };
        sqlx::query("UPDATE close_batches SET state='stopped',reason=?,finished_ms=? WHERE seq=?")
            .bind(reason)
            .bind(now_ms())
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(true);
    }
    if trade::clearing::funding_barrier(&mut tx, now_ms())
        .await?
        .is_some()
    {
        sqlx::query("UPDATE close_batches SET turn_ms=? WHERE seq=?")
            .bind(now_ms() + 40)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(true);
    }
    perp_funding::advance(&mut tx, now_ms()).await?;
    let mut prints = [false; 4];
    let mut market_wait = false;
    // A fill can split another pending leg, so re-read the next leg in this
    // transaction instead of executing a stale, prefetched quantity.
    for _ in 0..WORK_LIMIT {
        if now_ms() >= until {
            break;
        }
        let row = sqlx::query(
            "SELECT l.* FROM close_legs l WHERE batch=? AND state='waiting' AND NOT EXISTS(SELECT 1 FROM perp_admission_markets b WHERE b.symbol=l.symbol) ORDER BY seq LIMIT 1",
        )
        .bind(seq)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(leg) = row else {
            market_wait = true;
            break;
        };
        if empty_book_slice(&mut tx, &u, &leg).await? > 0 {
            break;
        }
        if execute_leg(app, &mut tx, &u, &leg).await?
            && let Some(i) = BASES
                .iter()
                .position(|s| *s == leg.get::<&str, _>("symbol"))
        {
            prints[i] = true
        }
    }
    let now = now_ms();
    sqlx::query("UPDATE close_batches SET turn_ms=?2,state=CASE WHEN EXISTS(SELECT 1 FROM close_legs WHERE batch=?1 AND state='waiting') THEN 'running' ELSE 'done' END WHERE seq=?1")
        .bind(seq).bind(if market_wait {now+40} else {now}).execute(&mut *tx).await?;
    sqlx::query("UPDATE close_batches SET finished_ms=? WHERE seq=? AND state='done'")
        .bind(now)
        .bind(seq)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (index, symbol) in BASES.iter().enumerate() {
        if prints[index] {
            app.streams.wake("perp", symbol)
        }
    }
    Ok(true)
}
async fn next_batch(app: &App) -> Result<bool> {
    let due:Option<(i64,i64)>=sqlx::query_as("SELECT seq,turn_ms FROM close_batches WHERE state='running' AND turn_ms<=? ORDER BY turn_ms,seq LIMIT 1")
        .bind(now_ms()).fetch_optional(&app.db).await?;
    let Some((seq, turn)) = due else {
        return Ok(false);
    };
    match work(app, seq, turn).await {
        Ok(progress) => Ok(progress),
        Err(e) => {
            // Retry the same uncommitted slice without making other accounts
            // wait for a faulty batch. A second worker may already have advanced it.
            sqlx::query(
                "UPDATE close_batches SET turn_ms=? WHERE seq=? AND state='running' AND turn_ms=?",
            )
            .bind(now_ms() + 350)
            .bind(seq)
            .bind(turn)
            .execute(&app.writer)
            .await?;
            eprintln!("全部平仓批次 {seq} 将重试 {}", e.1);
            Ok(true)
        }
    }
}
pub async fn worker(app: App) {
    loop {
        let wait = match next_batch(&app).await {
            Ok(true) => 1,
            Ok(false) => 200,
            Err(e) => {
                eprintln!("全部平仓处理失败 {}", e.1);
                200
            }
        };
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}
