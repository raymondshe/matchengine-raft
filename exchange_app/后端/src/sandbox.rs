// Fiat-provider integration fixture. Its balance-changing entry points are enabled only
// on databases bearing the C2C sandbox application id.
use crate::core::*;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub mod assets;

pub(crate) const GRANT_USDT: i64 = 1000 * SCALE;
pub(crate) const GRANT_CENTS: i64 = 300_000;
const CHANNELS: [(&str, &str); 3] = [
    ("alipay", "支付宝"),
    ("wechat", "微信支付"),
    ("bank", "银行卡"),
];
pub fn name(code: &str) -> Result<&'static str> {
    CHANNELS
        .iter()
        .find(|(key, _)| *key == code)
        .map(|(_, name)| *name)
        .ok_or_else(|| bad("不支持该收付款方式"))
}
pub fn methods(v: &Value) -> Result<Vec<&str>> {
    let selected = v["methods"]
        .as_array()
        .ok_or_else(|| bad("请选择广告的支付方式"))?;
    ensure(
        (1..=CHANNELS.len()).contains(&selected.len()),
        "请选择一至三种支付方式",
    )?;
    let mut out = Vec::new();
    for item in selected {
        let code = item.as_str().ok_or_else(|| bad("支付方式无效"))?;
        name(code)?;
        ensure(!out.contains(&code), "支付方式重复")?;
        out.push(code);
    }
    Ok(out)
}
pub fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

pub async fn profile(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let claimed: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sandbox_grants WHERE uid=?)")
            .bind(uid)
            .fetch_one(&mut *c)
            .await?;
    let trading = assets::status(c, uid).await?;
    let mut accounts = serde_json::Map::new();
    for (channel, cents) in
        sqlx::query_as::<_, (String, i64)>("SELECT channel,cents FROM sandbox_cash WHERE uid=?")
            .bind(uid)
            .fetch_all(c)
            .await?
    {
        accounts.insert(channel, json!(money(cents)));
    }
    Ok(
        json!({"claimed":claimed,"accounts":accounts,"grantUsdt":"1000","grantCnyPerChannel":"3000.00","trading":trading}),
    )
}
pub async fn grant(c: &mut SqliteConnection, u: &User) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "联调余额仅用于顾客账户")?;
    issue(c, u).await
}
pub async fn admin_grant(c: &mut SqliteConnection, u: &User) -> Result<Value> {
    u.admin()?;
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *c)
        .await?;
    ensure(
        crate::ledger::environment_name(marker)? == "c2c-sandbox",
        "仅限隔离联调账本",
    )?;
    issue(c, u).await
}
async fn issue(c: &mut SqliteConnection, u: &User) -> Result<Value> {
    let reference = id();
    let added = sqlx::query("INSERT OR IGNORE INTO sandbox_grants VALUES(?,?,?)")
        .bind(&u.id)
        .bind(&reference)
        .bind(now())
        .execute(&mut *c)
        .await?
        .rows_affected();
    if added == 1 {
        change(
            c,
            &u.id,
            "funding",
            "USDT",
            (GRANT_USDT, 0),
            &reference,
            "领取隔离联调 USDT",
        )
        .await?;
        for (channel, _) in CHANNELS {
            credit(c, &u.id, channel, GRANT_CENTS).await?;
        }
    }
    profile(c, &u.id).await
}
async fn credit(c: &mut SqliteConnection, uid: &str, channel: &str, cents: i64) -> Result<()> {
    sqlx::query("INSERT INTO sandbox_cash VALUES(?,?,?) ON CONFLICT(uid,channel) DO UPDATE SET cents=cents+excluded.cents")
        .bind(uid).bind(channel).bind(cents).execute(c).await?;
    Ok(())
}
async fn transfer(
    c: &mut SqliteConnection,
    from: &str,
    to: &str,
    channel: &str,
    cents: i64,
) -> Result<()> {
    ensure(cents > 0 && from != to, "付款指令无效")?;
    let paid =
        sqlx::query("UPDATE sandbox_cash SET cents=cents-? WHERE uid=? AND channel=? AND cents>=?")
            .bind(cents)
            .bind(from)
            .bind(channel)
            .bind(cents)
            .execute(&mut *c)
            .await?
            .rows_affected();
    ensure(paid == 1, "该通道的测试人民币余额不足")?;
    credit(c, to, channel, cents).await
}
pub async fn pay(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.active()?;
    let order = text(v, "id", 64)?;
    let r=sqlx::query("SELECT o.buyer,o.seller,o.fiat,o.state,o.deadline,i.channel,r.reference,r.refund_ref FROM p2p_orders o
        JOIN sandbox_intents i ON i.order_id=o.id LEFT JOIN sandbox_receipts r ON r.order_id=o.id WHERE o.id=?")
        .bind(order).fetch_one(&mut *c).await?;
    ensure(u.id == r.get::<&str, _>("buyer"), "仅订单买方可付款")?;
    if let Some(reference) = r.get::<Option<String>, _>("reference") {
        return Ok(
            json!({"reference":reference,"refunded":r.get::<Option<String>,_>("refund_ref").is_some()}),
        );
    }
    ensure(
        r.get::<&str, _>("state") == "pending" && r.get::<i64, _>("deadline") > now(),
        "订单已结束或已超过付款期限",
    )?;
    crate::c2c_cancellations::active_request(c, order).await?;
    crate::p2p::verify_fiat(c, order).await?;
    let cents = r.get::<i64, _>("fiat") / 1_000_000;
    transfer(c, &u.id, r.get("seller"), r.get("channel"), cents).await?;
    let reference = id();
    sqlx::query("INSERT INTO sandbox_receipts(order_id,reference,cents,paid) VALUES(?,?,?,?)")
        .bind(order)
        .bind(&reference)
        .bind(cents)
        .bind(now())
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE p2p_orders SET state='paid' WHERE id=?")
        .bind(order)
        .execute(&mut *c)
        .await?;
    crate::c2c_receipts::note(c, order, &u.id, "testpay", None).await?;
    Ok(json!({"reference":reference,"refunded":false}))
}

// The order owns its original rail and payee. Principal and a fiat refund either both
// settle or both roll back in the enclosing command transaction.
pub async fn check_step(
    c: &mut SqliteConnection,
    order: &str,
    op: &str,
    buyer: &str,
    seller: &str,
) -> Result<()> {
    let receipt=sqlx::query("SELECT i.channel,r.cents,r.refunded FROM sandbox_intents i LEFT JOIN sandbox_receipts r ON r.order_id=i.order_id WHERE i.order_id=?")
        .bind(order).fetch_optional(&mut *c).await?;
    let Some(r) = receipt else { return Ok(()) };
    let cents = r.get::<Option<i64>, _>("cents");
    match op {
        "paid" => return Err(bad("请在联调支付页完成测试付款")),
        "release" | "resolve_release" => ensure(
            cents.is_some() && r.get::<Option<i64>, _>("refunded").is_none(),
            "缺少有效的测试到账回执",
        )?,
        "resolve_refund" if cents.is_some() && r.get::<Option<i64>, _>("refunded").is_none() => {
            transfer(
                c,
                seller,
                buyer,
                r.get("channel"),
                cents.unwrap_or_default(),
            )
            .await?;
            sqlx::query("UPDATE sandbox_receipts SET refund_ref=?,refunded=? WHERE order_id=?")
                .bind(id())
                .bind(now())
                .bind(order)
                .execute(c)
                .await?;
        }
        _ => {}
    }
    Ok(())
}
