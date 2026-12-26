use crate::{
    auth,
    core::*,
    native_nodes as node, payout_evm, payout_worker,
    sol_wire::{self as wire, Intent},
    withdrawals::{self as book, Reply},
};
use axum::{Json, http::HeaderMap};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub async fn register_custody(app: &App) -> Result<()> {
    if app.payout.sol_nonces.is_empty() {
        return Ok(());
    }
    let lane = app.payout.lane("SOL")?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    for (address, role) in std::iter::once((&lane.address, "source"))
        .chain(app.payout.sol_nonces.iter().map(|a| (a, "nonce")))
    {
        let conflicts:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM addresses WHERE network='SOL' AND address=?1)
            OR EXISTS(SELECT 1 FROM withdrawals WHERE network='SOL' AND address=?1 AND state NOT IN ('verify','cancelled','declined'))
            OR EXISTS(SELECT 1 FROM sol_custody_accounts WHERE address=?1 AND role<>?2)")
            .bind(address).bind(role).fetch_one(&mut *tx).await?;
        ensure(!conflicts, "SOL 托管公钥与充值池、外部收款或原账户用途冲突")?;
        sqlx::query("INSERT OR IGNORE INTO sol_custody_accounts VALUES(?,?)")
            .bind(address)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
pub async fn check_import(
    c: &mut SqliteConnection,
    address: &str,
    cfg: &book::Config,
) -> Result<()> {
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sol_custody_accounts WHERE address=?1)
        OR EXISTS(SELECT 1 FROM withdrawals WHERE network='SOL' AND address=?1 AND state NOT IN ('verify','cancelled','declined'))")
        .bind(address).fetch_one(c).await?;
    ensure(
        !used && !cfg.is_source(address) && !cfg.sol_nonces.iter().any(|a| a == address),
        "SOL 托管公钥和已登记的外部收款地址不能加入充值池",
    )
}
pub async fn external(
    c: &mut SqliteConnection,
    cfg: &book::Config,
    source: &str,
    to: &str,
) -> Result<()> {
    wire::account(to)?;
    let internal: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM addresses WHERE network='SOL' AND address IN (?1,?2))
        OR EXISTS(SELECT 1 FROM sol_custody_accounts WHERE address=?2)",
    )
    .bind(source)
    .bind(to)
    .fetch_one(c)
    .await?;
    ensure(
        !internal && to != source && !cfg.is_source(to) && !cfg.sol_nonces.iter().any(|a| a == to),
        "请使用外部 SOL 收款地址，托管账户与充值池须分开",
    )
}
pub async fn terms(c: &mut SqliteConnection, w: &SqliteRow, revision: i64) -> Result<Intent> {
    let r=sqlx::query("SELECT p.*,v.action,v.message_hash FROM sol_payouts p JOIN sol_payout_versions v USING(wid) WHERE p.wid=? AND v.revision=?")
        .bind(w.get::<&str,_>("id")).bind(revision).fetch_one(c).await?;
    let i = Intent {
        withdrawal: w.get("id"),
        network: "SOL".into(),
        asset: "SOL".into(),
        action: r.get("action"),
        revision,
        genesis: r.get("genesis"),
        source: w.get("source"),
        address: w.get("address"),
        amount: fmt(w.get("amount")),
        nonce_account: r.get("nonce_account"),
        durable_nonce: r.get("durable_nonce"),
        anchor_slot: r.get("anchor_slot"),
        fee_lamports: r.get::<i64, _>("fee_lamports").to_string(),
        max_fee_lamports: r.get::<i64, _>("fee_cap").to_string(),
    };
    ensure(
        i.source == r.get::<&str, _>("source")
            && i.package()?["signingHash"] == r.get::<&str, _>("message_hash"),
        "SOL 指令摘要与登记记录不符",
    )?;
    Ok(i)
}
pub async fn package(app: &App, c: &mut SqliteConnection, w: &SqliteRow) -> Reply {
    let i = terms(c, w, w.get("revision")).await?;
    Ok(Json(payout_evm::approved_value(app, i.package()?)?))
}
pub async fn attempts(c: &mut SqliteConnection, wid: &str, staff: bool) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT v.*,p.note,p.nonce_account FROM sol_payout_versions v JOIN sol_payouts p USING(wid) WHERE v.wid=? ORDER BY revision DESC")
        .bind(wid).fetch_all(c).await?;
    Ok(rows.iter().map(|r|{
        let mut v=json!({"revision":r.get::<i64,_>("revision"),"action":r.get::<&str,_>("action"),"txHash":r.get::<Option<&str>,_>("signature"),"sentAt":r.get::<i64,_>("last_send")});
        if staff {v["nodeNote"]=json!(r.get::<&str,_>("note"));v["nonceAccount"]=json!(r.get::<&str,_>("nonce_account"));}
        v
    }).collect())
}

// Current and Initialized are both variant 1 in the system nonce account's
// little-endian bincode layout. Uninitialized and legacy nonce accounts cannot be used.
pub fn nonce_state(value: &Value, authority: &str) -> Result<(String, i64)> {
    ensure(
        value["owner"] == wire::SYSTEM
            && value["executable"] == false
            && value["data"][1] == "base64",
        "需要 System Program 持久 nonce 账户",
    )?;
    let bytes = wire::decode(value["data"][0].as_str().unwrap_or(""))?;
    ensure(
        bytes.len() == 80
            && bytes[..8] == [1, 0, 0, 0, 1, 0, 0, 0]
            && bytes[8..40] == wire::key(authority)?,
        "nonce 账户未初始化或不属于当前独立签名方",
    )?;
    let fee = u64::from_le_bytes(bytes[72..80].try_into().unwrap());
    let fee = i64::try_from(fee)
        .ok()
        .ok_or_else(|| bad("nonce 账户网络费无效"))?;
    Ok((bs58::encode(&bytes[40..72]).into_string(), fee))
}
fn recipient(value: &Value, lamports: u64, rent: u64) -> Result<()> {
    if value.is_null() {
        return ensure(lamports >= rent, "到账数量不足以建立新的 SOL 收款账户");
    }
    ensure(
        value["executable"] == false
            && value["owner"].is_string()
            && value["owner"] != "Sysvar1111111111111111111111111111111111111",
        "无法向可执行程序或系统变量提币",
    )
}
pub async fn check_request(
    app: &App,
    h: &HeaderMap,
    key: &str,
    source: &str,
    to: &str,
    amount: i64,
) -> Result<()> {
    let mut read = app.db.acquire().await?;
    let caller = auth::user(&mut read, h).await?;
    book::eligible(&mut read, &caller.id, "SOL").await?;
    external(&mut read, &app.payout, source, to).await?;
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM withdrawals WHERE uid=? AND request_key=?)",
    )
    .bind(&caller.id)
    .bind(key)
    .fetch_one(&mut *read)
    .await?;
    if known {
        return Ok(());
    }
    crate::withdrawal_book::allowed(&mut read, &caller.id, "SOL", "SOL", to).await?;
    drop(read);
    node::identity(app, "SOL").await?;
    let (state, minimum) = tokio::try_join!(
        node::rpc(
            app,
            "SOL",
            "getAccountInfo",
            json!([to,{"commitment":"finalized","encoding":"base64","dataSlice":{"offset":0,"length":0}}])
        ),
        node::rpc(
            app,
            "SOL",
            "getMinimumBalanceForRentExemption",
            json!([0,{"commitment":"finalized"}])
        )
    )?;
    recipient(
        state
            .get("value")
            .ok_or_else(|| unavailable("无法核对 SOL 接收账户"))?,
        amount as u64 * 10,
        minimum
            .as_u64()
            .ok_or_else(|| unavailable("无法核对 SOL 最低余额"))?,
    )
}
struct Candidate {
    account: String,
    nonce: String,
    fee: i64,
    slot: i64,
    balance: u64,
}
async fn available(c: &mut SqliteConnection, app: &App) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT j.value FROM json_each(?1) j WHERE NOT EXISTS(SELECT 1 FROM sol_payouts p WHERE p.genesis=?2 AND p.nonce_account=j.value AND p.final_revision IS NULL) ORDER BY j.key")
        .bind(json!(app.payout.sol_nonces).to_string()).bind(app.chains.native.sol_genesis()).fetch_all(c).await?)
}
async fn inspect(app: &App, w: &SqliteRow, nonces: &[String], rent: u64) -> Result<Vec<Candidate>> {
    let source = w.get::<&str, _>("source");
    let amount = w.get::<i64, _>("amount") as u64 * 10;
    let mut keys = vec![source, w.get("address")];
    keys.extend(nonces.iter().map(String::as_str));
    let snapshot = node::rpc(
        app,
        "SOL",
        "getMultipleAccounts",
        json!([keys,{"encoding":"base64","commitment":"finalized","dataSlice":{"offset":0,"length":80}}]),
    )
    .await?;
    let slot = node::num(&snapshot["context"]["slot"])?;
    let rows = snapshot["value"]
        .as_array()
        .filter(|r| r.len() == keys.len())
        .ok_or_else(|| unavailable("Solana 节点缺少最终确认的账户快照"))?;
    ensure(
        rows[0]["owner"] == wire::SYSTEM
            && rows[0]["executable"] == false
            && rows[0]["data"] == json!(["", "base64"]),
        "SOL 出款方须为普通系统钱包",
    )?;
    let balance = rows[0]["lamports"]
        .as_u64()
        .ok_or_else(|| unavailable("SOL 出款余额无效"))?;
    recipient(&rows[1], amount, rent)?;
    let cap = app.payout.lane("SOL")?.cap;
    Ok(nonces
        .iter()
        .zip(&rows[2..])
        .filter_map(|(account, r)| {
            let (nonce, fee) = nonce_state(r, source).ok()?;
            (fee <= cap).then(|| Candidate {
                account: account.clone(),
                nonce,
                fee,
                slot,
                balance,
            })
        })
        .collect())
}
pub async fn prepare(
    app: &App,
    h: &HeaderMap,
    wid: &str,
    action: &str,
    prior: i64,
    v: &Value,
) -> Reply {
    if action == "void" {
        return cancel_intent(app, h, wid, prior, text(v, "reason", 240)?).await;
    }
    ensure(
        action == "approve" && prior == 0,
        "SOL 指令只能创建付款或互斥撤销版本",
    )?;
    let mut read = app.db.acquire().await?;
    auth::user(&mut read, h).await?.admin()?;
    let w = book::get(&mut read, wid).await?;
    ensure(w.get::<&str, _>("state") == "review", "本笔提币已处理")?;
    payout_worker::payment_allowed(app, &mut read, &w).await?;
    let free = available(&mut read, app).await?;
    drop(read);
    ensure(
        !free.is_empty(),
        "所有 SOL nonce 账户都有在途提币，请在最终确认后重试",
    )?;
    node::identity(app, "SOL").await?;
    let rent = node::rpc(
        app,
        "SOL",
        "getMinimumBalanceForRentExemption",
        json!([0,{"commitment":"finalized"}]),
    )
    .await?
    .as_u64()
    .ok_or_else(|| unavailable("无法核对 Solana 账户最低余额"))?;
    // RPC supports at most 100 accounts per snapshot. More nonce accounts use
    // additional pages, keeping slow node reads outside the SQLite writer.
    let mut insufficient = false;
    for group in free.chunks(98) {
        let candidates = inspect(app, &w, group, rent).await?;
        if candidates.is_empty() {
            continue;
        }
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let admin = auth::user(&mut tx, h).await?;
        admin.admin()?;
        let w = book::get(&mut tx, wid).await?;
        ensure(
            w.get::<&str, _>("state") == "review"
                && w.get::<i64, _>("revision") == 0
                && w.get::<&str, _>("uid") != admin.id,
            "本单已处理或无权审批本人出款",
        )?;
        payout_worker::payment_allowed(app, &mut tx, &w).await?;
        let lane = app.payout.lane("SOL")?;
        let genesis = app.chains.native.sol_genesis();
        let newest:Option<i64>=sqlx::query_scalar("SELECT MAX(final_slot) FROM sol_payouts WHERE genesis=? AND source=? AND final_revision IS NOT NULL").bind(genesis).bind(&lane.address).fetch_one(&mut *tx).await?;
        let (reserved, _) = source_reserve(&mut tx, genesis, &lane.address).await?;
        let required = i128::from(reserved) + i128::from(w.get::<i64, _>("amount")) * 10;
        for cc in candidates {
            ensure(
                newest.is_none_or(|at| at <= cc.slot),
                "SOL 节点落后于已结算槽位，请重读最终状态",
            )?;
            let rest = i128::from(cc.balance) - required - i128::from(cc.fee);
            if rest != 0 && rest < i128::from(rent) {
                insufficient = true;
                continue;
            }
            let saved=sqlx::query("INSERT INTO sol_payouts(wid,genesis,source,nonce_account,durable_nonce,anchor_slot,fee_lamports,fee_cap) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING")
                .bind(wid).bind(genesis).bind(&lane.address).bind(&cc.account).bind(&cc.nonce).bind(cc.slot).bind(cc.fee).bind(lane.cap).execute(&mut *tx).await?;
            if saved.rows_affected() == 0 {
                continue;
            }
            let i = Intent {
                withdrawal: wid.into(),
                network: "SOL".into(),
                asset: "SOL".into(),
                revision: 1,
                action: "pay".into(),
                genesis: genesis.into(),
                source: lane.address.clone(),
                address: w.get("address"),
                amount: fmt(w.get("amount")),
                nonce_account: cc.account,
                durable_nonce: cc.nonce,
                anchor_slot: cc.slot,
                fee_lamports: cc.fee.to_string(),
                max_fee_lamports: lane.cap.to_string(),
            };
            let pkg = save_version(&mut tx, &i).await?;
            sqlx::query("UPDATE withdrawals SET state='sign',revision=1,updated=?,reason='等待 Solana 独立签名' WHERE id=?").bind(now()).bind(wid).execute(&mut *tx).await?;
            audit(
                &mut tx,
                &admin.id,
                "withdraw_sol_approve",
                wid,
                &i.nonce_account,
            )
            .await?;
            tx.commit().await?;
            return Ok(Json(payout_evm::approved_value(app, pkg)?));
        }
        tx.rollback().await?;
    }
    if insufficient {
        return Err(bad("SOL 托管可用资金不足以覆盖在途出款和网络费"));
    }
    Err(unavailable(
        "可用 nonce 已被占用，或其链上权限、费用尚未满足出款条件",
    ))
}
async fn save_version(c: &mut SqliteConnection, i: &Intent) -> Result<Value> {
    let pkg = i.package()?;
    sqlx::query(
        "INSERT INTO sol_payout_versions(wid,revision,action,message_hash) VALUES(?,?,?,?)",
    )
    .bind(&i.withdrawal)
    .bind(i.revision)
    .bind(&i.action)
    .bind(pkg["signingHash"].as_str())
    .execute(c)
    .await?;
    Ok(pkg)
}
async fn cancel_intent(app: &App, h: &HeaderMap, wid: &str, prior: i64, reason: &str) -> Reply {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let admin = auth::user(&mut tx, h).await?;
    admin.admin()?;
    let w = book::get(&mut tx, wid).await?;
    ensure(
        prior == 1
            && w.get::<i64, _>("revision") == 1
            && matches!(w.get::<&str, _>("state"), "sign" | "broadcast")
            && admin.id != w.get::<&str, _>("uid"),
        "原 SOL 付款已结束或撤销指令已出具",
    )?;
    let mut i = terms(&mut tx, &w, 1).await?;
    i.action = "void".into();
    i.revision = 2;
    let pkg = save_version(&mut tx, &i).await?;
    sqlx::query(
        "UPDATE withdrawals SET state='sign',revision=2,tx_hash='',reason=?,updated=? WHERE id=?",
    )
    .bind(reason)
    .bind(now())
    .bind(wid)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, &admin.id, "withdraw_sol_void", wid, reason).await?;
    tx.commit().await?;
    Ok(Json(payout_evm::approved_value(app, pkg)?))
}
pub async fn attach(
    app: &App,
    c: &mut SqliteConnection,
    w: &SqliteRow,
    admin: &User,
    rev: i64,
    v: &Value,
) -> Result<Value> {
    let wid = w.get::<&str, _>("id");
    let i = terms(c, w, rev).await?;
    let raw = text(v, "raw", 1644)?;
    let sig = i.signed(raw)?;
    let known: Option<String> =
        sqlx::query_scalar("SELECT signature FROM sol_payout_versions WHERE wid=? AND revision=?")
            .bind(wid)
            .bind(rev)
            .fetch_one(&mut *c)
            .await?;
    if known.as_deref() == Some(&sig) {
        return Ok(json!({"item":book::describe(w),"txHash":sig}));
    }
    ensure(
        rev == w.get::<i64, _>("revision")
            && matches!(w.get::<&str, _>("state"), "sign" | "broadcast")
            && admin.id != w.get::<&str, _>("uid"),
        "签名版本已过期或本单已结算",
    )?;
    if i.payment() {
        payout_worker::payment_allowed(app, c, w).await?;
    }
    sqlx::query("UPDATE sol_payout_versions SET raw=?,signature=? WHERE wid=? AND revision=?")
        .bind(raw)
        .bind(&sig)
        .bind(wid)
        .bind(rev)
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE withdrawals SET state='broadcast',tx_hash=?,updated=?,reason='等待 Solana 最终确认' WHERE id=?").bind(&sig).bind(now()).bind(wid).execute(&mut *c).await?;
    audit(c, &admin.id, "withdraw_sol_signed", wid, &sig).await?;
    Ok(json!({"item":book::describe(&book::get(c,wid).await?),"txHash":sig}))
}

pub async fn pending_evidence(c: &mut SqliteConnection, w: &SqliteRow) -> Result<bool> {
    let wid = w.get::<&str, _>("id");
    let rows=sqlx::query("SELECT v.*,p.final_revision,p.final_slot FROM sol_payout_versions v JOIN sol_payouts p USING(wid) WHERE wid=? ORDER BY revision")
        .bind(wid).fetch_all(&mut *c).await?;
    let revision = w.get::<i64, _>("revision");
    if !(1..=2).contains(&revision) || rows.len() != revision as usize {
        return Ok(false);
    }
    for (index, row) in rows.iter().enumerate() {
        let rev = row.get::<i64, _>("revision");
        if rev != index as i64 + 1 || row.get::<Option<i64>, _>("final_revision").is_some() {
            return Ok(false);
        }
        let i = terms(c, w, rev).await?;
        let sig = row.get::<Option<&str>, _>("signature");
        if let Some(s) = sig
            && i.signed(row.get("raw"))? != s
        {
            return Ok(false);
        }
        let known:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sol_custody_accounts WHERE (address=? AND role='source') OR (address=? AND role='nonce')")
            .bind(&i.source).bind(&i.nonce_account).fetch_one(&mut *c).await?;
        if known != 2 {
            return Ok(false);
        }
        if rev == revision
            && w.get::<&str, _>("state") == "broadcast"
            && sig != Some(w.get("tx_hash"))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn rechecks(c: &mut SqliteConnection, wid: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT original_revision,observed_revision,same_outcome,checked,signature,block,
      json_extract(original_proof,'$.slot') old_slot,json_extract(observed_proof,'$.slot') seen_slot
      FROM sol_payout_rechecks WHERE wid=? ORDER BY seq DESC LIMIT 20",
    )
    .bind(wid)
    .fetch_all(c)
    .await?;
    Ok(rows.iter().map(|r|json!({"at":r.get::<i64,_>("checked"),"fromSlot":r.get::<i64,_>("old_slot"),
        "slot":r.get::<i64,_>("seen_slot"),"revision":r.get::<i64,_>("observed_revision"),"sameOutcome":r.get::<bool,_>("same_outcome"),
        "txHash":r.get::<&str,_>("signature"),"blockHash":r.get::<&str,_>("block")})).collect())
}

async fn source_reserve(
    c: &mut SqliteConnection,
    genesis: &str,
    source: &str,
) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT lamports,requests FROM sol_source_reserves WHERE genesis=? AND source=?",
    )
    .bind(genesis)
    .bind(source)
    .fetch_optional(c)
    .await?
    .unwrap_or((0, 0)))
}
pub async fn custody(axum::extract::State(app): axum::extract::State<App>, h: HeaderMap) -> Reply {
    let mut read = app.db.acquire().await?;
    auth::user(&mut read, &h).await?.admin()?;
    drop(read);
    let env = app.environment();
    let Ok(lane) = app.payout.lane("SOL") else {
        return Ok(Json(
            json!({"network":"SOL","environment":env,"configured":false}),
        ));
    };
    if !app.chains.enabled("SOL") {
        return Ok(Json(
            json!({"network":"SOL","environment":env,"configured":false}),
        ));
    }
    node::identity(&app, "SOL").await?;
    let snapshot = node::rpc(
        &app,
        "SOL",
        "getBalance",
        json!([lane.address,{"commitment":"finalized"}]),
    )
    .await?;
    let slot = node::num(&snapshot["context"]["slot"])?;
    let balance = snapshot["value"]
        .as_u64()
        .ok_or_else(|| unavailable("缺少 SOL 出款钱包的最终余额"))?;
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let genesis = app.chains.native.sol_genesis();
    let newest:Option<i64>=sqlx::query_scalar("SELECT MAX(final_slot) FROM sol_payouts WHERE genesis=? AND source=? AND final_revision IS NOT NULL").bind(genesis).bind(&lane.address).fetch_one(&mut *tx).await?;
    ensure(
        newest.is_none_or(|n| n <= slot),
        "Solana 节点落后于已结算槽位",
    )?;
    let (reserved, pending) = source_reserve(&mut tx, genesis, &lane.address).await?;
    let free = available(&mut tx, &app).await?.len();
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM native_chain_holds WHERE network IN ('SOL','SOL-PAYOUT'))",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let difference = i128::from(balance) - i128::from(reserved);
    Ok(Json(
        json!({"network":"SOL","environment":env,"configured":true,"source":lane.address,"genesis":genesis,"finalizedSlot":slot,
        "balanceLamports":balance.to_string(),"reservedLamports":reserved.to_string(),"remainingLamports":difference.max(0).to_string(),
        "shortfallLamports":(-difference).max(0).to_string(),"pending":pending,"configuredNonces":app.payout.sol_nonces.len(),"unreservedNonces":free,"chainHold":held}),
    ))
}
pub async fn reserve_differences(c: &mut SqliteConnection) -> Result<i64> {
    Ok(sqlx::query_scalar("WITH expected AS MATERIALIZED(
        SELECT genesis,p.source,SUM(w.amount*10+p.fee_lamports) total,COUNT(*) n FROM sol_payouts p JOIN withdrawals w ON w.id=p.wid
        WHERE p.final_revision IS NULL GROUP BY genesis,p.source)
        SELECT (SELECT COUNT(*) FROM expected e LEFT JOIN sol_source_reserves s USING(genesis,source) WHERE e.total IS NOT s.lamports OR e.n IS NOT s.requests)
        +(SELECT COUNT(*) FROM sol_source_reserves s WHERE (s.requests<>0 OR s.lamports<>0) AND NOT EXISTS(SELECT 1 FROM expected e WHERE e.genesis=s.genesis AND e.source=s.source))").fetch_one(c).await?)
}
