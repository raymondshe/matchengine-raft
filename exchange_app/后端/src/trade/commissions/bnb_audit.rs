use super::*;
use crate::trade::commissions::bnb;

fn rounded(normal: i64, asset: i64, base: i64, futures: bool) -> i64 {
    if normal <= 0 || !(1..=MAX_FIXED).contains(&asset) || !(1..=MAX_FIXED).contains(&base) {
        return 0;
    }
    let original = i128::from(normal) * i128::from(asset);
    let unit = i128::from(base);
    let (paid, total) = if futures { (90, 100) } else { (75, 100) };
    let n = (original * paid + total * unit / 2) / (total * unit);
    if n * unit > original {
        0
    } else {
        i64::try_from(n).unwrap_or(0)
    }
}
fn witness(r: &SqliteRow, cash: &str, target: &str, observed: &str) -> bool {
    let before = r.get::<Option<i64>, _>(cash);
    let reference = r.get::<Option<i64>, _>(target);
    let actual = r.get::<Option<i64>, _>(observed);
    match reference {
        Some(_) => actual.is_some() && actual == before,
        None => before.is_none_or(|v| v == 0),
    }
}
pub(super) async fn inspect(
    c: &mut SqliteConnection,
    check: &mut Check,
    treasury: &mut BTreeMap<String, i128>,
) -> Result<Value> {
    let counts_before = check.count;
    let bad_settings:i64=sqlx::query_scalar("WITH settings AS (SELECT p.*,
        COALESCE((SELECT q.enabled FROM bnb_fee_preferences q WHERE q.uid=p.uid AND q.seq<p.seq ORDER BY q.seq DESC LIMIT 1),0) previous_spot,
        COALESCE((SELECT q.futures_enabled FROM bnb_fee_preferences q WHERE q.uid=p.uid AND q.seq<p.seq AND q.futures_enabled IS NOT NULL ORDER BY q.seq DESC LIMIT 1),0) previous_futures
        FROM bnb_fee_preferences p)
        SELECT count(*) FROM settings p WHERE
        NOT EXISTS(SELECT 1 FROM audit a WHERE a.actor=p.uid AND a.target=CAST(p.seq AS TEXT) AND
          ((p.futures_enabled IS NULL AND a.action='set_bnb_fee' AND a.reason=CASE p.enabled WHEN 1 THEN '开启 BNB 手续费抵扣' ELSE '关闭 BNB 手续费抵扣' END)
           OR (p.futures_enabled IS NOT NULL AND a.action='set_perp_bnb_fee' AND a.reason=CASE p.futures_enabled WHEN 1 THEN '开启合约 BNB 手续费抵扣' ELSE '关闭合约 BNB 手续费抵扣' END)))
        OR (p.futures_enabled IS NULL AND p.enabled=p.previous_spot)
        OR (p.futures_enabled IS NOT NULL AND (p.enabled<>p.previous_spot OR p.futures_enabled=p.previous_futures))
        OR p.after_fill<COALESCE((SELECT q.after_fill FROM bnb_fee_preferences q WHERE q.uid=p.uid AND q.seq<p.seq ORDER BY q.seq DESC LIMIT 1),0)
        OR (p.after_fill<>0 AND NOT EXISTS(SELECT 1 FROM fills WHERE seq=p.after_fill))").fetch_one(&mut *c).await?;
    check.require(bad_settings == 0, "BNB", "抵扣开关的账户授权和生效边界");

    let mut cursor = 0;
    let mut totals = BTreeMap::<String, (i128, i128)>::new();
    let (mut applied, mut pending, mut standard) = (0u64, 0u64, 0u64);
    loop {
        let rows=sqlx::query("SELECT b.*,x.journal,x.paid,o.wallet,o.side,o.symbol,o.uid owner,o.venue,f.created*1000+f.subsecond_ms fill_ms,
            (SELECT free_after FROM movements WHERE seq=b.opening_witness AND uid=o.uid AND wallet=CASE o.venue WHEN 'perp' THEN 'futures' ELSE 'spot' END AND asset='BNB') first_balance,
            (SELECT free_after FROM movements WHERE seq=b.closing_witness AND uid=o.uid AND wallet='spot' AND asset='BNB') last_balance
            FROM bnb_fee_fills b JOIN trade_fill_fees x ON x.fill_seq=b.fill_seq AND x.order_id=b.order_id JOIN orders o ON o.id=b.order_id JOIN fills f ON f.seq=b.fill_seq
            WHERE b.seq>? ORDER BY b.seq LIMIT 128").bind(cursor).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            cursor = r.get("seq");
            let uid = r.get::<&str, _>("uid");
            let order = r.get::<&str, _>("order_id");
            let wallet = r.get::<&str, _>("wallet");
            let venue = r.get::<&str, _>("venue");
            let futures = venue == "perp";
            let asset = asset_for(venue, r.get("side"), r.get("symbol"));
            let normal = r.get::<i64, _>("normal");
            let amount = r.get::<i64, _>("bnb");
            let at = r.get::<i64, _>("at_ms");
            let journal = r.get::<&str, _>("journal");
            let state = r.get::<&str, _>("state");
            let reason = r.get::<&str, _>("reason");
            let settled = r.get::<Option<i64>, _>("settled_ms");
            let immediate = matches!(wallet, "spot" | "futures");
            let direct = wallet == "spot" && asset == "BNB";
            let ok = state == "applied";
            match state {
                "applied" => applied += 1,
                "pending" => pending += 1,
                _ => standard += 1,
            }
            check.require(
                uid == r.get::<&str, _>("owner")
                    && ((futures && wallet == "futures")
                        || (venue == "spot"
                            && (wallet == "spot"
                                || wallet == format!("margin:{}", r.get::<&str, _>("symbol")))))
                    && Some(at) == r.get::<Option<i64>, _>("fill_ms"),
                journal,
                "BNB 手续费成交归属和时间",
            );
            let aq = (
                r.get::<i64, _>("asset_rate"),
                r.get::<i64, _>("asset_through"),
            );
            let bq = (r.get::<i64, _>("bnb_rate"), r.get::<i64, _>("bnb_through"));
            let (a, b) = if asset == "BNB" {
                ((SCALE, 0), (SCALE, 0))
            } else {
                (
                    bnb::average(c, asset, at, aq.1).await?,
                    bnb::average(c, "BNB", at, bq.1).await?,
                )
            };
            check.require(
                a == aq && b == bq && amount == rounded(normal, a.0, b.0, futures),
                journal,
                "BNB 行情窗口、折扣与取整",
            );
            let opening = r.get::<Option<i64>, _>("opening_cash");
            let closing = r.get::<Option<i64>, _>("closing_cash");
            let usable = opening.is_some_and(|n| amount > 0 && n >= amount);
            let was_closed = closing.is_some();
            let timing = match state {
                "applied" => {
                    reason.is_empty()
                        && usable
                        && (immediate || closing.is_some_and(|n| n >= amount))
                        && settled.is_some_and(|ms| {
                            ms >= at && ms - at < bnb::DEADLINE && (!immediate || ms == at)
                        })
                }
                "pending" => {
                    !immediate && usable && reason.is_empty() && settled.is_none() && !was_closed
                }
                "standard" => {
                    settled.is_some_and(|ms| ms >= at && (was_closed || ms == at))
                        && match reason {
                            "balance" => closing.or(opening).is_some_and(|n| amount > n),
                            "price" => a.0 == 0 || b.0 == 0,
                            "precision" => a.0 > 0 && b.0 > 0 && amount == 0,
                            "expired" => was_closed && settled.unwrap_or(0) - at >= bnb::DEADLINE,
                            "restricted" => was_closed,
                            "chain" | "capacity" => amount > 0,
                            _ => false,
                        }
                }
                _ => false,
            };
            check.require(
                timing
                    && (!was_closed || (!immediate && usable))
                    && witness(&r, "opening_cash", "opening_witness", "first_balance")
                    && witness(&r, "closing_cash", "closing_witness", "last_balance"),
                journal,
                "BNB 可用余额和结算状态",
            );
            let payment = r.get::<Option<i64>, _>("payment_move");
            let refund = r.get::<Option<i64>, _>("refund_move");
            let target = format!("{journal}/bnb");
            let legs=sqlx::query("SELECT seq,uid,wallet,asset,reason,free_delta,held_delta,free_after FROM movements WHERE ref=?
                AND reason IN('BNB抵扣成交手续费','平台BNB成交手续费','逐仓返还成交手续费','平台退回逐仓成交手续费')").bind(&target).fetch_all(&mut *c).await?;
            let mut valid = payment.is_some() == ok && refund.is_some() == (ok && !immediate);
            if ok {
                let last_cash = closing.or(opening);
                if direct {
                    let reference:Option<(i64,i64)>=sqlx::query_as("SELECT seq,free_after FROM movements WHERE ref=? AND uid=? AND wallet='spot' AND asset='BNB' AND reason='成交手续费' AND free_delta=? AND held_delta=0")
                        .bind(journal).bind(uid).bind(-amount).fetch_optional(&mut *c).await?;
                    valid &= reference.is_some_and(|(n, after)| {
                        Some(n) == payment && after.checked_add(amount) == last_cash
                    });
                } else {
                    let expected = [
                        (
                            uid,
                            if futures { "futures" } else { "spot" },
                            "BNB",
                            bnb::PAYMENT,
                            -amount,
                            payment,
                        ),
                        (POOL, TREASURY, "BNB", bnb::RECEIPT, amount, None),
                        (POOL, TREASURY, asset, bnb::RETURN, -normal, None),
                        (uid, wallet, asset, bnb::REFUND, normal, refund),
                    ];
                    for (owner, pocket, coin, kind, delta, movement) in
                        expected.into_iter().take(if immediate { 2 } else { 4 })
                    {
                        valid &= legs.iter().any(|m| {
                            m.get::<&str, _>("uid") == owner
                                && m.get::<&str, _>("wallet") == pocket
                                && m.get::<&str, _>("asset") == coin
                                && m.get::<&str, _>("reason") == kind
                                && m.get::<i64, _>("free_delta") == delta
                                && m.get::<i64, _>("held_delta") == 0
                                && movement.is_none_or(|n| m.get::<i64, _>("seq") == n)
                                && (kind != bnb::PAYMENT
                                    || m.get::<i64, _>("free_after").checked_add(amount)
                                        == last_cash)
                        });
                    }
                    *treasury.entry("BNB".into()).or_default() += i128::from(amount);
                    if !immediate {
                        *treasury.entry(asset.into()).or_default() -= i128::from(normal);
                    }
                }
                let entry = totals.entry(order.to_owned()).or_default();
                entry.0 += i128::from(if immediate { r.get("paid") } else { normal });
                entry.1 += i128::from(amount);
            }
            valid &= legs.len()
                == if !ok || direct {
                    0
                } else if immediate {
                    2
                } else {
                    4
                };
            check.require(valid, journal, "BNB 实付、专户入账与逐仓返还流水");
        }
    }
    let orphan:i64=sqlx::query_scalar("SELECT COUNT(*) FROM movements m WHERE m.reason IN('BNB抵扣成交手续费','平台BNB成交手续费','逐仓返还成交手续费','平台退回逐仓成交手续费')
        AND NOT EXISTS(SELECT 1 FROM trade_fill_fees x JOIN bnb_fee_fills b ON b.fill_seq=x.fill_seq AND b.order_id=x.order_id WHERE x.journal=substr(m.ref,1,length(m.ref)-4) AND m.ref=x.journal||'/bnb' AND b.state='applied')").fetch_one(&mut *c).await?;
    check.require(orphan == 0, "BNB", "存在无成交凭证的抵扣流水");
    let mut rows = sqlx::query("SELECT * FROM bnb_fee_order_totals").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let order = r.get::<&str, _>("order_id");
        check.require(
            totals.remove(order) == Some((wide(&r, "native_offset")?, wide(&r, "bnb_paid")?)),
            order,
            "委托实付币种累计",
        );
    }
    check.require(totals.is_empty(), "BNB", "存在缺失的抵扣累计");
    Ok(
        json!({"applied":applied,"pending":pending,"standard":standard,"mismatches":check.count-counts_before}),
    )
}
