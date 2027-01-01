use super::*;
use crate::trade::commissions::xlan;

pub(super) async fn inspect(
    c: &mut SqliteConnection,
    check: &mut Check,
    treasury: &mut BTreeMap<String, i128>,
) -> Result<Value> {
    let start = check.count;
    let present: i64 = sqlx::query_scalar(xlan::SCHEMA).fetch_one(&mut *c).await?;
    if present != 2 {
        let evidence: bool = sqlx::query_scalar(xlan::EVIDENCE).fetch_one(c).await?;
        check.require(present == 0 && !evidence, "XLAN", "缺少星澜币账本");
        return Ok(Value::Null);
    }
    let invalid: bool = sqlx::query_scalar(xlan::INVALID_POSTINGS)
        .fetch_one(&mut *c)
        .await?;
    check.require(!invalid, "XLAN", "星澜币资金流水、手续费返还或钱包归属异常");
    let columns: i64 = sqlx::query_scalar(xlan::rules::COLUMNS)
        .fetch_one(&mut *c)
        .await?;
    let modern_rules = columns == 6;
    let guards: i64 = sqlx::query_scalar(xlan::holding::SCHEMA)
        .fetch_one(&mut *c)
        .await?;
    let protected = guards == xlan::holding::COMPLETE;
    let valid_guard = match guards {
        0 => {
            !sqlx::query_scalar::<_, bool>(xlan::holding::TRACES)
                .fetch_one(&mut *c)
                .await?
        }
        xlan::holding::COMPLETE if modern_rules => {
            !sqlx::query_scalar::<_, bool>(xlan::holding::INVALID)
                .fetch_one(&mut *c)
                .await?
        }
        _ => false,
    };
    check.require(
        valid_guard,
        "XLAN",
        "持币保护规则、历史分界或实际抵扣超出限制",
    );
    let (fee_mode, projection) = if modern_rules {
        check.require(
            !sqlx::query_scalar::<_, bool>(&xlan::rules::invalid(protected))
                .fetch_one(&mut *c)
                .await?,
            "XLAN",
            "抵扣设置、变更记录或每日额度异常",
        );
        (
            "CASE WHEN o.venue='perp' THEN COALESCE(p.perp_mode,p.mode)
          WHEN o.wallet LIKE 'margin:%' THEN COALESCE(p.margin_mode,p.mode) ELSE p.mode END",
            "p.margin_mode,p.perp_mode,p.reserve,p.daily_limit",
        )
    } else {
        check.require(
            columns == 0
                && !sqlx::query_scalar::<_, bool>(xlan::rules::TRACES)
                    .fetch_one(&mut *c)
                    .await?,
            "XLAN",
            "星澜币限额账本不完整",
        );
        let bad_settings:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM xlan_preferences p WHERE
      NOT EXISTS(SELECT 1 FROM audit a WHERE a.actor=p.uid AND a.action='set_xlan_mode' AND a.target=CAST(p.seq AS TEXT) AND a.reason=p.mode)
      OR p.mode=COALESCE((SELECT mode FROM xlan_preferences WHERE uid=p.uid AND seq<p.seq ORDER BY seq DESC LIMIT 1),'off')
      OR p.after_fill<COALESCE((SELECT after_fill FROM xlan_preferences WHERE uid=p.uid AND seq<p.seq ORDER BY seq DESC LIMIT 1),0)
      OR (p.after_fill<>0 AND NOT EXISTS(SELECT 1 FROM fills WHERE seq=p.after_fill)))
      OR EXISTS(SELECT 1 FROM audit a WHERE a.action='set_xlan_mode' AND NOT EXISTS(SELECT 1 FROM xlan_preferences p
          WHERE p.uid=a.actor AND p.seq=CAST(a.target AS INTEGER) AND p.mode=a.reason))").fetch_one(&mut *c).await?;
        check.require(!bad_settings, "XLAN", "账户设置及生效顺序异常");
        (
            "p.mode",
            "NULL margin_mode,NULL perp_mode,0 reserve,NULL daily_limit",
        )
    };
    let missing:i64=sqlx::query_scalar(&format!("SELECT COUNT(*) FROM trade_fill_fees f JOIN orders o ON o.id=f.order_id
        LEFT JOIN xlan_settlements s ON s.fill_seq=f.fill_seq AND s.order_id=f.order_id
        WHERE s.preference IS NOT (SELECT CASE WHEN {fee_mode}<>'off' AND f.paid>0 THEN p.seq END FROM xlan_preferences p
        WHERE p.uid=o.uid AND p.after_fill<f.fill_seq ORDER BY p.after_fill DESC,p.seq DESC LIMIT 1)")).fetch_one(&mut *c).await?;
    check.require(missing == 0, "XLAN", "收费成交与星澜币偏好版本不符");
    let holding_column = if protected {
        "p.holding_rule"
    } else {
        "NULL holding_rule"
    };
    let modern = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='launch_events')",
    )
    .fetch_one(&mut *c)
    .await?;
    let locked = if modern {
        check.require(
            !sqlx::query_scalar::<_, bool>(crate::launchpool::BAD_LOCKS)
                .fetch_one(&mut *c)
                .await?,
            "XLAN",
            "奖励池冻结与流水不符",
        );
        "COALESCE((SELECT m.held_after FROM launch_events e JOIN movements m ON m.seq=e.lock_move
         WHERE e.uid=s.uid AND e.lock_move IS NOT NULL AND e.after_fill<s.fill_seq ORDER BY e.after_fill DESC,e.seq DESC LIMIT 1),0)"
    } else {
        check.require(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM movements WHERE asset='XLAN' AND held_delta<>0)",
            )
            .fetch_one(&mut *c)
            .await?,
            "XLAN",
            "奖励池冻结明细缺失",
        );
        "0"
    };
    let guard_start: i64 = if protected {
        sqlx::query_scalar(
            "SELECT COALESCE((SELECT settlements FROM xlan_holding_start WHERE singleton=1),-1)",
        )
        .fetch_one(&mut *c)
        .await?
    } else {
        0
    };
    let mut balances = BTreeMap::<String, i64>::new();
    let mut daily = BTreeMap::<(String, i64), i64>::new();
    let mut refunds = BTreeMap::<String, i128>::new();
    let (mut issued, mut burned, mut cursor, mut count) = (0i64, 0i64, 0i64, 0u64);
    loop {
        let rows=sqlx::query(&format!("SELECT s.*,{locked} locked,o.symbol,o.venue,o.wallet,o.side,p.mode,{projection},{holding_column},f.created*1000+f.subsecond_ms fill_ms,x.paid fee,
          b.seq IS NOT NULL priority FROM xlan_settlements s JOIN orders o ON o.id=s.order_id AND o.uid=s.uid
          JOIN trade_fill_fees x ON x.order_id=s.order_id AND x.fill_seq=s.fill_seq JOIN fills f ON f.seq=x.fill_seq
          JOIN xlan_preferences p ON p.seq=s.preference AND p.uid=s.uid
          LEFT JOIN bnb_fee_fills b ON b.order_id=s.order_id AND b.fill_seq=s.fill_seq
          WHERE s.seq>? ORDER BY s.seq LIMIT 128")).bind(cursor).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            count += 1;
            cursor = row.get("seq");
            let id = row.get::<&str, _>("id");
            let owner = row.get::<String, _>("uid");
            let asset = asset_for(row.get("venue"), row.get("side"), row.get("symbol"));
            let paid = row.get::<i64, _>("fee");
            let at = row.get::<i64, _>("fill_ms");
            let bnb = row.get::<bool, _>("priority");
            let through = row.get::<i64, _>("observed_ms");
            let quote = if bnb {
                (0, 0)
            } else {
                bnb::average(c, asset, at, through).await?
            };
            check.require(
                at == row.get::<i64, _>("at_ms")
                    && paid == row.get::<i64, _>("paid")
                    && asset == row.get::<&str, _>("asset")
                    && quote == (row.get("rate"), through),
                id,
                "手续费币种、原始金额或参考价不符",
            );
            let used = daily
                .entry((owner.clone(), xlan::rules::day(at)))
                .or_default();
            let prior = balances.entry(owner).or_default();
            let held: i64 = row.get("locked");
            check.require((0..=*prior).contains(&held), id, "抵扣时点的冻结数量不符");
            let rules = xlan::rules::Rules::row(&row);
            let mode = rules.scope(row.get("venue"), row.get("wallet"));
            let free = prior.saturating_sub(held);
            let (delta, refund, status) = xlan::calculate(
                mode,
                paid,
                quote.0,
                rules.spendable(free, *used, held),
                issued,
                bnb,
            );
            if protected {
                let guarded = row.get::<Option<i64>, _>("holding_floor");
                check.require(
                    if cursor <= guard_start {
                        guarded.is_none()
                    } else {
                        guarded == Some(rules.floor(*prior))
                    },
                    id,
                    "持币保护门槛与成交前持有量不符",
                );
            }
            *used -= delta.min(0);
            if modern_rules && let Some(recorded) = row.get::<Option<i64>, _>("free_before") {
                check.require(
                    recorded == free && row.get::<Option<i64>, _>("spent_after") == Some(*used),
                    id,
                    "星澜币可用余额或当日累计抵扣不符",
                );
            }
            check.require(
                *prior == row.get::<i64, _>("before_amount")
                    && delta == row.get::<i64, _>("delta")
                    && refund == row.get::<i64, _>("refund")
                    && status == row.get::<&str, _>("status"),
                id,
                "星澜币逐笔计提或抵扣不符",
            );
            *prior += delta;
            issued += delta.max(0);
            burned -= delta.min(0);
            if refund > 0 {
                *treasury.entry(asset.into()).or_default() -= i128::from(refund);
                *refunds.entry(asset.into()).or_default() += i128::from(refund);
            }
            check.require(
                issued == row.get::<i64, _>("issued_after")
                    && burned == row.get::<i64, _>("burned_after"),
                id,
                "星澜币发行和销毁累计不符",
            );
        }
    }
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM xlan_settlements")
        .fetch_one(&mut *c)
        .await?;
    check.require(total as u64 == count, "XLAN", "星澜币凭证缺少成交或授权");
    let wallets: Vec<(String, i64)> =
        sqlx::query_as("SELECT uid,free+held FROM wallets WHERE asset='XLAN'")
            .fetch_all(&mut *c)
            .await?;
    for (owner, free) in wallets {
        check.require(
            balances.remove(&owner).unwrap_or_default() == free,
            &owner,
            "星澜币持有总量不符",
        );
    }
    check.require(
        balances.values().all(|n| *n == 0),
        "XLAN",
        "星澜币资金账户缺失",
    );
    Ok(
        json!({"mismatches":check.count-start,"entries":count,"issued":fmt(issued),"burned":fmt(burned),"circulating":fmt(issued-burned),
        "refunds":refunds.into_iter().map(|(asset,amount)|json!({"asset":asset,"amount":fmt_wide(amount)})).collect::<Vec<_>>() }),
    )
}
