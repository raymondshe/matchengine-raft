//! Spot grids reuse the native spot matching engine and the same collateral,
//! commission and settlement records as individual customer orders.
use crate::{auth, core::*, order_limits::Admission, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use num_bigint::BigUint;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};
use trade::commissions::{self, Rates};

mod engine;
mod evidence;
mod history;
pub use engine::{restrict, stop, worker};
pub use evidence::{install, ledger};
pub use history::{card, events, list, resolve};

const KIND: &str = "spot_grid";
const TICK: i64 = 1_000_000;
type Reply = Result<Json<Value>>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Spec {
    symbol: String,
    spacing: String,
    lower: String,
    upper: String,
    quantity: String,
    grids: i64,
    rounds: i64,
    seconds: i64,
    stop: Option<String>,
    take: Option<String>,
}
fn parse(v: &Value) -> Result<Spec> {
    serde_json::from_value(v.clone()).map_err(|_| bad("请检查网格区间、数量和期限"))
}
fn atom(n: i128) -> Result<i64> {
    ensure(
        n >= 0 && n <= i128::from(MAX_FIXED),
        "网格金额或数量超出上限",
    )?;
    Ok(n as i64)
}
fn price(x: &str) -> Result<i64> {
    let n = fixed(x)?;
    ensure(n % TICK == 0, "网格价格须符合 0.01 USDT 档位")?;
    Ok(n)
}
fn ladder(low: i64, high: i64, grids: i64, geometric: bool) -> Result<Vec<i64>> {
    ensure(
        (2..=32).contains(&grids) && low >= TICK && high <= MAX_FIXED && high - low >= TICK * grids,
        "请选择 2 至 32 格，并留出足够的价格档位",
    )?;
    let (l, h) = (low / TICK, high / TICK);
    let mut points = vec![low];
    for i in 1..grids {
        // Prices are in ticks. Taking the integer nth root of the exact product
        // rounds once, with no binary floating point and no accumulated drift.
        let v = if geometric {
            let t = BigUint::from(l as u64).pow((grids - i) as u32)
                * BigUint::from(h as u64).pow(i as u32);
            i64::try_from(t.nth_root(grids as u32)).map_err(|_| bad("等比档位超出范围"))?
        } else {
            l + (h - l) * i / grids
        };
        ensure(
            v * TICK > *points.last().unwrap(),
            "等比取整后存在重复价格，请扩大区间或减少格数",
        )?;
        points.push(v * TICK);
    }
    points.push(high);
    Ok(points)
}

impl Spec {
    fn guards(&self) -> Result<(Option<i64>, Option<i64>)> {
        Ok((
            self.stop.as_deref().map(price).transpose()?,
            self.take.as_deref().map(price).transpose()?,
        ))
    }
    fn layout(&self, mark: i64, rates: Rates, lab: bool) -> Result<Value> {
        let (lo, hi, q) = (
            price(&self.lower)?,
            price(&self.upper)?,
            fixed(&self.quantity)?,
        );
        ensure(
            BASES.contains(&self.symbol.as_str())
                && matches!(self.spacing.as_str(), "arithmetic" | "geometric"),
            "网格币种或间距无效",
        )?;
        ensure(
            (1..=100).contains(&self.rounds)
                && ((300..=2592000).contains(&self.seconds) || (lab && self.seconds == 30)),
            "每格可成交 1 至 100 轮，期限 5 分钟至 30 天",
        )?;
        let (down, up) = self.guards()?;
        ensure(
            down.is_none_or(|v| v < lo.min(mark)) && up.is_none_or(|v| v > hi.max(mark)),
            "下界停止价须低于区间和现价，上界停止价须高于区间和现价",
        )?;
        trade::order_steps("spot", &self.symbol, lo, q)?;
        let levels = ladder(lo, hi, self.grids, self.spacing == "geometric")?;
        let pivot = levels
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| (**v - mark).abs())
            .unwrap()
            .0;
        let step = trade::quantity_step("spot", &self.symbol);
        let ppm = i128::from(rates.maker.max(rates.taker));
        let den = i128::from(commissions::DEN);
        ensure((0..den).contains(&ppm), "当前费率不适合创建网格")?;
        // Fund the next sell from this buy after the maximum undiscounted fee.
        let units = i128::from(q / step);
        let buy = atom((units * den + den - ppm - 1) / (den - ppm) * i128::from(step))?;
        let mut quote = 0i128;
        let mut base = 0i128;
        let mut cells = Vec::new();
        for (i, ab) in levels.windows(2).enumerate() {
            let (cost, proceeds) = (notional(buy, ab[0])?, notional(q, ab[1])?);
            ensure(
                cost <= MAX_FIXED && proceeds <= MAX_FIXED,
                "单格成交额超出上限",
            )?;
            ensure(
                cost >= 5 * SCALE && proceeds >= 5 * SCALE,
                "每笔网格委托至少 5 USDT，请提高每格数量",
            )?;
            let net = proceeds - (i128::from(proceeds) * ppm / den) as i64 - cost;
            ensure(
                net > 0,
                "扣除最高费率及数量取整后，卖出金额不足以买回，请扩大间距或增加每格数量",
            )?;
            if i < pivot {
                quote += i128::from(cost)
            } else {
                base += i128::from(q)
            }
            cells.push(json!({"cell":i+1,"bid":fmt(ab[0]),"ask":fmt(ab[1]),"first":if i<pivot{"buy"}else{"sell"},"spread":fmt(net)}));
        }
        Ok(
            json!({"cells":cells,"step":fmt(step),"pivot":pivot,"buyQty":fmt(buy),"sellQty":fmt(q),"base":fmt(atom(base)?),"quote":fmt(atom(quote)?)}),
        )
    }
}
fn seal(a: &App, h: &HeaderMap, terms: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("spot-grid-v1", a.environment(), auth::secret(h)?, terms))
        .map_err(|_| bad("网格核验失败"))
}
fn customer(u: &User) -> Result<()> {
    if u.role != "customer" {
        return Err(denied("仅限顾客本人管理现货网格"));
    }
    u.active()
}
fn read_rates(v: &Value) -> Result<Rates> {
    let rates = Rates {
        revision: text(v, "revision", 24)?
            .parse()
            .map_err(|_| bad("网格费率版本异常"))?,
        maker: v["makerPpm"].as_i64().ok_or_else(|| bad("挂单费率缺失"))?,
        taker: v["takerPpm"].as_i64().ok_or_else(|| bad("吃单费率缺失"))?,
    };
    ensure(
        rates.revision >= 0 && rates.json() == *v && rates.maker >= 0 && rates.taker >= 0,
        "网格费率异常",
    )?;
    Ok(rates)
}
async fn quote(
    c: &mut SqliteConnection,
    u: &User,
    s: &Spec,
    lab: bool,
) -> Result<(Value, Rates, i64, i64)> {
    ensure(BASES.contains(&s.symbol.as_str()), "请选择交易对")?;
    crate::native_deposits::asset_available(c, &s.symbol).await?;
    ensure(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM spot_grids WHERE uid=? AND symbol=? AND state='active')",
        )
        .bind(&u.id)
        .bind(&s.symbol)
        .fetch_one(&mut *c)
        .await?,
        "该交易对已有运行中的网格，请先结束原计划",
    )?;
    let (mark, at) = trade::references::fresh_spot(c, &s.symbol).await?;
    let fees = commissions::current(c, "spot", &s.symbol).await?;
    let layout = s.layout(mark, fees, lab)?;
    for (asset, key) in [("USDT", "quote"), (s.symbol.as_str(), "base")] {
        let required = decimal_atoms(text(&layout, key, 40)?)?;
        if required > 0 && balance(c, &u.id, "spot", asset).await?.0 < required {
            return Err(bad(&format!(
                "现货可用 {asset} 不足，首批挂单需要 {} {asset}",
                fmt(required)
            )));
        }
    }
    Ok((layout, fees, mark, at))
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("grid-preview:{}", u.id), 60)?;
    let mut s = parse(&v)?;
    s.lower = fmt(price(&s.lower)?);
    s.upper = fmt(price(&s.upper)?);
    s.quantity = fmt(fixed(&s.quantity)?);
    let (down, up) = s.guards()?;
    s.stop = down.map(fmt);
    s.take = up.map(fmt);
    let (layout, fees, mark, observed) = quote(&mut tx, &u, &s, a.sandbox).await?;
    let at = now_ms();
    ensure(
        (0..=90_000).contains(&(at - observed)),
        "预览期间行情已过期，请刷新参考价",
    )?;
    let terms = json!({"id":id(),"owner":u.id,"spec":s,"layout":layout,"mark":fmt(mark),"observedMs":observed,"fees":fees.json(),"previewMs":at,"expiresMs":at+60000});
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
    Ok(Json(json!({"terms":terms,"stamp":stamp,"serverMs":at})))
}
fn receipt(id: &str, owner: &str, symbol: &str, action: &str, n: i64, at: i64) -> Value {
    json!({"id":id,"owner":owner,"symbol":symbol,"kind":KIND,"action":action,"count":n,"atMs":at})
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
    ensure(
        *v == json!({"kind":KIND,"terms":t,"stamp":v["stamp"]}),
        "请按原网格预览确认",
    )?;
    let stamp = hex::decode(text(v, "stamp", 64)?).unwrap_or_default();
    ensure(
        t["owner"] == u.id && hmac::verify(&a.market_cursor_key, &seal(a, h, t)?, &stamp).is_ok(),
        "请在原设备核对网格计划",
    )?;
    let id = text(t, "id", 36)?;
    let s = parse(&t["spec"])?;
    let (layout, fees, _, _) = quote(c, u, &s, a.sandbox).await?;
    ensure(
        t["fees"] == fees.json() && t["layout"] == layout,
        "首批委托方向或费率已变化，请重新预览",
    )?;
    let at = now_ms();
    ensure(
        t["previewMs"]
            .as_i64()
            .is_some_and(|n| (0..60000).contains(&(at - n))),
        "网格预览已过期",
    )?;
    let (down, up) = s.guards()?;
    sqlx::query("INSERT INTO spot_grids(id,uid,symbol,quantity,nonce,request,created_ms,expires_ms,floors,rounds,down,up) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
 .bind(id).bind(&u.id).bind(&s.symbol).bind(fixed(&s.quantity)?).bind(nonce).bind(v.to_string()).bind(at).bind(at+s.seconds*1000).bind(s.grids).bind(s.rounds).bind(down).bind(up).execute(&mut *c).await?;
    for cell in 1..=s.grids {
        engine::place(a, c, u, t, cell, 1, at).await?;
    }
    audit(c, &u.id, KIND, id, "create").await?;
    Ok(receipt(id, &u.id, &s.symbol, "create", s.grids, at))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_geometric_roots_and_minimum_and_maximum_ticks() {
        let prices = ladder(1000 * SCALE, 16000 * SCALE, 4, true).unwrap();
        assert_eq!(
            prices,
            vec![
                1000 * SCALE,
                2000 * SCALE,
                4000 * SCALE,
                8000 * SCALE,
                16000 * SCALE
            ]
        );
        assert_eq!(
            ladder(1000 * SCALE, 2000 * SCALE, 2, true).unwrap()[1],
            141421 * TICK
        );
        assert!(ladder(TICK, 33 * TICK, 32, true).is_err());
        assert_eq!(
            ladder(MAX_FIXED - 32 * TICK, MAX_FIXED, 32, false)
                .unwrap()
                .len(),
            33
        );
        for n in 2..=32 {
            let p = ladder(100 * SCALE, MAX_FIXED, n, true).unwrap();
            assert!(p.windows(2).all(|ab| ab[0] < ab[1]));
        }
    }
    #[test]
    fn both_assets_rounding_and_fee_floor() {
        let s=parse(&json!({"lower":"1800","upper":"2200","symbol":"ETH","grids":4,"seconds":3600,"quantity":"0.01","rounds":2,"spacing":"arithmetic"})).unwrap();
        for fee in [0, 1, 100, 999, 1000, 1250, 10000] {
            let r = Rates {
                revision: 1,
                maker: fee,
                taker: 0,
            };
            let result = s.layout(2050 * SCALE, r, false).unwrap();
            let qty = number(&result, "buyQty").unwrap();
            assert_eq!(result["pivot"], 2);
            assert!(qty - qty * fee / commissions::DEN >= 1_000_000);
            assert!(
                result["cells"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| number(row, "spread").unwrap() > 0)
            );
        }
        assert!(
            s.layout(
                2000 * SCALE,
                Rates {
                    revision: 1,
                    maker: 1_000_000,
                    taker: 0
                },
                true
            )
            .is_err()
        );
    }
    #[test]
    fn grid_initial_maker_followed_by_alternating_gtc() {
        let s=parse(&json!({"lower":"1900","upper":"2100","symbol":"ETH","grids":2,"seconds":30,"quantity":"0.01","rounds":100,"spacing":"arithmetic"})).unwrap();
        assert!(s.layout(2000 * SCALE, Rates::default(), false).is_err());
        let t = json!({"spec":s,"layout":s.layout(2000*SCALE,Rates::default(),true).unwrap()});
        for turn in 1..=200 {
            let bid = engine::leg(&t, 1, turn).unwrap();
            let ask = engine::leg(&t, 2, turn).unwrap();
            assert_eq!(bid["type"], if turn == 1 { "limit_maker" } else { "limit" });
            assert_ne!(bid["side"], ask["side"]);
            assert_eq!(bid["price"], if turn % 2 == 1 { "1900" } else { "2000" });
            assert_eq!(ask["price"], if turn % 2 == 1 { "2100" } else { "2000" });
        }
    }
}
