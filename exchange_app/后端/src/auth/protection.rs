pub mod audit;
pub mod help;
use super::*;
use sqlx::sqlite::SqliteRow;
use std::collections::BTreeMap;

const RESTORE_DELAY_MS: i64 = 2 * 60 * 60 * 1000;
const OUTBOUND_DELAY_MS: i64 = 48 * 60 * 60 * 1000;
const REASON: &str = "账户所有人紧急停用";

pub fn outbound_cutoff_ms() -> i64 {
    now_ms() - OUTBOUND_DELAY_MS
}

/// Seconds since epoch for the same public clock used by the withdrawal history.
pub async fn outbound_until(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    let restored: Option<i64> = sqlx::query_scalar(
        "SELECT restored_ms FROM account_outbound_changes WHERE uid=? ORDER BY restored_ms DESC LIMIT 1",
    )
    .bind(uid)
    .fetch_optional(c)
    .await?;
    Ok(restored
        .map(|t| t + OUTBOUND_DELAY_MS)
        .filter(|t| *t > now_ms())
        .map_or(0, |t| (t + 999) / 1000))
}

pub async fn allow_outbound(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    ensure(
        outbound_until(c, uid).await? == 0,
        "账户恢复或解除验证器后的 48 小时内暂停提币和 C2C 交易",
    )
}

fn operation(q: &Login) -> Result<bool> {
    match q.purpose.as_str() {
        "disable" => Ok(false),
        "restore" => Ok(true),
        _ => Err(bad("请选择紧急停用或恢复账户")),
    }
}

fn describe(row: &SqliteRow, restored: bool) -> Result<Value> {
    let id: i64 = row.get("seq");
    let disabled: i64 = row.get("disabled_ms");
    let mut v = json!({"id":id.to_string(),"owner":row.get::<&str,_>("uid"),
        "action":if restored {"restore"} else {"disable"},"disabledMs":disabled,"restoreAfterMs":disabled+RESTORE_DELAY_MS,
        "impact":serde_json::from_str::<Value>(row.get("impact")).map_err(|_|bad("账户保护处理记录异常"))?});
    if restored {
        let t = row.get::<i64, _>("restored_ms");
        v["restoredMs"] = json!(t);
        v["outboundAfterMs"] = json!(t + OUTBOUND_DELAY_MS);
    }
    Ok(v)
}

// A client that lost its response can retrieve only the original receipt with
// the same installation and mail proof. No session or password is replayed.
async fn saved(
    c: &mut SqliteConnection,
    a: &App,
    q: &Login,
    email: &str,
    device: &str,
    restored: bool,
) -> Result<Option<Result<Value>>> {
    let field = if restored {
        "restored_challenge"
    } else {
        "disabled_challenge"
    };
    let sql=format!("SELECT p.*,e.mac,e.attempts FROM account_protection_cases p JOIN email_challenges e ON e.id=p.{field}
        WHERE e.id=? AND e.email=? AND e.uid=p.uid AND e.purpose=? AND e.device_hash=? AND e.status='used' AND e.expires>?");
    let row = sqlx::query(&sql)
        .bind(&q.challenge)
        .bind(email)
        .bind(&q.purpose)
        .bind(device)
        .bind(now())
        .fetch_optional(&mut *c)
        .await?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<i64, _>("attempts") >= 5 {
        return Ok(Some(Err(code_error())));
    }
    if !valid_mail_proof(a, q, &q.purpose, email, device, row.get("mac")) {
        sqlx::query("UPDATE email_challenges SET attempts=attempts+1 WHERE id=? AND attempts<5")
            .bind(&q.challenge)
            .execute(c)
            .await?;
        return Ok(Some(Err(code_error())));
    }
    Ok(Some(describe(&row, restored)))
}

pub async fn receipt(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let restored = operation(&q)?;
    admission::protection_proof(&a, ip, &q.challenge).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let r = saved(&mut tx, &a, &q, &email, &device(&h)?, restored).await?;
    tx.commit().await?;
    Ok(Json(r.unwrap_or_else(|| Err(code_error()))?))
}

async fn cancel_pending(c: &mut SqliteConnection, uid: &str, case: i64) -> Result<Value> {
    let row=sqlx::query("SELECT (SELECT COUNT(*) FROM orders WHERE uid=?1 AND state='open') AS orders,
        (SELECT COUNT(*) FROM exit_plans WHERE uid=?1 AND state='armed')+(SELECT COUNT(*) FROM perp_entry_exits WHERE uid=?1 AND state IN ('waiting','armed'))+(SELECT COUNT(*) FROM perp_conditional_orders WHERE uid=?1 AND state IN ('armed','queued')) AS exits,
        (SELECT COUNT(*) FROM close_batches WHERE uid=?1 AND state='running') AS batches,
        (SELECT COUNT(*) FROM spot_plans WHERE uid=?1 AND state IN ('armed','queued','working')) AS spot,
        (SELECT COUNT(*) FROM convert_plans WHERE owner=?1 AND state IN('active','paused')) AS conversions,
        (SELECT COUNT(*) FROM c2c_ad_editions WHERE owner=?1 AND state IN('online','paused')) AS ads,
        (SELECT COUNT(*) FROM p2p_orders WHERE (buyer=?1 OR seller=?1) AND state IN('pending','paid','disputed')) AS escrow,
        (SELECT COUNT(*) FROM withdrawals WHERE uid=?1 AND state IN('sign','broadcast')) AS in_flight,
        (SELECT COUNT(*) FROM contracts WHERE state='open' AND (buyer=?1 OR seller=?1)) AS positions")
        .bind(uid).fetch_one(&mut *c).await?;
    sqlx::query("INSERT INTO account_protection_funds(protection,escrow,prior_state) SELECT ?1,id,state FROM p2p_orders
        WHERE (buyer=?2 OR seller=?2) AND state IN('pending','paid','disputed')").bind(case).bind(uid).execute(&mut *c).await?;
    sqlx::query("INSERT INTO account_protection_funds(protection,withdrawal,prior_state) SELECT ?,id,state FROM withdrawals
        WHERE uid=? AND state IN('review','sign','broadcast')").bind(case).bind(uid).execute(&mut *c).await?;
    // The existing account restriction triggers stop armed exits and close-all
    // tasks. Capture their counts before updating the effective ban.
    sqlx::query("UPDATE users SET banned=1 WHERE id=?")
        .bind(uid)
        .execute(&mut *c)
        .await?;
    crate::api::restrict_account(c, uid, Some(uid)).await?;
    let pending =
        sqlx::query("SELECT * FROM withdrawals WHERE uid=? AND state='review' ORDER BY seq")
            .bind(uid)
            .fetch_all(&mut *c)
            .await?;
    let mut amounts = BTreeMap::<String, i128>::new();
    for w in &pending {
        let wid = w.get::<&str, _>("id");
        crate::withdrawals::refund(c, w).await?;
        sqlx::query("UPDATE withdrawals SET state='cancelled',reason=?,updated=? WHERE id=?")
            .bind(REASON)
            .bind(now())
            .bind(wid)
            .execute(&mut *c)
            .await?;
        audit(c, uid, "cancelled", wid, REASON).await?;
        *amounts.entry(w.get("asset")).or_default() +=
            i128::from(w.get::<i64, _>("amount")) + i128::from(w.get::<i64, _>("fee"));
    }
    let returned: Vec<_> = amounts
        .iter()
        .map(|(asset, amount)| json!({"asset":asset,"amount":fmt_wide(*amount)}))
        .collect();
    Ok(
        json!({"orders":row.get::<i64,_>("orders"),"spotPlans":row.get::<i64,_>("spot"),"positionPlans":row.get::<i64,_>("exits"),
        "convertPlans":row.get::<i64,_>("conversions"),"closeBatches":row.get::<i64,_>("batches"),"ads":row.get::<i64,_>("ads"),"escrows":row.get::<i64,_>("escrow"),
        "positions":row.get::<i64,_>("positions"),"withdrawalsReturned":pending.len(),"returned":returned,
        "withdrawalsInFlight":row.get::<i64,_>("in_flight")}),
    )
}

async fn current_case(c: &mut SqliteConnection, uid: &str) -> Result<SqliteRow> {
    sqlx::query("SELECT * FROM account_protection_cases WHERE uid=? AND restored_ms IS NULL")
        .bind(uid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| bad("账户没有待恢复的自主停用记录"))
}
fn may_restore(row: &SqliteRow) -> Result<()> {
    ensure(
        !row.get::<bool, _>("manual_ban"),
        "平台封禁仍在生效，请联系平台客服",
    )?;
    ensure(
        now_ms() >= row.get::<i64, _>("disabled_ms") + RESTORE_DELAY_MS,
        "紧急停用满 2 小时后可恢复",
    )
}

pub async fn apply(
    State(a): State<App>,
    ConnectInfo(ip): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Login>,
) -> AuthResult<Json<Value>> {
    let email = q.address()?;
    let restored = operation(&q)?;
    let d = device(&h)?;
    let label = q.label()?;
    admission::protection_proof(&a, ip, &q.challenge).await?;
    if q.challenge.len() != 36 || q.code.len() != 8 {
        return Err(code_error().into());
    }

    let owner = identity(&a, &email).await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(result) = saved(&mut tx, &a, &q, &email, &d, restored).await? {
        tx.commit().await?;
        return Ok(Json(result?));
    }
    let scope = owner.as_ref().map(|r| (r.id.as_str(), r.generation));
    if !verify(&mut tx, &a, &q, &q.purpose, &email, &d, scope).await? {
        tx.commit().await?;
        return Err(code_error().into());
    }
    let owner = owner
        .as_ref()
        .filter(|r| r.customer && r.device.is_some())
        .ok_or_else(code_error)?;
    let uid = &owner.id;
    let row = if restored {
        let old = current_case(&mut tx, uid).await?;
        may_restore(&old)?;
        // Verify entitlement before running Argon2, release the writer while
        // hashing, then consume the proof and compare the same generation again.
        tx.rollback().await?;
        password_policy(&q.password)?;
        ensure(
            !password_matches(owner.hash.clone(), q.password.clone()).await?,
            "请设置与原密码不同的新密码",
        )?;
        let hash = hash(q.password.clone()).await?;
        tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(result) = saved(&mut tx, &a, &q, &email, &d, true).await? {
            tx.commit().await?;
            return Ok(Json(result?));
        }
        let active = current_case(&mut tx, uid).await?;
        may_restore(&active)?;
        let current:(String,i64,bool)=sqlx::query_as("SELECT u.hash,d.generation,u.banned FROM users u JOIN account_devices d ON d.uid=u.id WHERE u.id=?")
            .bind(uid).fetch_one(&mut *tx).await?;
        ensure(
            current == (owner.hash.clone(), owner.generation, true)
                && active.get::<i64, _>("seq") == old.get::<i64, _>("seq"),
            "账户保护状态已变更，请重新验证",
        )?;
        if let Some(e) = authenticator::check(&mut tx, &a, uid, &q.authenticator_code).await? {
            tx.commit().await?;
            return Err(e.into());
        }
        if !verify(&mut tx, &a, &q, "restore", &email, &d, scope).await? {
            tx.commit().await?;
            return Err(code_error().into());
        }
        let t = now_ms();
        sqlx::query("UPDATE users SET banned=0,hash=? WHERE id=?")
            .bind(hash)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE account_devices SET device_hash=?,device_label=?,generation=generation+1,session_hash=NULL,bound_ms=? WHERE uid=?")
            .bind(&d).bind(label).bind(t).bind(uid).execute(&mut *tx).await?;
        sqlx::query("UPDATE account_protection_cases SET restored_ms=?,restored_challenge=? WHERE seq=? RETURNING *")
            .bind(t).bind(&q.challenge).bind(active.get::<i64,_>("seq")).fetch_one(&mut *tx).await?
    } else {
        recheck(&mut tx, owner).await?;
        let case=sqlx::query("INSERT INTO account_protection_cases(uid,disabled_ms,disabled_challenge,impact) VALUES(?,?,?,'{}')")
            .bind(uid).bind(now_ms()).bind(&q.challenge).execute(&mut *tx).await?.last_insert_rowid();
        sqlx::query("UPDATE account_devices SET device_hash='',session_hash=NULL,generation=generation+1 WHERE uid=?")
            .bind(uid).execute(&mut *tx).await?;
        let impact = cancel_pending(&mut tx, uid, case).await?;
        sqlx::query("UPDATE account_protection_cases SET impact=? WHERE seq=? RETURNING *")
            .bind(impact.to_string())
            .bind(case)
            .fetch_one(&mut *tx)
            .await?
    };
    sqlx::query("DELETE FROM sessions WHERE uid=?")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    activity::record(
        &mut tx,
        uid,
        &q.purpose,
        label,
        row.get(if restored {
            "restored_ms"
        } else {
            "disabled_ms"
        }),
        activity::Origin::new(ip, &d),
    )
    .await?;
    let result = describe(&row, restored)?;
    audit(
        &mut tx,
        uid,
        if restored {
            "account_restored"
        } else {
            "account_disabled"
        },
        &row.get::<i64, _>("seq").to_string(),
        label,
    )
    .await?;
    tx.commit().await?;

    Ok(Json(result))
}

pub async fn latest(c: &mut SqliteConnection, uid: &str) -> Result<Option<Value>> {
    let row =
        sqlx::query("SELECT * FROM account_protection_cases WHERE uid=? ORDER BY seq DESC LIMIT 1")
            .bind(uid)
            .fetch_optional(c)
            .await?;
    row.as_ref()
        .map(|r| describe(r, r.get::<Option<i64>, _>("restored_ms").is_some()))
        .transpose()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    owner: String,
    before: Option<i64>,
}
pub async fn staff_history(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    user(&mut tx, &h).await?.admin()?;
    ensure(
        !q.owner.is_empty() && q.owner.len() <= 64 && q.before.is_none_or(|s| s > 0),
        "账户或分页位置无效",
    )?;
    let rows = sqlx::query(
        "SELECT * FROM account_protection_cases WHERE uid=? AND seq<? ORDER BY seq DESC LIMIT 21",
    )
    .bind(&q.owner)
    .bind(q.before.unwrap_or(i64::MAX))
    .fetch_all(&mut *tx)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .take(20)
        .map(|row| describe(row, row.get::<Option<i64>, _>("restored_ms").is_some()))
        .collect::<Result<_>>()?;
    Ok(Json(
        json!({"owner":q.owner,"items":items,"next":(rows.len()>20).then(||items[19]["id"].clone())}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FundsQuery {
    case: i64,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn funds(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<FundsQuery>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = user(&mut c, &h).await?;
    let before = q.before.unwrap_or(i64::MAX);
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "资金明细每页 1 至 100 笔")?;
    ensure(q.case > 0 && before > 0, "保护记录或分页位置无效")?;
    let owner: Option<String> =
        sqlx::query_scalar("SELECT uid FROM account_protection_cases WHERE seq=?")
            .bind(q.case)
            .fetch_optional(&mut *c)
            .await?;
    let owner = owner
        .filter(|uid| uid == &u.id || u.admin().is_ok())
        .ok_or_else(|| bad("没有可查看的保护记录"))?;
    let rows=sqlx::query("SELECT x.seq,x.prior_state,COALESCE(x.escrow,x.withdrawal) reference,x.escrow IS NOT NULL is_escrow,
        COALESCE(o.state,w.state) state,COALESCE(o.quantity,w.amount) amount,COALESCE(w.asset,'USDT') asset,COALESCE(w.fee,0) fee
        FROM account_protection_funds x LEFT JOIN p2p_orders o ON o.id=x.escrow LEFT JOIN withdrawals w ON w.id=x.withdrawal
        WHERE x.protection=? AND x.seq<? ORDER BY x.seq DESC LIMIT ?").bind(q.case).bind(before).bind((limit+1) as i64).fetch_all(&mut *c).await?;
    let items:Vec<_>=rows.iter().take(limit).map(|r|json!({"seq":r.get::<i64,_>("seq").to_string(),"kind":if r.get::<bool,_>("is_escrow"){"escrow"}else{"withdrawal"},
        "id":r.get::<&str,_>("reference"),"before":r.get::<&str,_>("prior_state"),"state":r.get::<&str,_>("state"),
        "amount":fmt(r.get("amount")),"asset":r.get::<&str,_>("asset"),"fee":fmt(r.get("fee"))})).collect();
    Ok(Json(
        json!({"owner":owner,"case":q.case.to_string(),"items":items,"next":(rows.len()>limit).then(||items[limit-1]["seq"].clone())}),
    ))
}
