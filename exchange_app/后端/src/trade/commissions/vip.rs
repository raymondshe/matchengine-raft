//! Volume rewards are credited to funding, separate from the trading wallet.
//! All amounts are integer ledger atoms. Two indexed prefix reads bound the
//! rolling calculation independently of the user's number of fills.
use super::*;
mod evidence;
mod pages;
pub use evidence::{inspect, ledger};
pub use pages::{attach, level, page, receipt};
const WINDOW: i64 = 30 * 86_400_000;
const PAY: &str = "VIP成交返费";
const BACK: &str = "平台退回VIP手续费";
const ACTION: &str = "set_vip_program";
const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('vip_policies','vip_entries','vip_rebates')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='set_vip_program') OR EXISTS(SELECT 1 FROM movements WHERE reason IN ('VIP成交返费','平台退回VIP手续费')) OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='vip_require_paid')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 3 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?,
            "VIP 账本不完整，请恢复原账本",
        )?;
    }
    sqlx::raw_sql(include_str!("../../../vip.sql"))
        .execute(c)
        .await?;
    Ok(())
}
// Version 1. Each threshold is local to this platform.
const LEVELS: [(i64, i64, i64, i64); 6] = [
    (0, 0, 0, 0),
    (1000, 5000, SCALE / 20, 5),
    (10_000, 50_000, SCALE / 2, 8),
    (100_000, 500_000, 5 * SCALE, 12),
    (1_000_000, 5_000_000, 50 * SCALE, 16),
    (5_000_000, 25_000_000, 250 * SCALE, 20),
];
fn levels() -> Value {
    json!(LEVELS.iter().enumerate().map(|(i,(s,p,h,r))|json!({"level":i,"spot":s.to_string(),"perp":p.to_string(),"xlan":fmt(*h),"percent":r})).collect::<Vec<_>>())
}
fn tier([spot, perp]: [i128; 2], held: i64) -> usize {
    LEVELS
        .iter()
        .rposition(|&(s, p, x, _)| {
            held >= x && (spot >= i128::from(s * SCALE) || perp >= i128::from(p * SCALE))
        })
        .unwrap_or(0)
}
fn amount(level: usize, basis: i64) -> Result<i64> {
    let rate = LEVELS.get(level).ok_or_else(|| bad("无效的 VIP 等级"))?.3;
    ensure(basis > 0, "VIP 实收手续费无效")?;
    mul(basis, rate, 100)
}
fn policy(row: Option<&SqliteRow>) -> Value {
    let Some(r) = row else {
        return json!({"revision":"0","version":1,"active":false,"afterFill":"0","atMs":null});
    };
    json!({"revision":r.get::<i64,_>("seq").to_string(),"version":r.get::<i64,_>("version"),"active":r.get::<bool,_>("active"),
        "afterFill":r.get::<i64,_>("after_fill").to_string(),"atMs":r.get::<i64,_>("at_ms")})
}
async fn current_policy(c: &mut SqliteConnection) -> Result<Value> {
    Ok(policy(
        sqlx::query("SELECT * FROM vip_policies ORDER BY seq DESC LIMIT 1")
            .fetch_optional(c)
            .await?
            .as_ref(),
    ))
}
pub async fn set(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.admin()?;
    u.active()?;
    let active = v["active"]
        .as_bool()
        .ok_or_else(|| bad("请选择 VIP 返费状态"))?;
    let current = current_policy(c).await?;
    ensure(
        v == &json!({"kind":ACTION,"version":1,"active":active,"expected":current["revision"]}),
        "VIP 规则或状态已变更，请重新核对",
    )?;
    ensure(current["active"] != active, "当前已经是该状态")?;
    let rev=sqlx::query("INSERT INTO vip_policies(actor,nonce,active,version,after_fill,at_ms) VALUES(?,?,?,1,(SELECT COALESCE(MAX(seq),0) FROM fills),?)")
        .bind(&u.id).bind(nonce).bind(active).bind(now_ms()).execute(&mut *c).await?.last_insert_rowid();
    crate::core::audit(
        c,
        &u.id,
        ACTION,
        &rev.to_string(),
        if active { "enable" } else { "pause" },
    )
    .await?;
    current_policy(c).await
}
fn totals(r: &SqliteRow) -> Result<[i128; 2]> {
    Ok([wide(r, "spot_total")?, wide(r, "perp_total")?])
}
struct Snapshot {
    at: i64,
    prior: [i128; 2],
    volume: [i128; 2],
    held: i64,
}
impl Snapshot {
    async fn read(c: &mut SqliteConnection, uid: &str, now: i64) -> Result<Self> {
        let last=sqlx::query("SELECT at_ms,spot_total,perp_total FROM vip_entries WHERE uid=? ORDER BY fill_seq DESC LIMIT 1")
             .bind(uid).fetch_optional(&mut *c).await?;
        // A wall clock correction cannot reorder a charged fill before its predecessor.
        let at = last.as_ref().map_or(now, |r| now.max(r.get("at_ms")));
        let prior = last.as_ref().map(totals).transpose()?.unwrap_or_default();
        let cut=sqlx::query("SELECT spot_total,perp_total FROM vip_entries WHERE uid=? AND at_ms<=? ORDER BY at_ms DESC,fill_seq DESC LIMIT 1")
            .bind(uid).bind(at-WINDOW).fetch_optional(&mut *c).await?;
        let old = cut.as_ref().map(totals).transpose()?.unwrap_or_default();
        let volume = [prior[0] - old[0], prior[1] - old[1]];
        ensure(volume[0] >= 0 && volume[1] >= 0, "VIP 成交额需要核对")?;
        let (free, frozen) = crate::launchpool::units(c, uid).await?;
        let held = free + frozen;
        Ok(Self {
            at,
            prior,
            volume,
            held,
        })
    }
}
// Called before this fill's XLAN credit or burn, including for the maker.
pub(super) async fn open(c: &mut SqliteConnection, o: &Order, fill: i64) -> Result<bool> {
    let rule: Option<(i64, bool)> =
        sqlx::query_as("SELECT seq,active FROM vip_policies ORDER BY seq DESC LIMIT 1")
            .fetch_optional(&mut *c)
            .await?;
    let Some((rev, true)) = rule else {
        return Ok(false);
    };
    let (price, qty, at): (i64, i64, i64) =
        sqlx::query_as("SELECT price,quantity,created*1000+subsecond_ms FROM fills WHERE seq=?")
            .bind(fill)
            .fetch_one(&mut *c)
            .await?;
    let n = notional(qty, price)?;
    let s = Snapshot::read(c, &o.user, at).await?;
    let level = tier(s.volume, s.held);
    let mut total = s.prior;
    let side = usize::from(o.venue == "perp");
    total[side] = total[side]
        .checked_add(i128::from(n))
        .ok_or_else(|| bad("VIP 成交额超过范围"))?;
    sqlx::query("INSERT INTO vip_entries(id,uid,policy,fill_seq,order_id,at_ms,volume,spot_total,perp_total,spot_window,perp_window,xlan,tier)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(id()).bind(&o.user).bind(rev).bind(fill).bind(&o.id)
         .bind(s.at).bind(n).bind(total[0].to_string()).bind(total[1].to_string())
         .bind(s.volume[0].to_string()).bind(s.volume[1].to_string()).bind(s.held).bind(level as i64).execute(c).await?;
    Ok(true)
}
pub(super) async fn finish(
    c: &mut SqliteConnection,
    fill: i64,
    order: &str,
    deferred: Option<(bool, i64)>,
) -> Result<()> {
    let row=sqlx::query("SELECT e.id,e.uid,e.tier,e.at_ms,o.side,o.symbol,o.venue,f.paid,COALESCE(x.refund,0) credit,b.state,b.bnb
        FROM vip_entries e JOIN trade_fill_fees f ON f.fill_seq=e.fill_seq AND f.order_id=e.order_id
        JOIN orders o ON o.id=e.order_id LEFT JOIN bnb_fee_fills b ON b.fill_seq=e.fill_seq AND b.order_id=e.order_id
        LEFT JOIN xlan_settlements x ON x.fill_seq=e.fill_seq AND x.order_id=e.order_id WHERE e.fill_seq=? AND e.order_id=?")
        .bind(fill).bind(order).fetch_optional(&mut *c).await?;
    let Some(r) = row else {
        ensure(deferred.is_some(), "缺少 VIP 成交记录")?;
        return Ok(());
    };
    let state = r.get::<Option<&str>, _>("state");
    if state == Some("pending") && deferred.is_none() {
        return Ok(());
    }
    ensure(
        (state == Some("pending")) == deferred.is_some(),
        "VIP 抵扣状态不符",
    )?;
    let paid_bnb = deferred.map_or(state == Some("applied"), |d| d.0);
    let (asset, basis) = if paid_bnb {
        ("BNB", r.get::<i64, _>("bnb"))
    } else {
        (
            asset_for(r.get("venue"), r.get("side"), r.get("symbol")),
            r.get::<i64, _>("paid") - r.get::<i64, _>("credit"),
        )
    };
    let id: &str = r.get("id");
    let n = amount(r.get::<i64, _>("tier") as usize, basis)?;
    let debit = change_recorded(c, POOL, TREASURY, asset, (-n, 0), id, BACK).await?;
    let payout = change_recorded(c, r.get("uid"), "funding", asset, (n, 0), id, PAY).await?;
    let at = r.get::<i64, _>("at_ms");
    sqlx::query(
        "INSERT INTO vip_rebates(id,asset,basis,refund,at_ms,payout,debit) VALUES(?,?,?,?,?,?,?)",
    )
    .bind(id)
    .bind(asset)
    .bind(basis)
    .bind(n)
    .bind(deferred.map_or(at, |d| at.max(d.1)))
    .bind(payout)
    .bind(debit)
    .execute(c)
    .await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_volume_routes_and_prior_holdings() {
        for (i, (s, p, h, _)) in LEVELS.iter().copied().enumerate().skip(1) {
            let a = i128::from(s * SCALE);
            let b = i128::from(p * SCALE);
            assert_eq!(tier([a, 0], h), i);
            assert_eq!(tier([0, b], h), i);
            assert_eq!(tier([a - 1, b - 1], h), i - 1);
            assert_eq!(tier([a, b], h - 1), i - 1);
        }
    }
    #[test]
    fn fee_never_rounds_up() {
        assert_eq!(amount(1, 19).unwrap(), 0);
        assert_eq!(amount(1, 20).unwrap(), 1);
        assert_eq!(amount(5, 999).unwrap(), 199);
        assert!(amount(6, 100).is_err());
        assert!(amount(2, 0).is_err());
    }
}
