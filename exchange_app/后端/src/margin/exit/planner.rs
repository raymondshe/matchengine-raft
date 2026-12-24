//! A read-only walk of the external spot book. The accepted order can never
//! cross a worse tick than the one shown, even if the reference price moves.
use super::*;
use crate::trade::commissions::{DEN, Rates};

fn ceil(a: i128, b: i128) -> Result<i64> {
    ensure(b > 0 && a >= 0, "逐仓结算数量无效")?;
    i64::try_from((a + b - 1) / b).map_err(|_| bad("结算数量超过范围"))
}
fn gross(net: i64, rate: i64) -> Result<i64> {
    if net == 0 {
        return Ok(0);
    }
    // Fees are floored once on the cumulative taker basis, including fragments.
    // net = ceil(gross * (DEN-rate) / DEN), hence gross must strictly
    // exceed (net-1) * DEN / (DEN-rate). Round only once, then add an atom.
    ensure(net > 0 && (0..DEN).contains(&rate), "费率无法覆盖本息")?;
    let n = i128::from(net - 1) * i128::from(DEN) / i128::from(DEN - rate);
    i64::try_from(n + 1).map_err(|_| bad("所需成交金额超出范围"))
}
fn round_up(n: i64, step: i64) -> Result<i64> {
    ceil(n.into(), step.into())?
        .checked_mul(step)
        .filter(|q| *q <= MAX_FIXED)
        .ok_or_else(|| bad("超过单笔委托上限"))
}
fn reserve(cash: i64, price: i64, step: i64) -> Result<i64> {
    let q = mul(cash, SCALE, price)?;
    Ok(q / step * step)
}

#[derive(Debug, PartialEq)]
struct Match {
    qty: i64,
    price: i64,
    cash: i64,
    fee: i64,
    levels: i64,
}
const MIN: i64 = 5 * SCALE;
pub(super) fn whole_buy(budget: i64, cash: i64, step: i64, price: i64) -> Result<bool> {
    Ok(cash <= budget && budget - cash < MIN.max(notional(step, price)?))
}
fn size(
    book: &[(i64, i64)],
    buy: bool,
    whole: bool,
    budget: i64,
    shortage: i64,
    step: i64,
    rate: i64,
) -> Result<Match> {
    let target = gross(shortage, rate)?;
    let mut quantity = 0i64;
    let mut cash = 0i64;
    let mut count = 0i64;
    let mut last = 0;
    for &(price, available) in book {
        ensure(
            price > 0 && available > 0 && available % step == 0,
            "盘口数量不符",
        )?;
        if price != last {
            count += 1;
            last = price;
        }
        let room = if buy {
            reserve(budget, price, step)?
        } else {
            budget / step * step
        };
        // A close sweeps all spendable lots. A repayment trades the smallest
        // whole lot that covers principal, accrued interest, fees and minimum size.
        let want = if whole {
            room
        } else if buy {
            round_up(
                target.max(ceil(i128::from(MIN) * i128::from(SCALE), price.into())?),
                step,
            )?
        } else {
            let need = (target - cash).max(0);
            let min_qty = ceil(i128::from(MIN) * i128::from(SCALE), price.into())?;
            let add = ceil(i128::from(need) * i128::from(SCALE), price.into())?;
            round_up(
                quantity
                    .checked_add(add)
                    .ok_or_else(|| bad("交易额超出范围"))?
                    .max(min_qty),
                step,
            )?
        };
        ensure(
            room >= quantity && want >= quantity,
            "跨档价差过大，请分笔处理或增加逐仓余额",
        )?;
        let take = (want - quantity).min(available).min(room - quantity);
        if take == 0 {
            break;
        }
        quantity = quantity
            .checked_add(take)
            .filter(|n| *n <= MAX_FIXED)
            .ok_or_else(|| bad("数量超过单笔上限"))?;
        cash = cash
            .checked_add(notional(take, price)?)
            .filter(|n| *n <= MAX_FIXED)
            .ok_or_else(|| bad("成交金额超过单笔上限"))?;
        let incoming = if buy { quantity } else { cash };
        let enough = if whole {
            quantity == room
        } else {
            incoming >= target
        };
        if enough && notional(quantity, price)? >= MIN {
            let fee = mul(incoming, rate, DEN)?;
            ensure(
                incoming - fee >= shortage,
                "逐仓余额不足以覆盖本息和手续费，请先划入",
            )?;
            if buy && whole {
                ensure(
                    whole_buy(budget, cash, step, price)?,
                    "跨档价差过大，无法按当前余额全部结算",
                )?;
            }
            return Ok(Match {
                qty: quantity,
                price,
                cash,
                fee,
                levels: count,
            });
        }
        if quantity == room {
            return Err(bad("逐仓可用不足或低于 5 USDT 最小委托，请先划入"));
        }
    }
    Err(bad("保护价内的对手委托不足，未执行任何交易"))
}

pub(super) async fn plan(
    c: &mut SqliteConnection,
    u: &User,
    m: Market,
    req: &Request,
    due: [i64; 2],
    budget: [i64; 2],
    free: [i64; 2],
) -> Result<Option<Trade>> {
    let deficit = [due[0] > free[0], due[1] > free[1]];
    ensure(
        !deficit[0] || !deficit[1],
        "两种资产都不足，请先划入逐仓账户",
    )?;
    let by_cash = req.settle == "USDT";
    let buy = if deficit[1] {
        true
    } else if deficit[0] {
        false
    } else if req.mode == "repay" {
        return Ok(None);
    } else {
        !by_cash
    };
    let whole = req.mode == "close" && buy != by_cash;
    let pay = if buy { 0 } else { 1 };
    let need = (budget[1 - pay] - free[1 - pay]).max(0);
    let allowed = (free[pay] - budget[pay]).max(0);
    let step = trade::quantity_step("spot", m.symbol);
    if !deficit[0] && !deficit[1] && allowed < if buy { MIN } else { step } {
        return Ok(None);
    }
    ensure(allowed > 0, "逐仓净资产不足，请补充待还币种")?;
    let (mark, at) = trade::references::fresh_spot(c, m.symbol).await?;
    let (low, high) = req.band(mark)?;
    if !buy && need == 0 && notional(allowed / step * step, high)? < MIN {
        return Ok(None);
    }
    super::super::healthy(c, &u.id, m.symbol, mark, 120).await?;
    let rates = trade::commissions::current(c, "spot", m.symbol).await?;
    let sort = if buy { "ASC" } else { "DESC" };
    let rows=sqlx::query(&format!("SELECT o.price,o.book_left remaining,o.uid,o.wallet FROM orders o JOIN users u ON o.uid=u.id
       WHERE o.venue='spot' AND o.symbol=? AND o.side=? AND o.state='open' AND o.uid<>? AND u.banned=0 AND u.frozen=0
       AND o.price BETWEEN ? AND ? AND NOT EXISTS(SELECT 1 FROM order_deadlines d
         WHERE d.order_id=o.id AND d.good_till_ms<=?) ORDER BY price {sort},COALESCE(o.queue_anchor,o.seq),o.iceberg_turn,o.amend_seq LIMIT 512"))
       .bind(m.symbol).bind(if buy{"sell"}else{"buy"}).bind(&u.id).bind(low).bind(high).bind(now_ms()).fetch_all(&mut *c).await?;
    let mut book = Vec::new();
    let mut checked = std::collections::HashMap::new();
    for r in rows {
        let price = r.get::<i64, _>("price");
        if r.get::<&str, _>("wallet").starts_with("margin:") {
            let uid = r.get::<String, _>("uid");
            let key = (uid, price);
            if !checked.contains_key(&key) {
                let ok = trade::quote_market::margin_maker_ok(c, &key.0, m.symbol, price).await?;
                checked.insert(key.clone(), ok);
            }
            if !checked[&key] {
                continue;
            }
        }
        book.push((price, r.get::<i64, _>("remaining")))
    }
    if !buy && need == 0 && !book.is_empty() && notional(allowed / step * step, book[0].0)? < MIN {
        return Ok(None);
    }
    let p = size(&book, buy, whole, allowed, need, step, rates.taker)?;
    let trade = ticket(p, buy, mark, at, book[0].0, rates);
    let body = trade.command(m);
    crate::order_limits::Admission::prepare(c, u, &body, "order").await?;
    Ok(Some(trade))
}
fn ticket(p: Match, buy: bool, mark: i64, at: i64, best: i64, rates: Rates) -> Trade {
    Trade {
        side: if buy { "buy" } else { "sell" }.into(),
        quantity: fmt(p.qty),
        price: fmt(p.price),
        best: fmt(best),
        mark: fmt(mark),
        observed_ms: at,
        cash: fmt(p.cash),
        fee: fmt(p.fee),
        levels: p.levels,
        revision: rates.revision.to_string(),
        rate: rates.taker,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn covers_net_at_smallest_possible_gross() {
        for r in [0, 1, 500, 1000, 9999, 10000] {
            for n in [
                1,
                2,
                999,
                1000,
                1001,
                10_000_000,
                100_000_000,
                999_999_999_999,
            ] {
                let g = gross(n, r).unwrap();
                assert_eq!(g - mul(g, r, DEN).unwrap(), n);
                assert!(g - 1 - mul(g - 1, r, DEN).unwrap() < n)
            }
        }
    }
    #[test]
    fn levels_and_minimum() {
        let b = [(2000 * SCALE, 1_000_000), (1999 * SCALE, 2_000_000)];
        let p = size(&b, false, false, 3_000_000, 25 * SCALE, 10_000, 1000).unwrap();
        assert_eq!((p.qty, p.levels), (1_260_000, 2));
        assert!(p.cash - p.fee >= 25 * SCALE);
        assert!(size(&b, false, true, 4_000_000, 0, 10_000, 0).is_err());
        assert_eq!(
            size(&b[..1], true, false, 10 * SCALE, 1, 10_000, 1000)
                .unwrap()
                .qty,
            250_000
        );
    }
}
