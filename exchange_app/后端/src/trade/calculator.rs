//! Read-only, single-fill perpetual calculator. All prices and amounts are in
//! ledger atoms. A simulated opening has no known opposing collateral yet.
pub(crate) mod triggers;
use super::{
    OPEN_MINIMUM, PERP_LEVERAGES, PRICE_TICK,
    balance_size::Reserve,
    closeable,
    commissions::{self, DEN, Rates},
    fresh_mark, order_price_band, order_steps, pnl_atoms, quantity_step, stored_mark,
};
use crate::{auth, cooling, core::*, position_margin, position_risk::Terms};
use axum::{Json, extract::State, http::HeaderMap};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Request {
    symbol: String,
    contract: Option<String>,
    side: Option<String>,
    entry: Option<String>,
    leverage: Option<i64>,
    open_role: Option<String>,
    exit_role: String,
    size_mode: String,
    size: Option<String>,
    target_mode: String,
    target: String,
    trigger_leg: Option<String>,
    trigger_source: Option<String>,
}

fn rate(rates: Rates, role: &str) -> Result<i64> {
    match role {
        "maker" => Ok(rates.maker),
        "taker" => Ok(rates.taker),
        _ => Err(bad("请选择挂单或吃单费率")),
    }
}
fn amount(raw: Option<&str>) -> Result<i64> {
    fixed(
        raw.filter(|s| s.len() <= 24)
            .ok_or_else(|| bad("请核对试算金额"))?,
    )
}
fn fee(cash: i64, ppm: i64) -> i64 {
    (i128::from(cash) * i128::from(ppm) / i128::from(DEN)) as i64
}
fn roi(pnl: i128, margin: i64) -> Option<String> {
    (margin > 0).then(|| fmt_wide(pnl * 100 * i128::from(SCALE) / i128::from(margin)))
}
fn triggers(t: Terms, long: bool) -> (Option<String>, Option<String>) {
    let bounds = t.bounds();
    let warning = t.warning_bounds();
    if long {
        (bounds.0.map(fmt), warning.0.map(fmt))
    } else {
        (bounds.1.map(fmt), warning.1.map(fmt))
    }
}
fn at_risk(t: Terms, long: bool, price: i64) -> bool {
    let v = t.at(price);
    (if long { v.long_equity } else { v.short_equity }) <= v.maintenance
}

struct Model {
    risk: Terms,
    long: bool,
    qty: i64,
    leverage: Option<i64>,
    own: i64,
    other: Option<i64>,
    paid_open: i64,
    exit_ppm: i64,
    free: i64,
    hold: i64,
    closeable: Option<i64>,
}
struct ValueAt {
    raw: i128,
    gross: i128,
    due: i64,
    paid: i64,
    net: i128,
}

impl Model {
    async fn position(
        c: &mut SqliteConnection,
        owner: &str,
        id: &str,
        r: &Request,
        rates: Rates,
        free: i64,
    ) -> Result<Self> {
        ensure(
            !id.is_empty()
                && id.len() <= 64
                && r.entry.is_none()
                && r.side.is_none()
                && r.leverage.is_none()
                && r.open_role.is_none(),
            "已有仓位使用实际开仓参数",
        )?;
        let row = position_margin::open_lot(c, id).await?;
        let long = row.get::<&str, _>("buyer") == owner;
        ensure(
            (long || row.get::<&str, _>("seller") == owner)
                && row.get::<&str, _>("symbol") == r.symbol,
            "仓位已结束或不可访问",
        )?;
        let t = Terms::read(&row);
        let available = closeable(c, id, owner, t.quantity).await?;
        let qty = match r.size_mode.as_str() {
            "available" if r.size.is_none() => available,
            "quantity" => amount(r.size.as_deref())?,
            _ => return Err(bad("已有仓位请选择可平数量")),
        };
        ensure(qty > 0 && qty <= available, "数量超过当前可平仓位")?;
        order_steps("perp", &r.symbol, PRICE_TICK, qty)?;
        let (l, s, _) = t.close_amounts(qty, t.entry)?;
        let (own, other) = if long { (l, s) } else { (s, l) };
        let leverage = row.get(if long {
            "long_leverage"
        } else {
            "short_leverage"
        });
        Ok(Self {
            risk: t,
            long,
            qty,
            leverage,
            own,
            other: Some(other),
            paid_open: 0,
            exit_ppm: rate(rates, &r.exit_role)?,
            free,
            hold: 0,
            closeable: Some(available),
        })
    }
    fn opening(r: &Request, rates: Rates, free: i64) -> Result<Self> {
        let long = match r.side.as_deref() {
            Some("long") => true,
            Some("short") => false,
            _ => return Err(bad("请选择开仓方向")),
        };
        let entry = amount(r.entry.as_deref())?;
        order_steps("perp", &r.symbol, entry, quantity_step("perp", &r.symbol))?;
        let lev = r
            .leverage
            .filter(|n| PERP_LEVERAGES.contains(n))
            .ok_or_else(|| bad("不支持的杠杆倍数"))?;
        let reserve = reserve(&r.symbol, long, entry, lev, rates);
        let qty = match r.size_mode.as_str() {
            "quantity" => amount(r.size.as_deref())?,
            "budget" => reserve.lots(amount(r.size.as_deref())?, false),
            "available" if r.size.is_none() => reserve.lots(free, false),
            _ => return Err(bad("请选择开仓数量或保证金预算")),
        };
        order_steps("perp", &r.symbol, entry, qty)?;
        let cash = notional(qty, entry)?;
        ensure(
            cash >= OPEN_MINIMUM,
            "开仓名义金额不足 5 USDT，请调整数量或预算",
        )?;
        let hold = reserve.amount(qty, cash)?;
        let own = hold - rates.buffer(&r.symbol, qty, entry)?;
        let t = Terms {
            quantity: qty,
            entry,
            long_margin: own,
            short_margin: own,
        };
        Ok(Self {
            risk: t,
            long,
            qty,
            leverage: Some(lev),
            own,
            other: None,
            paid_open: fee(cash, rate(rates, r.open_role.as_deref().unwrap_or(""))?),
            exit_ppm: rate(rates, &r.exit_role)?,
            free,
            hold,
            closeable: None,
        })
    }
    fn value(&self, exit: i64) -> Result<ValueAt> {
        let sign = if self.long { 1 } else { -1 };
        let raw = sign * pnl_atoms(self.qty, exit - self.risk.entry);
        let gross = match self.other {
            Some(_) => sign * i128::from(self.risk.close_amounts(self.qty, exit)?.2),
            None => raw,
        };
        let due = fee(notional(self.qty, exit)?, self.exit_ppm);
        // When closing an actual lot, the trading engine can collect at most the
        // available balance after releasing margin and posting the realized PnL.
        let paid = if self.other.is_some() {
            i128::from(due).min(i128::from(self.free) + i128::from(self.own) + gross) as i64
        } else {
            due
        };
        Ok(ValueAt {
            raw,
            gross,
            due,
            paid,
            net: gross - i128::from(paid) - i128::from(self.paid_open),
        })
    }
    fn target(&self, mode: &str, input: &str) -> Result<(Option<i128>, Option<i64>)> {
        ensure(input.len() <= 24, "目标超出范围")?;
        if mode == "price" {
            let price = fixed(input)?;
            ensure(price % PRICE_TICK == 0, "平仓价格步长为 0.01 USDT")?;
            return Ok((None, Some(price)));
        }
        let (s, sign) = input.strip_prefix('-').map_or((input, 1i128), |v| (v, -1));
        let n = i128::from(nonnegative_fixed(s)?) * sign;
        let goal = match mode {
            "net" => n,
            "roi" => {
                ensure(self.own > 0, "分配保证金为零，不能按收益率反推")?;
                // Ceiling division also for negative percentages. The chosen tick
                // must achieve at least the requested net return.
                -(-n * i128::from(self.own)).div_euclid(100 * i128::from(SCALE))
            }
            _ => return Err(bad("请选择目标价格、净盈亏或收益率")),
        };
        Ok((Some(goal), self.solve(goal)?))
    }

    // Find the first qualifying price in the profitable direction. Keep loss
    // targets within own collateral. Contract amounts change by whole atoms
    // per price tick. A long's net can decrease *after* hitting the opposing
    // margin cap, so compare the two ticks straddling that cap before searching.
    fn solve(&self, goal: i128) -> Result<Option<i64>> {
        let step = i128::from(notional(self.qty, PRICE_TICK)?);
        ensure(step > 0, "数量不足报价精度")?;
        let basis = i128::from(self.qty) * i128::from(self.risk.entry) / i128::from(SCALE);
        let mut lo = 1i64;
        let mut hi = (i128::from(i64::MAX) / step).min(i128::from(MAX_FIXED / PRICE_TICK)) as i64;
        let net = |i: i64| self.value(i * PRICE_TICK).map(|v| v.net);
        if self.long {
            lo = ((basis - i128::from(self.own) + step - 1) / step).max(1) as i64;
            if let Some(other) = self.other {
                let last = ((basis + i128::from(other)) / step).min(i128::from(hi)) as i64;
                if last < hi && last >= lo {
                    hi = if net(last + 1)? > net(last)? {
                        last + 1
                    } else {
                        last
                    };
                }
            }
        } else {
            hi = ((basis + i128::from(self.own)) / step).min(i128::from(hi)) as i64;
        }
        if lo > hi
            || goal < net(if self.long { lo } else { hi })?
            || goal > net(if self.long { hi } else { lo })?
        {
            return Ok(None);
        }
        while lo < hi {
            if self.long {
                let mid = lo + (hi - lo) / 2;
                if net(mid)? >= goal {
                    hi = mid
                } else {
                    lo = mid + 1
                }
            } else {
                let mid = lo + (hi - lo + 1) / 2;
                if net(mid)? >= goal {
                    lo = mid
                } else {
                    hi = mid - 1
                }
            }
        }
        Ok(Some(lo * PRICE_TICK))
    }
}
fn reserve(symbol: &str, long: bool, price: i64, leverage: i64, fees: Rates) -> Reserve<'_> {
    Reserve {
        venue: "perp",
        side: if long { "buy" } else { "sell" },
        symbol,
        price,
        leverage,
        fees,
    }
}
fn comparison(m: &Model, symbol: &str, rates: Rates, net: i128) -> Result<Vec<Value>> {
    if m.other.is_some() {
        return Ok(Vec::new());
    }
    let entry = m.risk.entry;
    let cash = notional(m.qty, entry)?;
    let buffer = rates.buffer(symbol, m.qty, entry)?;
    PERP_LEVERAGES
        .iter()
        .map(|&lev| {
            let calc = reserve(symbol, m.long, entry, lev, rates);
            let hold = calc.amount(m.qty, cash)?;
            let own = hold - buffer;
            let t = Terms {
                quantity: m.qty,
                entry,
                long_margin: own,
                short_margin: own,
            };
            let q = calc.lots(m.free, false);
            let max = if notional(q, entry)? >= OPEN_MINIMUM {
                q
            } else {
                0
            };
            Ok(
                json!({"leverage":lev,"margin":fmt(own),"hold":fmt(hold),"maxQuantity":fmt(max),
           "liquidation":triggers(t,m.long).0,"roi":roi(net,own)}),
            )
        })
        .collect()
}
pub async fn preview(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "仅顾客可试算本人的合约")?;
    auth::rate(&a, format!("perp-calc:{}", u.id), 90)?;
    let r: Request = serde_json::from_value(v.clone()).map_err(|_| bad("请核对试算参数"))?;
    ensure(BASES.contains(&r.symbol.as_str()), "合约交易对无效")?;
    let free = balance(&mut tx, &u.id, "futures", "USDT").await?.0;
    let rates = commissions::current(&mut tx, "perp", &r.symbol).await?;
    let m = if let Some(id) = &r.contract {
        Model::position(&mut tx, &u.id, id, &r, rates, free).await?
    } else {
        Model::opening(&r, rates, free)?
    };
    let sample = stored_mark(&mut tx, &r.symbol).await?;
    let paused = m.other.is_none() && cooling::paused(&mut tx, &u.id, "futures").await?;
    let waiting = super::clearing::admission(&mut tx, &r.symbol)
        .await?
        .is_some();
    let at = now_ms();
    let fresh = sample
        .filter(|(price, time)| *price > 0 && fresh_mark(*time))
        .map(|x| x.0);
    let band = fresh.map(order_price_band);
    let estimate = if v.get("triggerLeg").is_some() || v.get("triggerSource").is_some() {
        u.active()?;
        let price = fresh.ok_or_else(|| bad("标记价尚未更新，请稍后再试"))?;
        ensure(
            !waiting && !m.risk.triggered(price),
            "当前仓位正在处理结算或已触及维持保证金线",
        )?;
        let reference = match r.trigger_source.as_deref() {
            Some("mark") => price,
            Some("contract") => {
                crate::position_exits::last_trade(&mut tx, &r.symbol)
                    .await?
                    .ok_or_else(|| bad("暂无本站合约成交价"))?
                    .0
            }
            _ => return Err(bad("请选择触发依据")),
        };
        Some(triggers::preview(
            &a, &h, &u.id, &r, &m, rates, at, reference,
        )?)
    } else {
        None
    };
    drop(tx);
    let (goal, exit) = m.target(&r.target_mode, &r.target)?;
    let exit = exit.ok_or_else(|| bad("该目标超出可试算范围，请核对保证金、价格范围和手续费"))?;
    let result = m.value(exit)?;
    let (trigger, warning) = triggers(m.risk, m.long);
    let paired = m.other.and_then(|_| triggers(m.risk, !m.long).0);
    let entry = m.risk.entry;
    let margin = m.own;
    let actual = m.other.is_some();
    let order_price = if actual { exit } else { entry };
    let reason = if u.frozen || u.banned {
        Some("账户交易受限")
    } else if paused {
        Some("开仓冷静期内仅供试算")
    } else if fresh.is_none() {
        Some("标记价尚未更新，仅供试算")
    } else if waiting {
        Some("正在处理合约结算，请稍后重新试算")
    } else if band.is_some_and(|(l, h)| !(l..=h).contains(&order_price)) {
        Some("委托价格超出当前标记价上下 10%")
    } else if fresh.is_some_and(|p| {
        if actual {
            m.risk.triggered(p)
        } else {
            at_risk(m.risk, m.long, p)
        }
    }) {
        Some("按当前标记价已触及维持保证金线")
    } else if m.hold > free {
        Some("合约账户可用 USDT 不足")
    } else {
        None
    };
    let mark = sample.map(|(p, t)| json!({"price":fmt(p),"atMs":t,"fresh":fresh.is_some()}));
    let rows = comparison(&m, &r.symbol, rates, result.net)?;
    let mark_risk = if let Some(p) = fresh {
        let val = m.risk.at(p);
        let equity = if m.long {
            val.long_equity
        } else {
            val.short_equity
        };
        Some(json!({"equity":fmt_wide(equity),"maintenance":fmt_wide(val.maintenance)}))
    } else {
        None
    };
    let draft = reason.is_none().then(|| {
        json!({
            "intent":if actual{"close"}else{"open"},"contract":r.contract,
            "side":if m.long!=actual{"buy"}else{"sell"},"symbol":r.symbol,"price":fmt(order_price),
            "quantity":fmt(m.qty),"leverage":m.leverage
        })
    });
    let mut response = json!({
        "request":v,"owner":u.id,"serverMs":at,"mark":mark,"atMark":mark_risk,
        "band":band.map(|(low,high)|json!({"low":fmt(low),"high":fmt(high)})),
        "positionSide":if m.long{"long"}else{"short"},"leverage":m.leverage,
        "quantity":fmt(m.qty),"positionQuantity":actual.then(||fmt(m.risk.quantity)),
        "positionMargin":actual.then(||fmt(if m.long{m.risk.long_margin}else{m.risk.short_margin})),
        "closeable":m.closeable.map(fmt),"entry":fmt(entry),"exit":fmt(exit),
        "free":fmt(free),"hold":fmt(m.hold),"initialMargin":fmt(margin),
        "feeBuffer":fmt(if actual{0}else{m.hold-margin}),
        "notional":fmt(notional(m.qty,entry)?),"exitNotional":fmt(notional(m.qty,exit)?),
        "feeSchedule":rates.json(),"openFee":fmt(m.paid_open),"exitFee":fmt(result.paid),
        "exitFeeDue":fmt(result.due),"raw":fmt_wide(result.raw),"gross":fmt_wide(result.gross),
        "net":fmt_wide(result.net),"roi":roi(result.net,margin),"targetNet":goal.map(fmt_wide),
        "breakEven":m.solve(0)?.map(fmt),"liquidation":trigger,"warning":warning,"paired":paired,
        "ownAtExit":at_risk(m.risk,m.long,exit),"pairedAtExit":actual && at_risk(m.risk,!m.long,exit),
        "comparison":rows,"draft":draft,"unavailable":reason
    });
    if let Some(e) = estimate {
        response["triggerEstimate"] = e;
    }
    Ok(Json(response))
}
