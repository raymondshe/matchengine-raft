//! Per-market ceilings on voluntary borrowing and collateral removal.
//! Execution, interest accrual and price changes do not trigger a rebalance.
use super::*;
mod evidence;
pub(super) use evidence::inspect;
pub use evidence::{install, ledger};
const STEPS: [&str; 5] = ["1", "1.5", "2", "2.5", "3"];
fn name(ticks: i64) -> &'static str {
    STEPS
        .get(ticks.saturating_sub(2) as usize)
        .copied()
        .unwrap_or("")
}

// Twice the remaining amount that can be borrowed, in units of 1e-16 USDT.
// A draw raises assets and debt equally. A withdrawal reduces only assets.
fn room(a: i128, d: i128, ticks: i64) -> i128 {
    (a - d) * i128::from(ticks) - 2 * a
}
pub(super) fn fits(a: i128, d: i128, ticks: i64) -> bool {
    d == 0 || room(a, d, ticks) >= 0
}
pub(super) fn capacity(a: i128, d: i128, unit: i64, h: &Holding, pool: i64, ticks: i64) -> i64 {
    if unit <= 0 {
        return 0;
    }
    let collateral =
        (room(a, d, ticks).max(0) / 2 / i128::from(unit)).min(i128::from(MAX_FIXED)) as i64;
    collateral
        .min(pool)
        .min(i64::MAX - h.free)
        .min(i64::MAX - h.loan.owed())
}

fn multiple(a: i128, d: i128) -> Option<String> {
    if a <= d {
        return None;
    }
    let equity = a - d;
    let mut rem = a % equity;
    let mut s = format!("{}.", a / equity);
    for _ in 0..4 {
        rem *= 10;
        s.push(char::from(b'0' + (rem / equity) as u8));
        rem %= equity;
    }
    Some(s)
}
pub(super) fn snapshot(
    r: &SqliteRow,
    p: &Portfolio,
    mark: i64,
    fresh: bool,
    pools: [i64; 2],
    cooling: bool,
) -> Value {
    let (a, d) = p.values(mark);
    let has_debt = p.coins.iter().any(|x| x.loan.owed() > 0);
    let factor = r.get::<Option<i64>, _>("limit_factor").unwrap_or(6);
    let options: Vec<Value> = (2..=6)
        .map(|k| {
            let max = |i: usize| {
                if fresh && !cooling {
                    capacity(
                        a,
                        d,
                        if i == 0 { SCALE } else { mark },
                        &p.coins[i],
                        pools[i],
                        k,
                    )
                } else {
                    0
                }
            };
            json!({"factor":name(k),"quote":fmt(max(0)),"base":fmt(max(1)),
            "within":(fresh||!has_debt).then(||fits(a,d,k))})
        })
        .collect();
    json!({"revision":r.get::<Option<i64>,_>("limit_revision").unwrap_or(0).to_string(),
        "factor":name(factor),"options":options,"cooling":cooling,
        "current":if fresh{multiple(a,d)}else{None},"hasDebt":has_debt})
}

async fn active(c: &mut SqliteConnection, uid: &str, m: Market) -> Result<(i64, i64, i64)> {
    Ok(sqlx::query_as("SELECT seq,factor,revision FROM margin_limits WHERE uid=? AND symbol=? ORDER BY revision DESC LIMIT 1")
        .bind(uid).bind(m.symbol).fetch_optional(c).await?.unwrap_or((0,6,0)))
}
pub(super) async fn factor(c: &mut SqliteConnection, uid: &str, m: Market) -> Result<i64> {
    Ok(active(c, uid, m).await?.1)
}
pub(super) fn guard(p: &Portfolio, price: i64, k: i64) -> Result<()> {
    let (a, d) = p.values(price);
    ensure(
        fits(a, d, k),
        &format!(
            "超过本交易对 {} 倍逐仓杠杆上限，请减少借款或划出数量",
            name(k)
        ),
    )
}

// Called inside the same writer transaction, immediately before recording the
// customer movement. Deferred FK and trigger bind the proof to that exact row.
pub(super) async fn authorize(
    c: &mut SqliteConnection,
    uid: &str,
    m: Market,
    asset: &str,
    delta: i64,
    reference: &str,
    borrow_price: Option<i64>,
    at: i64,
) -> Result<()> {
    let (rule, k, _) = active(c, uid, m).await?;
    if k == 6 {
        return Ok(());
    }
    let mut p = Portfolio::read_at(c, uid, m, at / 1000).await?;
    let debt = p.coins.iter().any(|x| x.loan.owed() > 0);
    let i = usize::from(asset != "USDT");
    let h = &mut p.coins[i];
    h.free = h
        .free
        .checked_add(delta)
        .filter(|v| *v >= 0)
        .ok_or_else(|| bad("逐仓账户余额不足或超过范围"))?;
    if delta > 0 {
        h.loan
            .owed()
            .checked_add(delta)
            .ok_or_else(|| bad("负债超过范围"))?;
        h.loan.principal += delta;
    }
    let (mark, observed) = if delta > 0 || debt {
        let (mark, t) = trade::references::fresh_spot(c, m.symbol).await?;
        ensure(
            (0..=90000).contains(&(at - t)) && borrow_price.is_none_or(|v| mark == v),
            "逐仓参考价已变化，请刷新",
        )?;
        guard(&p, mark, k)?;
        (mark, t)
    } else {
        (0, 0)
    };
    let event = sqlx::query(
        "INSERT INTO margin_limit_checks(rule,movement,ref,asset,delta,mark,observed,checked_ms)
        VALUES(?,(SELECT COALESCE(MAX(seq),0)+1 FROM movements),?,?,?,?,?,?)",
    )
    .bind(rule)
    .bind(reference)
    .bind(asset)
    .bind(delta)
    .bind(mark)
    .bind(observed)
    .bind(at)
    .execute(&mut *c)
    .await?
    .last_insert_rowid();
    record_debts(c, DebtEvidence::Limit, uid, m, event, at / 1000).await
}

fn line(r: &SqliteRow) -> Value {
    let k: i64 = r.get("factor");
    json!({"id":r.get::<&str,_>("id"),"symbol":r.get::<&str,_>("symbol"),
        "revision":r.get::<i64,_>("revision").to_string(),"factor":name(k),
        "previous":name(r.get("previous")),"changedMs":r.get::<i64,_>("changed_ms"),
        "created":r.get::<i64,_>("changed_ms")/1000,"state":if k<r.get::<i64,_>("previous"){"lowered"}else{"raised"},
        "asset":r.get::<&str,_>("symbol"),"wallet":format!("margin:{}",r.get::<&str,_>("symbol")),"amount":name(k)})
}
pub async fn configure(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    u.active()?;
    ensure(
        u.role == "customer" && v.as_object().is_some_and(|v| v.len() == 4),
        "请用顾客账户确认逐仓杠杆设置",
    )?;
    let market = Market::get(base(v)?)?;
    let (_, old, version) = active(c, &u.id, market).await?;
    ensure(
        v["symbol"] == market.symbol && v["expected"] == version.to_string().as_str(),
        "杠杆设置已更新，请刷新后确认",
    )?;
    let k = STEPS
        .iter()
        .position(|s| v["factor"] == *s)
        .ok_or_else(|| bad("请选择有效的杠杆档位"))? as i64
        + 2;
    ensure(old != k, "杠杆上限没有变化")?;
    if k > old {
        crate::cooling::allow(c, &u.id, "margin").await?;
        ensure(
            crate::auth::protection::outbound_until(c, &u.id).await? == 0,
            "账户恢复保护期内暂不能调高逐仓杠杆",
        )?;
    }
    let key = id();
    let row=sqlx::query("INSERT INTO margin_limits(uid,symbol,id,factor,previous,revision,nonce,changed_ms,after_move)
        VALUES(?,?,?,?,?,?,?,?,(SELECT COALESCE(MAX(seq),0) FROM movements)) RETURNING *")
        .bind(&u.id).bind(market.symbol).bind(&key).bind(k).bind(old).bind(version+1).bind(nonce).bind(now_ms()).fetch_one(&mut *c).await?;
    let reason = format!(
        "{}|{}|{}|{}|{}|{}",
        market.symbol,
        version + 1,
        old,
        k,
        row.get::<i64, _>("after_move"),
        row.get::<i64, _>("changed_ms")
    );
    crate::core::audit(c, &u.id, "margin_limit", &key, &reason).await?;
    Ok(json!({"owner":u.id,"marginLimit":line(&row)}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    symbol: String,
    scope: Option<String>,
    uid: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.trade_reads.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let m = Market::get(&q.symbol)?;
    let uid = match q.scope.as_deref().unwrap_or("mine") {
        "mine" if u.role == "customer" && q.uid.is_none() => &u.id,
        "platform" => {
            u.admin()?;
            let key = q.uid.as_ref().ok_or_else(|| bad("请填写顾客 UID"))?;
            ensure(
                key.len() <= 64
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE role='customer' AND id=?)",
                    )
                    .bind(key)
                    .fetch_one(&mut *tx)
                    .await?,
                "请核对顾客 UID",
            )?;
            key
        }
        _ => return Err(denied("不能查询此杠杆设置")),
    };
    let before = q.before.unwrap_or(i64::MAX);
    let limit = q.limit.unwrap_or(12);
    ensure(before > 0 && (1..=30).contains(&limit), "杠杆记录分页无效")?;
    let rows=sqlx::query("SELECT r.*,(SELECT COUNT(*) FROM margin_limit_checks x WHERE x.rule=r.seq AND x.delta>0) draws,
    (SELECT COUNT(*) FROM margin_limit_checks x WHERE x.rule=r.seq AND x.delta<0) transfers
    FROM margin_limits r WHERE r.uid=? AND r.symbol=? AND r.revision<? ORDER BY r.revision DESC LIMIT ?")
    .bind(uid).bind(m.symbol).bind(before).bind((limit+1) as i64).fetch_all(&mut *tx).await?;
    let items: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|r| {
            let mut o = line(r);
            o["draws"] = json!(r.get::<i64, _>("draws"));
            o["transfers"] = json!(r.get::<i64, _>("transfers"));
            o
        })
        .collect();
    let (_, k, version) = active(&mut tx, uid, m).await?;
    Ok(Json(
        json!({"owner":uid,"symbol":m.symbol,"factor":name(k),"revision":version.to_string(),"items":items,
   "next":(rows.len()>limit).then(||rows[limit-1].get::<i64,_>("revision").to_string())}),
    ))
}

pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    key: &str,
) -> Result<Option<Value>> {
    let row = sqlx::query("SELECT * FROM margin_limits WHERE uid=? AND id=?")
        .bind(owner)
        .bind(key)
        .fetch_optional(c)
        .await?;
    Ok(row.as_ref().map(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_ceiling_and_no_overflow() {
        for factor in 2..=6 {
            for equity in [
                1i128,
                2,
                3,
                100000000,
                100000001,
                i128::from(i64::MAX) * i128::from(MAX_FIXED),
            ] {
                let max = equity * i128::from(factor) / 2;
                assert!(fits(max, max - equity, factor));
                assert!(!fits(max + 1, max - equity + 1, factor));
                assert_eq!(room(equity, 0, factor) / 2, max - equity);
                assert!(multiple(max, max - equity).is_some());
            }
        }
        assert_eq!(multiple(6, 2).as_deref(), Some("1.5000"));
        assert_eq!(multiple(6, 6), None);
    }
}
