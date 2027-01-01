use super::*;
// Fee evidence is selected at the fill boundary even when the actual asset
// (margin BNB vs the native fee) is known only after a subsequent settlement.
const BASE: &str="SELECT m.seq member,m.uid guest,l.owner,
 CASE WHEN o.venue='perp' THEN l.perp ELSE l.spot END share,
 CASE WHEN o.venue='perp' THEN 'perp' WHEN o.wallet='spot' THEN 'spot' ELSE 'margin' END market,
 p.seq policy,peer.uid counterparty,a.device host_device,g.device guest_device,
 (a.restricted OR g.restricted) restricted,COALESCE((SELECT x.before_amount+x.delta FROM xlan_settlements x
 WHERE x.uid=l.owner AND x.fill_seq<t.fill_seq ORDER BY x.fill_seq DESC LIMIT 1),0) held,
 o.side,o.venue,o.symbol,t.paid,b.state,b.bnb,COALESCE(x.refund,0) discount,COALESCE(v.refund,0) vip,
 MAX(f.created*1000+COALESCE(f.subsecond_ms,0),COALESCE(b.settled_ms,0)) at_ms
 FROM trade_fill_fees t JOIN orders o ON o.id=t.order_id JOIN invite_members m ON m.uid=o.uid AND m.after_fill<t.fill_seq
 JOIN invite_links l ON l.code=m.code JOIN fills f ON f.seq=t.fill_seq
 JOIN orders peer ON peer.id=CASE WHEN o.side='buy' THEN f.sell ELSE f.buy END
 JOIN invite_programs p ON p.seq=(SELECT seq FROM invite_programs WHERE after_fill<t.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1) AND p.active
 JOIN invite_risk a ON a.seq=(SELECT seq FROM invite_risk WHERE uid=l.owner AND after_fill<t.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1)
 JOIN invite_risk g ON g.seq=(SELECT seq FROM invite_risk WHERE uid=m.uid AND after_fill<t.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1)
 LEFT JOIN bnb_fee_fills b ON b.fill_seq=t.fill_seq AND b.order_id=t.order_id
 LEFT JOIN xlan_settlements x ON x.fill_seq=t.fill_seq AND x.order_id=t.order_id
 LEFT JOIN vip_entries e ON e.fill_seq=t.fill_seq AND e.order_id=t.order_id LEFT JOIN vip_rebates v ON v.id=e.id
 WHERE t.fill_seq=? AND t.order_id=? AND b.state IS NOT 'pending' AND (t.paid>0 OR b.state='applied')";

pub(super) fn bracket(xlan: i64) -> i64 {
    if xlan >= 5 * SCALE {
        20
    } else if xlan >= SCALE / 2 {
        15
    } else {
        10
    }
}
fn split(net: i64, rate: i64, share: i64, ok: bool) -> Result<(i64, i64)> {
    ensure(
        net >= 0 && (0..=10).contains(&share) && [10, 15, 20].contains(&rate),
        "邀请返佣金额需要核对",
    )?;
    if !ok {
        return Ok((0, 0));
    }
    Ok((mul(net, rate - share, 100)?, mul(net, share, 100)?))
}
pub async fn settle(c: &mut SqliteConnection, fill: i64, order: &str) -> Result<()> {
    let Some(r) = sqlx::query(BASE)
        .bind(fill)
        .bind(order)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(());
    };
    let owner = r.get::<&str, _>("owner");
    let guest = r.get::<&str, _>("guest");
    let reason = if r.get::<&str, _>("counterparty") == owner {
        "direct"
    } else if r.get::<bool, _>("restricted") {
        "restricted"
    } else if r.get::<&str, _>("host_device").is_empty()
        || r.get::<&str, _>("guest_device").is_empty()
        || r.get::<&str, _>("host_device") == r.get::<&str, _>("guest_device")
    {
        "device"
    } else {
        "ok"
    };
    let held = r.get::<i64, _>("held");
    let rate = bracket(held);
    let share = r.get::<i64, _>("share");
    let (asset, gross) = if r.get::<Option<&str>, _>("state") == Some("applied") {
        ("BNB", r.get::<i64, _>("bnb"))
    } else {
        (
            crate::trade::commissions::asset_for(r.get("venue"), r.get("side"), r.get("symbol")),
            r.get::<i64, _>("paid") - r.get::<i64, _>("discount"),
        )
    };
    let basis = gross - r.get::<i64, _>("vip");
    let (a, b) = split(basis, rate, share, reason == "ok")?;
    let key = id();
    let debit = change_recorded(c, POOL, TREASURY, asset, (-a - b, 0), &key, RETURN).await?;
    let paid = change_recorded(c, owner, "funding", asset, (a, 0), &key, OWNER).await?;
    let rebate = change_recorded(c, guest, "funding", asset, (b, 0), &key, FRIEND).await?;
    sqlx::query("INSERT INTO invite_awards(id,member,owner,guest,policy,fill_seq,order_id,asset,market,basis,xlan,rate,share,reason,inviter,friend,debit,inviter_move,friend_move,at_ms)
 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
 .bind(key).bind(r.get::<i64,_>("member")).bind(owner).bind(guest).bind(r.get::<i64,_>("policy"))
 .bind(fill).bind(order).bind(asset).bind(r.get::<&str,_>("market")).bind(basis).bind(held)
 .bind(rate).bind(share).bind(reason).bind(a).bind(b).bind(debit).bind(paid).bind(rebate).bind(r.get::<i64,_>("at_ms")).execute(c).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_atoms_do_not_overdraw_or_round_up() {
        for n in [0, 1, 9, 10, 19, 39, 40, 1_000_003, i64::MAX] {
            for rate in [10, 15, 20] {
                for share in 0..=10 {
                    let (a, b) = split(n, rate, share, true).unwrap();
                    assert!(i128::from(a + b) * 100 <= i128::from(n) * i128::from(rate));
                    assert_eq!(i128::from(b), i128::from(n) * i128::from(share) / 100);
                    assert_eq!(split(n, rate, share, false).unwrap(), (0, 0));
                }
            }
        }
        assert!(split(10, 10, 11, true).is_err());
    }
    #[test]
    fn before_fill_xlan_levels() {
        assert_eq!(
            [0, SCALE / 2 - 1, SCALE / 2, 5 * SCALE - 1, 5 * SCALE].map(bracket),
            [10, 10, 15, 15, 20]
        );
    }
}
