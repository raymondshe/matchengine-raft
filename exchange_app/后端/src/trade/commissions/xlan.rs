use super::*;

pub(crate) const CAP: i64 = 100_000_000 * SCALE;
pub(crate) const EARN: &str = "星澜币手续费奖励";
pub(crate) const BURN: &str = "星澜币抵扣销毁";
pub(crate) const REFUND: &str = "星澜币抵扣返还";
pub(crate) const RETURN: &str = "平台退回星澜币抵扣手续费";

pub(crate) const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('xlan_preferences','xlan_settlements')";
pub(crate) const EVIDENCE:&str="SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='xlan_require_receipt')
          OR EXISTS(SELECT 1 FROM audit WHERE action IN ('set_xlan_mode','set_xlan_rules')) OR EXISTS(SELECT 1 FROM wallets WHERE asset='XLAN')
          OR EXISTS(SELECT 1 FROM movements WHERE asset='XLAN' OR reason IN ('星澜币手续费奖励','星澜币抵扣销毁','星澜币抵扣返还','平台退回星澜币抵扣手续费'))";
// Shared by the independent read-only wallet audit and the asynchronous fee audit.
pub(crate) const INVALID_POSTINGS:&str="SELECT EXISTS(SELECT 1 FROM wallets w LEFT JOIN users u ON u.id=w.uid
    WHERE w.asset='XLAN' AND (w.wallet<>'funding' OR u.role IS NOT 'customer' OR w.uid='@reserve'))
 OR EXISTS(SELECT 1 FROM xlan_settlements s
    LEFT JOIN movements t ON t.seq=s.token_move LEFT JOIN movements p ON p.seq=s.payout_move LEFT JOIN movements r ON r.seq=s.reserve_move
    LEFT JOIN trade_fill_fees f ON f.fill_seq=s.fill_seq AND f.order_id=s.order_id LEFT JOIN orders o ON o.id=s.order_id
    WHERE f.paid IS NOT s.paid OR o.uid IS NOT s.uid OR s.asset IS NOT CASE WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END
    OR (s.delta<>0 AND (t.ref IS NOT s.id OR t.uid<>s.uid OR t.wallet<>'funding' OR t.asset<>'XLAN' OR t.held_delta<>0 OR t.free_delta<>s.delta
        OR t.free_after+t.held_after<>s.before_amount+s.delta OR t.reason<>CASE WHEN s.delta>0 THEN '星澜币手续费奖励' ELSE '星澜币抵扣销毁' END))
    OR (s.refund>0 AND (p.ref IS NOT s.id OR p.uid<>s.uid OR p.wallet<>'funding' OR p.asset<>s.asset OR p.free_delta<>s.refund OR p.held_delta<>0 OR p.reason<>'星澜币抵扣返还'
       OR r.ref IS NOT s.id OR r.uid<>'@reserve' OR r.wallet<>'commissions' OR r.asset<>s.asset OR r.free_delta<>-s.refund OR r.held_delta<>0 OR r.reason<>'平台退回星澜币抵扣手续费')))
 OR EXISTS(SELECT 1 FROM movements m WHERE (m.asset='XLAN' OR m.reason IN ('星澜币手续费奖励','星澜币抵扣销毁','星澜币抵扣返还','平台退回星澜币抵扣手续费'))
   AND NOT (m.asset='XLAN' AND m.wallet='funding' AND m.held_delta<>0 AND m.free_delta=-m.held_delta AND m.reason IN ('奖励池投入','奖励池赎回','奖励池到期解锁'))
   AND NOT EXISTS(SELECT 1 FROM xlan_settlements s WHERE s.id=m.ref AND m.seq IN (s.token_move,s.payout_move,s.reserve_move)))";

pub(crate) fn ledger(db: &rusqlite::Connection) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 2 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(EVIDENCE, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let (issued,burned,last_issued,last_burned):(i64,i64,i64,i64)=db.query_row("SELECT COALESCE(SUM(MAX(delta,0)),0),COALESCE(SUM(MAX(-delta,0)),0),
        COALESCE((SELECT issued_after FROM xlan_settlements ORDER BY seq DESC LIMIT 1),0),
        COALESCE((SELECT burned_after FROM xlan_settlements ORDER BY seq DESC LIMIT 1),0) FROM xlan_settlements",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let invalid: bool = db.query_row(INVALID_POSTINGS, [], |r| r.get(0))?;
    let parts: i64 = db.query_row(rules::COLUMNS, [], |r| r.get(0))?;
    let guards: i64 = db.query_row(holding::SCHEMA, [], |r| r.get(0))?;
    let protected = guards == holding::COMPLETE;
    let holding_ok = match guards {
        0 => !db.query_row(holding::TRACES, [], |r| r.get::<_, bool>(0))?,
        holding::COMPLETE if parts == 6 => {
            !db.query_row(holding::INVALID, [], |r| r.get::<_, bool>(0))?
        }
        _ => false,
    };
    let limits_ok = match parts {
        0 => !db.query_row(rules::TRACES, [], |r| r.get::<_, bool>(0))?,
        6 => !db.query_row(&rules::invalid(protected), [], |r| r.get::<_, bool>(0))?,
        _ => false,
    };
    Ok((
        issued,
        burned,
        !invalid
            && holding_ok
            && limits_ok
            && (issued, burned) == (last_issued, last_burned)
            && issued <= CAP
            && burned <= issued,
    ))
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if tables != 2 {
        let prior: bool = sqlx::query_scalar(EVIDENCE).fetch_one(&mut *c).await?;
        ensure(tables == 0 && !prior, "星澜币账本不完整，请恢复原账本")?;
    }
    sqlx::raw_sql(include_str!("../../../xlan.sql"))
        .execute(&mut *c)
        .await?;
    rules::install(c).await?;
    holding::install(c).await
}

#[path = "xlan_holding.rs"]
pub(crate) mod holding;
#[path = "xlan_rules.rs"]
pub(crate) mod rules;
use rules::Rules;
pub use rules::{preference, preview, set};

// One accounting unit per USDT of fee value. The unit cannot be redeemed for cash.
// Every credit rounds down. Spending rounds up only after the actual refund is known.
pub(super) fn calculate(
    mode: &str,
    paid: i64,
    rate: i64,
    prior: i64,
    minted: i64,
    bnb: bool,
) -> (i64, i64, &'static str) {
    if bnb {
        return (0, 0, "bnb");
    }
    if !(1..=MAX_FIXED).contains(&rate) {
        return (0, 0, "price");
    }
    let (unit, rate) = (i128::from(SCALE), i128::from(rate));
    if mode == "auto" && prior > 0 {
        let refund = (i128::from(paid / 5)).min(i128::from(prior) * unit / rate);
        if refund > 0 {
            let spent = (refund * rate + unit - 1) / unit;
            return (-(spent as i64), refund as i64, "spent");
        }
    }
    if minted >= CAP {
        return (0, 0, "cap");
    }
    let credit = (i128::from(paid) * rate / (unit * 20)).min(i128::from(CAP - minted)) as i64;
    (credit, 0, if credit == 0 { "dust" } else { "earned" })
}

async fn totals(c: &mut SqliteConnection) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT issued_after,burned_after FROM xlan_settlements ORDER BY seq DESC LIMIT 1",
    )
    .fetch_optional(c)
    .await?
    .unwrap_or_default())
}

pub(super) async fn settle(
    c: &mut SqliteConnection,
    o: &Order,
    fill: i64,
    paid: i64,
    bnb_priority: bool,
) -> Result<()> {
    let Some(pref_row)=sqlx::query("SELECT * FROM xlan_preferences WHERE uid=? AND after_fill<? ORDER BY after_fill DESC,seq DESC LIMIT 1")
        .bind(&o.user).bind(fill).fetch_optional(&mut *c).await? else {return Ok(())};
    let pref = pref_row.get::<i64, _>("seq");
    let rule = Rules::row(&pref_row);
    let mode = rule.scope(&o.venue, &o.wallet);
    if mode == "off" {
        return Ok(());
    }
    let asset = asset_for(&o.venue, &o.side, &o.symbol);
    let at: i64 = sqlx::query_scalar("SELECT created*1000+subsecond_ms FROM fills WHERE seq=?")
        .bind(fill)
        .fetch_one(&mut *c)
        .await?;
    let (rate, through) = if bnb_priority {
        (0, 0)
    } else {
        bnb::average(c, asset, at, at).await?
    };
    let (minted, burned) = totals(c).await?;
    // Historical holdings include pledged units. Only spend the free portion.
    let (free, held) = crate::launchpool::units(c, &o.user).await?;
    let prior = free + held;
    ensure(prior <= minted - burned, "星澜币余额需要核对")?;
    let used = rules::spent(c, &o.user, at).await?;
    let (delta, refund, status) = calculate(
        mode,
        paid,
        rate,
        rule.spendable(free, used, held),
        minted,
        bnb_priority,
    );
    let key = id();
    let token = change_recorded(
        c,
        &o.user,
        "funding",
        "XLAN",
        (delta, 0),
        &key,
        if delta < 0 { BURN } else { EARN },
    )
    .await?;
    let reserve = change_recorded(c, POOL, TREASURY, asset, (-refund, 0), &key, RETURN).await?;
    let payout = change_recorded(c, &o.user, "funding", asset, (refund, 0), &key, REFUND).await?;
    sqlx::query("INSERT INTO xlan_settlements(id,uid,order_id,fill_seq,preference,asset,paid,rate,observed_ms,at_ms,
        before_amount,delta,refund,status,issued_after,burned_after,token_move,payout_move,reserve_move,free_before,spent_after,holding_floor) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(key).bind(&o.user).bind(&o.id).bind(fill).bind(pref).bind(asset).bind(paid).bind(rate).bind(through).bind(at)
        .bind(prior).bind(delta).bind(refund).bind(status).bind(minted+delta.max(0)).bind(burned-delta.min(0))
        .bind(token).bind(payout).bind(reserve).bind(free).bind(used-delta.min(0)).bind(rule.floor(prior)).execute(c).await?;
    Ok(())
}

const RECORD:&str="SELECT s.*,o.venue,o.wallet,o.symbol,o.side,o.intent,p.mode,p.margin_mode,p.perp_mode,p.reserve,p.daily_limit,p.holding_rule FROM xlan_settlements s
   JOIN orders o ON o.id=s.order_id AND o.uid=s.uid JOIN xlan_preferences p ON p.seq=s.preference AND p.uid=s.uid";

pub(crate) fn attach(r: &SqliteRow, item: &mut Value) {
    if let Some(id) = r.get::<Option<&str>, _>("xlan_id") {
        item["xlan"] = json!({"id":id,"state":r.get::<&str,_>("xlan_status"),"delta":fmt(r.get("xlan_delta")),"refund":fmt(r.get("xlan_refund"))});
    }
}

fn card(r: &SqliteRow, private: bool) -> Value {
    let rule = Rules::row(r);
    let mode = rule.scope(r.get("venue"), r.get("wallet"));
    let delta = r.get::<i64, _>("delta");
    let mut data = json!({"id":r.get::<&str,_>("id"),"asset":"XLAN","amount":fmt(delta.abs()),"delta":fmt(delta),"state":r.get::<&str,_>("status"),
    "created":r.get::<i64,_>("at_ms")/1000,"mode":mode,"order":r.get::<&str,_>("order_id"),
    "fill":r.get::<i64,_>("fill_seq").to_string(),"venue":r.get::<&str,_>("venue"),"wallet":r.get::<&str,_>("wallet"),
    "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"intent":r.get::<&str,_>("intent"),
    "feeAsset":r.get::<&str,_>("asset"),"paid":fmt(r.get("paid")),"rate":fmt(r.get("rate")),"through":r.get::<i64,_>("observed_ms"),
    "refund":fmt(r.get("refund"))});
    // Keep historical ticket snapshots byte-for-byte compatible. Support sees
    // only the applicable version and cause, never the customer's budget.
    if let (Some(free), Some(after)) = (
        r.get::<Option<i64>, _>("free_before"),
        r.get::<Option<i64>, _>("spent_after"),
    ) {
        let used = after + delta.min(0);
        let held = r.get::<i64, _>("before_amount") - free;
        let allowed = rule.spendable(free, used, held);
        let paid = r.get::<i64, _>("paid");
        let rate = r.get::<i64, _>("rate");
        let reason = rule.limited_by(mode, paid, rate, free, used, held, r.get("refund"));
        data["rulesRevision"] = json!(r.get::<i64, _>("preference").to_string());
        data["limitedBy"] = json!(reason);
        if private {
            data["budget"] = json!({"reserve":fmt(rule.reserve),"dailyLimit":rule.daily.map(fmt),
                "usedBefore":fmt(used),"usedAfter":fmt(after),"freeBefore":fmt(free),"spendable":fmt(allowed)});
            if rule.holding != "off" {
                let mut proof = rule.protection(free, held);
                proof["floor"] = json!(r.get::<Option<i64>, _>("holding_floor").map(fmt));
                data["budget"]["holding"] = proof;
            }
        }
    }
    data
}

pub(crate) async fn receipt(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let row = sqlx::query(&format!("{RECORD} WHERE s.uid=? AND s.id=?"))
        .bind(owner)
        .bind(id)
        .fetch_optional(c)
        .await?;
    Ok(row.as_ref().map(|r| card(r, false)))
}

#[derive(Deserialize)]
pub struct Filter {
    before: Option<i64>,
    #[serde(rename = "changesBefore")]
    changes_before: Option<i64>,
    reference: Option<String>,
    owner: Option<String>,
}
async fn page(
    c: &mut SqliteConnection,
    uid: Option<&str>,
    q: Filter,
    data: &mut Value,
) -> Result<()> {
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "分页位置无效")?;
    let admin = uid.is_none();
    ensure(admin || q.owner.is_none(), "仅可查询本人的星澜币记录")?;
    let owner = uid.or(q.owner.as_deref());
    let key = q.reference.as_deref();
    let mut query = format!("{RECORD} WHERE s.seq<?");
    if owner.is_some() {
        query.push_str(" AND s.uid=?");
    }
    if key.is_some() {
        query.push_str(" AND (s.id=? OR s.order_id=?)");
    }
    query.push_str(" ORDER BY s.seq DESC LIMIT 21");
    let mut select = sqlx::query(&query).bind(before);
    if let Some(u) = owner {
        ensure(!u.is_empty() && u.len() <= 128, "账户编号无效")?;
        select = select.bind(u);
    }
    if let Some(k) = key {
        ensure(!k.is_empty() && k.len() <= 128, "凭证编号无效")?;
        select = select.bind(k).bind(k);
    }
    let rows = select.fetch_all(&mut *c).await?;
    let (issued, burned) = totals(c).await?;
    data["supply"] = json!({"cap":fmt(CAP),"issued":fmt(issued),"burned":fmt(burned),"circulating":fmt(issued-burned)});
    data["items"] = json!(
        rows.iter()
            .take(20)
            .map(|r| {
                let mut item = card(r, true);
                item["balanceAfter"] = json!(fmt(
                    r.get::<i64, _>("before_amount") + r.get::<i64, _>("delta")
                ));
                if admin {
                    item["owner"] = json!(r.get::<&str, _>("uid"));
                }
                item
            })
            .collect::<Vec<_>>()
    );
    data["next"] = json!((rows.len() > 20).then(|| rows[19].get::<i64, _>("seq").to_string()));
    Ok(())
}

// Use the same published schedules as the order matcher. Markets without a
// publication remain free, including on existing development installations.
async fn markets(c: &mut SqliteConnection) -> Result<Vec<Value>> {
    let mut rows = Vec::with_capacity(BASES.len() * 2);
    for venue in ["spot", "perp"] {
        for symbol in BASES {
            let mut row = super::current(c, venue, symbol).await?.json();
            row["venue"] = json!(venue);
            row["symbol"] = json!(symbol);
            rows.push(row);
        }
    }
    Ok(rows)
}

pub async fn customer(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    let mut data = preference(&mut c, &u.id).await?;
    data["owner"] = json!(u.id);
    let (free, held) = crate::launchpool::units(&mut c, &u.id).await?;
    let (_, rule) = rules::current(&mut c, &u.id).await?;
    data["budget"] = rule.budget(&mut c, &u.id, free, held).await?;
    data["holdingLevels"] = holding::levels();
    data["changes"] = rules::changes(&mut c, &u.id, q.changes_before).await?;
    data["available"] = json!(fmt(free));
    data["locked"] = json!(fmt(held));
    data["total"] = json!(fmt(free + held));
    let (earned,spent):(i64,i64)=sqlx::query_as("SELECT COALESCE(SUM(MAX(delta,0)),0),COALESCE(SUM(MAX(-delta,0)),0) FROM xlan_settlements WHERE uid=?").bind(&u.id).fetch_one(&mut *c).await?;
    data["earned"] = json!(fmt(earned));
    data["spent"] = json!(fmt(spent));
    data["markets"] = json!(markets(&mut c).await?);
    data["bnb"] = bnb::preference(&mut c, &u.id).await?;
    page(&mut c, Some(&u.id), q, &mut data).await?;
    Ok(Json(data))
}

pub async fn admin(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let (holders, available, locked): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*),COALESCE(SUM(free),0),COALESCE(SUM(held),0) FROM wallets WHERE asset='XLAN' AND free+held>0",
    )
    .fetch_one(&mut *c)
    .await?;
    let mut data = json!({"holdingLevels":holding::levels(),"holders":holders,"available":fmt(available),"locked":fmt(locked),"total":fmt(available+locked)});
    if let Some(uid) = q.owner.as_deref() {
        ensure(!uid.is_empty() && uid.len() <= 128, "账户编号无效")?;
        data["changes"] = rules::changes(&mut c, uid, q.changes_before).await?;
    }
    page(&mut c, None, q, &mut data).await?;
    Ok(Json(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn earned_is_capped_without_reissuing_burns() {
        assert_eq!(
            calculate("earn", 100 * SCALE, SCALE, 0, CAP - 1, false),
            (1, 0, "earned")
        );
        assert_eq!(
            calculate("auto", SCALE, SCALE, 0, CAP, false),
            (0, 0, "cap")
        );
        assert_eq!(
            calculate("auto", SCALE, SCALE, 20, CAP, false),
            (-20, 20, "spent")
        );
        assert_eq!(
            calculate("earn", i64::MAX, MAX_FIXED, 0, 0, false),
            (CAP, 0, "earned")
        );
        assert_eq!(calculate("earn", 19, SCALE, 0, 0, false), (0, 0, "dust"));
    }
    #[test]
    fn refunds_never_exceed_the_fee_or_the_balance() {
        for rate in [1, SCALE / 3, SCALE - 1, SCALE, 3 * SCALE + 1, MAX_FIXED] {
            for available in [0, 1, 2, 99, SCALE, CAP] {
                for paid in [1, 5, 19, 20, SCALE, MAX_FIXED, i64::MAX] {
                    let (delta, refund, _) = calculate("auto", paid, rate, available, CAP, false);
                    assert!(-delta <= available && refund <= paid / 5);
                    let rounding = i128::from(-delta) * i128::from(SCALE)
                        - i128::from(refund) * i128::from(rate);
                    assert!((0..i128::from(SCALE)).contains(&rounding));
                }
            }
        }
        assert_eq!(
            calculate("auto", SCALE, 0, SCALE, 0, false),
            (0, 0, "price")
        );
        assert_eq!(
            calculate("auto", SCALE, SCALE, SCALE, 0, true),
            (0, 0, "bnb")
        );
    }
}
