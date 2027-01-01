use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let sql="SELECT p.*,u.banned,d.session_hash,d.device_hash,
        EXISTS(SELECT 1 FROM device_audit a WHERE a.action IN('disable','restore') AND a.uid=p.uid AND a.action='disable' AND a.at_ms=p.disabled_ms) stop_event,
        EXISTS(SELECT 1 FROM device_audit a WHERE a.action IN('disable','restore') AND a.uid=p.uid AND a.action='restore' AND a.at_ms=p.restored_ms) start_event,
        EXISTS(SELECT 1 FROM audit a WHERE a.action IN('account_disabled','account_restored') AND a.actor=p.uid AND a.target=CAST(p.seq AS TEXT) AND a.action='account_disabled') stop_audit,
        EXISTS(SELECT 1 FROM audit a WHERE a.action IN('account_disabled','account_restored') AND a.actor=p.uid AND a.target=CAST(p.seq AS TEXT) AND a.action='account_restored') start_audit,
        EXISTS(SELECT 1 FROM sessions s WHERE s.uid=p.uid) has_session,
        EXISTS(SELECT 1 FROM orders o WHERE o.uid=p.uid AND o.state='open') orders_open,
        EXISTS(SELECT 1 FROM exit_plans e WHERE e.uid=p.uid AND e.state='armed') exits_open,
        EXISTS(SELECT 1 FROM spot_plans s WHERE s.uid=p.uid AND s.state IN('armed','working','queued')) spot_open,
        EXISTS(SELECT 1 FROM close_batches b WHERE b.uid=p.uid AND b.state='running') closing,
        EXISTS(SELECT 1 FROM p2p_orders o WHERE (o.buyer=p.uid OR o.seller=p.uid) AND o.state IN('pending','paid')) escrow_open,
        (SELECT COUNT(*) FROM account_protection_funds x WHERE x.protection=p.seq AND x.escrow IS NOT NULL) escrows,
        (SELECT COUNT(*) FROM account_protection_funds x WHERE x.protection=p.seq AND x.prior_state='review') returned,
        (SELECT COUNT(*) FROM account_protection_funds x WHERE x.protection=p.seq AND x.prior_state IN('sign','broadcast')) in_flight
        FROM account_protection_cases p JOIN users u ON u.id=p.uid JOIN account_devices d ON d.uid=p.uid ORDER BY p.seq";
    let mut count = 0u64;
    let mut errors = 0u64;
    let mut issues = Vec::new();
    let mut check = |ok: bool, id: String, what: &str| {
        if !ok {
            errors += 1;
            if issues.len() < 30 {
                issues.push(json!({"id":id,"issue":what}));
            }
        }
    };
    let mut rows = sqlx::query(sql).fetch(&mut *c);
    let mut expected = BTreeMap::<(i64, String), String>::new();
    while let Some(r) = rows.try_next().await? {
        count += 1;
        let seq: i64 = r.get("seq");
        let restored: Option<i64> = r.get("restored_ms");
        let summary: Value =
            serde_json::from_str(r.get("impact")).map_err(|_| bad("账户保护回执不可读取"))?;
        check(
            r.get::<bool, _>("stop_event")
                && r.get::<bool, _>("stop_audit")
                && restored.is_some() == r.get::<bool, _>("start_audit")
                && restored.is_none_or(|ms| {
                    ms >= r.get::<i64, _>("disabled_ms") + RESTORE_DELAY_MS
                        && r.get::<bool, _>("start_event")
                }),
            seq.to_string(),
            "安全操作、时间或审计记录",
        );
        if restored.is_none() {
            check(
                r.get::<bool, _>("banned")
                    && r.get::<Option<String>, _>("session_hash").is_none()
                    && r.get::<&str, _>("device_hash").is_empty()
                    && !r.get::<bool, _>("has_session"),
                seq.to_string(),
                "停用账户的登录状态",
            );
            check(
                ![
                    "orders_open",
                    "exits_open",
                    "spot_open",
                    "closing",
                    "escrow_open",
                ]
                .iter()
                .any(|k| r.get::<bool, _>(*k)),
                seq.to_string(),
                "停用账户仍有可执行委托或待交易托管",
            );
        }
        check(
            [
                ("escrows", "escrows"),
                ("withdrawalsReturned", "returned"),
                ("withdrawalsInFlight", "in_flight"),
            ]
            .iter()
            .all(|(key, col)| summary[*key].as_i64() == Some(r.get::<i64, _>(*col))),
            seq.to_string(),
            "资金凭证数量与停用回执",
        );
        if let Some(amounts) = summary["returned"].as_array() {
            for x in amounts {
                let k = (seq, x["asset"].as_str().unwrap_or("").to_owned());
                check(
                    expected
                        .insert(k, x["amount"].as_str().unwrap_or("").to_owned())
                        .is_none(),
                    seq.to_string(),
                    "重复的提币退回币种",
                );
            }
        } else {
            check(false, seq.to_string(), "缺少提币退回汇总")
        }
    }
    drop(rows);
    let mut sums = BTreeMap::<(i64, String), i128>::new();
    let mut entries = 0u64;
    let mut rows=sqlx::query("SELECT x.*,p.uid,w.uid w_owner,w.state,w.amount,w.fee,w.asset,o.buyer,o.seller,
        (SELECT COUNT(*) FROM movements m WHERE m.wallet IN('funding','withdrawal','withdrawal_fees') AND m.ref=w.id AND m.uid=w.uid AND m.asset=w.asset
            AND m.reason='解除提币占用' AND m.wallet='withdrawal' AND m.held_delta=-(w.amount+w.fee) AND m.free_delta=0) debit,
        (SELECT COUNT(*) FROM movements m WHERE m.wallet IN('funding','withdrawal','withdrawal_fees') AND m.ref=w.id AND m.uid=w.uid AND m.asset=w.asset
            AND m.reason='提币退回资金账户' AND m.wallet='funding' AND m.free_delta=w.amount+w.fee AND m.held_delta=0) credit
        FROM account_protection_funds x JOIN account_protection_cases p ON p.seq=x.protection
        LEFT JOIN withdrawals w ON w.id=x.withdrawal LEFT JOIN p2p_orders o ON o.id=x.escrow ORDER BY x.seq").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        entries += 1;
        let uid = r.get::<&str, _>("uid");
        let seq = r.get::<i64, _>("protection");
        if let Some(w) = r.get::<Option<String>, _>("withdrawal") {
            check(
                r.get::<Option<&str>, _>("w_owner") == Some(uid),
                w.clone(),
                "提币不属于停用账户",
            );
            if r.get::<&str, _>("prior_state") == "review" {
                check(
                    r.get::<&str, _>("state") == "cancelled"
                        && r.get::<i64, _>("credit") == 1
                        && r.get::<i64, _>("debit") == 1,
                    w,
                    "待审提币状态或双边退款流水",
                );
                *sums.entry((seq, r.get("asset"))).or_default() +=
                    i128::from(r.get::<i64, _>("amount")) + i128::from(r.get::<i64, _>("fee"));
            }
        } else {
            check(
                r.get::<Option<&str>, _>("buyer") == Some(uid)
                    || r.get::<Option<&str>, _>("seller") == Some(uid),
                seq.to_string(),
                "托管订单不属于停用账户",
            );
        }
    }
    drop(rows);
    for (key, amount) in sums {
        check(
            expected.remove(&key) == Some(fmt_wide(amount)),
            key.0.to_string(),
            "实际退回金额与停用回执",
        );
    }
    for (seq, _) in expected.keys() {
        check(false, seq.to_string(), "回执中的退回金额缺少资金记录")
    }
    let orphans:i64=sqlx::query_scalar("SELECT COUNT(*) FROM device_audit a WHERE a.action IN ('disable','restore') AND NOT EXISTS
        (SELECT 1 FROM account_protection_cases p WHERE p.uid=a.uid AND CASE a.action WHEN 'disable' THEN p.disabled_ms ELSE p.restored_ms END=a.at_ms)")
        .fetch_one(&mut *c).await?;
    check(orphans == 0, "events".into(), "安全操作缺少保护记录");
    let bad_rooms:i64=sqlx::query_scalar("SELECT COUNT(*) FROM account_protection_help h JOIN account_protection_cases p ON p.seq=h.protection
        JOIN tickets t ON t.id=h.ticket LEFT JOIN messages m ON m.seq=h.first_message
        WHERE t.uid<>p.uid OR m.ticket IS NOT h.ticket OR m.sender IS NOT p.uid OR length(h.access_hash)<>64")
        .fetch_one(&mut *c).await?;
    check(bad_rooms == 0, "help".into(), "专属咨询归属或首次留言");
    let bad_replies:i64=sqlx::query_scalar("SELECT COUNT(*) FROM account_protection_replies a LEFT JOIN account_protection_help h ON h.ticket=a.ticket
        LEFT JOIN account_protection_cases p ON p.seq=h.protection LEFT JOIN messages m ON m.seq=a.message
        WHERE p.uid IS NULL OR m.ticket IS NOT a.ticket OR m.sender IS NOT p.uid").fetch_one(&mut *c).await?;
    check(
        bad_replies == 0,
        "messages".into(),
        "专属咨询发送回执与消息归属",
    );
    Ok(json!({"cases":count,"funds":entries,"mismatches":errors,"issues":issues}))
}

static ACTIVE: Semaphore = Semaphore::const_new(1);
pub async fn report(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    user(&mut tx, &h).await?.admin()?;
    let _guard = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("账户保护正在核对"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let out = inspect(&mut tx).await?;
    println!("{out}");
    ensure(out["mismatches"] == 0, "账户保护对账存在差异")
}
