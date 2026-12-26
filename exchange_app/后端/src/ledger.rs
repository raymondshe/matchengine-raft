use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio::sync::Semaphore;

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        eprintln!("ledger database: {e}");
        Error(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "账本读取或校验失败".into(),
        )
    }
}

pub(crate) fn read_only(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(8))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    Ok(db)
}

pub(crate) fn environment(db: &Connection) -> Result<&'static str> {
    environment_name(db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))?)
}
// Older platform servers accept only application_id 0. A promoted ledger must
// remain signed-only after a backup, a rename, or an attempted binary rollback.
pub(crate) const SIGNED_PLATFORM: i64 = 0x45585031;
// Independent spot/perpetual reference data is incompatible with old trading
// workers. Keep the environment and the signed-device policy in the lower bits.
pub(crate) const SEPARATE_REFERENCES: i64 = 0x2000_0000;
pub(crate) const AUTHENTICATORS: i64 = 0x0800_0000;
pub(crate) const TRON_DEPOSIT_ANCHORS: i64 = 0x0080_0000;
pub(crate) const MAIL_IDENTITY: i64 = 0x0020_0000;
// A legacy matching process would see the whole hidden reserve as one maker.
pub(crate) const ICEBERGS: i64 = 0x0000_8000;
// Legacy writers treat all XLAN as spendable and cannot settle pledged amounts.
pub(crate) const LAUNCHPOOL: i64 = 0x0000_2000;
// Older writers ignore deadlines on spot and isolated-margin makers.
pub(crate) const SPOT_DEADLINES: i64 = 0x0000_0080;
pub(crate) const CURRENT_FORMAT: i64 = SPOT_DEADLINES
    | LAUNCHPOOL
    | SEPARATE_REFERENCES
    | AUTHENTICATORS
    | TRON_DEPOSIT_ANCHORS
    | MAIL_IDENTITY
    | ICEBERGS;
pub(crate) fn original_marker(id: i64) -> i64 {
    id & !CURRENT_FORMAT
}
pub(crate) fn environment_name(id: i64) -> Result<&'static str> {
    match original_marker(id) {
        0 | SIGNED_PLATFORM => Ok("platform"),
        0x43534332 => Ok("c2c-sandbox"),
        0x54524c31 => Ok("tron-lab"),
        0x42545231 => Ok("btc-regtest"),
        0x534f4c31 => Ok("sol-lab"),
        _ => Err(bad("未知的账本环境")),
    }
}

#[derive(Default)]
struct Amounts {
    free: i128,
    held: i128,
    deposits: i128,
    payouts: i128,
    grants: i128,
}

#[derive(Default)]
struct Differences {
    count: u64,
    samples: Vec<Value>,
}
impl Differences {
    fn record(&mut self, kind: &str, owner: &str, wallet: &str, asset: &str, reference: &str) {
        self.count += 1;
        if self.samples.len() < 30 {
            self.samples.push(json!({"issue":kind,"owner":owner,"wallet":wallet,"asset":asset,"reference":reference}));
        }
    }
}

// Wallet rows sort after their last journal entry, even for the maximum SQLite rowid.
// Keep only the current pocket and per-asset totals while replaying a consistent read transaction.
const HISTORY: &str = "SELECT uid,wallet,asset,seq,0 AS ending,free_delta,held_delta,free_after,held_after FROM movements
    UNION ALL SELECT uid,wallet,asset,9223372036854775807,1,0,0,free,held FROM wallets ORDER BY 1,2,3,4,5";

const EXTERNAL: &str = "WITH evidence(ref,uid,wallet,asset,df,dh,reason,entries) AS (
    SELECT network||':'||txid||':'||idx,uid,'funding',asset,amount,0,CASE WHEN network IN ('BTC','BSC','SOL') THEN '原生币链上充值确认' ELSE '链上充值确认' END,1 FROM deposits
    UNION ALL SELECT n.network||':'||n.txid||':'||n.idx||':wei',n.uid,'funding','ETH',n.amount-d.amount,0,'ETH 历史尾数结转',1
        FROM native_deposit_receipts n JOIN deposits d USING(network,txid,idx) WHERE n.network='ERC20' AND n.asset='ETH' AND n.amount>d.amount
    UNION ALL SELECT ref,uid,'funding','USDT',?1,0,'领取隔离联调 USDT',1 FROM sandbox_grants
    UNION ALL SELECT id,uid,'withdrawal',asset,0,-amount-fee,'链上提币最终到账',1 FROM withdrawals WHERE state='done'
    UNION ALL SELECT ref,uid,wallet,asset,free_delta,held_delta,reason,-1 FROM movements
        WHERE reason IN ('链上充值确认','原生币链上充值确认','领取隔离联调 USDT','链上提币最终到账')
    UNION ALL SELECT ref,uid,wallet,asset,free_delta,held_delta,reason,-1 FROM movements WHERE reason='ETH 历史尾数结转')
    SELECT ref,uid,wallet,asset FROM evidence GROUP BY ref,uid,wallet,asset,df,dh,reason HAVING SUM(entries)<>0";

fn sandbox_cash(db: &Connection, mode: &str, d: &mut Differences) -> Result<Vec<Value>> {
    if mode != "c2c-sandbox" {
        let present:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sandbox_cash) OR EXISTS(SELECT 1 FROM sandbox_intents) OR EXISTS(SELECT 1 FROM sandbox_receipts)",[],|r|r.get(0))?;
        if present {
            d.record("平台账本出现联调支付记录", "", "", "CNY", "");
        }
        return Ok(Vec::new());
    }
    let mut checks=db.prepare("SELECT r.order_id,o.buyer,i.channel FROM sandbox_receipts r JOIN sandbox_intents i ON i.order_id=r.order_id
        JOIN p2p_orders o ON o.id=r.order_id WHERE (r.refunded IS NULL)<>(r.refund_ref IS NULL)
        OR r.cents<>o.fiat/1000000 OR i.channel NOT IN ('alipay','wechat','bank') OR (r.refunded IS NOT NULL AND o.state<>'refunded')")?;
    let mut rows = checks.query([])?;
    while let Some(r) = rows.next()? {
        d.record(
            "联调支付回执与订单不符",
            &r.get::<_, String>(1)?,
            &r.get::<_, String>(2)?,
            "CNY",
            &r.get::<_, String>(0)?,
        );
    }
    let mut stmt=db.prepare("WITH channels(name) AS (VALUES('alipay'),('bank'),('wechat')),
        amounts(uid,channel,expected,actual) AS (
           SELECT uid,name,?1,0 FROM sandbox_grants CROSS JOIN channels
           UNION ALL SELECT o.buyer,i.channel,-r.cents,0 FROM sandbox_receipts r JOIN sandbox_intents i USING(order_id) JOIN p2p_orders o ON o.id=i.order_id WHERE r.refunded IS NULL
           UNION ALL SELECT o.seller,i.channel,r.cents,0 FROM sandbox_receipts r JOIN sandbox_intents i USING(order_id) JOIN p2p_orders o ON o.id=i.order_id WHERE r.refunded IS NULL
           UNION ALL SELECT uid,channel,0,cents FROM sandbox_cash)
        SELECT uid,channel,expected,actual FROM amounts ORDER BY uid,channel")?;
    let mut rows = stmt.query([crate::sandbox::GRANT_CENTS])?;
    let mut prior = None;
    let (mut expected, mut actual) = (0_i128, 0_i128);
    let mut channels = BTreeMap::<String, (i128, i128)>::new();
    let mut finish = |key: Option<(String, String)>, want: i128, got: i128| {
        if let Some((owner, rail)) = key {
            if got != want || want < 0 {
                d.record("联调通道余额与逐单收退款不符", &owner, &rail, "CNY", "");
            }
            let total = channels.entry(rail).or_default();
            total.0 += want;
            total.1 += got;
        }
    };
    while let Some(r) = rows.next()? {
        let key = (r.get::<_, String>(0)?, r.get::<_, String>(1)?);
        if prior.as_ref() != Some(&key) {
            finish(prior.take(), expected, actual);
            prior = Some(key);
            (expected, actual) = (0, 0);
        }
        expected += i128::from(r.get::<_, i64>(2)?);
        actual += i128::from(r.get::<_, i64>(3)?);
    }
    finish(prior, expected, actual);
    Ok(channels.into_iter().map(|(c,(e,a))|json!({"channel":c,"expectedCents":e.to_string(),"actualCents":a.to_string(),"differenceCents":(a-e).to_string()})).collect())
}

fn tron_proofs(db: &Connection, differences: &mut Differences) -> Result<Value> {
    let marker: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if marker & TRON_DEPOSIT_ANCHORS == 0 {
        return Ok(Value::Null);
    }
    let mut checks=db.prepare("SELECT d.uid,d.txid FROM deposits d
        LEFT JOIN tron_token_proofs p ON p.txid=d.txid AND p.idx=d.idx
        LEFT JOIN tron_credited_blocks b ON b.height=p.height AND b.block_hash=p.block_hash
        LEFT JOIN tron_deposit_rechecks q ON q.txid=d.txid
        WHERE d.network='TRC20' AND ((q.txid IS NULL AND (b.height IS NULL OR d.height<>p.height
            OR d.amount IS NOT p.verified_amount OR d.address IS NOT p.verified_address OR p.block_time<=0 OR d.asset<>'USDT'))
          OR (q.conflict=1 AND NOT EXISTS(SELECT 1 FROM native_account_holds h JOIN users u ON u.id=h.uid
            WHERE h.network='TRC20-HISTORY:'||q.txid AND h.uid=d.uid AND u.frozen)))
        UNION ALL SELECT '',p.txid FROM tron_token_proofs p WHERE NOT EXISTS(
            SELECT 1 FROM deposits d WHERE d.network='TRC20' AND d.txid=p.txid AND d.idx=p.idx)
        UNION ALL SELECT '',q.txid FROM tron_deposit_rechecks q WHERE NOT EXISTS(
            SELECT 1 FROM deposits d WHERE d.network='TRC20' AND d.txid=q.txid)
        UNION ALL SELECT '',h.expected FROM native_chain_holds h WHERE h.network GLOB 'TRC20-HISTORY:*'
            AND NOT EXISTS(SELECT 1 FROM tron_deposit_rechecks q WHERE q.txid=h.expected AND q.conflict=1 AND h.network='TRC20-HISTORY:'||q.txid)")?;
    let mut rows = checks.query([])?;
    while let Some(row) = rows.next()? {
        differences.record(
            "TRON 固化凭证或账户保护与入账记录不符",
            &row.get::<_, String>(0)?,
            "funding",
            "USDT",
            &row.get::<_, String>(1)?,
        );
    }
    let (blocks, pending, conflicts): (i64,i64,i64)=db.query_row("SELECT (SELECT COUNT(*) FROM tron_credited_blocks),
        (SELECT COUNT(*) FROM tron_deposit_rechecks),(SELECT COUNT(*) FROM tron_deposit_rechecks WHERE conflict=1)",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    Ok(
        json!({"verifiedBlocks":blocks,"pendingTransactions":pending,"conflictingTransactions":conflicts}),
    )
}

pub(crate) fn inspect(db: &Connection) -> Result<Value> {
    let mode = environment(db)?;
    let mut differences = Differences::default();
    let mut assets = BTreeMap::<String, Amounts>::new();
    let mut stmt = db.prepare(HISTORY)?;
    let mut rows = stmt.query([])?;
    let mut last: Option<(String, String, String)> = None;
    let (mut free, mut held) = (0_i128, 0_i128);
    let mut found_wallet = false;
    let (mut movements, mut wallets, mut through) = (0_u64, 0_u64, 0_i64);
    while let Some(r) = rows.next()? {
        let (uid, wallet, asset): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        if !last
            .as_ref()
            .is_some_and(|(u, w, a)| u == &uid && w == &wallet && a == &asset)
        {
            if let Some((u, w, a)) = &last
                && !found_wallet
            {
                differences.record("流水缺少钱包", u, w, a, "");
            }
            last = Some((uid.clone(), wallet.clone(), asset.clone()));
            (free, held) = (0, 0);
            found_wallet = false;
        }
        let (f, h) = (
            i128::from(r.get::<_, i64>(7)?),
            i128::from(r.get::<_, i64>(8)?),
        );
        if r.get::<_, bool>(4)? {
            found_wallet = true;
            wallets += 1;
            let a = assets.entry(asset.clone()).or_default();
            a.free += f;
            a.held += h;
            if (free, held) != (f, h) || f < 0 || h < 0 {
                differences.record("钱包余额与累计流水不符", &uid, &wallet, &asset, "");
            }
        } else {
            movements += 1;
            let seq = r.get::<_, i64>(3)?;
            through = through.max(seq);
            free += i128::from(r.get::<_, i64>(5)?);
            held += i128::from(r.get::<_, i64>(6)?);
            if (free, held) != (f, h) || free < 0 || held < 0 {
                differences.record(
                    "逐笔余额与变动不符",
                    &uid,
                    &wallet,
                    &asset,
                    &seq.to_string(),
                );
            }
        }
    }
    if let Some((u, w, a)) = &last
        && !found_wallet
    {
        differences.record("流水缺少钱包", u, w, a, "");
    }
    let mut stmt = db.prepare("SELECT asset,amount,0 FROM deposits
        UNION ALL SELECT n.asset,n.amount-d.amount,0 FROM native_deposit_receipts n JOIN deposits d USING(network,txid,idx)
            WHERE n.network='ERC20' AND n.asset='ETH' AND n.amount>d.amount
        UNION ALL SELECT asset,amount,1 FROM withdrawals WHERE state='done'")?;
    let mut sources = stmt.query([])?;
    while let Some(r) = sources.next()? {
        let asset = r.get::<_, String>(0)?;
        let n = i128::from(r.get::<_, i64>(1)?);
        let a = assets.entry(asset).or_default();
        if r.get::<_, bool>(2)? {
            a.payouts += n;
        } else {
            a.deposits += n;
        }
    }
    let (bundles, valid_bundles) = crate::sandbox::assets::ledger(db, mode)?;
    if !valid_bundles {
        differences.record("隔离联调交易币与发放凭证不符", "", "funding", "", "");
    } else if bundles > 0 && mode == "c2c-sandbox" {
        for (asset, quantity) in crate::sandbox::assets::BUNDLE {
            assets.entry(asset.into()).or_default().grants =
                i128::from(quantity) * i128::from(bundles);
        }
    }
    let grants: i64 = db.query_row("SELECT COUNT(*) FROM sandbox_grants", [], |r| r.get(0))?;
    if mode == "c2c-sandbox" {
        if grants > 0 {
            assets.entry("USDT".into()).or_default().grants =
                i128::from(grants) * i128::from(crate::sandbox::GRANT_USDT);
        }
        if assets.values().any(|a| a.deposits != 0 || a.payouts != 0) {
            differences.record("联调账本出现链上收支", "", "", "", "");
        }
    } else if grants != 0 {
        differences.record("实盘账本出现联调发放", "", "", "USDT", "");
    }
    let mut stmt = db.prepare(EXTERNAL)?;
    let mut unmatched = stmt.query([crate::sandbox::GRANT_USDT])?;
    while let Some(r) = unmatched.next()? {
        differences.record(
            "出入金凭证与记账账户或金额不符",
            &r.get::<_, String>(1)?,
            &r.get::<_, String>(2)?,
            &r.get::<_, String>(3)?,
            &r.get::<_, String>(0)?,
        );
    }
    let cash = sandbox_cash(db, mode, &mut differences)?;
    let (guard_events, valid_guard) = crate::position_margin::guard::ledger(db)?;
    if !valid_guard {
        differences.record(
            "合约保护设置、触发价格或保证金流水不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    let (rules, events, outbound_ok) = crate::outbound::ledger(db)?;
    if !outbound_ok {
        differences.record("转出保护授权、占用或结算记录不符", "", "funding", "", "");
    }
    let (reserves, unmatched) = crate::portfolio::ledger(db)?;
    if unmatched != 0 {
        differences.record("顾客钱包冻结金额与业务占用不符", "", "wallet", "", "");
    }
    let (targets, hits, valid_targets) = crate::position_close_all::targets::ledger(db)?;
    if !valid_targets {
        differences.record(
            "总盈亏全平条件、触发依据或批次不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    let (icebergs, refills, valid_ice) = crate::trade::iceberg::ledger(db)?;
    if !valid_ice {
        differences.record("冰山委托、补量、冻结或公开盘口不符", "", "spot", "", "");
    }
    let (scaled, scaled_legs, valid_scaled) = crate::scaled::ledger(db)?;
    if !valid_scaled {
        differences.record("分批委托授权、分档或成交记录不符", "", "orders", "", "");
    }
    let (grids, legs, valid_grids) = crate::grid::ledger(db)?;
    if !valid_grids {
        differences.record("现货网格授权、档位或交割记录不符", "", "spot", "", "");
    }
    let (twap, children, valid_twap) = crate::twap::ledger(db)?;
    if !valid_twap {
        differences.record("分时委托授权、期次或成交不符", "", "", "", "");
    }
    let (cooling, valid_cooling) = crate::cooling::ledger(db)?;
    if !valid_cooling {
        differences.record("交易冷静期、限制内委托或解冻流水不符", "", "", "", "");
    }
    let (reductions, reduce_orders, valid_reductions) = crate::position_margin::reduce::ledger(db)?;
    if !valid_reductions {
        differences.record(
            "同向减仓、子委托、成交或保证金流水不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    let (reversals, valid_reversals) = crate::position_margin::reverse::ledger(db)?;
    if !valid_reversals {
        differences.record(
            "合约反手委托、开平仓成交或保证金流水不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    let (cover_count, cover_draws, covers_ok) = crate::funding_cover::ledger(db)?;
    if !covers_ok {
        differences.record(
            "资金费补足授权、原始余额或结算凭证不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    let (transfer_batches, transfer_legs, transfers_ok) = crate::margin::transfers::ledger(db)?;
    if !transfers_ok {
        differences.record("批量划转回执、余额或双边流水不符", "", "", "", "");
    }
    let (repay_batches, repay_lines, repay_ok) = crate::margin::wallet_repay::ledger(db)?;
    if !repay_ok {
        differences.record("多账户还款、本息或对应划转不符", "", "margin", "", "");
    }
    let (limits, limit_checks, limits_ok) = crate::margin::limits::ledger(db)?;
    if !limits_ok {
        differences.record("逐仓杠杆档位、计息或借款划出记录不符", "", "margin", "", "");
    }
    let (margin_exits, valid_exits) = crate::margin::exit::ledger(db)?;
    if !valid_exits {
        differences.record(
            "逐仓结算、原始成交、双币还款或现货划转不符",
            "",
            "margin",
            "",
            "",
        );
    }
    let (invite_rows, valid_invites) = crate::invite::ledger(db)?;
    if !valid_invites {
        differences.record(
            "邀请关系、净手续费或返佣流水不符",
            "",
            "commissions",
            "",
            "",
        );
    }
    let (vip_credits, valid_vip) = crate::trade::commissions::vip::ledger(db)?;
    if !valid_vip {
        differences.record("VIP 成交、等级或返费凭证不符", "", "commissions", "", "");
    }
    let (pools, launch_events, launch_ok) = crate::launchpool::ledger(db)?;
    if !launch_ok {
        differences.record(
            "奖励池预算、权重、解锁或入账记录不符",
            "",
            "launch_pool",
            "",
            "",
        );
    }
    let (drop_receipts, valid_drop) = crate::xlan_drop::ledger(db)?;
    if !valid_drop {
        differences.record("持币空投快照、分配或奖励专户不符", "", "xlan_pool", "", "");
    }
    let (earn_events, valid_earn) = crate::earn::ledger(db)?;
    if !valid_earn {
        differences.record("活期申购、奖励预算、持仓或赎回流水不符", "", "earn", "", "");
    }
    let (payments, refunds, valid_payments) = crate::wallet_pay::ledger(db)?;
    let (adjustments, valid_leverage) = crate::position_margin::leverage::ledger(db)?;
    let (batch_count, batch_ok) = crate::position_margin::leverage::batches::ledger(db)?;
    if !batch_ok {
        differences.record(
            "批量调杠杆回执与分笔保证金变动不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    if !valid_leverage {
        differences.record(
            "持仓杠杆、保证金与强平触发价不符",
            "",
            "futures",
            "USDT",
            "",
        );
    }
    if !valid_payments {
        differences.record("站内收付与双方流水或付款授权不符", "", "funding", "", "");
    }
    let mut totals = Vec::new();
    let (issued, burned, valid) = crate::trade::commissions::xlan::ledger(db)?;
    if !valid {
        differences.record("星澜币发行、销毁与手续费返还不符", "", "", "XLAN", "");
    }
    if issued != 0 || burned != 0 {
        assets.entry("XLAN".into()).or_default();
    }
    for (asset, a) in assets {
        let internal = asset == "XLAN";
        if internal && (a.deposits != 0 || a.payouts != 0) {
            differences.record("星澜币出现外部收支", "", "", &asset, "");
        }
        let expected = if internal {
            i128::from(issued) - i128::from(burned)
        } else {
            a.deposits + a.grants - a.payouts
        };
        let delta = a.free + a.held - expected;
        if delta != 0 {
            differences.record("资产总额与外部收支不符", "", "", &asset, "");
        }
        let mut line = json!({"asset":asset,"free":fmt_wide(a.free),"held":fmt_wide(a.held),"deposits":fmt_wide(a.deposits),
            "settledWithdrawals":fmt_wide(a.payouts),"sandboxGrants":fmt_wide(a.grants),"expected":fmt_wide(expected),"difference":fmt_wide(delta)});
        if internal {
            line["issued"] = json!(fmt(issued));
            line["burned"] = json!(fmt(burned));
        }
        totals.push(line);
    }
    let tron = tron_proofs(db, &mut differences)?;
    let mut report = json!({"environment":mode,"wallets":wallets,"movements":movements,"throughMovement":through.to_string(),"assets":totals,"sandboxCash":cash,"tronDeposits":tron,
        "outboundRules":rules,"outboundEvents":events,"reserveRecords":reserves,"reserveDifferences":unmatched,"pnlTargets":targets,"pnlTriggered":hits,"icebergOrders":icebergs,"icebergRefills":refills,"scaledBatches":scaled,"scaledOrders":scaled_legs,"spotGrids":grids,"gridOrders":legs,"twapPlans":twap,"twapOrders":children,"coolingPeriods":cooling,"sandboxAssetClaims":bundles,"marginExits":margin_exits,"repayBatches":repay_batches,"repayLines":repay_lines,"positionReductions":reductions,"reduceOrders":reduce_orders,"positionReversals":reversals,"inviteAwards":invite_rows,"vipCredits":vip_credits,"launchPools":pools,"launchEvents":launch_events,"dropReceipts":drop_receipts,"guardEvents":guard_events,"earnEvents":earn_events,"leverageAdjustments":adjustments,"leverageBatches":batch_count,"walletPayments":payments,"mismatches":differences.count,"issues":differences.samples});
    report["walletRefunds"] = json!(refunds);
    report["marginLimits"] = json!(limits);
    report["marginLimitChecks"] = json!(limit_checks);
    report["transferBatches"] = json!(transfer_batches);
    report["transferLegs"] = json!(transfer_legs);
    report["fundingCovers"] = json!(cover_count);
    report["fundingCoverDraws"] = json!(cover_draws);
    Ok(report)
}

pub(crate) fn audit_file(path: &Path) -> Result<Value> {
    let mut db = read_only(path)?;
    let tx = db.transaction()?;
    inspect(&tx)
}
pub fn cli(path: &Path) -> Result<()> {
    let report = audit_file(path)?;
    println!("{report}");
    ensure(report["mismatches"] == 0, "资金总账存在差异")
}

static AUDIT: Semaphore = Semaphore::const_new(1);
pub async fn report(
    State(app): State<App>,
    h: HeaderMap,
    lease: crate::audit_reads::Lease,
) -> Result<Json<Value>> {
    let mut c = app.db.acquire().await?;
    auth::user(&mut c, &h).await?.admin()?;
    drop(c);
    let permit = AUDIT
        .try_acquire()
        .map_err(|_| unavailable("已有资金总账核对正在执行"))?;
    let path = app.db.connect_options().get_filename().to_owned();
    let report = tokio::task::spawn_blocking(move || {
        let _permits = (permit, lease);
        audit_file(&path)
    })
    .await
    .map_err(|_| unavailable("资金总账任务中断"))??;
    Ok(Json(report))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pocket {
    owner: Option<String>,
    wallet: Option<String>,
    asset: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}
const COLUMNS: &str = "SELECT COALESCE(cut.working_id,paid.working_id) size_order,CAST(COALESCE(cut.seq,paid.seq) AS TEXT) size_revision,m.seq,m.ref,m.reason,m.created,m.wallet,m.asset,m.free_delta,m.held_delta,m.free_after,m.held_after,
    CASE WHEN m.reason IN ('站内付款','站内收款') THEN (SELECT original FROM pay_refunds x WHERE x.id=m.ref) END refund_original,
    CASE WHEN m.reason IN ('账户划出','账户划入') THEN (SELECT l.batch FROM transfer_legs l JOIN transfer_batches b ON b.id=l.batch WHERE l.reference=m.ref AND b.uid=m.uid AND m.seq IN(l.debit,l.credit)) END transfer_batch,
    CASE WHEN m.reason='逐仓还款' THEN (SELECT l.batch FROM margin_repay_lines l JOIN margin_repay_batches b ON b.id=l.batch WHERE l.repayment=m.ref AND b.uid=m.uid)
         WHEN m.reason IN('多账户还款划出','多账户还款划入') THEN m.ref END repayment_batch,
    CASE WHEN m.reason='组合委托结转成交所得' THEN (SELECT h.working_id FROM spot_list_proceeds h JOIN spot_order_lists l USING(working_id)
       WHERE h.release_move=m.seq AND l.owner=m.uid AND l.wallet=m.wallet AND l.symbol=m.asset) END proceeds_order,
    CASE WHEN m.wallet='spot' OR substr(m.wallet,1,7)='margin:' THEN CASE
     WHEN m.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账') THEN
      EXISTS(SELECT 1 FROM spot_deliveries d WHERE d.journal=m.ref AND m.seq IN(d.buy_cash,d.buy_coin,d.sell_coin,d.sell_cash))
       OR EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.journal IN(m.ref||'/buy',m.ref||'/sell') AND x.venue='spot' AND x.fill_seq<=(SELECT after_fill FROM spot_delivery_epoch))
     WHEN m.reason='成交手续费' THEN EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.journal=m.ref AND x.venue='spot')
     WHEN m.reason='组合委托锁定成交所得' THEN EXISTS(SELECT 1 FROM spot_proceeds_fills x WHERE x.movement=m.seq)
     WHEN m.reason IN('BNB抵扣成交手续费','逐仓返还成交手续费') THEN EXISTS(SELECT 1 FROM bnb_fee_fills b WHERE b.payment_move=m.seq OR b.refund_move=m.seq)
     WHEN m.reason='逐仓还款' THEN EXISTS(SELECT 1 FROM spot_delivery_repayments d WHERE d.movement=m.seq)
       OR EXISTS(SELECT 1 FROM margin_loan_events e JOIN spot_margin_events s ON s.event=e.seq WHERE e.reference=m.ref AND s.fill_seq IS NOT NULL AND EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.fill_seq=s.fill_seq))
       OR EXISTS(SELECT 1 FROM margin_loan_events e JOIN spot_margin_allocations s ON s.event=e.seq WHERE e.reference=m.ref AND s.fill_seq IS NOT NULL AND EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.fill_seq=s.fill_seq))
    END END spot_delivery FROM movements m
    LEFT JOIN spot_list_reductions cut ON m.reason='改单退回多余冻结' AND cut.movement=m.seq AND cut.owner=m.uid
    LEFT JOIN spot_list_reductions paid ON m.reason='逐仓还款' AND paid.repayment=m.ref AND paid.owner=m.uid";

async fn journal(c: &mut SqliteConnection, owner: &str, q: &Pocket) -> Result<Json<Value>> {
    let limit = q.limit.unwrap_or(40);
    ensure(
        q.before.is_none_or(|n| n > 0) && (1..=100).contains(&limit),
        "流水分页位置或数量无效",
    )?;
    let end = q.before.map_or(i64::MAX, |v| v - 1);
    let mut rows=match (&q.wallet,&q.asset) {
        (None,None)=>sqlx::query(&format!("{COLUMNS} WHERE m.uid=? AND m.seq<=? ORDER BY m.seq DESC LIMIT ?"))
            .bind(owner).bind(end).bind(limit+1).fetch_all(&mut *c).await?,
        (Some(wallet),Some(asset)) if !wallet.is_empty() && wallet.len()<=64 && !asset.is_empty() && asset.len()<=16=>
            sqlx::query(&format!("{COLUMNS} WHERE m.uid=? AND m.wallet=? AND m.asset=? AND m.seq<=? ORDER BY m.seq DESC LIMIT ?"))
            .bind(owner).bind(wallet).bind(asset).bind(end).bind(limit+1).fetch_all(&mut *c).await?,
        _=>return Err(bad("请同时选择钱包和资产")),
    };
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let items: Vec<_> = rows
        .into_iter()
        .map(|r| {
            let seq = r.get::<i64, _>("seq");
            let linked = r.get::<Option<bool>, _>("spot_delivery").unwrap_or(false);
            let proceeds: Option<String> = r.get("proceeds_order");
            let size_order = r.get::<Option<String>, _>("size_order");
            let size_revision = r.get::<Option<String>, _>("size_revision");
            let mut value = row(r);
            if value["refund_original"].is_null() {
                value.as_object_mut().unwrap().remove("refund_original");
            }
            if value["repayment_batch"].is_null() {
                value.as_object_mut().unwrap().remove("repayment_batch");
            }
            value.as_object_mut().unwrap().remove("size_order");
            value.as_object_mut().unwrap().remove("size_revision");
            if let (Some(order), Some(revision)) = (size_order, size_revision) {
                value["listReduction"] = json!({"order":order,"revision":revision});
            }
            value.as_object_mut().unwrap().remove("spot_delivery");
            value.as_object_mut().unwrap().remove("proceeds_order");
            if let Some(order) = proceeds {
                value["proceedsOrder"] = json!(order);
            }
            if linked {
                value["spotDelivery"] = json!(true);
            }
            value["seq"] = json!(seq.to_string());
            value
        })
        .collect();
    let next = if more {
        items.last().map(|r| r["seq"].clone())
    } else {
        None
    };
    let pockets = list(
        c,
        "SELECT wallet,asset,free,held FROM wallets WHERE uid=? ORDER BY wallet,asset",
        &[owner],
    )
    .await?;
    Ok(Json(
        json!({"owner":owner,"wallet":q.wallet,"asset":q.asset,"pockets":pockets,"items":items,"next":next}),
    ))
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Pocket>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let owner = q
        .owner
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| bad("请指定要查看的账户"))?;
    journal(&mut tx, owner, &q).await
}
pub async fn mine(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Pocket>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let user = auth::user(&mut tx, &h).await?;
    ensure(q.owner.is_none(), "个人流水按已登录账户查询")?;
    journal(&mut tx, &user.id, &q).await
}

pub async fn customer_totals(c: &mut SqliteConnection) -> Result<Value> {
    let mut totals = BTreeMap::<String, (i128, i128)>::new();
    let mut rows=sqlx::query_as::<_,(String,i64,i64)>("SELECT w.asset,w.free,w.held FROM wallets w JOIN users u ON w.uid=u.id WHERE u.role='customer' AND w.uid<>?").bind(POOL).fetch(c);
    while let Some((asset, free, held)) = rows.try_next().await? {
        let a = totals.entry(asset).or_default();
        a.0 += i128::from(free);
        a.1 += i128::from(held);
    }
    Ok(json!(
        totals
            .into_iter()
            .map(|(asset, (f, h))| json!({"asset":asset,"free":fmt_wide(f),"held":fmt_wide(h)}))
            .collect::<Vec<_>>()
    ))
}
