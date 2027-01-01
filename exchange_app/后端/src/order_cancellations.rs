use crate::{auth, core::*, margin};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

mod reports;
pub use reports::{audit, cli, detail, history, receipt};
const SUBJECTS: &str = include_str!("order_cancellations/subjects.sql");
const REASON: &str = "批量撤单解冻";
const QUOTE_MS: i64 = 60_000;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    // Pre-financing receipts limited repayment to the book leg. The standby leg
    // can now return principal too. Keep every receipt, including its sequence.
    let old: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='order_cancel_items' AND instr(sql,'repay_cap BETWEEN 0 AND order_hold AND')>0)")
        .fetch_one(&mut *c).await?;
    if old {
        sqlx::raw_sql(
            "ALTER TABLE order_cancel_items RENAME TO previous_order_cancel_items;
            DROP INDEX IF EXISTS order_cancel_one_child; DROP INDEX IF EXISTS order_cancel_page;",
        )
        .execute(&mut *c)
        .await?;
    }
    sqlx::raw_sql(include_str!("../order_cancellations.sql"))
        .execute(&mut *c)
        .await?;
    if old {
        sqlx::raw_sql("INSERT INTO order_cancel_items(seq,batch,kind,subject,order_id,symbol,side,asset,quantity,filled,order_hold,plan_hold,repay_cap,repaid,repay_reference)
            SELECT seq,batch,kind,subject,order_id,symbol,side,asset,quantity,filled,order_hold,plan_hold,repay_cap,repaid,repay_reference FROM previous_order_cancel_items;
            DROP TABLE previous_order_cancel_items;").execute(c).await?;
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    wallet: String,
    symbol: String,
    side: String,
    category: String,
}
impl Scope {
    fn validate(&self) -> Result<()> {
        ensure(
            matches!(self.wallet.as_str(), "spot" | "futures")
                || margin::Market::wallet(&self.wallet).is_some(),
            "请选择交易账户",
        )?;
        ensure(
            self.symbol == "all" || BASES.contains(&self.symbol.as_str()),
            "请选择交易对",
        )?;
        ensure(
            margin::Market::wallet(&self.wallet)
                .is_none_or(|m| self.symbol == "all" || self.symbol == m.symbol),
            "逐仓账户与所选交易对不符",
        )?;
        ensure(
            matches!(self.side.as_str(), "all" | "buy" | "sell"),
            "请选择委托方向",
        )?;
        ensure(
            matches!(self.category.as_str(), "all" | "orders" | "conditions"),
            "请选择撤单类型",
        )
    }
    // Scope values are bound. Leaving an unrestricted column out allows the query
    // planner to seek directly to a wallet and pair in a large active book.
    fn predicate(&self) -> String {
        let mut sql = String::from("uid=?1 AND wallet=?2");
        if self.symbol != "all" {
            sql.push_str(" AND symbol=?3");
        }
        if self.side != "all" {
            sql.push_str(" AND side=?4");
        }
        match self.category.as_str() {
            "orders" => sql.push_str(" AND kind='order'"),
            "conditions" => sql.push_str(" AND kind<>'order'"),
            _ => {}
        }
        sql
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Approval {
    id: String,
    scope: Scope,
    expires_ms: i64,
    reviewed: i64,
    preview: Value,
    orders: String,
    spot_plans: String,
    exit_plans: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entry_plans: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conditional_opens: Option<String>,
    revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_revision: Option<String>,
}
fn signed(app: &App, uid: &str, h: &HeaderMap, approval: &Approval) -> Result<Vec<u8>> {
    serde_json::to_vec(&(
        "cancel-open-orders-v1",
        app.environment(),
        uid,
        auth::secret(h)?,
        approval,
    ))
    .map_err(|_| bad("无法读取批量撤单条件"))
}
pub async fn quote(
    State(app): State<App>,
    h: HeaderMap,
    Json(scope): Json<Scope>,
) -> Result<Json<Value>> {
    scope.validate()?;
    let mut tx = app.db.begin().await?;
    let user = auth::user(&mut tx, &h).await?;
    user.active()?;
    ensure(user.role == "customer", "请使用交易账户")?;
    let sql=format!("WITH scoped AS (SELECT asset,kind,order_hold,plan_hold,repay_cap,origin_seq,revision,size_revision,order_id,symbol
        FROM ({SUBJECTS}) WHERE {} AND ?3 IS NOT NULL AND ?4 IS NOT NULL),
        funds AS (SELECT asset,kind,order_hold,plan_hold,repay_cap,origin_seq,revision,size_revision FROM scoped
          UNION ALL SELECT s.symbol,NULL,h.secured,0,0,0,0,0 FROM scoped s JOIN spot_list_proceeds h ON h.working_id=s.order_id
          WHERE s.kind='order' AND h.distributed=0 AND h.secured>0)
        SELECT asset,count(kind) n,count(*) FILTER(WHERE kind='order') orders,
        SUM(order_hold+plan_hold) reserved,SUM(repay_cap) repay,
        COALESCE(MAX(origin_seq) FILTER(WHERE kind='order'),0) order_tip,
        COALESCE(MAX(origin_seq) FILTER(WHERE kind='spot_condition'),0) spot_tip,
        COALESCE(MAX(origin_seq) FILTER(WHERE kind IN ('fixed','trailing')),0) exit_tip,COALESCE(MAX(origin_seq) FILTER(WHERE kind='entry_exit'),0) entry_tip,COALESCE(MAX(origin_seq) FILTER(WHERE kind='conditional_open'),0) conditional_tip,MAX(revision) revision,MAX(size_revision) size_revision
        FROM funds GROUP BY asset ORDER BY asset",scope.predicate());
    let rows = sqlx::query(&sql)
        .bind(&user.id)
        .bind(&scope.wallet)
        .bind(&scope.symbol)
        .bind(&scope.side)
        .fetch_all(&mut *tx)
        .await?;
    let list_revision: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(seq) FROM spot_list_reductions WHERE owner=? AND leg='pending'",
    )
    .bind(&user.id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let max = |k: &str| {
        rows.iter()
            .map(|r| r.get::<i64, _>(k))
            .max()
            .unwrap_or(0)
            .to_string()
    };
    let count: i64 = rows.iter().map(|r| r.get::<i64, _>("n")).sum();
    let orders: i64 = rows.iter().map(|r| r.get::<i64, _>("orders")).sum();
    let assets:Vec<_>=rows.iter().map(|r|json!({"asset":r.get::<&str,_>("asset"),"reserved":fmt(r.get("reserved")),"repayCap":fmt(r.get("repay"))})).collect();
    let now = now_ms();
    let terms = Approval {
        id: id(),
        scope,
        expires_ms: now + QUOTE_MS,
        reviewed: count,
        preview: json!({"orders":orders,"conditions":count-orders,"assets":assets}),
        orders: max("order_tip"),
        spot_plans: max("spot_tip"),
        exit_plans: max("exit_tip"),
        entry_plans: Some(max("entry_tip")),
        conditional_opens: Some(max("conditional_tip")),
        revision: max("revision"),
        size_revision: Some(max("size_revision")),
        list_revision: list_revision.map(|n| n.to_string()),
    };
    let signature = hex::encode(
        hmac::sign(&app.market_cursor_key, &signed(&app, &user.id, &h, &terms)?).as_ref(),
    );
    Ok(Json(
        json!({"owner":user.id,"scope":terms.scope,"id":terms.id,"serverTime":now,"expiresMs":terms.expires_ms,
        "count":count,"orders":orders,"conditions":count-orders,"assets":assets,
        "authorization":(count>0).then(||json!({"terms":terms,"signature":signature}))}),
    ))
}
fn summary(r: &SqliteRow) -> Value {
    json!({"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"createdMs":r.get::<i64,_>("created_ms"),"reviewed":r.get::<i64,_>("reviewed"),
        "scope":{"wallet":r.get::<&str,_>("wallet"),"symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"category":r.get::<&str,_>("category")}})
}

async fn totals(c: &mut SqliteConnection, batch: i64) -> Result<Value> {
    // Read-only audits can open an archive made before proceeds-funded orders existed.
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_proceeds_cancel_reports')",
    )
    .fetch_one(&mut *c)
    .await?;
    let proceeds = if installed {
        "UNION ALL SELECT i.symbol,NULL,h.secured,0 FROM order_cancel_items i
        JOIN spot_list_proceeds h ON h.working_id=i.subject JOIN spot_proceeds_cancel_reports p ON p.batch=i.batch
        WHERE i.batch=?1 AND i.kind='order' AND h.release_move IS NOT NULL"
    } else {
        ""
    };
    let sql=format!("SELECT asset,count(kind) n,count(*) FILTER(WHERE kind='order') orders,SUM(released) released,SUM(repaid) repaid
        FROM (SELECT asset,kind,order_hold+plan_hold released,repaid FROM order_cancel_items WHERE batch=?1 {proceeds}) GROUP BY asset ORDER BY asset");
    let rows = sqlx::query(&sql).bind(batch).fetch_all(c).await?;
    let count: i64 = rows.iter().map(|r| r.get::<i64, _>("n")).sum();
    let orders: i64 = rows.iter().map(|r| r.get::<i64, _>("orders")).sum();
    let assets:Vec<_>=rows.iter().map(|r|{
        let released:i64=r.get("released");let repaid:i64=r.get("repaid");
        json!({"asset":r.get::<&str,_>("asset"),"released":fmt(released),"repaid":fmt(repaid),"available":fmt(released-repaid)})
    }).collect();
    Ok(json!({"count":count,"orders":orders,"conditions":count-orders,"assets":assets}))
}

pub async fn accept(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    nonce: &str,
    body: &Value,
) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "请使用交易账户")?;
    let authorization = &body["authorization"];
    let terms: Approval = serde_json::from_value(authorization["terms"].clone())
        .map_err(|_| bad("请重新核对批量撤单"))?;
    let signature =
        hex::decode(text(authorization, "signature", 64)?).map_err(|_| bad("撤单确认无效"))?;
    hmac::verify(
        &app.market_cursor_key,
        &signed(app, &u.id, h, &terms)?,
        &signature,
    )
    .map_err(|_| bad("撤单确认与当前账户、设备或范围不符"))?;
    let time = now_ms();
    ensure(
        time < terms.expires_ms && terms.reviewed > 0,
        "撤单核对已到期，请重新读取",
    )?;
    terms.scope.validate()?;
    let retired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=? AND fingerprint GLOB 'cancel-orders-abandoned/*' AND fingerprint=?)")
        .bind(&u.id).bind(format!("cancel-orders-abandoned/{}",terms.id)).fetch_one(&mut *c).await?;
    ensure(!retired, "原撤单申请已结束，请重新核对")?;
    let s = &terms.scope;
    let used: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM order_cancel_batches WHERE id=?)")
            .bind(&terms.id)
            .fetch_one(&mut *c)
            .await?;
    ensure(!used, "本次确认已执行，请查询撤单记录")?;
    let batch=sqlx::query("INSERT INTO order_cancel_batches(id,uid,nonce,wallet,symbol,side,category,reviewed,created_ms) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(&terms.id).bind(&u.id).bind(nonce).bind(&s.wallet).bind(&s.symbol).bind(&s.side).bind(&s.category).bind(terms.reviewed).bind(time)
        .execute(&mut *c).await?.last_insert_rowid();
    let sql=format!("INSERT INTO order_cancel_items(batch,kind,subject,order_id,symbol,side,asset,quantity,filled,order_hold,plan_hold,repay_cap)
        SELECT ?5,kind,subject,order_id,symbol,side,asset,quantity,filled,order_hold,plan_hold,repay_cap FROM ({SUBJECTS})
        WHERE {} AND revision<=?6 AND size_revision<=?10 AND NOT EXISTS(SELECT 1 FROM spot_list_reductions r WHERE kind='order' AND r.working_id=subject AND r.leg='pending' AND r.seq>?13) AND origin_seq<=CASE kind WHEN 'order' THEN ?7 WHEN 'spot_condition' THEN ?8 WHEN 'entry_exit' THEN ?11 WHEN 'conditional_open' THEN ?12 ELSE ?9 END ORDER BY kind,origin_seq",s.predicate());
    let number = |n: &str| n.parse::<i64>().map_err(|_| bad("撤单核对版本无效"));
    let list_tip = number(terms.list_revision.as_deref().unwrap_or("0"))?;
    if list_tip > 0 {
        sqlx::query("INSERT INTO spot_list_cancel_approvals(batch,through_revision) VALUES(?,?)")
            .bind(batch)
            .bind(list_tip)
            .execute(&mut *c)
            .await?;
    }
    let count = sqlx::query(&sql)
        .bind(&u.id)
        .bind(&s.wallet)
        .bind(&s.symbol)
        .bind(&s.side)
        .bind(batch)
        .bind(number(&terms.revision)?)
        .bind(number(&terms.orders)?)
        .bind(number(&terms.spot_plans)?)
        .bind(number(&terms.exit_plans)?)
        .bind(number(terms.size_revision.as_deref().unwrap_or("0"))?)
        .bind(number(terms.entry_plans.as_deref().unwrap_or("0"))?)
        .bind(number(terms.conditional_opens.as_deref().unwrap_or("0"))?)
        .bind(list_tip)
        .execute(&mut *c)
        .await?
        .rows_affected();
    ensure(
        count <= terms.reviewed as u64,
        "撤单范围发生变化，请重新核对",
    )?;
    let inconsistent:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM order_cancel_items i LEFT JOIN orders o ON o.id=i.order_id
        LEFT JOIN spot_plans p ON i.kind='spot_condition' AND p.id=i.subject WHERE i.batch=?1 AND
        ((i.order_id IS NOT NULL AND (o.uid IS NOT ?2 OR o.wallet IS NOT ?3 OR o.state IS NOT 'open' OR o.symbol IS NOT i.symbol OR o.side IS NOT i.side
          OR o.reserve IS NOT i.order_hold OR o.remaining IS NOT i.quantity)) OR
        (i.kind='spot_condition' AND i.order_id IS NOT CASE p.state WHEN 'armed' THEN p.maker_id WHEN 'working' THEN p.child_id END)))")
        .bind(batch).bind(&u.id).bind(&s.wallet).fetch_one(&mut *c).await?;
    ensure(!inconsistent, "关联委托与托管记录不一致，批量撤单未执行")?;
    // Remove the reviewed remainder and its linked order exactly once. Existing
    // depth, account chart and trailing-stop triggers run within this transaction.
    sqlx::query("UPDATE perp_conditional_orders SET state='cancelled',updated_ms=?,reason='用户批量撤单' WHERE state IN ('armed','queued') AND id IN
        (SELECT subject FROM order_cancel_items WHERE batch=? AND kind='conditional_open')").bind(time).bind(batch).execute(&mut *c).await?;
    sqlx::query("UPDATE perp_entry_exits SET state='cancelled',take_live=0,stop_live=0,reason='用户批量撤单' WHERE state IN ('armed','waiting')
        AND order_id IN (SELECT subject FROM order_cancel_items WHERE batch=? AND kind='entry_exit')").bind(batch).execute(&mut *c).await?;
    sqlx::query("UPDATE orders SET state='cancelled',reserve=0,borrow_reserve=0 WHERE state='open' AND id IN
        (SELECT order_id FROM order_cancel_items WHERE batch=? AND order_id IS NOT NULL)").bind(batch).execute(&mut *c).await?;
    sqlx::query("UPDATE spot_plans SET state='cancelled',reserve=0,updated_ms=?,reason='用户批量撤单'
        WHERE id IN (SELECT subject FROM order_cancel_items WHERE batch=? AND kind='spot_condition')").bind(time).bind(batch).execute(&mut *c).await?;
    sqlx::query("UPDATE exit_plans SET state='cancelled',updated_ms=?,reason='用户批量撤单' WHERE state='armed' AND id IN
        (SELECT subject FROM order_cancel_items WHERE batch=? AND kind IN ('fixed','trailing'))").bind(time).bind(batch).execute(&mut *c).await?;

    let funds:Vec<(String,i64)>=sqlx::query_as("SELECT asset,SUM(order_hold+plan_hold) FROM order_cancel_items WHERE batch=? GROUP BY asset")
        .bind(batch).fetch_all(&mut *c).await?;
    for (asset, held) in funds {
        change(
            c,
            &u.id,
            &s.wallet,
            &asset,
            (held, -held),
            &terms.id,
            REASON,
        )
        .await?;
    }
    let loans=sqlx::query("SELECT seq,kind,subject,order_id,symbol,asset,repay_cap FROM order_cancel_items WHERE batch=? AND repay_cap>0 ORDER BY seq").bind(batch).fetch_all(&mut *c).await?;
    for r in loans {
        let cause = margin::Cause {
            source: "cancel",
            order: r.get("order_id"),
        };
        let (amount, reference) = if r.get::<&str, _>("kind") == "spot_condition" {
            margin::repay_condition(
                c,
                &u.id,
                r.get("asset"),
                r.get("repay_cap"),
                cause,
                r.get("subject"),
            )
            .await?
        } else {
            margin::repay(
                c,
                &u.id,
                margin::Market::get(r.get("symbol"))?,
                r.get("asset"),
                r.get("repay_cap"),
                cause,
                true,
            )
            .await?
        };
        sqlx::query("UPDATE order_cancel_items SET repaid=?,repay_reference=? WHERE seq=?")
            .bind(amount)
            .bind(reference)
            .bind(r.get::<i64, _>("seq"))
            .execute(&mut *c)
            .await?;
    }
    sqlx::query("INSERT INTO spot_proceeds_cancel_reports SELECT batch FROM spot_proceeds_cancel_due WHERE batch=?")
        .bind(batch).execute(&mut *c).await?;
    Ok(
        json!({"id":terms.id,"owner":u.id,"scope":terms.scope,"createdMs":time,"reviewed":terms.reviewed,"result":totals(c,batch).await?}),
    )
}
