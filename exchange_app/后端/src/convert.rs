use crate::{auth, core::*, native_deposits, trade};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod history;
mod plans;
pub mod small;
pub use plans::{restrict, worker};
const INVENTORY: &str = "convert_inventory";
const COINS: [&str; 5] = ["USDT", "BTC", "ETH", "BNB", "SOL"];
const SPREAD: i64 = 10;
const VALID_MS: i64 = 10_000;
const ACTIVE_CAP: i64 = 32;

const TABLE_COUNT: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('convert_fills','convert_plans','convert_events','convert_inventory_moves')";
const PRIOR_USE: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='convert_dealer_stock') OR EXISTS(SELECT 1 FROM wallets WHERE wallet='convert_inventory') OR EXISTS(SELECT 1 FROM movements WHERE reason LIKE '闪兑%') OR EXISTS(SELECT 1 FROM commands WHERE fingerprint LIKE 'convert-abandoned/%' OR (json_type(result,'$.mode') IN ('text') AND json_extract(result,'$.mode') IN ('instant','limit','recurring') AND json_type(result,'$.pair.payWallet')='text'))";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    match sqlx::query_scalar::<_, i64>(TABLE_COUNT)
        .fetch_one(&mut *c)
        .await?
    {
        0 => ensure(
            !sqlx::query_scalar::<_, bool>(PRIOR_USE)
                .fetch_one(&mut *c)
                .await?,
            "原有闪兑账本缺失",
        )?,
        4 => (),
        _ => return Err(bad("闪兑账本结构不完整")),
    }
    sqlx::raw_sql(include_str!("../convert.sql"))
        .execute(&mut *c)
        .await?;
    small::install(c).await
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pair {
    from: String,
    to: String,
    pay_wallet: String,
    receive_wallet: String,
}
impl Pair {
    fn validate(&self) -> Result<()> {
        ensure(
            COINS.contains(&self.from.as_str())
                && COINS.contains(&self.to.as_str())
                && self.from != self.to,
            "请选择不同的可兑换币种",
        )?;
        ensure(
            [&self.pay_wallet, &self.receive_wallet]
                .iter()
                .all(|w| matches!(w.as_str(), "funding" | "spot")),
            "请选择现货或资金账户",
        )
    }
    async fn available(&self, c: &mut SqliteConnection) -> Result<()> {
        native_deposits::asset_available(c, &self.from).await?;
        native_deposits::asset_available(c, &self.to).await
    }
    fn row(r: &SqliteRow) -> Self {
        Self {
            from: r.get("source"),
            to: r.get("target"),
            pay_wallet: r.get("pay_wallet"),
            receive_wallet: r.get("receive_wallet"),
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Price {
    from: i64,
    to: i64,
    from_ms: i64,
    to_ms: i64,
    spread: i64,
}
impl Price {
    async fn read(c: &mut SqliteConnection, pair: &Pair, at: i64) -> Result<Self> {
        async fn mark(c: &mut SqliteConnection, asset: &str, at: i64) -> Result<(i64, i64)> {
            if asset == "USDT" {
                return Ok((SCALE, at));
            }
            let (value, observed) = trade::references::fresh_spot(c, asset).await?;
            ensure(value <= MAX_FIXED, "闪兑参考价超出范围")?;
            Ok((value, observed))
        }
        let (from, from_ms) = mark(c, &pair.from, at).await?;
        let (to, to_ms) = mark(c, &pair.to, at).await?;
        Ok(Self {
            from,
            to,
            from_ms,
            to_ms,
            spread: SPREAD,
        })
    }
    fn amounts(&self, requested: i64, unit: &str) -> Result<(i64, i64)> {
        ensure(
            (1..=MAX_FIXED).contains(&requested)
                && (1..=MAX_FIXED).contains(&self.from)
                && (1..=MAX_FIXED).contains(&self.to)
                && (0..10000).contains(&self.spread),
            "闪兑金额或价格超出范围",
        )?;
        let num = i128::from(self.from) * i128::from(10000 - self.spread);
        let den = i128::from(self.to) * 10000;
        let amount = i128::from(requested);
        let (pay, receive) = match unit {
            "from" => (amount, amount * num / den),
            "to" => ((amount * den - 1) / num + 1, amount),
            _ => return Err(bad("请选择支付或到账数量")),
        };
        ensure(
            pay > 0
                && pay <= i128::from(MAX_FIXED)
                && receive > 0
                && receive <= i128::from(MAX_FIXED),
            "兑换金额低于精度或超过单笔上限",
        )?;
        Ok((pay as i64, receive as i64))
    }
}
fn customer(u: &User) -> Result<()> {
    u.active()?;
    if u.role != "customer" || u.id == POOL {
        return Err(denied("请使用顾客账户进行兑换"));
    }
    Ok(())
}
async fn dealer(
    c: &mut SqliteConnection,
    pair: &Pair,
    pay: i64,
    receive: i64,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT w.uid FROM wallets w CROSS JOIN users u WHERE w.wallet='convert_inventory' AND w.asset=? AND w.free>0 AND w.free>=? AND u.id=w.uid AND u.role='admin' AND u.frozen=0 AND u.banned=0 AND u.id<>'@reserve' AND NOT EXISTS(SELECT 1 FROM wallets incoming WHERE incoming.uid=w.uid AND incoming.wallet='convert_inventory' AND incoming.asset=? AND incoming.free>?) ORDER BY w.free DESC,w.uid LIMIT 1")
        .bind(&pair.to).bind(receive).bind(&pair.from).bind(i64::MAX-pay).fetch_optional(c).await?)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuoteInput {
    pair: Pair,
    unit: String,
    amount: String,
}
#[derive(Serialize, Deserialize)]
struct Terms {
    id: String,
    pair: Pair,
    unit: String,
    requested: i64,
    pay: i64,
    receive: i64,
    price: Price,
    issued: i64,
    expires: i64,
}
fn signer<'a>(a: &'a App, u: &'a str, session: &'a str) -> crate::c2c_quote_proof::Signer<'a> {
    crate::c2c_quote_proof::Signer {
        key: &a.market_cursor_key,
        scope: "convert-quote-v1",
        environment: a.environment(),
        owner: u,
        session,
    }
}
pub async fn quote(
    State(a): State<App>,
    h: HeaderMap,
    Json(q): Json<QuoteInput>,
) -> Result<Json<Value>> {
    q.pair.validate()?;
    let requested = fixed(&q.amount)?;
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    q.pair.available(&mut tx).await?;
    let at = now_ms();
    let price = Price::read(&mut tx, &q.pair, at).await?;
    let (pay, receive) = price.amounts(requested, &q.unit)?;
    ensure(
        balance(&mut tx, &u.id, &q.pair.pay_wallet, &q.pair.from)
            .await?
            .0
            >= pay,
        "支付账户可用余额不足",
    )?;
    ensure(
        dealer(&mut tx, &q.pair, pay, receive).await?.is_some(),
        "当前兑换库存不足，请调整数量或稍后再试",
    )?;
    ensure(
        balance(&mut tx, &u.id, &q.pair.receive_wallet, &q.pair.to)
            .await?
            .0
            <= i64::MAX - receive,
        "到账账户余额超出范围",
    )?;
    let t = Terms {
        id: id(),
        pair: q.pair,
        unit: q.unit,
        requested,
        pay,
        receive,
        price,
        issued: at,
        expires: at + VALID_MS,
    };
    let proof = signer(&a, &u.id, &auth::secret(&h)?).seal(&t)?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"id":t.id,"pair":t.pair,"unit":t.unit,"requested":fmt(requested),"pay":fmt(pay),"receive":fmt(receive),
        "fromPrice":fmt(t.price.from),"toPrice":fmt(t.price.to),"spreadBps":t.price.spread,"fromMarkMs":t.price.from_ms,"toMarkMs":t.price.to_ms,
        "issuedMs":t.issued,"expiresMs":t.expires,"proof":proof}),
    ))
}
struct Source<'a> {
    owner: &'a str,
    mode: &'a str,
    plan: Option<&'a str>,
    slot: i64,
    missed: i64,
}
async fn book(
    c: &mut SqliteConnection,
    s: Source<'_>,
    t: &Terms,
    maker: &str,
    at: i64,
) -> Result<Value> {
    let fill = id();
    let held = s.mode == "limit";
    let pay = if held { (0, -t.pay) } else { (-t.pay, 0) };
    change(
        c,
        s.owner,
        &t.pair.pay_wallet,
        &t.pair.from,
        pay,
        &fill,
        "闪兑支付",
    )
    .await?;
    change(
        c,
        maker,
        INVENTORY,
        &t.pair.from,
        (t.pay, 0),
        &fill,
        "闪兑库存收入",
    )
    .await?;
    change(
        c,
        maker,
        INVENTORY,
        &t.pair.to,
        (-t.receive, 0),
        &fill,
        "闪兑库存支出",
    )
    .await?;
    change(
        c,
        s.owner,
        &t.pair.receive_wallet,
        &t.pair.to,
        (t.receive, 0),
        &fill,
        "闪兑到账",
    )
    .await?;
    sqlx::query("INSERT INTO convert_fills(id,quote_id,plan,owner,dealer,mode,source,target,pay_wallet,receive_wallet,pay,receive,unit,requested,from_price,to_price,spread_bps,from_mark_ms,to_mark_ms,quoted_ms,expires_ms,booked_ms,slot_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&fill).bind((s.mode=="instant").then_some(&t.id)).bind(s.plan).bind(s.owner).bind(maker).bind(s.mode).bind(&t.pair.from).bind(&t.pair.to).bind(&t.pair.pay_wallet).bind(&t.pair.receive_wallet)
        .bind(t.pay).bind(t.receive).bind(&t.unit).bind(t.requested).bind(t.price.from).bind(t.price.to).bind(t.price.spread).bind(t.price.from_ms).bind(t.price.to_ms).bind(t.issued).bind(t.expires).bind(at).bind(s.slot).execute(&mut *c).await?;
    sqlx::query("INSERT INTO convert_events(owner,plan,fill,action,at_ms,slot_ms,missed) VALUES(?,?,?,'filled',?,?,?)").bind(s.owner).bind(s.plan).bind(&fill).bind(at).bind(s.slot).bind(s.missed).execute(&mut *c).await?;
    Ok(
        json!({"id":fill,"owner":s.owner,"mode":s.mode,"state":"filled","quote":if s.mode=="instant"{Some(&t.id)}else{None},"plan":s.plan,"pair":t.pair,"pay":fmt(t.pay),"receive":fmt(t.receive),"atMs":at}),
    )
}
pub async fn accept(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
) -> Result<Value> {
    customer(u)?;
    let t: Terms = signer(a, &u.id, &auth::secret(h)?).open(text(v, "proof", 4500)?)?;
    ensure(text(v, "quote", 64)? == t.id, "报价编号不一致")?;
    let old = sqlx::query("SELECT * FROM convert_fills WHERE quote_id=? AND owner=?")
        .bind(&t.id)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?;
    if let Some(r) = old {
        return Ok(history::fill_ack(&r));
    }
    let at = now_ms();
    ensure(
        t.issued <= at && at < t.expires,
        "闪兑报价已过期，请重新获取",
    )?;
    t.pair.available(c).await?;
    let maker = dealer(c, &t.pair, t.pay, t.receive)
        .await?
        .ok_or_else(|| bad("当前兑换库存不足，请重新获取报价"))?;
    book(
        c,
        Source {
            owner: &u.id,
            mode: "instant",
            plan: None,
            slot: 0,
            missed: 0,
        },
        &t,
        &maker,
        at,
    )
    .await
}
pub async fn inventory(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.admin()?;
    let asset = asset(v)?;
    native_deposits::asset_available(c, asset).await?;
    let direction = choice(v, "direction", &["add", "remove"])?;
    let qty = number(v, "quantity")?;
    let (from, to) = if direction == "add" {
        ("funding", INVENTORY)
    } else {
        (INVENTORY, "funding")
    };
    let rid = id();
    let at = now_ms();
    change(c, &u.id, from, asset, (-qty, 0), &rid, "闪兑库存划出").await?;
    change(c, &u.id, to, asset, (qty, 0), &rid, "闪兑库存划入").await?;
    sqlx::query("INSERT INTO convert_inventory_moves(id,owner,asset,direction,quantity,at_ms) VALUES(?,?,?,?,?,?)").bind(&rid).bind(&u.id).bind(asset).bind(direction).bind(qty).bind(at).execute(&mut *c).await?;
    crate::core::audit(c, &u.id, "convert_inventory", &rid, direction).await?;
    Ok(json!({"id":rid,"owner":u.id,"asset":asset,"quantity":fmt(qty),"direction":direction}))
}
pub use plans::{create, manage};
