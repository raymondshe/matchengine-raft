use super::*;
use rusqlite::{Connection as Db, Row as Record, params};
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('position_reversals','position_reverse_lots')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='position_reverse') OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.openOrder') IS NOT NULL AND json_extract(result,'$.closeOrder') IS NOT NULL)";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "反手记录缺失，请核对原账本",
    )?;
    sqlx::raw_sql(include_str!("../../../position_reversals.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn seq(x: &str) -> Result<i64> {
    x.parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| bad("反手流水序号有误"))
}
fn amounts(db: &Db, uid: &str, key: &str) -> Result<(i64, i64)> {
    Ok(db.query_row("SELECT free_after,held_after FROM movements WHERE seq=? AND uid=? AND wallet='futures' AND asset='USDT'",params![seq(key)?,uid],|r|Ok((r.get(0)?,r.get(1)?)))?)
}
fn order(db: &Db, r: &Receipt, close: bool) -> Result<bool> {
    let t = &r.terms;
    let (order, first, last, leg) = if close {
        (&r.close_order, &r.close_first, &r.close_last, &t.close)
    } else {
        (&r.open_order, &r.open_first, &r.open_last, &t.open)
    };
    let side = if t.direction == "long" { "buy" } else { "sell" };
    let price = fixed(&t.price)?;
    let size = fixed(&r.quantity)?;
    let lev = t.request.leverage;
    let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orders o LEFT JOIN trade_order_fees p ON p.order_id=o.id
  WHERE o.id=? AND o.uid=? AND o.symbol=? AND o.wallet='futures' AND o.venue='perp' AND o.kind='market' AND o.side=? AND o.price=? AND o.quantity=?
  AND o.state='filled' AND o.remaining=0 AND o.reserve=0 AND o.intent=? AND o.lev=? AND o.contract_id=? AND COALESCE(p.revision,0)=?)",
  params![order,r.owner,r.symbol,side,price,size,if close{"close"}else{"open"},if close{1}else{lev},if close{r.contract.as_str()}else{""},t.fee_revision.parse::<i64>().unwrap_or(-1)],|v|v.get(0))?;
    if !valid {
        return Ok(false);
    }
    let mut left = size;
    let mut reserved = (notional(size, price)? - 1) / lev + 1;
    let mut sums = Sums::default();
    let mut st = db.prepare(FILLS)?;
    let mut rows = st.query([order])?;
    let mut through = 0;
    while let Some(x) = rows.next()? {
        let fill: i64 = x.get("seq")?;
        let p: i64 = x.get("price")?;
        let q: i64 = x.get("quantity")?;
        if q <= 0 || q > left || through == 0 && fill != seq(first)? {
            return Ok(false);
        }
        through = fill;
        let (margin, pnl) = if close {
            let ok:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM perp_close_receipts z JOIN contracts k ON k.id=z.settled WHERE z.order_id=? AND z.fill_seq=? AND z.uid=? AND z.origin=?
   AND k.state='settled' AND k.entry=? AND k.exit=? AND k.quantity=? AND k.symbol=? AND CASE WHEN ?='sell' THEN k.buyer ELSE k.seller END=?)",
    params![order,fill,r.owner,r.contract,fixed(&t.entry)?,p,q,r.symbol,side,r.owner],|row|row.get(0))?;
            if !ok {
                return Ok(false);
            }
            (x.get("margin")?, x.get("pnl")?)
        } else {
            let lot = r
                .lots
                .get(sums.trades.len())
                .ok_or_else(|| bad("反手开仓配对有误"))?;
            let slice = mul(reserved, q, left)?;
            reserved -= slice;
            let initial = slice
                .checked_add(notional(q, p - price)? / lev)
                .ok_or_else(|| bad("反手开仓金额超限"))?;
            // A later close, transfer, or leverage change may reduce this lot. Verify
            // its immutable opening amount against the original order's reserve slices.
            let ok:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM position_reverse_lots v JOIN contracts k ON k.id=v.contract WHERE v.reversal=? AND v.fill_seq=? AND v.contract=? AND v.margin=?
      AND k.entry=? AND k.quantity<=? AND k.symbol=? AND CASE WHEN ?='buy' THEN k.buyer ELSE k.seller END=?)",
       params![r.id,fill,lot.id,initial,p,q,r.symbol,side,r.owner],|row|row.get(0))?;
            if !ok
                || lot.fill != fill.to_string()
                || lot.entry != fmt(p)
                || lot.quantity != fmt(q)
                || lot.margin != fmt(initial)
                || lot.own_trigger
                    != own_trigger(
                        Terms {
                            entry: p,
                            quantity: q,
                            long_margin: initial,
                            short_margin: initial,
                        },
                        side == "buy",
                    )
            {
                return Ok(false);
            }
            (initial, 0)
        };
        let mut fees = [0; 7];
        for (i, k) in COLUMNS.iter().enumerate() {
            fees[i] = x.get(*k)?;
        }
        sums.add(p, q, margin, pnl, fees, (fixed(&t.low)?, fixed(&t.high)?))?;
        left -= q;
    }
    Ok(through == seq(last)? && left == 0 && sums.finish(size)? == *leg)
}
fn check(db: &Db, row: &Record) -> Result<bool> {
    let raw = row.get::<_, String>("receipt")?;
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("反手回执错误"))?;
    let request = row.get::<_, String>("request")?;
    let body: Value = serde_json::from_str(&request).map_err(|_| bad("反手原始申请错误"))?;
    let t = &r.terms;
    let (low, high) = t.request.limits(fixed(&t.mark)?)?;
    if t.id != r.id
        || t.owner != r.owner
        || t.symbol != r.symbol
        || t.direction != r.direction
        || t.quantity != r.quantity
        || t.request.contract != r.contract
        || !matches!(
            (t.side.as_str(), t.direction.as_str()),
            ("long", "short") | ("short", "long")
        )
        || t.nearest_trigger != first_trigger(&r.lots, t.direction == "long")?
        || t.prior_trigger
            != own_trigger(
                Terms {
                    entry: fixed(&t.entry)?,
                    quantity: fixed(&r.quantity)?,
                    long_margin: decimal_atoms(&t.close.margin)?,
                    short_margin: decimal_atoms(&t.close.margin)?,
                },
                t.side == "long",
            )
        || fmt(low) != t.low
        || fmt(high) != t.high
        || t.price != if t.side == "long" { &t.low } else { &t.high }.as_str()
        || t.quoted_ms.checked_add(LIFE) != Some(t.expires_ms)
        || !(t.quoted_ms..t.expires_ms).contains(&r.created_ms)
        || !(0..=90_000).contains(&t.quoted_ms.saturating_sub(t.observed_ms))
        || r.open_order != row.get::<_, String>("open_order")?
        || r.close_order != row.get::<_, String>("close_order")?
        || r.contract != row.get::<_, String>("origin")?
        || r.id != row.get::<_, String>("id")?
        || r.owner != row.get::<_, String>("uid")?
        || r.symbol != row.get::<_, String>("symbol")?
        || r.direction != row.get::<_, String>("direction")?
        || r.created_ms != row.get::<_, i64>("created_ms")?
        || fixed(&r.quantity)? != row.get::<_, i64>("quantity")?
        || r.lots.len() as i64 != t.open.count
        || t.open.count != row.get::<_, i64>("lots")?
        || row.get::<_, i64>("actions")? != 1
        || digest(request.as_bytes()) != row.get::<_, String>("fingerprint")?
        || raw != row.get::<_, String>("result")?
        || body
            != json!({"kind":KIND,"contract":r.contract,"terms":t,"stamp":text(&body,"stamp",64)?})
        || seq(&r.close_last)? >= seq(&r.open_first)?
        || seq(&r.before)? > seq(&r.between)?
        || seq(&r.between)? >= seq(&r.after)?
    {
        return Ok(false);
    }
    let auth:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM perp_reference_quotes WHERE symbol=? AND observed_ms=? AND mark_price=?)
   AND (?=0 AND ?=0 OR EXISTS(SELECT 1 FROM trade_fee_schedules WHERE seq=? AND venue='perp' AND symbol=? AND taker_ppm=?))",
   params![r.symbol,t.observed_ms,fixed(&t.mark)?,t.fee_revision.parse::<i64>().unwrap_or(-1),t.taker_ppm,t.fee_revision,r.symbol,t.taker_ppm],|r|r.get(0))?;
    let a = amounts(db, &r.owner, &r.before)?;
    let b = amounts(db, &r.owner, &r.after)?;
    check_balances(t, amounts(db, &r.owner, &r.between)?)?;
    Ok(auth
        && fmt(a.0) == t.free_before
        && fmt(a.1) == t.held_before
        && fmt(b.0) == t.free_after
        && fmt(b.1) == t.held_after
        && order(db, &r, true)?
        && order(db, &r, false)?)
}
pub fn ledger(db: &Db) -> Result<(i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count: i64 = db.query_row("SELECT COUNT(*) FROM position_reversals", [], |r| r.get(0))?;
    let extra:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM audit a LEFT JOIN position_reversals v ON v.id=a.target WHERE a.action='position_reverse' AND v.id IS NULL)
 OR EXISTS(SELECT 1 FROM position_reverse_lots l LEFT JOIN position_reversals v ON v.id=l.reversal WHERE v.id IS NULL)
 OR EXISTS(SELECT 1 FROM commands c WHERE json_extract(result,'$.openOrder') IS NOT NULL AND json_extract(result,'$.closeOrder') IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM position_reversals v WHERE v.uid=c.uid AND v.nonce=c.nonce))",[],|r|r.get(0))?;
    if extra {
        return Ok((count, false));
    }
    let mut st=db.prepare("SELECT v.*,c.result,c.fingerprint,
  (SELECT COUNT(*) FROM position_reverse_lots WHERE reversal=v.id) lots,
  (SELECT COUNT(*) FROM audit a WHERE a.action='position_reverse' AND a.target=v.id AND a.actor=v.uid AND a.reason=v.direction) actions
  FROM position_reversals v LEFT JOIN commands c ON c.uid=v.uid AND c.nonce=v.nonce ORDER BY v.seq")?;
    let mut rows = st.query([])?;
    while let Some(row) = rows.next()? {
        if !matches!(check(db, row), Ok(true)) {
            return Ok((count, false));
        }
    }
    Ok((count, true))
}
