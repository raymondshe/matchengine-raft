use super::{Order, margin_orders};
use crate::{core::*, margin};
use serde_json::Value;
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, sqlite::SqliteRow};

mod reports;
pub use reports::{audit, cli, history};

pub fn allowed(venue: &str) -> &'static [&'static str] {
    if venue == "spot" {
        &[MAKER, "EXPIRE_TAKER", "EXPIRE_BOTH", "DECREMENT"]
    } else {
        &[MAKER, "EXPIRE_TAKER", "EXPIRE_BOTH"]
    }
}
pub const MAKER: &str = "EXPIRE_MAKER";
const TAKER_REFUND: &str = "自成交保护退回新单冻结";
const MAKER_REFUND: &str = "自成交保护退回挂单冻结";
const OCO_REFUND: &str = "自成交保护退回条件冻结";

#[derive(Clone, Copy)]
pub enum Mode {
    Maker,
    Taker,
    Both,
    Decrement,
}
impl Mode {
    pub fn read(venue: &str, order: &Value) -> Result<Self> {
        match order.get("selfTradePreventionMode") {
            None => Ok(Self::Maker),
            Some(v) => match v.as_str() {
                Some(MAKER) => Ok(Self::Maker),
                Some("EXPIRE_TAKER") => Ok(Self::Taker),
                Some("EXPIRE_BOTH") => Ok(Self::Both),
                Some("DECREMENT") if venue == "spot" => Ok(Self::Decrement),
                _ => Err(bad("本交易市场不支持所选自成交保护方式")),
            },
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Maker => MAKER,
            Self::Taker => "EXPIRE_TAKER",
            Self::Both => "EXPIRE_BOTH",
            Self::Decrement => "DECREMENT",
        }
    }
    fn quantities(self, taker: i64, maker: i64) -> (i64, i64) {
        match self {
            Self::Maker => (0, maker),
            Self::Taker => (taker, 0),
            Self::Both => (taker, maker),
            Self::Decrement => (taker.min(maker), taker.min(maker)),
        }
    }
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    for table in ["orders", "spot_plans", "exit_plans"] {
        let has_mode: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name='stp_mode')",
        )
        .bind(table)
        .fetch_one(&mut *c)
        .await?;
        if !has_mode {
            sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN stp_mode TEXT CHECK(stp_mode IN ('EXPIRE_MAKER','EXPIRE_TAKER','EXPIRE_BOTH','DECREMENT'))"))
                .execute(&mut *c).await?;
        }
        if table != "exit_plans" {
            let has_qty: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name='stp_prevented')",
            )
            .bind(table)
            .fetch_one(&mut *c)
            .await?;
            if !has_qty {
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN stp_prevented INTEGER NOT NULL DEFAULT 0 CHECK(stp_prevented BETWEEN 0 AND quantity)"))
                    .execute(&mut *c).await?;
            }
        }
    }
    for column in ["stp_before", "stp_during"] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('order_amendments') WHERE name=?)",
        )
        .bind(column)
        .fetch_one(&mut *c)
        .await?;
        if !exists {
            sqlx::query(&format!("ALTER TABLE order_amendments ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0 CHECK({column}>=0)")).execute(&mut *c).await?;
        }
    }
    sqlx::raw_sql(include_str!("../../order_prevention.sql"))
        .execute(c)
        .await?;
    Ok(())
}

struct Refund {
    held: i64,
    loan: Option<String>,
}
async fn reduce(
    c: &mut SqliteConnection,
    order: &mut Order,
    removed: i64,
    reference: &str,
    reason: &str,
    price: i64,
) -> Result<Refund> {
    if removed == 0 {
        return Ok(Refund {
            held: 0,
            loan: None,
        });
    }
    let held = if order.quote.is_some() && order.side == "buy" && removed < order.left {
        (i128::from(removed) * i128::from(price) / i128::from(SCALE)).min(i128::from(order.reserve))
            as i64
    } else {
        mul(order.reserve, removed, order.left)?
    };
    let (borrowed, unused) = margin_orders::unspent(order.reserve, order.borrowed, held, 0);
    change(
        c,
        &order.user,
        &order.wallet,
        order.asset(),
        (held, -held),
        reference,
        reason,
    )
    .await?;
    let loan = if unused > 0 && order.repay_cancel {
        margin::repay(
            c,
            &order.user,
            margin::Market::get(&order.symbol)?,
            order.asset(),
            unused,
            margin::Cause {
                source: "expiry",
                order: Some(&order.id),
            },
            true,
        )
        .await?
        .1
    } else {
        None
    };
    let left = order.left - removed;
    let updated = sqlx::query("UPDATE orders SET remaining=?,reserve=reserve-?,borrow_reserve=?,stp_prevented=stp_prevented+?,state=?
        WHERE id=? AND state='open' AND remaining=? AND reserve=? AND borrow_reserve=? AND stp_prevented=?")
        .bind(left).bind(held).bind(borrowed).bind(removed)
        .bind(if left == 0 {"expired_in_match"} else {"open"}).bind(&order.id)
        .bind(order.left).bind(order.reserve).bind(order.borrowed).bind(order.prevented).execute(c).await?;
    ensure(updated.rows_affected() == 1, "委托冻结与保护记录不符")?;
    order.left = left;
    order.reserve -= held;
    order.prevented += removed;
    order.borrowed = borrowed;
    Ok(Refund { held, loan })
}

// Until the first real maker fill, both OCO legs share collateral. Keep the
// untriggered leg's size and its extra hold aligned with the surviving maker.
async fn reduce_oco(
    c: &mut SqliteConnection,
    maker: &Order,
    before: i64,
    removed: i64,
    reference: &str,
) -> Result<(Option<String>, i64)> {
    if removed == 0 || maker.venue != "spot" {
        return Ok((None, 0));
    }
    let plan=sqlx::query("SELECT id,reserve,quantity-stp_prevented AS live FROM spot_plans WHERE maker_id=? AND state='armed'")
        .bind(&maker.id).fetch_optional(&mut *c).await?;
    let Some(plan) = plan else {
        return Ok((None, 0));
    };
    ensure(
        plan.get::<i64, _>("live") == before,
        "条件单备用数量与挂单余量不符",
    )?;
    let released = mul(plan.get("reserve"), removed, before)?;
    let id: String = plan.get("id");
    change(
        c,
        &maker.user,
        &maker.wallet,
        maker.asset(),
        (released, -released),
        reference,
        OCO_REFUND,
    )
    .await?;
    if released > 0 && margin::Market::wallet(&maker.wallet).is_some() {
        crate::spot_conditions::credit::release(
            c,
            crate::spot_conditions::credit::Released {
                plan: &id,
                owner: &maker.user,
                coin: maker.asset(),
                kept: plan.get::<i64, _>("reserve") - released,
                book: 0,
                source: "expiry",
                adjustment: Some(("stp", reference)),
            },
        )
        .await?;
    }
    sqlx::query("UPDATE spot_plans SET reserve=reserve-?,stp_prevented=stp_prevented+?,state=?,reason='自成交保护同步调整同组条件',updated_ms=? WHERE id=?")
        .bind(released).bind(removed).bind(if maker.left==0 {"expired"} else {"armed"}).bind(now_ms()).bind(&id).execute(c).await?;
    Ok((Some(id), released))
}

pub(super) async fn apply(
    c: &mut SqliteConnection,
    taker: &mut Order,
    maker: &mut Order,
    mode: Mode,
    at: i64,
) -> Result<()> {
    let reference = id();
    let (taker_left, maker_left) = (taker.left, maker.left);
    let (taker_held, maker_held) = (taker.reserve, maker.reserve);
    let (take, make) = mode.quantities(taker_left, maker_left);
    let price = maker.price;
    let taker_refund = reduce(c, taker, take, &reference, TAKER_REFUND, price).await?;
    let maker_refund = reduce(c, maker, make, &reference, MAKER_REFUND, price).await?;
    let (oco, extra) = reduce_oco(c, maker, maker_left, make, &reference).await?;
    let event = sqlx::query("INSERT INTO prevented_matches(id,uid,venue,symbol,mode,taker,maker,price,taker_limit,taker_left,maker_left,
        taker_removed,maker_removed,taker_held,maker_held,taker_released,maker_released,taker_loan,maker_loan,oco,oco_released,created_ms)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(reference).bind(&taker.user).bind(&taker.venue).bind(&taker.symbol).bind(mode.name())
        .bind(&taker.id).bind(&maker.id).bind(maker.price).bind(taker.price).bind(taker_left).bind(maker_left).bind(take).bind(make).bind(taker_held).bind(maker_held)
        .bind(taker_refund.held).bind(maker_refund.held).bind(taker_refund.loan).bind(maker_refund.loan)
        .bind(oco).bind(extra).bind(at).execute(&mut *c).await?;
    if taker.peak > 0 || maker.peak > 0 {
        let source = Some(event.last_insert_rowid());
        super::iceberg::refill(c, taker, take, None, source, at).await?;
        super::iceberg::refill(c, maker, make, None, source, at).await?;
    }
    Ok(())
}

// Shared collateral and borrowed funds require the per-order lifecycle in apply().
pub(super) fn plain_spot_maker(row: &SqliteRow, taker: &Order) -> bool {
    row.get::<&str, _>("uid") == taker.user
        && row.get::<&str, _>("wallet") == "spot"
        && row.get::<i64, _>("borrow_reserve") == 0
        && row.get::<i64, _>("reserve") > 0
        && !row.get::<bool, _>("linked_plan")
        && row.get::<Option<i64>, _>("good_till_ms").is_none()
}

pub(super) async fn expire_spot_makers(
    c: &mut SqliteConnection,
    taker: &Order,
    rows: &[SqliteRow],
) -> Result<()> {
    let at = now_ms();
    let mut batch = QueryBuilder::<Sqlite>::new("INSERT INTO stp_spot_maker_expirations
        (event,owner,symbol,taker,taker_limit,taker_left,taker_held,maker,price,maker_left,maker_held,asset,created_ms) ");
    let asset = if taker.side == "buy" {
        taker.symbol.as_str()
    } else {
        "USDT"
    };
    batch.push_values(rows, |mut row, maker| {
        row.push_bind(id())
            .push_bind(&taker.user)
            .push_bind(&taker.symbol)
            .push_bind(&taker.id)
            .push_bind(taker.price)
            .push_bind(taker.left)
            .push_bind(taker.reserve)
            .push_bind(maker.get::<&str, _>("id"))
            .push_bind(maker.get::<i64, _>("price"))
            .push_bind(maker.get::<i64, _>("remaining"))
            .push_bind(maker.get::<i64, _>("reserve"))
            .push_bind(asset)
            .push_bind(at);
    });
    batch.build().execute(c).await?;
    Ok(())
}
