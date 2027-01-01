use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::{collections::BTreeMap, path::Path};
use tokio::sync::Semaphore;
#[path = "bnb_audit.rs"]
mod bnb_audit;
#[path = "xlan_audit.rs"]
mod xlan_audit;

#[derive(Default)]
struct Check {
    count: u64,
    issues: Vec<Value>,
}
impl Check {
    fn require(&mut self, ok: bool, id: &str, detail: &str) {
        if !ok {
            self.count += 1;
            if self.issues.len() < 30 {
                self.issues.push(json!({"id":id,"issue":detail}));
            }
        }
    }
}
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let mut check = Check::default();
    let invalid:i64=sqlx::query_scalar("SELECT COUNT(*) FROM trade_fee_schedules s WHERE
        s.previous IS NOT (SELECT MAX(p.seq) FROM trade_fee_schedules p WHERE p.venue=s.venue AND p.symbol=s.symbol AND p.seq<s.seq)
        OR NOT EXISTS(SELECT 1 FROM audit a WHERE a.action='set_trade_fees' AND a.target=CAST(s.seq AS TEXT) AND a.actor=s.actor)")
        .fetch_one(&mut *c).await?;
    check.require(invalid == 0, "schedules", "费率发布记录与版本顺序");
    let missing:i64=sqlx::query_scalar("WITH sides AS (
        SELECT f.seq,x.order_id FROM trade_order_fees x JOIN orders o ON o.id=x.order_id AND o.side='buy'
        JOIN fills f ON f.buy=x.order_id AND f.seq>(SELECT MIN(after_fill) FROM trade_order_fee_editions WHERE order_id=x.order_id)
        UNION ALL SELECT f.seq,x.order_id FROM trade_order_fees x JOIN orders o ON o.id=x.order_id AND o.side='sell'
        JOIN fills f ON f.sell=x.order_id AND f.seq>(SELECT MIN(after_fill) FROM trade_order_fee_editions WHERE order_id=x.order_id))
        SELECT COUNT(*) FROM sides s WHERE NOT EXISTS(SELECT 1 FROM trade_fill_fees p WHERE p.fill_seq=s.seq AND p.order_id=s.order_id)")
        .fetch_one(&mut *c).await?;
    check.require(missing == 0, "fills", "适用费率的成交缺少手续费凭证");
    let invalid_editions:i64=sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM trade_order_fee_editions e JOIN orders o ON o.id=e.order_id
        JOIN trade_fee_schedules s ON s.seq=e.revision LEFT JOIN fills f ON f.seq=e.after_fill
        WHERE o.symbol<>s.symbol OR o.venue<>s.venue OR (e.after_fill<>0 AND CASE o.side WHEN 'buy' THEN f.buy ELSE f.sell END IS NOT o.id)
        OR NOT EXISTS(SELECT 1 FROM trade_order_fees x WHERE x.order_id=e.order_id))
        +(SELECT COUNT(*) FROM trade_order_fees x WHERE x.revision IS NOT (SELECT revision FROM trade_order_fee_editions e WHERE e.order_id=x.order_id ORDER BY after_fill DESC LIMIT 1))")
        .fetch_one(&mut *c).await?;
    check.require(invalid_editions == 0, "editions", "委托费率与生效成交边界");
    let records="SELECT x.*, f.quantity,f.price,f.symbol fill_symbol,f.venue fill_venue,f.buy,f.sell,f.taker_side,o.side,o.symbol os,o.venue ov,o.wallet,o.intent,
        s.maker_ppm,s.taker_ppm,s.venue sv,s.symbol ss,t.remainder,t.paid paid_total,t.waived waived_total,
        d.preference,d.normal,d.bnb,d.state bnb_state,
        CASE WHEN o.venue='spot' THEN (SELECT CASE WHEN p.enabled THEN p.seq END FROM bnb_fee_preferences p
          WHERE p.uid=o.uid AND p.after_fill<x.fill_seq ORDER BY p.after_fill DESC,p.seq DESC LIMIT 1)
          ELSE (SELECT CASE WHEN p.futures_enabled THEN p.seq END FROM bnb_fee_preferences p WHERE p.uid=o.uid AND p.futures_enabled IS NOT NULL
                AND p.after_fill<x.fill_seq ORDER BY p.after_fill DESC,p.seq DESC LIMIT 1) END eligible,
        (SELECT revision FROM trade_order_fee_editions e WHERE e.order_id=x.order_id AND e.after_fill<x.fill_seq ORDER BY after_fill DESC LIMIT 1) active_revision,
        CASE WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END fee_asset,
        (SELECT COUNT(*) FROM movements m WHERE m.ref=x.journal AND m.reason IN ('成交手续费','平台成交手续费')) legs,
        EXISTS(SELECT 1 FROM movements m WHERE m.ref=x.journal AND m.reason IN ('成交手续费','平台成交手续费') AND m.reason='成交手续费'
          AND m.uid=o.uid AND m.wallet=o.wallet AND m.asset=CASE WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END
          AND m.free_delta=-x.paid AND m.held_delta=0 AND (x.available IS NULL OR m.free_after=x.available-x.paid)) debit_ok,
        EXISTS(SELECT 1 FROM movements m WHERE m.ref=x.journal AND m.reason IN ('成交手续费','平台成交手续费') AND m.reason='平台成交手续费'
          AND m.uid='@reserve' AND m.wallet='commissions' AND m.asset=CASE WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END
          AND m.free_delta=x.paid AND m.held_delta=0) credit_ok,
        (SELECT free_after FROM movements m WHERE m.seq=x.balance_seq AND m.uid=o.uid AND m.wallet='futures' AND m.asset='USDT') cash_witness
        FROM trade_fill_fees x JOIN fills f ON f.seq=x.fill_seq JOIN orders o ON o.id=x.order_id
        JOIN trade_fee_schedules s ON s.seq=x.revision JOIN trade_order_fees t ON t.order_id=x.order_id
        LEFT JOIN bnb_fee_fills d ON d.fill_seq=x.fill_seq AND d.order_id=x.order_id ORDER BY x.order_id,x.fill_seq";
    let mut rows = sqlx::query(records).fetch(&mut *c);
    let mut treasury = BTreeMap::<String, i128>::new();
    let mut previous = String::new();
    let (mut carry, mut paid_sum, mut waived_sum) = (0i64, 0i128, 0i128);
    let mut recorded = (0i64, 0i128, 0i128);
    let mut count = 0u64;
    while let Some(r) = rows.try_next().await? {
        let order = r.get::<&str, _>("order_id");
        let journal = r.get::<&str, _>("journal");
        if order != previous {
            check.require(
                (carry, paid_sum, waived_sum) == recorded,
                &previous,
                "委托累计与逐笔手续费",
            );
            previous = order.into();
            (carry, paid_sum, waived_sum) = (0, 0, 0);
            recorded = (
                r.get("remainder"),
                wide(&r, "paid_total")?,
                wide(&r, "waived_total")?,
            );
        }
        let venue = r.get::<&str, _>("venue");
        let side = r.get::<&str, _>("side");
        let symbol = r.get::<&str, _>("symbol");
        let taker = r.get::<Option<&str>, _>("taker_side");
        let rev = r.get::<i64, _>("revision");
        check.require(
            taker.is_some()
                && r.get::<&str, _>(if side == "buy" { "buy" } else { "sell" }) == order
                && venue == r.get::<&str, _>("fill_venue")
                && symbol == r.get::<&str, _>("fill_symbol")
                && venue == r.get::<&str, _>("ov")
                && venue == r.get::<&str, _>("sv")
                && symbol == r.get::<&str, _>("os")
                && symbol == r.get::<&str, _>("ss")
                && r.get::<Option<i64>, _>("active_revision") == Some(rev),
            journal,
            "成交归属与当时费率",
        );
        let quantity = r.get::<i64, _>("quantity");
        let basis = if venue == "spot" && side == "buy" {
            i128::from(quantity)
        } else {
            i128::from(quantity) * i128::from(r.get::<i64, _>("price")) / i128::from(SCALE)
        };
        let rate = r.get::<i64, _>(if taker == Some(side) {
            "taker_ppm"
        } else {
            "maker_ppm"
        });
        let exact = basis * i128::from(rate) + i128::from(carry);
        let due = exact / i128::from(DEN);
        let paid = r.get::<i64, _>("paid");
        let waived = r.get::<i64, _>("waived");
        let cash = r.get::<Option<i64>, _>("available");
        let close = venue == "perp" && r.get::<&str, _>("intent") == "close" && due > 0;
        let expected_discount = r.get::<Option<i64>, _>("eligible").filter(|_| due > 0);
        check.require(
            expected_discount == r.get::<Option<i64>, _>("preference")
                && r.get::<Option<i64>, _>("normal").map(i128::from)
                    == expected_discount.map(|_| due),
            journal,
            "成交时的 BNB 设置与原价",
        );
        let standard = cash.map_or(due, |n| due.min(i128::from(n)));
        let immediate = matches!(r.get::<&str, _>("wallet"), "spot" | "futures")
            && r.get::<Option<&str>, _>("bnb_state") == Some("applied");
        let actual = if immediate {
            if r.get::<&str, _>("fee_asset") == "BNB" {
                i128::from(r.get::<i64, _>("bnb"))
            } else {
                0
            }
        } else {
            standard
        };
        check.require(
            carry == r.get::<i64, _>("carry_in")
                && exact % i128::from(DEN) == i128::from(r.get::<i64, _>("carry_out"))
                && i128::from(waived) == if immediate { 0 } else { due - standard }
                && close == cash.is_some()
                && i128::from(paid) == actual,
            journal,
            "逐笔计费、尾数与平仓减免",
        );
        if let Some(cash) = cash {
            check.require(
                r.get::<Option<i64>, _>("cash_witness") == Some(cash),
                journal,
                "平仓扣费前可用余额凭据",
            );
        }
        check.require(
            if paid == 0 {
                r.get::<i64, _>("legs") == 0
            } else {
                r.get::<i64, _>("legs") == 2
                    && r.get::<bool, _>("credit_ok")
                    && r.get::<bool, _>("debit_ok")
            },
            journal,
            "手续费双边资金流水",
        );
        carry = (exact % i128::from(DEN)) as i64;
        paid_sum += i128::from(paid);
        waived_sum += i128::from(waived);
        *treasury.entry(r.get::<String, _>("fee_asset")).or_default() += i128::from(paid);
        count += 1;
    }
    drop(rows);
    check.require(
        (carry, paid_sum, waived_sum) == recorded,
        &previous,
        "委托累计与逐笔手续费",
    );
    let orphans:i64=sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM movements m WHERE m.reason IN ('成交手续费','平台成交手续费') AND NOT EXISTS(
        SELECT 1 FROM trade_fill_fees x WHERE x.journal=m.ref))+(SELECT COUNT(*) FROM movements m WHERE uid='@reserve' AND wallet='commissions' AND reason NOT IN('平台成交手续费','平台BNB成交手续费','平台退回逐仓成交手续费','平台退回星澜币抵扣手续费','平台退回VIP手续费','平台划出邀请分成'))
        +(SELECT COUNT(*) FROM trade_order_fees t WHERE (t.remainder<>0 OR t.paid<>'0' OR t.waived<>'0') AND NOT EXISTS(SELECT 1 FROM trade_fill_fees f WHERE f.order_id=t.order_id))")
        .fetch_one(&mut *c).await?;
    check.require(orphans == 0, "ledger", "手续费流水与来源");
    let discounts = bnb_audit::inspect(c, &mut check, &mut treasury).await?;
    let platform = xlan_audit::inspect(c, &mut check, &mut treasury).await?;
    let (vip_result, valid_vip) = vip::inspect(c, &mut treasury).await?;
    check.require(valid_vip, "VIP", "等级、累计成交额和返费流水");
    let (invite, valid_invite) = crate::invite::inspect(c, &mut treasury).await?;
    check.require(valid_invite, "invite", "邀请关系、分成比例和到账流水");
    let cash: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT asset,free,held FROM wallets WHERE uid=? AND wallet=?")
            .bind(POOL)
            .bind(TREASURY)
            .fetch_all(&mut *c)
            .await?;
    let totals: Vec<_> = treasury
        .iter()
        .map(|(a, n)| json!({"asset":a,"paid":fmt_wide(*n)}))
        .collect();
    for (coin, free, held) in cash {
        check.require(
            held == 0 && treasury.remove(&coin).unwrap_or(0) == i128::from(free),
            &coin,
            "平台手续费账户余额",
        );
    }
    check.require(
        treasury.values().all(|n| *n == 0),
        "treasury",
        "缺少手续费账户",
    );
    let lists = crate::spot_conditions::lists::audit(c).await?;
    Ok(
        json!({"mismatches":check.count+lists["mismatches"].as_u64().unwrap_or(0),"issues":check.issues,"entries":count,"missing":missing,"totals":totals,"orderLists":lists,"bnbDiscounts":discounts,"xlan":platform,"vip":vip_result,"invite":invite}),
    )
}
static ACTIVE: Semaphore = Semaphore::const_new(1);
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let _guard = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("交易手续费正在核对"))?;
    Ok(Json(inspect(&mut c).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    bnb::archive(&mut c).await?;
    let mut tx = c.begin().await?;
    let result = inspect(&mut tx).await?;
    println!("{result}");
    ensure(result["mismatches"] == 0, "手续费对账存在差异")
}
