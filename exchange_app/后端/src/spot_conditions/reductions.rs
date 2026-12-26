use super::{collateral, record_query};
use crate::{auth, core::*, trade};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const RELEASE: &str = "条件委托减量解冻";
const RECEIPT: &str = "SELECT s.*,p.uid,p.symbol,p.wallet,p.side,f.price market_price,
    a.credit released_credit,a.repaid credit_repaid,a.repayment credit_receipt, f.created*1000+COALESCE(f.subsecond_ms,0) market_ms FROM spot_condition_reductions s
    JOIN spot_plans p ON p.id=s.plan JOIN fills f ON f.seq=s.market_seq LEFT JOIN spot_margin_adjustments a ON a.reference=s.reference";
fn changed() -> Error {
    Error(
        StatusCode::CONFLICT,
        "条件单已有成交、触发或变更，请重新核对".into(),
    )
}

struct Size {
    total: i64,
    left: i64,
    filled: i64,
    prevented: i64,
    book: i64,
    extra: i64,
}
impl Size {
    fn read(r: &SqliteRow) -> Option<Self> {
        let stage = r.get::<&str, _>("state");
        if !matches!(stage, "armed" | "working") {
            return None;
        }
        let total = r.get::<i64, _>("quantity");
        let (left, filled, book) = if r.get::<Option<&str>, _>("visible_id").is_some() {
            if r.get::<Option<&str>, _>("order_state") != Some("open") {
                return None;
            }
            let left = r.get::<i64, _>("remaining");
            (
                left,
                r.get::<i64, _>("order_quantity") - left - r.get::<i64, _>("order_prevented"),
                r.get::<i64, _>("order_reserve"),
            )
        } else if stage == "armed" {
            (total - r.get::<i64, _>("stp_prevented"), 0, 0)
        } else {
            return None;
        };
        let prevented = total - left - filled;
        Some(Self {
            total,
            left,
            filled,
            prevented,
            book,
            extra: r.get("reserve"),
        })
    }
    fn terms(&self, r: &SqliteRow) -> Value {
        let mut v = json!({"revision":r.get::<i64,_>("size_revision").to_string(),"state":r.get::<&str,_>("state"),
            "orderId":r.get::<Option<&str>,_>("visible_id"),"quantity":fmt(self.total),"remaining":fmt(self.left),
            "filled":fmt(self.filled),"prevented":fmt(self.prevented),"orderReserve":fmt(self.book),"conditionReserve":fmt(self.extra)});
        if r.get::<Option<&str>, _>("credit_effect").is_some() {
            v["orderBorrowReserve"] =
                json!(fmt(r.get::<Option<i64>, _>("order_credit").unwrap_or(0)));
            v["conditionBorrowReserve"] = json!(fmt(r.get("extra_credit")));
        }
        v
    }
}
pub(super) fn terms(r: &SqliteRow) -> Option<Value> {
    Size::read(r).map(|s| s.terms(r))
}
async fn owned(c: &mut SqliteConnection, uid: &str, id: &str) -> Result<SqliteRow> {
    sqlx::query(&format!("{} WHERE p.id=? AND p.uid=?", record_query(true)))
        .bind(id)
        .bind(uid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的条件委托".into()))
}
pub(super) async fn guard_replace(
    c: &mut SqliteConnection,
    uid: &str,
    id: &str,
    expected: Option<&Value>,
) -> Result<()> {
    let r = owned(c, uid, id).await?;
    if let Some(e) = expected {
        if terms(&r).as_ref() != Some(e) {
            return Err(changed());
        }
    } else if r.get::<i64, _>("size_revision") != 0 {
        return Err(changed());
    }
    Ok(())
}

fn hold(side: &str, qty: i64, price: i64) -> Result<i64> {
    if side == "buy" {
        notional(qty, price)
    } else {
        Ok(qty)
    }
}

pub async fn apply(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "请使用交易账户")?;
    let plan = text(v, "id", 64)?;
    ensure(
        v.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| matches!(k.as_str(), "kind" | "id" | "expected" | "remaining"))
        }),
        "减量仅修改未执行数量",
    )?;
    let r = owned(c, &u.id, plan).await?;
    let old = Size::read(&r).ok_or_else(changed)?;
    if v["expected"] != old.terms(&r) {
        return Err(changed());
    }
    let left = number(v, "remaining")?;
    ensure(
        left < old.left,
        "新剩余数量须小于当前余量，全部撤回请使用撤单",
    )?;
    let removed = old.left - left;
    let symbol = r.get::<&str, _>("symbol");
    let side = r.get::<&str, _>("side");
    let stage = r.get::<&str, _>("state");
    let order = r.get::<Option<&str>, _>("visible_id");
    let book_price = r.get::<Option<i64>, _>("order_price");
    let prices = [
        r.get::<Option<i64>, _>("take_price"),
        r.get::<Option<i64>, _>("stop_price"),
    ];
    let active_prices = if stage == "armed" {
        prices
    } else {
        [book_price, None]
    };
    let max_price = active_prices
        .iter()
        .copied()
        .flatten()
        .max()
        .ok_or_else(changed)?;
    let filter_qty = if stage == "armed" {
        left
    } else {
        r.get::<i64, _>("order_quantity") - removed
    };
    for price in active_prices.into_iter().flatten() {
        trade::order_steps("spot", symbol, price, left)?;
        ensure(
            notional(filter_qty, price)? >= 5 * SCALE,
            "减量后每个有效委托须满足 5 USDT 最低金额",
        )?;
    }
    let book_after = book_price
        .map(|price| hold(side, left, price))
        .transpose()?
        .unwrap_or(0);
    let extra_after = hold(side, left, max_price)? - book_after;
    ensure(
        extra_after >= 0
            && extra_after <= old.extra
            && book_after <= old.book
            && old.prevented >= 0
            && old.book + old.extra == hold(side, old.left, max_price)?,
        "原条件冻结与委托数量不一致",
    )?;
    let (market_seq,): (i64,) = sqlx::query_as(
        "SELECT seq FROM fills WHERE venue='spot' AND symbol=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?;
    let reference = id();
    let at = now_ms();
    if let Some(oid) = order {
        // Price, original sequence and queue anchor stay on the existing book row.
        let ack=sqlx::query("UPDATE orders SET quantity=quantity-?,remaining=?,reserve=?,borrow_reserve=MIN(borrow_reserve,?) WHERE id=? AND uid=? AND state='open' AND remaining=? AND reserve=?")
            .bind(removed).bind(left).bind(book_after).bind(book_after).bind(oid).bind(&u.id).bind(old.left).bind(old.book).execute(&mut *c).await?;
        ensure(ack.rows_affected() == 1, "子单冻结或状态已变化")?;
    }
    sqlx::query("UPDATE spot_plans SET quantity=quantity-?,reserve=?,updated_ms=? WHERE id=?")
        .bind(removed)
        .bind(extra_after)
        .bind(at)
        .bind(plan)
        .execute(&mut *c)
        .await?;
    let freed = old.book - book_after + old.extra - extra_after;
    change(
        c,
        &u.id,
        r.get("wallet"),
        collateral(side, symbol),
        (freed, -freed),
        &reference,
        RELEASE,
    )
    .await?;
    if r.get::<Option<&str>, _>("credit_effect").is_some() {
        let book_credit = r.get::<Option<i64>, _>("order_credit").unwrap_or(0);
        super::credit::release(
            c,
            super::credit::Released {
                plan,
                owner: &u.id,
                coin: collateral(side, symbol),
                kept: extra_after,
                book: (book_credit - book_after).max(0),
                source: "amend",
                adjustment: Some(("reduce", &reference)),
            },
        )
        .await?;
    }
    let seq=sqlx::query("INSERT INTO spot_condition_reductions(reference,plan,order_id,stage,old_total,old_left,new_left,filled,prevented,book_before,book_after,extra_before,extra_after,at_ms,market_seq,nonce)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(&reference).bind(plan).bind(order).bind(stage).bind(old.total).bind(old.left).bind(left)
        .bind(old.filled).bind(old.prevented).bind(old.book).bind(book_after).bind(old.extra).bind(extra_after).bind(at).bind(market_seq).bind(nonce)
        .execute(&mut *c).await?.last_insert_rowid();
    Ok(receipt(
        &sqlx::query(&format!("{RECEIPT} WHERE s.seq=?"))
            .bind(seq)
            .fetch_one(c)
            .await?,
    ))
}
fn receipt(r: &SqliteRow) -> Value {
    let before = r.get::<i64, _>("book_before") + r.get::<i64, _>("extra_before");
    let after = r.get::<i64, _>("book_after") + r.get::<i64, _>("extra_after");
    let left = r.get::<i64, _>("new_left");
    let removed = r.get::<i64, _>("old_left") - left;
    let mut result = json!({"kind":"reduce_spot_condition","owner":r.get::<&str,_>("uid"),"id":r.get::<&str,_>("plan"),
        "reference":r.get::<&str,_>("reference"),"revision":r.get::<i64,_>("seq").to_string(),"atMs":r.get::<i64,_>("at_ms"),
        "orderId":r.get::<Option<&str>,_>("order_id"),"state":r.get::<&str,_>("stage"),"side":r.get::<&str,_>("side"),
        "symbol":r.get::<&str,_>("symbol"),"wallet":r.get::<&str,_>("wallet"),"asset":collateral(r.get("side"),r.get("symbol")),
        "oldQuantity":fmt(r.get("old_total")),"quantity":fmt(r.get::<i64,_>("old_total")-removed),"oldRemaining":fmt(r.get("old_left")),
        "remaining":fmt(left),"removed":fmt(removed),"filled":fmt(r.get("filled")),"prevented":fmt(r.get("prevented")),
        "orderReleased":fmt(r.get::<i64,_>("book_before")-r.get::<i64,_>("book_after")),"conditionReleased":fmt(r.get::<i64,_>("extra_before")-r.get::<i64,_>("extra_after")),
        "reserveBefore":fmt(before),"reserved":fmt(after),"released":fmt(before-after),
        "marketSeq":r.get::<i64,_>("market_seq").to_string(),"marketPrice":fmt(r.get("market_price")),"marketAt":r.get::<i64,_>("market_ms")});
    if let Some(credit) = r.get::<Option<i64>, _>("released_credit") {
        let repaid = r.get::<i64, _>("credit_repaid");
        result["marginReturn"] = json!({"creditReleased":fmt(credit),"repaid":fmt(repaid),"available":fmt(before-after-repaid),"receipt":r.get::<Option<&str>,_>("credit_receipt")});
    }
    result
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    before: Option<i64>,
    limit: Option<usize>,
    revision: Option<i64>,
    scope: Option<String>,
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let limit = q.limit.unwrap_or(20);
    let scope = q.scope.as_deref().unwrap_or("mine");
    ensure(
        (1..=100).contains(&limit)
            && q.before.is_none_or(|n| n > 0)
            && q.revision.is_none_or(|n| n > 0 && q.before.is_none())
            && matches!(scope, "mine" | "platform"),
        "减量记录筛选条件无效",
    )?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    if scope == "platform" {
        u.admin()?
    }
    let owner: String =
        sqlx::query_scalar("SELECT uid FROM spot_plans WHERE id=? AND (uid=? OR ?)")
            .bind(&id)
            .bind(&u.id)
            .bind(scope == "platform")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的条件委托".into()))?;
    let mut rows = if let Some(s) = q.revision {
        sqlx::query(&format!("{RECEIPT} WHERE s.plan=? AND s.seq=?"))
            .bind(&id)
            .bind(s)
            .fetch_all(&mut *tx)
            .await?
    } else {
        sqlx::query(&format!(
            "{RECEIPT} WHERE s.plan=? AND s.seq<? ORDER BY s.seq DESC LIMIT ?"
        ))
        .bind(&id)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?
    };
    let next = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().map(|r| r.get::<i64, _>("seq").to_string())
    } else {
        None
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":owner,"plan":id,"scope":scope,"next":next,"items":rows.iter().map(receipt).collect::<Vec<_>>()}),
    ))
}

async fn report(c: &mut SqliteConnection) -> Result<Value> {
    let r = sqlx::query(include_str!("reduction_audit.sql"))
        .fetch_one(&mut *c)
        .await?;
    let live = format!(
        "{} WHERE p.state IN ('armed','working') AND EXISTS
        (SELECT 1 FROM spot_condition_reductions s WHERE s.plan=p.id)",
        record_query(false)
    );
    let mut rows = sqlx::query(&live).fetch(&mut *c);
    let mut active = 0;
    let mut inconsistent = 0;
    while let Some(row) = rows.try_next().await? {
        active += 1;
        if !live_reserves_match(&row) {
            inconsistent += 1;
        }
    }
    Ok(
        json!({"reductions":r.get::<i64,_>("n"),"bookReductions":r.get::<i64,_>("book"),
            "activePlans":active,"activeMismatches":inconsistent,"mismatches":r.get::<i64,_>("differences")+inconsistent}),
    )
}

fn live_reserves_match(r: &SqliteRow) -> bool {
    let Some(s) = Size::read(r) else { return false };
    let armed = r.get::<&str, _>("state") == "armed";
    let side = r.get::<&str, _>("side");
    let book_price = r.get::<Option<i64>, _>("order_price");
    let max_price = if armed {
        r.get::<Option<i64>, _>("take_price")
            .max(r.get("stop_price"))
    } else {
        book_price
    };
    let Some(max_price) = max_price else {
        return false;
    };
    let group_prevented = r.get::<i64, _>("stp_prevented");
    let maker = r.get::<Option<&str>, _>("maker_id");
    let book_order = r.get::<Option<&str>, _>("visible_id");
    if s.left <= 0
        || s.filled < 0
        || group_prevented > s.prevented
        || (armed && (s.filled != 0 || s.prevented != group_prevented || book_order != maker))
    {
        return false;
    }
    if let Some(price) = book_price {
        let expected_size = if maker == book_order {
            s.total
        } else {
            s.total - group_prevented
        };
        if r.get::<i64, _>("order_quantity") != expected_size
            || hold(side, s.left, price).ok() != Some(s.book)
        {
            return false;
        }
    }
    hold(side, s.left, max_price)
        .ok()
        .is_some_and(|total| s.book.checked_add(s.extra) == Some(total))
}
pub async fn audit(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let out = report(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    use sqlx::{Connection, sqlite::SqliteConnectOptions};
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let out = report(&mut tx).await?;
    tx.commit().await?;
    println!("{out}");
    ensure(out["mismatches"] == 0, "条件单减量记录与资金流水存在差异")
}
