//! Collect small available balances into one asset. Quotes are private and non-reserving.
//! One customer command commits every four-entry inventory exchange, or none.
use super::*;
mod audit;
mod history;
use crate::c2c_quote_proof::Signer;
pub(super) use audit::reconcile;
pub use history::{records, support_card};
type Reply = Result<Json<Value>>;

pub(super) const RATE: i64 = 200;
const HOUR: i64 = 3_600_000;
const KIND: &str = "convert_small";
const TARGETS: [&str; 4] = ["BNB", "BTC", "ETH", "USDT"];
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('small_batches','small_legs')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM convert_fills WHERE spread_bps=200)
 OR EXISTS(SELECT 1 FROM audit WHERE action='convert_small')
 OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind')='convert_small')";

pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "小额兑换记录缺失，请核对备份",
    )?;
    sqlx::raw_sql(include_str!("../../small_exchange.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Leg {
    source: String,
    pay: i64,
    held: i64,
    receive: i64,
    price: Price,
}
#[derive(Serialize, Deserialize)]
struct Basket {
    id: String,
    wallet: String,
    target: String,
    ceiling: i64,
    quoted: i64,
    legs: Vec<Leg>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    wallet: String,
    target: String,
    ceiling: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    asset: String,
    free: String,
    held: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    wallet: String,
    target: String,
    ceiling: i64,
    items: Vec<Pick>,
}

fn valid(wallet: &str, target: &str, ceiling: i64) -> bool {
    matches!(wallet, "funding" | "spot")
        && TARGETS.contains(&target)
        && matches!(ceiling, 5 | 10 | 20)
}
fn below(free: i64, held: i64, price: i64, ceiling: i64) -> bool {
    // Compare before any display rounding. A large frozen balance cannot be hidden.
    (1..=MAX_FIXED).contains(&free)
        && held >= 0
        && (1..=MAX_FIXED).contains(&price)
        && (i128::from(free) + i128::from(held)) * i128::from(price)
            < i128::from(ceiling) * i128::from(SCALE).pow(2)
}
fn fresh(p: &Price, source: &str, target: &str, at: i64) -> bool {
    [(&p.from, p.from_ms, source), (&p.to, p.to_ms, target)]
        .into_iter()
        .all(|(n, t, a)| {
            (1..=MAX_FIXED).contains(n)
                && (0..=90000).contains(&at.saturating_sub(t))
                && (a != "USDT" || *n == SCALE)
        })
}
fn protected(l: &Leg, p: &Price, to: &str, at: i64, limit: i64) -> bool {
    if !fresh(&l.price, &l.source, to, at)
        || !fresh(p, &l.source, to, at)
        || p.from_ms < l.price.from_ms
        || p.to_ms < l.price.to_ms
        || !below(l.pay, l.held, p.from, limit)
    {
        return false;
    }
    // A 5% move in either USDT mark OR in the cross rate requires fresh consent.
    let close = |a: i128, b: i128| (a - b).abs() * 20 < a;
    let (x, y, u, v) = (
        i128::from(l.price.from),
        i128::from(l.price.to),
        i128::from(p.from),
        i128::from(p.to),
    );
    close(x, u) && close(y, v) && close(x * v, u * y)
}
fn pair(source: &str, target: &str, wallet: &str) -> Pair {
    Pair {
        from: source.into(),
        to: target.into(),
        pay_wallet: wallet.into(),
        receive_wallet: "spot".into(),
    }
}
fn signer<'a>(app: &'a App, owner: &'a str, session: &'a str) -> Signer<'a> {
    Signer {
        scope: "small-exchange-v1",
        ..super::signer(app, owner, session)
    }
}
fn gross(l: &Leg) -> Result<i64> {
    let before = Price {
        spread: 0,
        ..l.price
    };
    Ok(before.amounts(l.pay, "from")?.1)
}
fn summary(b: &Basket, uid: &str, at: Option<i64>, fills: &[String]) -> Result<Value> {
    let (mut net, mut total) = (0i64, 0i64);
    let mut items = Vec::new();
    for (i, l) in b.legs.iter().enumerate() {
        let before = gross(l)?;
        ensure(l.receive > 0 && l.receive <= before, "小额兑换数量异常")?;
        net = net
            .checked_add(l.receive)
            .ok_or_else(|| bad("兑换金额超限"))?;
        total = total
            .checked_add(before)
            .ok_or_else(|| bad("兑换金额超限"))?;
        items.push(json!({"asset":l.source,"pay":fmt(l.pay),"fromPrice":fmt(l.price.from),"toPrice":fmt(l.price.to),
    "fromMarkMs":l.price.from_ms,"toMarkMs":l.price.to_ms,"gross":fmt(before),"fee":fmt(before-l.receive),
    "receive":fmt(l.receive),"fill":fills.get(i)}));
    }
    Ok(
        json!({"kind":KIND,"owner":uid,"id":b.id,"wallet":b.wallet,"target":b.target,"ceiling":b.ceiling,
   "feeBps":RATE,"issuedMs":b.quoted,"expiresMs":b.quoted+VALID_MS,"atMs":at,
   "nextMs":at.map(|n|n+HOUR),"items":items,"gross":fmt(total),"fee":fmt(total-net),"receive":fmt(net)}),
    )
}
async fn next_ms(c: &mut SqliteConnection, id: &str) -> Result<i64> {
    let last = sqlx::query_scalar::<_, i64>(
        "SELECT booked_ms FROM small_batches WHERE owner=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(c)
    .await?;
    Ok(last.map_or(0, |t| t.saturating_add(HOUR)))
}
async fn ensure_ready(c: &mut SqliteConnection, uid: &str, at: i64) -> Result<()> {
    ensure(
        at >= next_ms(c, uid).await?,
        "每小时只能完成一次小额兑换，请查看下次可兑换时间",
    )
}
async fn build_leg(
    c: &mut SqliteConnection,
    pair: &Pair,
    amount: (i64, i64),
    limit: i64,
    at: i64,
) -> Result<Leg> {
    pair.validate()?;
    pair.available(c).await?;
    let mut price = Price::read(c, pair, at).await?;
    price.spread = RATE;
    let (pay, held) = amount;
    ensure(pay > 0, "暂无可用余额")?;
    ensure(fresh(&price, &pair.from, &pair.to, at), "参考价已过期")?;
    ensure(
        below(pay, held, price.from, limit),
        "总余额折合达到筛选上限",
    )?;
    let (_, receive) = price.amounts(pay, "from")?;
    Ok(Leg {
        source: pair.from.clone(),
        pay,
        held,
        receive,
        price,
    })
}
async fn stock(c: &mut SqliteConnection, uid: &str, b: &Basket) -> Result<String> {
    let total = b.legs.iter().map(|l| l.receive).sum::<i64>();
    ensure(
        balance(c, uid, "spot", &b.target).await?.0 <= i64::MAX - total,
        "到账余额超过上限",
    )?;
    // Require one funded dealer for the entire basket. The same target
    // inventory may not be counted once for each qualifying source asset.
    let mut q = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT w.uid FROM wallets w JOIN users u ON u.id=w.uid WHERE w.wallet='convert_inventory' AND u.role='admin' AND u.frozen=0 AND u.banned=0 AND u.id<>'@reserve' AND w.asset=",
    );
    q.push_bind(&b.target)
        .push(" AND w.free>=")
        .push_bind(total);
    for l in &b.legs {
        q.push(" AND NOT EXISTS(SELECT 1 FROM wallets a WHERE a.uid=w.uid AND a.wallet='convert_inventory' AND a.asset=").push_bind(&l.source)
    .push(" AND a.free>").push_bind(i64::MAX-l.pay).push(")");
    }
    q.push(" ORDER BY w.free DESC,w.uid LIMIT 1");
    q.build_query_scalar()
        .fetch_optional(c)
        .await?
        .ok_or_else(|| bad("本批兑换库存不足，请减少选择或稍后再试"))
}
pub async fn options(
    State(a): State<App>,
    h: HeaderMap,
    input: std::result::Result<Query<Options>, axum::extract::rejection::QueryRejection>,
) -> Reply {
    let Query(q) = input.map_err(|_| bad("请核对小额兑换筛选条件"))?;
    ensure(
        valid(&q.wallet, &q.target, q.ceiling),
        "请核对兑换账户、目标币种和筛选上限",
    )?;
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("small-list:{}", u.id), 120)?;
    let at = now_ms();
    let mut items = Vec::new();
    for source in COINS {
        if source == q.target {
            continue;
        }
        let (free, held) = balance(&mut tx, &u.id, &q.wallet, source).await?;
        if free == 0 && held == 0 {
            continue;
        }
        let p = pair(source, &q.target, &q.wallet);
        let result = build_leg(&mut tx, &p, (free, held), q.ceiling, at).await;
        let mut row = json!({"asset":source,"free":fmt(free),"held":fmt(held)});
        match result {
            Ok(l) => {
                row["value"] = json!(fmt(mul(l.pay, l.price.from, SCALE)?));
                row["estimate"] = json!(fmt(l.receive));
                if dealer(&mut tx, &p, l.pay, l.receive).await?.is_none() {
                    row["reason"] = json!("目标币种库存不足")
                }
            }
            Err(e)
                if matches!(
                    e.0,
                    StatusCode::UNPROCESSABLE_ENTITY | StatusCode::SERVICE_UNAVAILABLE
                ) =>
            {
                row["reason"] = json!(e.1)
            }
            Err(e) => return Err(e),
        }
        items.push(row)
    }
    let next = next_ms(&mut tx, &u.id).await?;
    Ok(Json(
        json!({"owner":u.id,"wallet":q.wallet,"target":q.target,"ceiling":q.ceiling,
  "feeBps":RATE,"serverMs":at,"nextMs":next,"items":items}),
    ))
}
pub async fn quote(
    State(a): State<App>,
    h: HeaderMap,
    input: std::result::Result<Json<Selection>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let Json(q) = input.map_err(|_| bad("请核对小额兑换选项"))?;
    ensure(
        valid(&q.wallet, &q.target, q.ceiling) && (1..=4).contains(&q.items.len()),
        "请核对小额兑换选项",
    )?;
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("small-quote:{}", u.id), 36)?;
    let at = now_ms();
    ensure_ready(&mut tx, &u.id, at).await?;
    let mut b = Basket {
        id: id(),
        wallet: q.wallet,
        target: q.target,
        ceiling: q.ceiling,
        quoted: at,
        legs: vec![],
    };
    for pick in q.items {
        let p = pair(&pick.asset, &b.target, &b.wallet);
        p.validate()?;
        ensure(
            !b.legs.iter().any(|l| l.source == pick.asset),
            "同一币种只能选择一次",
        )?;
        let amounts = balance(&mut tx, &u.id, &b.wallet, &pick.asset).await?;
        ensure(
            pick.free == fmt(amounts.0) && pick.held == fmt(amounts.1),
            "账户余额已变化，请刷新后重新选择",
        )?;
        b.legs
            .push(build_leg(&mut tx, &p, amounts, b.ceiling, at).await?);
    }
    stock(&mut tx, &u.id, &b).await?;
    let mut out = summary(&b, &u.id, None, &[])?;
    out["proof"] = json!(signer(&a, &u.id, &auth::secret(&h)?).seal(&b)?);
    Ok(Json(out))
}
pub async fn accept(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    let qid = text(v, "quote", 64)?;
    let proof = text(v, "proof", 4500)?;
    ensure(
        v == &json!({"kind":KIND,"quote":qid,"proof":proof}),
        "请按原报价确认小额兑换",
    )?;
    let b: Basket = signer(a, &u.id, &auth::secret(h)?).open(proof)?;
    ensure(
        qid == b.id && valid(&b.wallet, &b.target, b.ceiling) && (1..=4).contains(&b.legs.len()),
        "报价信息不一致",
    )?;
    let at = now_ms();
    ensure_ready(c, &u.id, at).await?;
    ensure(
        (b.quoted..b.quoted + VALID_MS).contains(&at),
        "小额兑换报价已过期，请重新获取",
    )?;
    let mut marks = Vec::new();
    for l in &b.legs {
        let p = pair(&l.source, &b.target, &b.wallet);
        p.validate()?;
        p.available(c).await?;
        ensure(
            balance(c, &u.id, &b.wallet, &l.source).await? == (l.pay, l.held),
            "账户余额已变化，整批未兑换，请重新选择",
        )?;
        let live = Price::read(c, &p, at).await?;
        ensure(
            l.price.spread == RATE
                && l.price.amounts(l.pay, "from")?.1 == l.receive
                && below(l.pay, l.held, l.price.from, b.ceiling)
                && protected(l, &live, &b.target, at, b.ceiling),
            "价格已过期、偏离达到 5% 或估值已超限，请重新获取报价",
        )?;
        marks.push(live);
    }
    let provider = stock(c, &u.id, &b).await?;
    let mut fills = Vec::new();
    for l in &b.legs {
        let t = Terms {
            id: id(),
            pair: pair(&l.source, &b.target, &b.wallet),
            unit: "from".into(),
            requested: l.pay,
            pay: l.pay,
            receive: l.receive,
            price: Price { ..l.price },
            issued: b.quoted,
            expires: b.quoted + VALID_MS,
        };
        let ack = book(
            c,
            Source {
                owner: &u.id,
                mode: "instant",
                plan: None,
                slot: 0,
                missed: 0,
            },
            &t,
            &provider,
            at,
        )
        .await?;
        fills.push(text(&ack, "id", 64)?.to_owned());
    }
    let out = summary(&b, &u.id, Some(at), &fills)?;
    sqlx::query("INSERT INTO small_batches(id,owner,wallet,target,ceiling,n,receive,fee,quoted_ms,booked_ms,nonce,request,receipt) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
 .bind(&b.id).bind(&u.id).bind(&b.wallet).bind(&b.target).bind(b.ceiling).bind(b.legs.len() as i64)
 .bind(fixed(text(&out,"receive",32)?)?).bind(nonnegative_fixed(text(&out,"fee",32)?)?).bind(b.quoted).bind(at)
 .bind(nonce).bind(v.to_string()).bind(out.to_string()).execute(&mut *c).await?;
    for (i, l) in b.legs.iter().enumerate() {
        let p = &marks[i];
        sqlx::query("INSERT INTO small_legs(batch,ordinal,source,fill,held,live_from,live_to,from_ms,to_ms) VALUES(?,?,?,?,?,?,?,?,?)")
    .bind(&b.id).bind(i as i64).bind(&l.source).bind(&fills[i]).bind(l.held)
    .bind(p.from).bind(p.to).bind(p.from_ms).bind(p.to_ms).execute(&mut *c).await?;
    }
    crate::core::audit(c, &u.id, KIND, &b.id, "小额资产兑换至现货").await?;
    ensure(
        now_ms() < b.quoted + VALID_MS,
        "小额兑换报价已过期，整批未入账",
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_threshold_includes_held_and_never_uses_rounded_display_value() {
        assert!(below(1, 20 * SCALE - 2, SCALE, 20));
        assert!(!below(1, 20 * SCALE - 1, SCALE, 20));
        assert!(!below(MAX_FIXED, i64::MAX, MAX_FIXED, 20));
        assert!(!below(5 * SCALE, 0, SCALE, 5));
    }
    #[test]
    fn price_limits_include_cross_and_expiry() {
        let p = |x, y| Price {
            from: x,
            to: y,
            from_ms: 10,
            to_ms: 10,
            spread: RATE,
        };
        let l = Leg {
            source: "SOL".into(),
            pay: 1,
            held: 0,
            receive: 1,
            price: p(10000, 10000),
        };
        assert!(protected(&l, &p(10499, 10000), "BNB", 90010, 20));
        for (x, y) in [(10500, 10000), (9500, 10000), (10000, 10500), (10400, 9600)] {
            assert!(!protected(&l, &p(x, y), "BNB", 10, 20))
        }
        assert!(!protected(&l, &p(10000, 10000), "BNB", 90011, 20));
    }
}
