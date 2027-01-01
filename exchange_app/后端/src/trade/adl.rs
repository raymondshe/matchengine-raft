use super::*;
use crate::{auth, perp_insurance, position_risk::Terms};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use num_bigint::BigUint;
use serde::Deserialize;
use sqlx::{QueryBuilder, Sqlite};
use tokio::sync::Semaphore;

pub(crate) fn gap(terms: Terms, long: bool, q: i64, p: i64) -> Result<i128> {
    let loss = pnl_atoms(q, p - terms.entry) * if long { -1 } else { 1 };
    let margin = mul(
        if long {
            terms.long_margin
        } else {
            terms.short_margin
        },
        q,
        terms.quantity,
    )?;
    Ok((loss - i128::from(margin)).max(0))
}

pub(crate) fn payable(t: Terms, long: bool, q: i64, p: i64, cash: i64, step: i64) -> Result<i64> {
    let debt = gap(t, long, q, p)?;
    if debt <= i128::from(cash) {
        return Ok(q);
    }
    if cash == 0 {
        return Ok(0);
    }
    // Search a conservative bound on the continuous loss. Two integer floors
    // can differ by one atom, so confirm the selected executable lot size.
    let mut part = (i128::from(cash) * i128::from(q) / debt) as i64 / step * step;
    if part > 0 && gap(t, long, part, p)? > i128::from(cash) {
        part =
            (i128::from(cash.saturating_sub(1)) * i128::from(q) / (debt + 1)) as i64 / step * step;
    }
    if let Some(next) = part.checked_add(step)
        && next <= q
        && gap(t, long, next, p)? <= i128::from(cash)
    {
        part = next;
    }
    Ok(part)
}

pub(super) async fn funded_quantity(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    long: bool,
    q: i64,
    p: i64,
) -> Result<i64> {
    let t = Terms::read(r);
    if gap(t, long, q, p)? == 0 {
        return Ok(q);
    }
    let symbol = r.get::<&str, _>("symbol");
    let wallet = perp_insurance::wallet_name(perp_insurance::bucket(symbol)?);
    let cash = balance(c, POOL, wallet, "USDT").await?.0;
    payable(t, long, q, p, cash, quantity_step("perp", symbol))
}

// The nearest solvent price atom leaves, at most, one price increment of dust
// on the distressed slice. Each transfer stays within the collateral deposited.
pub(crate) fn bankruptcy(t: Terms, long: bool, q: i64) -> Result<i64> {
    let margin = mul(
        if long { t.long_margin } else { t.short_margin },
        q,
        t.quantity,
    )?;
    let distance = i128::from(margin) * i128::from(SCALE) / i128::from(q);
    i64::try_from(i128::from(t.entry) + if long { -distance } else { distance })
        .map_err(|_| bad("破产结算价超出范围"))
}

fn profit(t: Terms, long: bool, mark: i64) -> i128 {
    pnl_atoms(t.quantity, mark - t.entry) * if long { 1 } else { -1 }
}
fn margin(t: Terms, long: bool) -> i64 {
    if long { t.long_margin } else { t.short_margin }
}

// For a profitable isolated lot PNL% × effective leverage simplifies to
// profit / (isolated margin + profit). A 256-bit fraction separates any two
// unequal positive ratios with signed 128-bit denominators without floats.
fn weight(pnl: i128, margin: i64) -> [u8; 33] {
    debug_assert!(pnl > 0 && margin >= 0);
    let value = (BigUint::from(pnl as u128) << 256usize)
        / BigUint::from((pnl + i128::from(margin)) as u128);
    let raw = value.to_bytes_be();
    let mut result = [0; 33];
    result[33 - raw.len()..].copy_from_slice(&raw);
    result
}

const PAGE: i64 = 128;
const LOT: &str = "c.rowid priority,c.id,c.symbol,c.buyer,c.seller,c.entry,c.quantity,c.long_margin,c.short_margin";
async fn prepare(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    budget: &mut usize,
) -> Result<bool> {
    let old: Option<(i64, i64, bool)> =
        sqlx::query_as("SELECT mark,cursor,ready FROM perp_adl_books WHERE symbol=?")
            .bind(symbol)
            .fetch_optional(&mut *c)
            .await?;
    let (cursor, ready) = if let Some((m, cursor, ready)) = old
        && m == mark
    {
        (cursor, ready)
    } else {
        sqlx::query("DELETE FROM perp_adl_rank WHERE symbol=?")
            .bind(symbol)
            .execute(&mut *c)
            .await?;
        sqlx::query("DELETE FROM perp_adl_dirty WHERE symbol=?")
            .bind(symbol)
            .execute(&mut *c)
            .await?;
        sqlx::query("INSERT INTO perp_adl_books VALUES(?,?,0,0) ON CONFLICT(symbol) DO UPDATE SET mark=excluded.mark,cursor=0,ready=0")
            .bind(symbol).bind(mark).execute(&mut *c).await?;
        (0, false)
    };
    let rows = if ready {
        sqlx::query(&format!("SELECT {LOT} FROM perp_adl_dirty d CROSS JOIN contracts c ON c.id=d.contract WHERE d.symbol=? ORDER BY d.contract LIMIT ?"))
            .bind(symbol).bind(PAGE).fetch_all(&mut *c).await?
    } else {
        sqlx::query(&format!("SELECT {LOT} FROM contracts c WHERE c.state='open' AND c.symbol=? AND c.rowid>? ORDER BY c.rowid LIMIT ?"))
            .bind(symbol).bind(cursor).bind(PAGE).fetch_all(&mut *c).await?
    };
    let mut batch = Vec::new();
    for r in &rows {
        let t = Terms::read(r);
        let long = mark > t.entry;
        let pnl = profit(t, long, mark);
        // A separate pair may supply an ADL leg only if its passive party can
        // carry its full equity. The distressed lot's own counterparty is
        // evaluated independently at the same priority.
        if pnl > 0 && pnl <= i128::from(margin(t, !long)) {
            batch.push((r, long, weight(pnl, margin(t, long))));
        }
    }
    if !batch.is_empty() {
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT OR REPLACE INTO perp_adl_rank(contract,symbol,is_long,score,priority,buyer,seller,entry) ",
        );
        insert.push_values(&batch, |mut b, (r, long, score)| {
            b.push_bind(r.get::<&str, _>("id"))
                .push_bind(symbol)
                .push_bind(*long)
                .push_bind(score.to_vec())
                .push_bind(r.get::<i64, _>("priority"))
                .push_bind(r.get::<&str, _>("buyer"))
                .push_bind(r.get::<&str, _>("seller"))
                .push_bind(r.get::<i64, _>("entry"));
        });
        insert.build().execute(&mut *c).await?;
    }
    if ready && !rows.is_empty() {
        sqlx::query("DELETE FROM perp_adl_dirty WHERE symbol=? AND contract<=?")
            .bind(symbol)
            .bind(rows.last().unwrap().get::<&str, _>("id"))
            .execute(&mut *c)
            .await?;
    }
    let more = rows.len() == PAGE as usize;
    if !ready {
        sqlx::query("UPDATE perp_adl_books SET cursor=?,ready=? WHERE symbol=?")
            .bind(
                rows.last()
                    .map(|r| r.get::<i64, _>("priority"))
                    .unwrap_or(cursor),
            )
            .bind(!more)
            .bind(symbol)
            .execute(&mut *c)
            .await?;
    }
    if more {
        *budget = budget.saturating_sub(8);
    }
    // Changes can arrive between the last baseline page and this transaction.
    if !ready && !more {
        return Ok(!sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM perp_adl_dirty WHERE symbol=?)",
        )
        .bind(symbol)
        .fetch_one(c)
        .await?);
    }
    Ok(!more)
}

async fn target(c: &mut SqliteConnection, lot: &SqliteRow, sample: Sample) -> Result<SqliteRow> {
    let t = Terms::read(lot);
    let peer_long = !sample.long;
    let own = weight(profit(t, peer_long, sample.mark), margin(t, peer_long));
    let priority: i64 = sqlx::query_scalar("SELECT rowid FROM contracts WHERE id=?")
        .bind(lot.get::<&str, _>("id"))
        .fetch_one(&mut *c)
        .await?;
    let px = bankruptcy(t, sample.long, t.quantity)?;
    let cmp = if peer_long { "<=" } else { ">=" };
    let lookup = format!(
        "SELECT {LOT} FROM perp_adl_rank r CROSS JOIN contracts c ON c.id=r.contract
        WHERE r.symbol=?1 AND r.is_long=?2 AND r.score>=?3 AND (r.score>?3 OR r.priority<?4)
        AND r.buyer NOT IN (?5,?6) AND r.seller NOT IN (?5,?6) AND r.entry {cmp} ?7
        ORDER BY r.score DESC,r.priority"
    );
    let mut selected = sqlx::query(&lookup)
        .bind(lot.get::<&str, _>("symbol"))
        .bind(peer_long)
        .bind(own.to_vec())
        .bind(priority)
        .bind(lot.get::<&str, _>("buyer"))
        .bind(lot.get::<&str, _>("seller"))
        .bind(px)
        .fetch(&mut *c);
    while let Some(r) = selected.try_next().await? {
        let other = Terms::read(&r);
        let q = t.quantity.min(other.quantity);
        let price = bankruptcy(t, sample.long, q)?;
        let raw = pnl_atoms(q, price - other.entry);
        let (_, _, paired) = closing_amounts(&r, q, price)?;
        if gap(t, sample.long, q, sample.mark)? > 0
            && raw == i128::from(paired)
            && raw * if peer_long { 1 } else { -1 } >= 0
        {
            return Ok(r);
        }
    }
    drop(selected);
    Ok(
        sqlx::query(&format!("SELECT {LOT} FROM contracts c WHERE c.id=?"))
            .bind(lot.get::<&str, _>("id"))
            .fetch_one(c)
            .await?,
    )
}

pub(super) async fn reduce(
    c: &mut SqliteConnection,
    lot: &SqliteRow,
    sample: Sample,
    budget: &mut usize,
) -> Result<bool> {
    let origin = lot.get::<&str, _>("id");
    let symbol = lot.get::<&str, _>("symbol");
    if !prepare(c, symbol, sample.mark, budget).await? {
        return Ok(false);
    }
    let peer = target(c, lot, sample).await?;
    let peer_id = peer.get::<&str, _>("id");
    let t = Terms::read(lot);
    let pt = Terms::read(&peer);
    let q = t.quantity.min(pt.quantity);
    let px = bankruptcy(t, sample.long, q)?;
    let journal = id();
    let forced = Forced {
        sample,
        origin,
        order: None,
    };
    let direct = origin == peer_id;
    let pair = cut(
        c,
        origin,
        q,
        px,
        &journal,
        Some(forced),
        (!direct).then_some(!sample.long),
    )
    .await?;
    let receipt = pair.closed;
    let (peer_closed, carried) = if direct {
        unlock(c, &pair.long, &journal).await?;
        unlock(c, &pair.short, &journal).await?;
        (receipt.clone(), None)
    } else {
        let matched = cut(c, peer_id, q, px, &journal, None, Some(sample.long)).await?;
        let peer_closed = matched.closed;
        let (long, short, long_origin, short_origin) = if sample.long {
            unlock(c, &pair.long, &journal).await?;
            unlock(c, &matched.short, &journal).await?;
            (matched.long, pair.short, peer_id, origin)
        } else {
            unlock(c, &pair.short, &journal).await?;
            unlock(c, &matched.long, &journal).await?;
            (pair.long, matched.short, origin, peer_id)
        };
        reconcile_carried_orders(
            c,
            peer_id,
            peer.get(if sample.long { "buyer" } else { "seller" }),
        )
        .await?;
        let carried = carry_legs(
            c,
            symbol,
            q,
            px,
            long,
            short,
            Some(long_origin),
            Some(short_origin),
            &journal,
        )
        .await?;
        (peer_closed, carried)
    };
    let pool = perp_insurance::bucket(symbol)?;
    let cash = balance(c, POOL, perp_insurance::wallet_name(pool), "USDT")
        .await?
        .0;
    sqlx::query("INSERT INTO perp_adl_executions(seq,peer_origin,peer_closed,carried,extra_buyer,extra_seller,rank_quantity,rank_margin,fund_seq,available)
        SELECT seq,?,?,?,?,?,?,?,(SELECT COALESCE(MAX(seq),0) FROM perp_insurance_entries WHERE bucket=?),? FROM perp_liquidations WHERE contract=?")
        .bind(peer_id).bind(&peer_closed).bind(carried).bind((!direct).then(||peer.get::<&str,_>("buyer")))
        .bind((!direct).then(||peer.get::<&str,_>("seller"))).bind(pt.quantity).bind(margin(pt,!sample.long)).bind(pool).bind(cash).bind(&receipt).execute(&mut *c).await?;
    let reduced = peer.get::<&str, _>(if sample.long { "seller" } else { "buyer" });
    let queued=sqlx::query("INSERT INTO perp_adl_sweeps(seq,uid,symbol,through_order,through_plan)
        SELECT l.seq,?1,?2,(SELECT COALESCE(MAX(seq),0) FROM orders),(SELECT COALESCE(MAX(seq),0) FROM exit_plans)
        FROM perp_liquidations l WHERE l.contract=?3 AND
        (EXISTS(SELECT 1 FROM orders WHERE uid=?1 AND symbol=?2 AND venue='perp' AND state='open')
        OR EXISTS(SELECT 1 FROM exit_plans WHERE uid=?1 AND symbol=?2 AND state='armed'))")
        .bind(reduced).bind(symbol).bind(&receipt).execute(&mut *c).await?.rows_affected();
    if queued > 0 {
        drain(c, symbol, budget).await?;
    }
    if q < t.quantity {
        *budget = budget.saturating_sub(1);
    }
    Ok(q == t.quantity)
}

pub(super) async fn drain(
    c: &mut SqliteConnection,
    symbol: &str,
    budget: &mut usize,
) -> Result<()> {
    while *budget > 0 {
        let Some((seq,uid,last_order,last_plan))=sqlx::query_as::<_,(i64,String,i64,i64)>(
            "SELECT seq,uid,through_order,through_plan FROM perp_adl_sweeps WHERE symbol=? ORDER BY seq LIMIT 1")
            .bind(symbol).fetch_optional(&mut *c).await? else {break};
        let limit = (*budget).min(64);
        let orders=sqlx::query("SELECT o.*,(SELECT good_till_ms FROM order_deadlines d WHERE d.order_id=o.id) good_till_ms
            FROM orders o WHERE o.uid=? AND o.symbol=? AND o.venue='perp' AND o.state='open' AND o.seq<=? ORDER BY o.seq LIMIT ?")
            .bind(&uid).bind(symbol).bind(last_order).bind(limit as i64).fetch_all(&mut *c).await?;
        *budget -= orders.len();
        let more = orders.len() == limit;
        for r in orders {
            let at = now_ms();
            let due = r
                .get::<Option<i64>, _>("good_till_ms")
                .is_some_and(|end| end <= at);
            let o = Order::read(r);
            if due {
                deadlines::expire(c, &o, at).await?;
            } else {
                release_remainder(c, &o, "cancelled", "自动减仓撤回剩余委托").await?;
                sqlx::query("INSERT INTO perp_adl_order_returns VALUES(?,?,?,?)")
                    .bind(&o.id)
                    .bind(seq)
                    .bind(o.left)
                    .bind(o.reserve)
                    .execute(&mut *c)
                    .await?;
            }
        }
        if more {
            continue;
        }
        let room = (*budget).min(64);
        let plans:Vec<String>=sqlx::query_scalar("UPDATE exit_plans SET state='cancelled',updated_ms=?,reason='自动减仓撤回同合约条件单'
          WHERE seq IN (SELECT seq FROM exit_plans WHERE uid=? AND symbol=? AND state='armed' AND seq<=? ORDER BY seq LIMIT ?) RETURNING id")
            .bind(now_ms()).bind(&uid).bind(symbol).bind(last_plan).bind(room as i64).fetch_all(&mut *c).await?;
        *budget -= plans.len();
        let more = plans.len() == room;
        for plan in plans {
            sqlx::query("INSERT INTO perp_adl_plan_returns VALUES(?,?)")
                .bind(plan)
                .bind(seq)
                .execute(&mut *c)
                .await?;
        }
        if !more {
            sqlx::query("DELETE FROM perp_adl_sweeps WHERE seq=?")
                .bind(seq)
                .execute(&mut *c)
                .await?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankQuery {
    symbol: String,
    contract: String,
}
static READERS: Semaphore = Semaphore::const_new(4);
pub async fn rank(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<RankQuery>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let user = auth::user(&mut c, &headers).await?;
    let symbol = crate::candles::local_base("venue-perp", &q.symbol)?;
    let (mark, at) = fresh_stored_mark(&mut c, symbol).await?;
    let mine=sqlx::query(&format!("SELECT {LOT} FROM contracts c WHERE c.id=? AND c.symbol=? AND c.state='open' AND (c.buyer=? OR c.seller=?)"))
        .bind(&q.contract).bind(symbol).bind(&user.id).bind(&user.id).fetch_optional(&mut *c).await?
        .ok_or_else(||Error(axum::http::StatusCode::NOT_FOUND,"当前账户无此持仓".into()))?;
    let long = mine.get::<&str, _>("buyer") == user.id;
    let t = Terms::read(&mine);
    let pnl = profit(t, long, mark);
    let mut result = json!({"contract":q.contract,"symbol":q.symbol,"side":if long{"long"}else{"short"},
        "mark":fmt(mark),"markMs":at,"eligible":pnl>0,"level":0,"rank":null,"total":null});
    if pnl > 0 {
        let _permit = READERS
            .try_acquire()
            .map_err(|_| unavailable("减仓排序查询繁忙，请稍后刷新"))?;
        let score = weight(pnl, margin(t, long));
        let seq = mine.get::<i64, _>("priority");
        let sql = format!("SELECT {LOT} FROM contracts c WHERE c.state='open' AND c.symbol=?");
        let mut rows = sqlx::query(&sql).bind(symbol).fetch(&mut *c);
        let (mut ahead, mut total) = (0i64, 0i64);
        while let Some(r) = rows.try_next().await? {
            total += 1;
            let other = Terms::read(&r);
            let p = profit(other, long, mark);
            if p > 0 {
                let other_score = weight(p, margin(other, long));
                if other_score > score
                    || (other_score == score && r.get::<i64, _>("priority") < seq)
                {
                    ahead += 1;
                }
            }
        }
        result["total"] = json!(total);
        result["rank"] = json!(ahead + 1);
        result["level"] = json!(5 - ahead * 5 / total);
    }
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_ranking_separates_ratios_that_round_to_the_same_float() {
        let p = 100_000_000_000_000_000i128;
        assert_eq!(
            (p as f64) / (2 * p) as f64,
            ((p + 1) as f64) / (2 * p + 1) as f64
        );
        assert!(weight(p + 1, p as i64) > weight(p, p as i64));
        assert_eq!(weight(21, 3), weight(7, 1));
        assert!(weight(p, 0) > weight(p, 1));
    }

    #[test]
    fn insured_slices_remain_tradeable_and_rounding_never_spends_extra_atoms() {
        for size in [10_001, 740_001, 235_670_000] {
            for margin in [0, 1, 3_019, 91_351_000] {
                let t = Terms {
                    quantity: size,
                    entry: 100 * SCALE,
                    long_margin: margin,
                    short_margin: margin,
                };
                for (long, price) in [(true, 89 * SCALE + 19), (false, 114 * SCALE - 7)] {
                    for cash in [0, 1, 2, 740, 103_209, 12_000_000] {
                        let part = payable(t, long, size, price, cash, 10_000).unwrap();
                        assert!(part == size || part % 10_000 == 0);
                        assert!(
                            part <= size && gap(t, long, part, price).unwrap() <= i128::from(cash)
                        );
                    }
                    if gap(t, long, size, price).unwrap() > 0 {
                        for part in [size, size / 2, 1] {
                            let px = bankruptcy(t, long, part).unwrap();
                            assert_eq!(gap(t, long, part, px).unwrap(), 0);
                        }
                    }
                }
            }
        }
    }
}
