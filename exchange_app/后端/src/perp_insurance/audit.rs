use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;

static ACTIVE: Semaphore = Semaphore::const_new(1);
#[derive(Default)]
struct Differences {
    count: u64,
    examples: Vec<Value>,
}
impl Differences {
    fn check(&mut self, ok: bool, id: &str, reason: &str) {
        if !ok {
            self.count += 1;
            if self.examples.len() < 25 {
                self.examples.push(json!({"id":id,"issue":reason}));
            }
        }
    }
}
const JOURNAL: &str =
    "m.reason IN('合约保险基金注资扣款','合约保险基金注资','合约保险基金赔付','强平保险基金到账')";
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let mut errors = Differences::default();
    let mut books = [0i128; 2];
    let source=format!("SELECT e.*,(SELECT count(*) FROM movements m WHERE {JOURNAL} AND m.ref=e.ref) legs,
        EXISTS(SELECT 1 FROM movements m WHERE {JOURNAL} AND m.ref=e.ref AND m.uid='@reserve' AND m.asset='USDT'
            AND m.wallet='insurance:'||e.bucket AND m.free_delta=e.delta AND m.held_delta=0 AND m.free_after=e.balance_after
            AND m.held_after=0 AND m.reason=CASE e.kind WHEN 'capital' THEN '合约保险基金注资' ELSE '合约保险基金赔付' END) pool_ok,
        EXISTS(SELECT 1 FROM movements m WHERE {JOURNAL} AND m.ref=e.ref AND m.uid=e.uid AND m.asset='USDT'
            AND m.wallet=CASE e.kind WHEN 'capital' THEN 'funding' ELSE 'futures' END AND m.free_delta=-e.delta AND m.held_delta=0
            AND m.reason=CASE e.kind WHEN 'capital' THEN '合约保险基金注资扣款' ELSE '强平保险基金到账' END) owner_ok,
        EXISTS(SELECT 1 FROM audit a WHERE a.action='fund_insurance' AND a.target=e.ref AND a.actor=e.uid) authorized,
        EXISTS(SELECT 1 FROM perp_liquidations l WHERE l.contract=e.contract AND l.journal=e.ref AND l.paid=-e.delta
            AND e.uid=CASE WHEN l.side='long' THEN l.seller ELSE l.buyer END AND e.bucket=CASE WHEN l.symbol='SOL' THEN 'sol' ELSE 'major' END) linked
        FROM perp_insurance_entries e ORDER BY seq");
    let mut entries = 0;
    let mut stream = sqlx::query(&source).fetch(&mut *c);
    while let Some(r) = stream.try_next().await? {
        let reference = r.get::<&str, _>("ref");
        let slot = usize::from(r.get::<&str, _>("bucket") == "sol");
        books[slot] += i128::from(r.get::<i64, _>("delta"));
        entries += 1;
        errors.check(
            books[slot] == i128::from(r.get::<i64, _>("balance_after")) && books[slot] >= 0,
            reference,
            "基金余额序列",
        );
        errors.check(
            r.get::<i64, _>("legs") == 2
                && r.get::<bool, _>("pool_ok")
                && r.get::<bool, _>("owner_ok"),
            reference,
            "基金双边流水",
        );
        errors.check(
            if r.get::<&str, _>("kind") == "capital" {
                r.get::<bool, _>("authorized")
            } else {
                r.get::<bool, _>("linked")
            },
            reference,
            "注资授权或赔付关联仓位",
        );
    }
    drop(stream);
    for (i, pool) in ["major", "sol"].into_iter().enumerate() {
        let cash = balance(c, POOL, wallet_name(pool), "USDT").await?;
        errors.check(
            (i128::from(cash.0), cash.1) == (books[i], 0),
            pool,
            "基金资金账户",
        );
    }
    let source=format!("SELECT {FIELDS},c.state,c.symbol actual_symbol,c.buyer actual_buyer,c.seller actual_seller,
       f.seq trade_seq,f.price trade_price,f.quantity trade_quantity,f.venue trade_venue,f.symbol trade_symbol,f.taker_side,f.buy,f.sell,
       ad.seq adl_seq, o.contract_id order_contract,o.uid order_owner,o.intent order_intent,o.kind order_kind,
       e.seq paid_seq,e.delta booked,e.balance_after paid_after,
       COALESCE((SELECT balance_after FROM perp_insurance_entries WHERE seq=l.basis_seq AND bucket=CASE l.symbol WHEN 'SOL' THEN 'sol' ELSE 'major' END),0) before_balance,
       (l.basis_seq=0 OR EXISTS(SELECT 1 FROM perp_insurance_entries WHERE seq=l.basis_seq AND bucket=CASE l.symbol WHEN 'SOL' THEN 'sol' ELSE 'major' END)) basis_found,
       (SELECT MAX(seq) FROM perp_insurance_entries WHERE bucket=e.bucket AND seq<e.seq) preceding,
       (SELECT price FROM mark_samples WHERE symbol=l.symbol AND observed_ms=l.sample_ms) stored_mark,
       EXISTS(SELECT 1 FROM movements m WHERE m.reason='逐仓合约盈亏结算' AND m.ref=l.journal AND m.uid=l.buyer AND m.wallet='futures' AND m.asset='USDT' AND m.free_delta=0 AND m.held_delta=c.pnl) long_ok,
       EXISTS(SELECT 1 FROM movements m WHERE m.reason='逐仓合约盈亏结算' AND m.ref=l.journal AND m.uid=l.seller AND m.wallet='futures' AND m.asset='USDT' AND m.free_delta=0 AND m.held_delta=-c.pnl) short_ok
       FROM perp_liquidations l JOIN contracts c ON c.id=l.contract LEFT JOIN fills f ON f.seq=l.fill_seq LEFT JOIN orders o ON o.id=l.risk_order
       LEFT JOIN perp_adl_executions ad ON ad.seq=l.seq LEFT JOIN perp_insurance_entries e ON e.contract=l.contract ORDER BY l.seq");
    let mut stream = sqlx::query(&source).fetch(&mut *c);
    let mut receipts = 0;
    let mut book = 0;
    let mut paid_total = 0i128;
    let mut gap_total = 0i128;
    while let Some(r) = stream.try_next().await? {
        receipts += 1;
        let id = r.get::<&str, _>("contract");
        let route = r.get::<&str, _>("route");
        let symbol = r.get::<&str, _>("symbol");
        let q = r.get::<i64, _>("quantity");
        let exit = r.get::<i64, _>("exit");
        let entry = r.get::<i64, _>("entry");
        let pnl = r.get::<i64, _>("pnl");
        let long = r.get::<&str, _>("side") == "long";
        let mark = r.get::<i64, _>("mark");
        let paid = r.get::<i64, _>("paid");
        let (raw, gap) = difference(q, entry, exit, pnl);
        let lm = r.get::<i64, _>("long_margin");
        let sm = r.get::<i64, _>("short_margin");
        errors.check(
            r.get::<&str, _>("state") == "liquidated"
                && symbol == r.get::<&str, _>("actual_symbol")
                && r.get::<&str, _>("buyer") == r.get::<&str, _>("actual_buyer")
                && r.get::<&str, _>("seller") == r.get::<&str, _>("actual_seller"),
            id,
            "仓位归属",
        );
        errors.check(
            pnl == trade::settlement_pnl(raw, lm, sm)
                && (pnl == 0 || r.get::<bool, _>("long_ok") && r.get::<bool, _>("short_ok")),
            id,
            "保证金盈亏与双边流水",
        );
        let trigger = Terms {
            quantity: r.get("trigger_quantity"),
            entry,
            long_margin: r.get("trigger_long"),
            short_margin: r.get("trigger_short"),
        };
        let value = trigger.at(mark);
        errors.check(
            trigger.quantity >= q
                && (if long {
                    value.long_equity
                } else {
                    value.short_equity
                }) <= value.maintenance,
            id,
            "强平触发条件",
        );
        errors.check(
            r.get::<Option<i64>, _>("stored_mark")
                .is_none_or(|p| p == mark),
            id,
            "风控观察价",
        );
        let eligible = route != "legacy" && gap > 0 && (raw < 0) == long;
        let before = r.get::<i64, _>("before_balance");
        errors.check(
            if eligible {
                r.get::<Option<bool>, _>("basis_found") == Some(true)
                    && i128::from(paid) == gap.min(i128::from(before))
            } else {
                paid == 0 && r.get::<Option<i64>, _>("basis_seq").is_none()
            },
            id,
            "赔付与当时可用资金",
        );
        errors.check(
            if paid > 0 {
                r.get::<Option<i64>, _>("booked") == Some(-paid)
                    && r.get::<Option<i64>, _>("paid_after") == Some(before - paid)
                    && r.get::<Option<i64>, _>("basis_seq")
                        == Some(r.get::<Option<i64>, _>("preceding").unwrap_or(0))
            } else {
                r.get::<Option<i64>, _>("paid_seq").is_none()
            },
            id,
            "赔付与唯一基金记账",
        );
        if route == "book" {
            book += 1;
            let side = if long { "sell" } else { "buy" };
            let (low, high) = trade::order_price_band(mark);
            errors.check(
                r.get::<Option<i64>, _>("trade_seq").is_some()
                    && r.get::<Option<i64>, _>("trade_price") == Some(exit)
                    && r.get::<Option<i64>, _>("trade_quantity") == Some(q)
                    && r.get::<Option<&str>, _>("trade_venue") == Some("perp")
                    && r.get::<Option<&str>, _>("trade_symbol") == Some(symbol)
                    && r.get::<Option<&str>, _>("taker_side") == Some(side)
                    && r.get::<Option<&str>, _>(side) == r.get::<Option<&str>, _>("risk_order")
                    && r.get::<Option<&str>, _>("order_contract") == Some(r.get("origin"))
                    && r.get::<Option<&str>, _>("order_owner")
                        == Some(r.get(if long { "buyer" } else { "seller" }))
                    && r.get::<Option<&str>, _>("order_intent") == Some("close")
                    && r.get::<Option<&str>, _>("order_kind") == Some("market")
                    && if long {
                        (mark..=high).contains(&exit)
                    } else {
                        (low..=mark).contains(&exit)
                    },
                id,
                "盘口成交证据与保护价",
            );
        } else {
            errors.check(
                (mark == exit || r.get::<Option<i64>, _>("adl_seq").is_some())
                    && r.get::<Option<i64>, _>("fill_seq").is_none(),
                id,
                "配对结算与盘口隔离",
            );
        }
        paid_total += i128::from(paid);
        gap_total += gap;
    }
    drop(stream);
    let (adl_count, adl_absorbed) = inspect_adl(c, &mut errors).await?;
    let bad_cancels:i64=sqlx::query_scalar("SELECT COUNT(*) FROM perp_liq_cancellations x JOIN orders o ON o.id=x.order_id
      WHERE o.uid<>x.uid OR o.venue<>'perp' OR o.intent<>'open' OR o.state<>'cancelled' OR o.reserve<>0 OR o.remaining<>x.quantity
        OR (NOT EXISTS(SELECT 1 FROM perp_liquidations l WHERE l.origin=x.origin AND l.symbol=o.symbol AND x.uid=CASE l.side WHEN 'long' THEN l.buyer ELSE l.seller END)
            AND NOT EXISTS(SELECT 1 FROM perp_risk_order_returns w JOIN perp_risk_runs r ON r.seq=w.run
                JOIN perp_risk_lots q ON q.run=r.seq AND q.contract=x.origin WHERE w.order_id=x.order_id AND r.symbol=o.symbol AND r.stage='positions'))
        OR (x.released>0 AND NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=x.order_id AND m.uid=x.uid AND m.wallet='futures'
            AND m.asset='USDT' AND m.reason='强平前撤回开仓余量' AND m.free_delta=x.released AND m.held_delta=-x.released))").fetch_one(&mut *c).await?;
    let extra_cancels:i64=sqlx::query_scalar("SELECT COUNT(*) FROM movements m WHERE m.reason='强平前撤回开仓余量' AND NOT EXISTS(
        SELECT 1 FROM perp_liq_cancellations x WHERE x.order_id=m.ref AND x.uid=m.uid AND x.released=m.free_delta)").fetch_one(&mut *c).await?;
    errors.check(
        bad_cancels == 0 && extra_cancels == 0,
        "orders",
        "强平开仓单撤回及解冻",
    );
    let foreign_cash:i64=sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM wallets WHERE uid='@reserve' AND wallet IN ('insurance:major','insurance:sol') AND (asset<>'USDT' OR held<>0))
       +(SELECT COUNT(*) FROM movements WHERE uid='@reserve' AND wallet IN ('insurance:major','insurance:sol')
           AND (asset<>'USDT' OR held_delta<>0 OR reason NOT IN ('合约保险基金注资','合约保险基金赔付')))").fetch_one(&mut *c).await?;
    errors.check(foreign_cash == 0, "wallets", "保险基金出现无关资产或业务");
    let missing:i64=sqlx::query_scalar("SELECT COUNT(*) FROM contracts c WHERE state='liquidated' AND NOT EXISTS(SELECT 1 FROM perp_liquidations l WHERE l.contract=c.id)").fetch_one(&mut *c).await?;
    errors.check(missing == 0, "contracts", "强平仓位缺少凭证");
    let orphan:i64=sqlx::query_scalar(&format!("SELECT COUNT(*) FROM movements m WHERE {JOURNAL} AND NOT EXISTS(SELECT 1 FROM perp_insurance_entries e WHERE e.ref=m.ref)")).fetch_one(&mut *c).await?;
    errors.check(orphan == 0, "movements", "无对应基金业务的流水");
    let mut refunds=sqlx::query("SELECT w.*,r.mark,c.buyer,c.seller,x.uid,r.symbol=c.symbol same_market FROM perp_risk_order_returns w
        JOIN perp_risk_runs r ON r.seq=w.run JOIN perp_liq_cancellations x ON x.order_id=w.order_id JOIN contracts c ON c.id=x.origin").fetch(&mut *c);
    while let Some(row) = refunds.try_next().await? {
        let terms = Terms::read(&row);
        let mark = row.get("mark");
        let val = terms.at(mark);
        let owner = if val.long_equity <= val.short_equity {
            "buyer"
        } else {
            "seller"
        };
        errors.check(
            row.get::<bool, _>("same_market")
                && terms.triggered(mark)
                && row.get::<&str, _>("uid") == row.get::<&str, _>(owner),
            row.get("order_id"),
            "开仓撤单触发仓位权益",
        );
    }
    drop(refunds);
    let clearing_errors=sqlx::query_scalar::<_,i64>("SELECT count(*) FROM perp_risk_runs r
        WHERE NOT EXISTS(SELECT 1 FROM mark_samples m WHERE m.symbol=r.symbol AND m.observed_ms=r.observed_ms AND m.price=r.mark)
        OR r.slices<1 OR r.checked_lots<0 OR r.book_fills<>(SELECT COUNT(*) FROM perp_risk_receipts x JOIN perp_liquidations l
            ON l.contract=x.contract WHERE x.run=r.seq AND l.route='book')
        OR ((r.stage='done')<>(r.finished_ms IS NOT NULL))
        OR (r.stage!='positions' AND EXISTS(SELECT 1 FROM perp_risk_lots q WHERE q.run=r.seq))
        OR (r.stage='done' AND EXISTS(SELECT 1 FROM perp_risk_events e WHERE e.run=r.seq))").fetch_one(&mut *c).await?;
    let queue_errors: i64=sqlx::query_scalar("SELECT
        (SELECT COUNT(*) FROM perp_risk_receipts x LEFT JOIN perp_risk_runs r ON r.seq=x.run
            LEFT JOIN perp_liquidations l ON l.contract=x.contract WHERE r.seq IS NULL OR l.contract IS NULL
            OR l.route='legacy' OR r.symbol<>l.symbol OR r.observed_ms IS NOT l.sample_ms OR r.mark<>l.mark)
        +(SELECT COUNT(*) FROM perp_risk_lots q LEFT JOIN perp_risk_runs r ON r.seq=q.run
            LEFT JOIN contracts c ON c.id=q.contract WHERE r.seq IS NULL OR c.id IS NULL OR r.symbol<>c.symbol)
        +(SELECT COUNT(*) FROM perp_risk_events e LEFT JOIN perp_risk_runs r ON r.seq=e.run LEFT JOIN fills f ON f.seq=e.fill_seq
            WHERE r.seq IS NULL OR CASE WHEN e.fill_seq IS NULL THEN e.observed_ms<>r.observed_ms OR e.price<>r.mark
            ELSE f.seq IS NULL OR f.venue<>'perp' OR f.symbol<>r.symbol OR f.price<>e.price OR f.created*1000+COALESCE(f.subsecond_ms,0)<>e.observed_ms END)
        +(SELECT COUNT(*) FROM perp_risk_waiting_marks w WHERE w.observed_ms<=COALESCE((SELECT MAX(m.observed_ms) FROM mark_samples m WHERE m.symbol=w.symbol),0)
            OR w.received_ms<w.observed_ms OR w.received_ms-w.observed_ms>90000)").fetch_one(&mut *c).await?;
    errors.check(
        clearing_errors == 0,
        "risk-runs",
        "风控批次、采样或成交笔数",
    );
    errors.check(
        queue_errors == 0,
        "risk-queue",
        "风控凭证、待复核仓位或价格事件",
    );
    Ok(
        json!({"mismatches":errors.count,"issues":errors.examples,"receipts":receipts,"bookExecutions":book,"adlExecutions":adl_count,"adlAbsorbed":fmt_wide(adl_absorbed),"fundEntries":entries,
        "covered":fmt_wide(paid_total),"uncovered":fmt_wide(gap_total-paid_total),"clearingErrors":clearing_errors,"queueErrors":queue_errors,"missingReceipts":missing,"orphanMovements":orphan}),
    )
}
async fn inspect_adl(c: &mut SqliteConnection, errors: &mut Differences) -> Result<(i64, i128)> {
    let sql="SELECT d.*,l.contract,l.origin,l.buyer,l.seller,l.symbol,l.side,l.route,l.paid,l.fill_seq,l.journal,l.mark,l.trigger_quantity,l.trigger_long,l.trigger_short,
        c.entry,c.quantity,c.exit,c.pnl,peer.entry pe,peer.quantity pq,peer.exit px,peer.pnl pp,peer.state ps,
        peer.symbol peer_symbol,peer.long_margin pl,peer.short_margin pm,peer.buyer pb,peer.seller ss,
        carried.id carry_exists,carried.entry carry_entry,carried.buyer carry_long,carried.seller carry_short,carried.symbol carry_symbol,
        (SELECT balance_after FROM perp_insurance_entries e WHERE e.seq=d.fund_seq AND e.bucket=CASE l.symbol WHEN 'SOL' THEN 'sol' ELSE 'major' END) cash_evidence,
        EXISTS(SELECT 1 FROM movements m WHERE m.ref=l.journal AND m.uid=peer.buyer AND m.reason='逐仓合约盈亏结算' AND m.held_delta=peer.pnl) peer_long_ok,
        EXISTS(SELECT 1 FROM movements m WHERE m.ref=l.journal AND m.uid=peer.seller AND m.reason='逐仓合约盈亏结算' AND m.held_delta=-peer.pnl) peer_short_ok
        FROM perp_adl_executions d JOIN perp_liquidations l ON l.seq=d.seq JOIN contracts c ON c.id=l.contract
        JOIN contracts peer ON peer.id=d.peer_closed LEFT JOIN contracts carried ON carried.id=d.carried";
    let mut stream = sqlx::query(sql).fetch(&mut *c);
    let mut count = 0;
    let mut total = 0i128;
    while let Some(r) = stream.try_next().await? {
        count += 1;
        let id = r.get::<&str, _>("contract");
        let long = r.get::<&str, _>("side") == "long";
        let symbol = r.get::<&str, _>("symbol");
        let mark = r.get("mark");
        let exit = r.get("exit");
        let q = r.get("quantity");
        let cash = r.get("available");
        let initial = Terms {
            quantity: r.get("trigger_quantity"),
            entry: r.get("entry"),
            long_margin: r.get("trigger_long"),
            short_margin: r.get("trigger_short"),
        };
        let missing = trade::adl::gap(initial, long, q, mark)?;
        total += missing;
        errors.check(
            q > 0
                && initial.quantity >= q
                && trade::adl::bankruptcy(initial, long, q)? == exit
                && missing > 0
                && trade::adl::payable(
                    initial,
                    long,
                    initial.quantity,
                    mark,
                    cash,
                    trade::quantity_step("perp", symbol),
                )? == 0
                && r.get::<&str, _>("route") == "paired"
                && r.get::<i64, _>("paid") == 0
                && r.get::<Option<i64>, _>("fill_seq").is_none(),
            id,
            "自动减仓触发、数量和破产结算价",
        );
        let fund_seq = r.get::<i64, _>("fund_seq");
        errors.check(
            if fund_seq == 0 {
                cash == 0
            } else {
                r.get::<Option<i64>, _>("cash_evidence") == Some(cash)
            },
            id,
            "自动减仓基金余额凭据",
        );
        let direct = r.get::<&str, _>("peer_closed") == id;
        let rank_q = r.get::<i64, _>("rank_quantity");
        let pm = r.get::<i64, _>(if long { "pm" } else { "pl" });
        let delta = trade::pnl_atoms(q, exit - r.get::<i64, _>("pe"));
        let signed = if long { -delta } else { delta };
        errors.check(
            rank_q >= q
                && mul(r.get("rank_margin"), q, rank_q)? == pm
                && signed >= 0
                && r.get::<i64, _>("pq") == q
                && r.get::<i64, _>("px") == exit
                && r.get::<&str, _>("peer_symbol") == symbol
                && delta == i128::from(r.get::<i64, _>("pp"))
                && (delta == 0
                    || r.get::<bool, _>("peer_long_ok") && r.get::<bool, _>("peer_short_ok")),
            id,
            "减仓对手数量、保证金与盈亏流水",
        );
        let peer_buyer = r.get::<&str, _>("pb");
        let peer_seller = r.get::<&str, _>("ss");
        let buyer = r.get::<&str, _>("buyer");
        let seller = r.get::<&str, _>("seller");
        errors.check(
            if direct {
                r.get::<Option<&str>, _>("carried").is_none()
                    && r.get::<&str, _>("peer_origin") == r.get::<&str, _>("origin")
            } else {
                r.get::<&str, _>("ps") == "settled"
                    && r.get::<Option<&str>, _>("extra_buyer") == Some(peer_buyer)
                    && r.get::<Option<&str>, _>("extra_seller") == Some(peer_seller)
                    && ![buyer, seller].contains(&peer_buyer)
                    && ![buyer, seller].contains(&peer_seller)
                    && r.get::<Option<i64>, _>("carry_entry") == Some(exit)
                    && r.get::<Option<&str>, _>("carry_symbol") == Some(symbol)
                    && r.get::<Option<&str>, _>("carry_long")
                        == Some(if long { peer_buyer } else { buyer })
                    && r.get::<Option<&str>, _>("carry_short")
                        == Some(if long { seller } else { peer_seller })
            },
            id,
            "自动减仓归属及剩余敞口接续",
        );
    }
    drop(stream);
    let wrong:i64=sqlx::query_scalar("SELECT
      (SELECT COUNT(*) FROM perp_adl_order_returns k JOIN orders o ON o.id=k.order_id
       JOIN perp_adl_executions a ON a.seq=k.execution JOIN perp_liquidations l ON l.seq=a.seq JOIN contracts p ON p.id=a.peer_closed
       WHERE o.uid<>CASE l.side WHEN 'long' THEN p.seller ELSE p.buyer END OR o.symbol<>l.symbol OR o.venue<>'perp'
       OR o.state<>'cancelled' OR o.remaining<>k.quantity OR o.reserve<>0 OR
       (k.released>0 AND NOT EXISTS(SELECT 1 FROM movements m WHERE m.ref=k.order_id AND m.uid=o.uid AND m.reason='自动减仓撤回剩余委托'
            AND m.wallet='futures' AND m.asset='USDT' AND m.free_delta=k.released AND m.held_delta=-k.released)))
      +(SELECT COUNT(*) FROM movements m WHERE m.reason='自动减仓撤回剩余委托' AND NOT EXISTS(SELECT 1 FROM perp_adl_order_returns k WHERE k.order_id=m.ref))
      +(SELECT COUNT(*) FROM perp_adl_plan_returns z JOIN exit_plans e ON e.id=z.plan_id JOIN perp_adl_executions a ON a.seq=z.execution
        JOIN contracts p ON p.id=a.peer_closed JOIN perp_liquidations l ON l.seq=a.seq WHERE e.symbol<>l.symbol
        OR e.uid<>CASE l.side WHEN 'long' THEN p.seller ELSE p.buyer END OR e.state<>'cancelled' OR e.reason<>'自动减仓撤回同合约条件单')
      +(SELECT COUNT(*) FROM perp_adl_sweeps w JOIN perp_adl_executions a ON a.seq=w.seq JOIN perp_liquidations l ON l.seq=w.seq
        JOIN contracts p ON p.id=a.peer_closed WHERE w.symbol<>l.symbol OR w.uid<>CASE l.side WHEN 'long' THEN p.seller ELSE p.buyer END
        OR NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=w.symbol AND r.stage='positions' AND r.observed_ms=l.sample_ms))")
        .fetch_one(c).await?;
    errors.check(
        wrong == 0,
        "adl-orders",
        "自动减仓撤单归属、条件单和余额返还",
    );
    Ok((count, total))
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _guard = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("已有合约保险基金对账正在运行"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let v = inspect(&mut tx).await?;
    println!("{v}");
    ensure(v["mismatches"] == 0, "合约保险基金对账存在差异")
}
