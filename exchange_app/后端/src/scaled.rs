//! One price ladder. Every level is an ordinary order from the same write
//! transaction; no separate execution engine or synthetic fill is involved.
use crate::{auth, core::*, margin, margin_orders, order_limits, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use trade::commissions::{self, Rates};
mod evidence;
mod history;
pub use evidence::{install, ledger};
pub use history::{card, detail, list, resolve};
const KIND: &str = "scaled_order";
const CANCEL: &str = "scaled_cancel";
const TICK: i64 = 1_000_000;
type Reply = Result<Json<Value>>;

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Spec {
    market: String,
    symbol: String,
    side: String,
    lower: String,
    upper: String,
    quantity: String,
    parts: i64,
    distribution: String,
    variance: i64,
    post_only: bool,
    leverage: i64,
    contract: Option<String>,
    effect: String,
}
fn spec(v: &Value) -> Result<Spec> {
    let mut s: Spec = serde_json::from_value(v.clone()).map_err(|_| bad("请核对分批委托参数"))?;
    s.lower = fmt(fixed(&s.lower)?);
    s.upper = fmt(fixed(&s.upper)?);
    s.quantity = fmt(fixed(&s.quantity)?);
    Ok(s)
}
fn average(cash: i128, size: i64) -> Option<String> {
    (size > 0)
        .then(|| fmt_wide((cash * i128::from(SCALE) + i128::from(size / 2)) / i128::from(size)))
}
fn atom(x: i128) -> Result<i64> {
    ensure(
        (1..=i128::from(MAX_FIXED)).contains(&x),
        "分批委托总额超出上限",
    )?;
    Ok(x as i64)
}
impl Spec {
    fn venue(&self) -> &'static str {
        if self.market == "futures" {
            "perp"
        } else {
            "spot"
        }
    }
    fn wallet(&self) -> String {
        if self.market == "margin" {
            format!("margin:{}", self.symbol)
        } else {
            self.market.clone()
        }
    }
    fn intent(&self) -> &'static str {
        if self.contract.is_some() {
            "close"
        } else {
            "open"
        }
    }
    fn asset(&self) -> &str {
        if self.contract.is_some() || self.venue() == "spot" && self.side == "sell" {
            &self.symbol
        } else {
            "USDT"
        }
    }
    fn lots(&self, total: i64, seed: &str) -> Result<Vec<i64>> {
        let n = self.parts;
        ensure((2..=20).contains(&n), "分批委托支持 2 至 20 档")?;
        ensure(total >= n, "每档至少需要一个数量步长")?;
        ensure(
            if self.distribution == "random" {
                (1..=10).contains(&self.variance)
            } else {
                self.variance == 0
            },
            "随机偏差应为 1% 至 10%，其他分配方式请设为 0",
        )?;
        let triangle = n * (n + 1) / 2;
        let mut lots = match self.distribution.as_str() {
            "ascending" | "descending" => {
                ensure(
                    total >= triangle,
                    "严格递增或递减需要更多交易单位，请提高总量或减少档数",
                )?;
                let mut values = (1..=n).map(|i| total * i / triangle).collect::<Vec<_>>();
                let rest = total - values.iter().sum::<i64>();
                for value in values.iter_mut().rev().take(rest as usize) {
                    *value += 1
                }
                values
            }
            "flat" | "random" => (0..n)
                .map(|i| total / n + i64::from(i >= n - total % n))
                .collect(),
            _ => return Err(bad("请选择数量分配方式")),
        };
        if self.distribution == "descending" {
            lots.reverse()
        }
        if self.distribution == "random" {
            // Pair opposite cells. Each perturbation has an equal and opposite
            // counterpart; both sides stay within the variance after lot rounding.
            let span = (total / n) * self.variance / 100;
            ensure(span > 0, "随机分配需要更大的每档数量或偏差")?;
            for i in 0..lots.len() / 2 {
                let j = lots.len() - 1 - i;
                let hash = digest(format!("scaled-lots/{seed}/{i}").as_bytes());
                let h = u64::from_str_radix(&hash[..16], 16).map_err(|_| bad("随机分配失败"))?;
                let shift = (1 + ((h >> 1) % span as u64) as i64) * if h & 1 == 0 { 1 } else { -1 };
                lots[i] += shift;
                lots[j] -= shift;
            }
        }
        ensure(
            lots.iter().all(|n| *n > 0) && lots.iter().sum::<i64>() == total,
            "数量分配不符合交易步长",
        )?;
        Ok(lots)
    }
    fn layout(&self, seed: &str, rates: Rates) -> Result<Value> {
        ensure(
            matches!(self.market.as_str(), "spot" | "margin" | "futures")
                && BASES.contains(&self.symbol.as_str())
                && matches!(self.side.as_str(), "buy" | "sell"),
            "请选择市场、币种和买卖方向",
        )?;
        ensure(
            self.effect == margin_orders::NONE
                || self.market == "margin"
                    && matches!(
                        self.effect.as_str(),
                        "MARGIN_BUY" | "AUTO_REPAY" | "AUTO_BORROW_REPAY"
                    ),
            "逐仓借还方式无效",
        )?;
        ensure(
            if self.market == "futures" && self.contract.is_none() {
                [1, 2, 3, 5, 10].contains(&self.leverage)
            } else {
                self.leverage == 1
            },
            "杠杆倍数与委托类型不符",
        )?;
        if let Some(id) = &self.contract {
            ensure(
                self.market == "futures" && id.len() == 36 && uuid::Uuid::parse_str(id).is_ok(),
                "只减仓须指定合约仓位",
            )?
        }
        let (lo, hi, total) = (
            fixed(&self.lower)?,
            fixed(&self.upper)?,
            fixed(&self.quantity)?,
        );
        let step = trade::quantity_step(self.venue(), &self.symbol);
        trade::order_steps(self.venue(), &self.symbol, lo, total)?;
        let units = self.lots(total / step, seed)?;
        let gaps = self.parts - 1;
        ensure(
            hi % TICK == 0 && hi - lo >= gaps * TICK,
            "价格区间不足，请确保相邻档位相差至少 0.01 USDT",
        )?;
        let mut rows = Vec::new();
        let (mut cost, mut required) = (0i128, 0i128);
        for (i, lots) in units.into_iter().enumerate() {
            let n = i as i64;
            let p = lo + (((hi - lo) / TICK * n + gaps / 2) / gaps) * TICK;
            let qty = lots * step;
            let cash = notional(qty, p)?;
            ensure(
                cash > 0 && (self.contract.is_some() || cash >= 5 * SCALE),
                &format!("第 {} 档金额不足，开仓或现货每档至少 5 USDT", n + 1),
            )?;
            let reserve = if self.contract.is_some() {
                qty
            } else {
                trade::balance_size::Reserve {
                    venue: self.venue(),
                    side: &self.side,
                    symbol: &self.symbol,
                    leverage: self.leverage,
                    price: p,
                    fees: rates,
                }
                .amount(qty, cash)?
            };
            cost += i128::from(cash);
            required += i128::from(reserve);
            rows.push(json!({"level":n+1,"price":fmt(p),"quantity":fmt(qty),"notional":fmt(cash),"required":fmt(reserve)}));
        }
        Ok(
            json!({"rows":rows,"step":fmt(step),"total":fmt(atom(cost)?),"average":average(cost,total),"asset":self.asset(),"required":fmt(atom(required)?),"wallet":self.wallet(),"intent":self.intent()}),
        )
    }
    fn child(&self, row: &Value, room: i64) -> Value {
        let mut v = json!({"kind":"order","wallet":self.wallet(),"venue":self.venue(),"symbol":self.symbol,"side":self.side,
  "type":"limit","price":row["price"],"quantity":row["quantity"],"intent":self.intent(),"leverage":self.leverage,"selfTradePreventionMode":"EXPIRE_TAKER"});
        if self.post_only {
            if self.venue() == "perp" {
                v["timeInForce"] = json!("GTX")
            } else {
                v["type"] = json!("limit_maker")
            }
        }
        if let Some(id) = &self.contract {
            v["contract"] = json!(id)
        }
        if self.market == "margin" {
            v["sideEffectType"] = json!(self.effect);
            if margin_orders::borrowing(&self.effect) {
                v["maxBorrow"] = json!(fmt(room));
                v["autoRepayAtCancel"] = json!(true)
            }
        }
        v
    }
}

fn customer(u: &User) -> Result<()> {
    if u.role != "customer" {
        return Err(denied("分批委托仅限本人操作"));
    }
    u.active()
}
fn seal(a: &App, h: &HeaderMap, t: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("scaled-v1", a.environment(), auth::secret(h)?, t))
        .map_err(|_| bad("分批委托核验失败"))
}
async fn quote(c: &mut SqliteConnection, u: &User, s: &Spec, seed: &str) -> Result<(Value, Rates)> {
    customer(u)?;
    ensure(BASES.contains(&s.symbol.as_str()), "请选择交易对")?;
    let wallet = s.wallet();
    let fees = commissions::current(c, s.venue(), &s.symbol).await?;
    let layout = s.layout(seed, fees)?;
    let capacity = order_limits::batch(c, &u.id, &wallet, &s.symbol, s.parts).await?;
    if s.venue() == "spot" {
        crate::native_deposits::asset_available(c, &s.symbol).await?
    } else {
        ensure(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
            )
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?,
            "请等待市价全平结束",
        )?;
        if s.contract.is_none() {
            crate::cooling::allow(c, &u.id, "futures").await?
        }
    }
    let mark = if s.market == "spot" {
        None
    } else {
        let (p, ms) = trade::references::fresh_for_venue(c, s.venue(), &s.symbol).await?;
        let (l, h) = trade::order_price_band(p);
        ensure(
            fixed(&s.lower)? >= l && fixed(&s.upper)? <= h,
            "所有档位须在参考价上下 10% 内",
        )?;
        Some((p, ms))
    };
    let needed = number(&layout, "required")?;
    let (available, credit) = if let Some(cid) = &s.contract {
        let r = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open' AND symbol=?")
            .bind(cid)
            .bind(&s.symbol)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("指定仓位已结束或不存在"))?;
        ensure(
            r.get::<&str, _>(if s.side == "buy" { "seller" } else { "buyer" }) == u.id,
            "只可按平仓方向减少本人仓位",
        )?;
        ensure(
            !crate::position_risk::Terms::read(&r).triggered(mark.unwrap().0),
            "持仓正在风控处置",
        )?;
        (trade::closeable(c, cid, &u.id, r.get("quantity")).await?, 0)
    } else if s.market == "margin" {
        let p = mark.unwrap().0;
        margin::healthy(c, &u.id, &s.symbol, p, 120).await?;
        margin::order_funds(c, &u.id, margin::Market::get(&s.symbol)?, s.asset(), p).await?
    } else {
        (balance(c, &u.id, &wallet, s.asset()).await?.0, 0)
    };
    let borrow = (needed - available).max(0);
    if borrow > 0 {
        ensure(
            s.contract.is_none(),
            "总量超过当前可平数量，请核对其他平仓委托",
        )?;
        ensure(
            margin_orders::borrowing(&s.effect),
            &format!("可用余额不足，整批需要 {} {}", fmt(needed), s.asset()),
        )?;
        ensure(
            borrow <= credit,
            "所需借款超过当前可借额度，请核对逐仓风险率、借贷池和冷静期",
        )?;
    }
    let best: Option<i64> = sqlx::query_scalar(if s.side == "buy" {
        "SELECT MIN(price) FROM depth_levels WHERE venue=? AND symbol=? AND side='sell'"
    } else {
        "SELECT MAX(price) FROM depth_levels WHERE venue=? AND symbol=? AND side='buy'"
    })
    .bind(s.venue())
    .bind(&s.symbol)
    .fetch_one(&mut *c)
    .await?;
    let (lo, hi) = (fixed(&s.lower)?, fixed(&s.upper)?);
    let crosses = best.is_some_and(|p| if s.side == "buy" { p <= hi } else { p >= lo });
    ensure(!s.post_only || !crosses, "只挂单档位会立即成交，请调整区间")?;
    let context = json!({"layout":layout,"fees":fees.json(),"capacity":capacity,"available":fmt(available),"credit":fmt(credit),"borrow":fmt(borrow),
 "mark":mark.map(|v|fmt(v.0)),"observedMs":mark.map(|v|v.1),"best":best.map(fmt),"crosses":crosses});
    Ok((context, fees))
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    auth::rate(&a, format!("scaled-preview:{}", u.id), 60)?;
    let s = spec(&v)?;
    let key = id();
    let (snapshot, _) = quote(&mut c, &u, &s, &key).await?;
    let t = now_ms();
    ensure(
        snapshot["observedMs"]
            .as_i64()
            .is_none_or(|ms| (0..=90_000).contains(&t.saturating_sub(ms))),
        "行情已过期，请刷新后再核对",
    )?;
    let terms = json!({"id":key,"owner":u.id,"spec":s,"snapshot":snapshot,"previewMs":t,"expiresMs":t+60000});
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
    Ok(Json(json!({"terms":terms,"stamp":stamp,"serverMs":t})))
}
fn ack(
    key: &str,
    owner: &str,
    market: &str,
    symbol: &str,
    op: &str,
    count: i64,
    quantity: i64,
    t: i64,
) -> Value {
    json!({"id":key,"owner":owner,"market":market,"symbol":symbol,"kind":op,"count":count,"quantity":fmt(quantity),"atMs":t})
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    let t = &v["terms"];
    let stamp = hex::decode(text(v, "stamp", 64)?).unwrap_or_default();
    ensure(
        *v == json!({"kind":KIND,"terms":t,"stamp":v["stamp"]})
            && t["owner"] == u.id
            && hmac::verify(&a.market_cursor_key, &seal(a, h, t)?, &stamp).is_ok(),
        "请在原设备核对分批委托预览",
    )?;
    let key = text(t, "id", 36)?;
    let s = spec(&t["spec"])?;
    let snap = &t["snapshot"];
    let (live, fees) = quote(c, u, &s, key).await?;
    ensure(
        snap["layout"] == live["layout"]
            && snap["fees"] == live["fees"]
            && snap["capacity"]["rule"] == live["capacity"]["rule"],
        "档位、费率或委托限额已变化，请重新核对",
    )?;
    let mut room = nonnegative_fixed(text(snap, "borrow", 36)?)?;
    ensure(
        nonnegative_fixed(text(&live, "borrow", 36)?)? <= room,
        "所需借款增加，请重新核对",
    )?;
    let at = now_ms();
    ensure(
        t["previewMs"]
            .as_i64()
            .is_some_and(|ms| (0..60000).contains(&(at - ms))),
        "分批委托预览已过期",
    )?;
    let total = fixed(&s.quantity)?;
    sqlx::query("INSERT INTO scaled_orders(id,uid,symbol,wallet,side,quantity,parts,nonce,request,created_ms) VALUES(?,?,?,?,?,?,?,?,?,?)")
 .bind(key).bind(&u.id).bind(&s.symbol).bind(s.wallet()).bind(&s.side).bind(total).bind(s.parts).bind(nonce).bind(v.to_string()).bind(at).execute(&mut *c).await?;
    // Place least aggressive orders first to preserve executable depth for
    // tighter limits. All changes, including loans and STP, share this transaction.
    for index in 0..s.parts {
        let level = if s.side == "buy" {
            index + 1
        } else {
            s.parts - index
        };
        let row = &snap["layout"]["rows"][(level - 1) as usize];
        let body = s.child(row, room);
        let admission = order_limits::Admission::prepare(c, u, &body, "order")
            .await?
            .ok_or_else(|| bad("分档委托名额不可用"))?;
        let mut r = Box::pin(trade::submit_with_fees(
            a,
            c,
            u,
            &body,
            trade::Placement::New,
            Some(fees),
        ))
        .await?;
        admission.finish(c, &mut r).await?;
        let oid = text(&r, "id", 36)?;
        let borrowed = if margin_orders::borrowing(&s.effect) {
            sqlx::query_scalar("SELECT COALESCE(SUM(amount),0) FROM margin_loan_events WHERE order_id=? AND action='borrow'").bind(oid).fetch_one(&mut *c).await?
        } else {
            0i64
        };
        ensure((0..=room).contains(&borrowed), "整批借款超出已确认上限")?;
        room -= borrowed;
        sqlx::query(
            "INSERT INTO scaled_legs(batch,level,child,borrowed,capacity) VALUES(?,?,?,?,?)",
        )
        .bind(key)
        .bind(level)
        .bind(oid)
        .bind(borrowed)
        .bind(r["orderCapacity"].to_string())
        .execute(&mut *c)
        .await?;
    }
    audit(c, &u.id, KIND, key, "create").await?;
    Ok(ack(
        key, &u.id, &s.market, &s.symbol, KIND, s.parts, total, at,
    ))
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    ensure(u.role == "customer", "仅顾客本人可撤销")?;
    let key = text(v, "id", 36)?;
    ensure(
        *v == json!({"kind":CANCEL,"id":key}),
        "请核对要撤销的分批委托",
    )?;
    let row =
        sqlx::query("SELECT symbol,wallet,created_ms FROM scaled_orders WHERE id=? AND uid=?")
            .bind(key)
            .bind(&u.id)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("没有对应的分批委托"))?;
    let open=sqlx::query_as::<_,(String,i64)>("SELECT l.child,o.remaining FROM scaled_legs l JOIN orders o ON o.id=l.child WHERE batch=? AND state='open' ORDER BY level")
  .bind(key).fetch_all(&mut *c).await?;
    ensure(!open.is_empty(), "本批没有剩余挂单")?;
    let mut qty = 0;
    let mut children = Vec::new();
    for (child, left) in &open {
        trade::cancel(c, &u.id, child).await?;
        qty += left;
        children.push(json!({"id":child,"remaining":fmt(*left)}));
    }
    let n = open.len() as i64;
    let at = now_ms().max(row.get("created_ms"));
    sqlx::query("INSERT INTO scaled_cancellations(batch,uid,nonce,count,quantity,children,created_ms) VALUES(?,?,?,?,?,?,?)")
 .bind(key).bind(&u.id).bind(nonce).bind(n).bind(qty).bind(json!(children).to_string()).bind(at).execute(&mut *c).await?;
    audit(c, &u.id, CANCEL, key, "cancel").await?;
    Ok(ack(
        key,
        &u.id,
        market(row.get("wallet")),
        row.get("symbol"),
        CANCEL,
        n,
        qty,
        at,
    ))
}
fn market(w: &str) -> &str {
    if w.starts_with("margin:") {
        "margin"
    } else {
        w
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn input() -> Spec {
        spec(&json!({"market":"spot","symbol":"ETH","side":"buy","quantity":"0.0301","lower":"1800.01","upper":"1999.98","parts":4,"leverage":1,"postOnly":false,"effect":"NO_SIDE_EFFECT","distribution":"flat","variance":0})).unwrap()
    }
    #[test]
    fn discrete_sizes_cover_all_counts_weights_and_residuals() {
        let mut s = input();
        for n in 2..=20 {
            s.parts = n;
            let triangle = n * (n + 1) / 2;
            for total in triangle..(3 * triangle + 1) {
                for dist in ["ascending", "descending", "flat"] {
                    s.distribution = dist.into();
                    let v = s.lots(total, "seed").unwrap();
                    assert_eq!(v.iter().sum::<i64>(), total);
                    assert!(v.windows(2).all(|p| match dist {
                        "ascending" => p[0] < p[1],
                        "descending" => p[0] > p[1],
                        _ => p[0].abs_diff(p[1]) <= 1,
                    }));
                }
            }
        }
    }
    #[test]
    fn reproducible_paired_variance_and_both_endpoints() {
        let mut s = input();
        s.distribution = "random".into();
        s.variance = 7;
        let layout = s.layout("sequence", Rates::default()).unwrap();
        assert_eq!(s.layout("sequence", Rates::default()).unwrap(), layout);
        assert_eq!(layout["rows"][0]["price"], s.lower);
        assert_eq!(layout["rows"][3]["price"], s.upper);
        for n in 2..=20 {
            s.parts = n;
            for variance in 1..=10 {
                s.variance = variance;
                let total = 501 * n - 1;
                let lots = s.lots(total, "sequence").unwrap();
                assert_eq!(lots.iter().sum::<i64>(), total);
                for (i, qty) in lots.iter().enumerate() {
                    assert!((qty - if i == 0 { 500 } else { 501 }).abs() <= variance * 5);
                }
            }
        }
    }
    #[test]
    fn every_contract_slice_carries_its_own_fee_reserve() {
        let mut s = input();
        s.market = "futures".into();
        s.leverage = 5;
        let rates = Rates {
            revision: 19,
            maker: 500,
            taker: 1000,
        };
        let layout = s.layout("test", rates).unwrap();
        let total: i64 = layout["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let (q, p) = (number(r, "quantity").unwrap(), number(r, "price").unwrap());
                let notional = notional(q, p).unwrap();
                (notional + 4) / 5 + rates.buffer("ETH", q, p).unwrap()
            })
            .sum();
        assert_eq!(fmt(total), layout["required"]);
    }
}
