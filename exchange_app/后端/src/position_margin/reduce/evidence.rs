use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('position_reductions','position_reduce_orders')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='position_reduce') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.orders')='array' AND json_type(result,'$.terms.request.allocation')='text')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "同向减仓记录缺失，请核对原账本",
    )?;
    sqlx::raw_sql(include_str!("../../../position_reductions.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn seq(x: &str) -> Result<i64> {
    x.parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| bad("同向减仓流水序号有误"))
}
fn amounts(db: &Db, uid: &str, key: &str) -> Result<(i64, i64)> {
    Ok(db.query_row("SELECT free_after,held_after FROM movements WHERE seq=? AND uid=? AND wallet='futures' AND asset='USDT'",params![seq(key)?,uid],|r|Ok((r.get(0)?,r.get(1)?)))?)
}
fn check(db: &Db, row: &Record) -> Result<bool> {
    let raw = row.get::<_, String>("receipt")?;
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("同向减仓回执格式有误"))?;
    let request = row.get::<_, String>("request")?;
    let body: Value = serde_json::from_str(&request).map_err(|_| bad("同向减仓申请格式有误"))?;
    let t = &r.terms;
    let q = &t.request;
    let (low, high) = price_limits(fixed(&t.mark)?, q.band_bps)?;
    let available = decimal_atoms(&t.available)?;
    let size = decimal_atoms(&t.size)?;
    let target = q.target(available)?;
    if r.id != t.id
        || r.owner != t.owner
        || r.symbol != q.symbol
        || r.direction != q.direction
        || r.quantity != t.quantity
        || r.id != row.get::<_, String>("id")?
        || r.owner != row.get::<_, String>("uid")?
        || r.symbol != row.get::<_, String>("symbol")?
        || r.direction != row.get::<_, String>("direction")?
        || r.created_ms != row.get::<_, i64>("created_ms")?
        || target != row.get::<_, i64>("quantity")?
        || t.quantity != fmt(target)
        || available > size
        || t.remaining != fmt(size - target)
        || t.low != fmt(low)
        || t.high != fmt(high)
        || t.price != fmt(if q.long() { low } else { high })
        || t.quoted_ms.checked_add(LIFE) != Some(t.expires_ms)
        || !(t.quoted_ms..t.expires_ms).contains(&r.created_ms)
        || !(0..=90_000).contains(&r.created_ms.saturating_sub(t.observed_ms))
        || t.observed_ms > t.quoted_ms
        || r.orders.len() != t.lines.len()
        || !(1..=MAX_ORDERS).contains(&t.lines.len())
        || t.positions < t.lines.len()
        || t.lines.len() as i64 != row.get::<_, i64>("legs")?
        || row.get::<_, i64>("actions")? != 1
        || digest(request.as_bytes()) != row.get::<_, String>("fingerprint")?
        || raw != row.get::<_, String>("result")?
        || body != json!({"kind":KIND,"symbol":r.symbol,"terms":t,"stamp":text(&body,"stamp",64)?})
        || seq(&r.before)? >= seq(&r.after)?
    {
        return Ok(false);
    }
    let auth:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM perp_reference_quotes WHERE symbol=? AND observed_ms=? AND mark_price=?)
    AND (?=0 AND ?=0 OR EXISTS(SELECT 1 FROM trade_fee_schedules WHERE seq=? AND venue='perp' AND symbol=? AND taker_ppm=?))",
    params![r.symbol,t.observed_ms,fixed(&t.mark)?,t.fee_revision.parse::<i64>().unwrap_or(-1),t.taker_ppm,t.fee_revision,r.symbol,t.taker_ppm],|r|r.get(0))?;
    let a = amounts(db, &r.owner, &r.before)?;
    let b = amounts(db, &r.owner, &r.after)?;
    check_balances(t)?;
    if !auth
        || fmt(a.0) != t.free_before
        || fmt(a.1) != t.held_before
        || fmt(b.0) != t.free_after
        || fmt(b.1) != t.held_after
    {
        return Ok(false);
    }
    let mut total = Sums::default();
    let mut prev = 0i64;
    let mut selected = 0i128;
    let mut selected_free = 0i128;
    let side = if q.long() { "sell" } else { "buy" };
    let mut order=db.prepare("SELECT EXISTS(SELECT 1 FROM position_reduce_orders v JOIN orders o ON o.id=v.order_id LEFT JOIN trade_order_fees p ON p.order_id=o.id
        WHERE v.reduction=? AND v.ordinal=? AND v.order_id=? AND v.contract=? AND o.uid=? AND o.symbol=? AND o.wallet='futures' AND o.venue='perp' AND o.kind='market'
        AND o.side=? AND o.price=? AND o.quantity=? AND o.state='filled' AND o.remaining=0 AND o.reserve=0 AND o.intent='close' AND o.lev=1
        AND o.contract_id=v.contract AND COALESCE(p.revision,0)=?)")?;
    let mut settlement=db.prepare("SELECT EXISTS(SELECT 1 FROM perp_close_receipts z JOIN contracts k ON k.id=z.settled
        WHERE z.order_id=? AND z.fill_seq=? AND z.uid=? AND z.origin=? AND k.state='settled' AND k.entry=? AND k.exit=?
        AND k.quantity=? AND k.symbol=? AND CASE WHEN ?='sell' THEN k.buyer ELSE k.seller END=?)")?;
    let mut fills = db.prepare(FILLS)?;
    for (i, (l, id)) in t.lines.iter().zip(&r.orders).enumerate() {
        let n = fixed(&l.quantity)?;
        let size = decimal_atoms(&l.size)?;
        let free = decimal_atoms(&l.available)?;
        if n > free
            || free > size
            || n % q.step() != 0
            || l.remaining != fmt(size - n)
            || (i + 1 < t.lines.len() && q.allocation != "proportional" && n != free)
        {
            return Ok(false);
        }
        selected += i128::from(size);
        selected_free += i128::from(free);
        let valid: bool = order.query_row(
            params![
                r.id,
                i as i64,
                id,
                l.contract,
                r.owner,
                r.symbol,
                side,
                fixed(&t.price)?,
                n,
                t.fee_revision.parse::<i64>().unwrap_or(-1)
            ],
            |r| r.get(0),
        )?;
        if !valid {
            return Ok(false);
        }
        let mut sums = Sums::default();
        let mut rows = fills.query([id])?;
        let mut remainder = size;
        let mut held = decimal_atoms(&l.margin_before)?;
        while let Some(x) = rows.next()? {
            let fill: i64 = x.get("seq")?;
            let p: i64 = x.get("price")?;
            let qty: i64 = x.get("quantity")?;
            let margin: i64 = x.get("margin")?;
            let pnl: i64 = x.get("pnl")?;
            if fill <= prev
                || qty <= 0
                || qty > remainder
                || margin != mul(held, qty, remainder)?
                || total.trades.len() >= MAX_FILLS
            {
                return Ok(false);
            }
            prev = fill;
            remainder -= qty;
            held -= margin;
            let ok: bool = settlement.query_row(
                params![
                    id,
                    fill,
                    r.owner,
                    l.contract,
                    fixed(&l.entry)?,
                    p,
                    qty,
                    r.symbol,
                    side,
                    r.owner
                ],
                |r| r.get(0),
            )?;
            if !ok {
                return Ok(false);
            }
            let mut fees = [0; 7];
            for (j, k) in COLUMNS.iter().enumerate() {
                fees[j] = x.get(*k)?;
            }
            sums.add(p, qty, margin, pnl, fees, (low, high))?;
            total.add(p, qty, margin, pnl, fees, (low, high))?;
        }
        if sums.finish(n)? != l.close {
            return Ok(false);
        }
    }
    Ok(selected <= i128::from(size)
        && selected_free <= i128::from(available)
        && selected - selected_free <= i128::from(size - available)
        && (t.positions != t.lines.len()
            || (selected == i128::from(size) && selected_free == i128::from(available)))
        && total.finish(target)? == t.total)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let (count,orders,actions,posted):(i64,i64,i64,i64)=db.query_row("SELECT (SELECT COUNT(*) FROM position_reductions),(SELECT COUNT(*) FROM position_reduce_orders),
        (SELECT COUNT(*) FROM audit WHERE action='position_reduce'),(SELECT COUNT(*) FROM commands WHERE json_type(result,'$.orders')='array' AND json_type(result,'$.terms.request.allocation')='text')",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    if count != actions || count != posted {
        return Ok((count, orders, false));
    }
    let mut st=db.prepare("SELECT v.*,c.result,c.fingerprint,
        (SELECT COUNT(*) FROM position_reduce_orders WHERE reduction=v.id) legs,
        (SELECT COUNT(*) FROM audit a WHERE a.action='position_reduce' AND a.target=v.id AND a.actor=v.uid AND a.reason=v.direction) actions
        FROM position_reductions v LEFT JOIN commands c ON c.uid=v.uid AND c.nonce=v.nonce ORDER BY v.seq")?;
    let mut rows = st.query([])?;
    let mut legs = 0;
    while let Some(row) = rows.next()? {
        if !matches!(check(db, row), Ok(true)) {
            return Ok((count, orders, false));
        }
        legs += row.get::<_, i64>("legs")?;
    }
    Ok((count, orders, legs == orders))
}
