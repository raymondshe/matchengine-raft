use crate::{auth, core::*, withdrawals::Reply};
use axum::{Json, extract::State, http::HeaderMap};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{collections::BTreeMap, path::Path};
static REPORTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
type Balances = BTreeMap<(String, String), i128>;
async fn run(c: &mut SqliteConnection, mut issue: impl FnMut(Value)) -> Result<Value> {
    let mut after = 0;
    let mut requests = 0;
    let mut mismatches = 0;
    let mut paid = BTreeMap::<String, i128>::new();
    let mut held = Balances::new();
    let mut fees = Balances::new();
    loop {
        let batch = sqlx::query("SELECT * FROM withdrawals WHERE seq>? ORDER BY seq LIMIT 128")
            .bind(after)
            .fetch_all(&mut *c)
            .await?;
        if batch.is_empty() {
            break;
        }
        for w in batch {
            after = w.get::<i64, _>("seq");
            requests += 1;
            let id = w.get::<&str, _>("id");
            let uid = w.get::<&str, _>("uid");
            let a = w.get::<&str, _>("asset");
            let state = w.get::<&str, _>("state");
            let fee = w.get::<i64, _>("fee");
            let amount = w.get::<i64, _>("amount");
            let total = amount + fee;
            let journal=sqlx::query("SELECT uid,wallet,asset,free_delta,held_delta FROM movements WHERE ref=? AND wallet IN ('funding','withdrawal','withdrawal_fees') ORDER BY seq").bind(id).fetch_all(&mut *c).await?;
            let got: Vec<_> = journal
                .iter()
                .map(|r| {
                    (
                        r.get::<&str, _>("uid"),
                        r.get::<&str, _>("wallet"),
                        r.get::<&str, _>("asset"),
                        r.get::<i64, _>("free_delta"),
                        r.get::<i64, _>("held_delta"),
                    )
                })
                .collect();
            let mut expected = vec![];
            if state != "verify" {
                expected.extend([
                    (uid, "funding", a, -total, 0),
                    (uid, "withdrawal", a, 0, total),
                ]);
                if state == "done" {
                    expected.push((uid, "withdrawal", a, 0, -total));
                    if fee > 0 {
                        expected.push((POOL, "withdrawal_fees", a, fee, 0));
                        *fees.entry((POOL.into(), a.into())).or_default() += i128::from(fee)
                    }
                    *paid.entry(a.into()).or_default() += i128::from(amount);
                } else if ["declined", "cancelled", "refunded"].contains(&state) {
                    expected.extend([
                        (uid, "withdrawal", a, 0, -total),
                        (uid, "funding", a, total, 0),
                    ])
                } else {
                    *held.entry((uid.into(), a.into())).or_default() += i128::from(total)
                }
            }
            if state != "verify" {
                let authorized:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawal_email_receipts WHERE wid=? AND verified_at>=? AND device_generation>0)").bind(id).bind(w.get::<i64,_>("created")).fetch_one(&mut *c).await?;
                if !authorized {
                    mismatches += 1;
                    issue(json!({"id":id,"check":"email_authorization"}))
                }
            }
            if got != expected {
                mismatches += 1;
                issue(json!({"id":id,"check":"journal"}))
            }
            if w.get::<&str, _>("network") == "SOL"
                && matches!(state, "sign" | "broadcast")
                && !crate::sol_payout::pending_evidence(c, &w)
                    .await
                    .unwrap_or(false)
            {
                mismatches += 1;
                issue(json!({"id":id,"check":"sol_pending_authority"}));
            }
            if state == "done" || state == "refunded" {
                let valid = if w.get::<&str, _>("network") == "SOL" {
                    crate::sol_monitor::evidence(c, &w).await.unwrap_or(false)
                } else if w.get::<&str, _>("network") == "BTC" {
                    crate::btc_monitor::evidence(c, &w).await.unwrap_or(false)
                } else if w.get::<&str, _>("network") == "TRC20" {
                    crate::tron_monitor::evidence(c, &w).await.unwrap_or(false)
                } else {
                    let proof=sqlx::query("SELECT tx_hash,raw,action,revision FROM withdrawal_intents WHERE wid=? AND tx_hash=?").bind(id).bind(w.get::<&str,_>("tx_hash")).fetch_optional(&mut *c).await?;
                    if let Some(p) = proof {
                        let intent = crate::payout_worker::intent(c, &w, p.get("revision")).await;
                        intent.is_ok_and(|i| {
                            i.signed(p.get("raw"))
                                .is_ok_and(|hash| hash == p.get::<&str, _>("tx_hash"))
                        }) && w.get::<Option<i64>, _>("block_height").is_some()
                            && crate::native_nodes::txid("BSC", w.get("block_hash")).is_ok()
                            && w.get::<&str, _>("network_fee_wei")
                                .parse::<u128>()
                                .is_ok_and(|v| v > 0)
                            && (state != "done" || p.get::<&str, _>("action") == "pay")
                    } else {
                        false
                    }
                };
                if !valid {
                    mismatches += 1;
                    issue(json!({"id":id,"check":"settled_proof"}))
                }
            }
        }
    }
    let sol_reserves = crate::sol_payout::reserve_differences(c).await?;
    if sol_reserves > 0 {
        mismatches += sol_reserves;
        issue(json!({"check":"sol_source_reserve","sources":sol_reserves}));
    }
    let mut balances=sqlx::query("SELECT uid,wallet,asset,free,held FROM wallets WHERE wallet IN ('withdrawal','withdrawal_fees')").fetch(&mut *c);
    while let Some(r) = balances.try_next().await? {
        let key = (r.get::<String, _>("uid"), r.get::<String, _>("asset"));
        let (free, reserve) = if r.get::<&str, _>("wallet") == "withdrawal" {
            (0, held.remove(&key).unwrap_or(0))
        } else {
            (fees.remove(&key).unwrap_or(0), 0)
        };
        if (free, reserve)
            != (
                i128::from(r.get::<i64, _>("free")),
                i128::from(r.get::<i64, _>("held")),
            )
        {
            mismatches += 1;
            issue(json!({"owner":key.0,"asset":key.1,"check":"wallet"}))
        }
    }
    drop(balances);
    for ((uid, a), _) in held.into_iter().chain(fees) {
        mismatches += 1;
        issue(json!({"owner":uid,"asset":a,"check":"missing_wallet"}))
    }
    let orphan:i64=sqlx::query_scalar("SELECT COUNT(*) FROM movements m WHERE (wallet IN ('withdrawal','withdrawal_fees') OR reason IN ('链上提币申请','提币退回资金账户')) AND NOT EXISTS(SELECT 1 FROM withdrawals w WHERE w.id=m.ref)").fetch_one(&mut *c).await?;
    if orphan > 0 {
        mismatches += orphan;
        issue(json!({"check":"unmatched_movements","count":orphan}))
    }
    let (address_receipts, address_differences) = crate::withdrawal_book::audit::verify(c).await?;
    if address_differences > 0 {
        mismatches += address_differences;
        issue(json!({"check":"withdrawal_address_authority","count":address_differences}));
    }
    Ok(
        json!({"requests":requests,"addressReceipts":address_receipts,"addressDifferences":address_differences,"paid":paid.into_iter().map(|(a,v)|(a,fmt_wide(v))).collect::<BTreeMap<_,_>>(),"mismatches":mismatches}),
    )
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Reply {
    let mut db = app.db.begin().await?;
    auth::user(&mut db, &h).await?.admin()?;
    let _permit = REPORTS
        .try_acquire()
        .map_err(|_| unavailable("已有出款对账进行中"))?;
    let mut issues = vec![];
    let summary = run(&mut db, |r| {
        if issues.len() < 100 {
            issues.push(r)
        }
    })
    .await?;
    Ok(Json(json!({"summary":summary,"issues":issues})))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut db = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut tx = db.begin().await?;
    let summary = run(&mut tx, |r| println!("{}", json!({"difference":r}))).await?;
    tx.commit().await?;
    println!("{}", summary);
    ensure(
        summary["mismatches"] == 0,
        "提币冻结、签名凭据或已结流水存在差异",
    )
}
