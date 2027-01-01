use crate::{
    auth,
    core::*,
    native_nodes::{self as nodes, Proof},
};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::sync::LazyLock;
use tokio::sync::Semaphore;

static MANUAL_LOOKUPS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(16));

pub async fn asset_available(c: &mut SqliteConnection, coin: &str) -> Result<()> {
    let Some(n) = nodes::network_for(coin) else {
        return Ok(());
    };
    network_available(c, n).await
}
pub(super) async fn network_available(c: &mut SqliteConnection, n: &str) -> Result<()> {
    if network_held(c, n).await? {
        return Err(unavailable(
            "该资产正在核对已入账区块，暂停充值、划转及新现货委托",
        ));
    }
    Ok(())
}
pub(crate) async fn network_held(c: &mut SqliteConnection, n: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM native_chain_holds WHERE network=?1 OR network=?1||'-PAYOUT' OR (?1='TRC20' AND network GLOB 'TRC20-HISTORY:*'))",
    )
    .bind(n)
    .fetch_one(c)
    .await?)
}
pub async fn hold(
    c: &mut SqliteConnection,
    n: &str,
    height: i64,
    expected: &str,
    observed: &str,
) -> Result<()> {
    let changed=sqlx::query("INSERT INTO native_chain_holds(network,height,expected,observed,detected) VALUES(?,?,?,?,?)
        ON CONFLICT(network) DO UPDATE SET height=excluded.height,expected=excluded.expected,observed=excluded.observed
        WHERE excluded.height<native_chain_holds.height")
        .bind(n).bind(height).bind(expected).bind(observed).bind(now()).execute(&mut *c).await?.rows_affected();
    if changed == 0 {
        return Ok(());
    }
    sqlx::query("INSERT INTO native_account_holds(network,uid,height)
        SELECT ?1,uid,MIN(height) FROM (
            SELECT uid,height FROM native_deposit_receipts WHERE network=?1 AND height>=?2
            UNION ALL SELECT uid,height FROM deposits WHERE network=?1 AND ?1 IN ('ERC20','TRC20') AND height>=?2
        ) GROUP BY uid
        ON CONFLICT(network,uid) DO UPDATE SET height=MIN(native_account_holds.height,excluded.height)")
        .bind(n).bind(height).execute(&mut *c).await?;
    // Set the effective account flag before releasing the writer. Existing matching,
    // merchant and C2C authorization checks immediately protect proceeds in other assets.
    freeze_owners(c, n).await
}
pub(super) async fn freeze_owners(c: &mut SqliteConnection, n: &str) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO native_guarded_accounts(uid,manual_frozen,pending)
        SELECT u.id,u.frozen,1 FROM native_account_holds h JOIN users u ON u.id=h.uid WHERE h.network=?").bind(n).execute(&mut *c).await?;
    sqlx::query("UPDATE users SET frozen=1 WHERE frozen=0 AND id IN (SELECT uid FROM native_account_holds WHERE network=?)")
        .bind(n).execute(&mut *c).await?;
    Ok(())
}
pub async fn restore_guards(c: &mut SqliteConnection) -> Result<()> {
    sqlx::query("UPDATE users SET frozen=(SELECT manual_frozen FROM native_guarded_accounts g WHERE g.uid=users.id)
        WHERE id IN (SELECT g.uid FROM native_guarded_accounts g WHERE g.pending=0 AND NOT EXISTS(SELECT 1 FROM native_account_holds h WHERE h.uid=g.uid))")
        .execute(&mut *c).await?;
    sqlx::query("DELETE FROM native_guarded_accounts WHERE pending=0 AND NOT EXISTS(SELECT 1 FROM native_account_holds h WHERE h.uid=native_guarded_accounts.uid)").execute(c).await?;
    Ok(())
}
pub async fn guard_worker(app: App) {
    let mut after = String::new();
    loop {
        let result:Result<usize>=async{
            let ids:Vec<String>=sqlx::query_scalar("SELECT uid FROM native_guarded_accounts WHERE pending=1 AND uid>? ORDER BY uid LIMIT 64")
                .bind(&after).fetch_all(&app.db).await?;
            for uid in &ids{
                let mut tx=app.writer.begin_with("BEGIN IMMEDIATE").await?;
                let n=sqlx::query("UPDATE native_guarded_accounts SET pending=0 WHERE uid=? AND pending=1")
                    .bind(uid).execute(&mut *tx).await?.rows_affected();
                if n>0{
                    if let Err(err)=crate::api::restrict_account(&mut tx,uid,None).await{
                        tx.rollback().await?;eprintln!("native account guard: {}",err.1);continue
                    }
                    audit(&mut tx,POOL,"native_deposit_hold",uid,"已入账区块发生变化，资金与在途订单进入复核").await?;
                    restore_guards(&mut tx).await?;
                }
                tx.commit().await?;
            }
            if let Some(uid)=ids.last(){after=uid.clone();}
            Ok(ids.len())
        }.await;
        match result {
            Ok(64) => continue,
            Err(e) => eprintln!("native guard worker: {}", e.1),
            _ => {}
        }
        after.clear();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}
pub async fn holds(c: &mut SqliteConnection) -> Result<Value> {
    let rows = sqlx::query("SELECT CASE WHEN network='BTC-PAYOUT' THEN 'BTC' WHEN network GLOB 'TRC20-HISTORY:*' THEN 'TRC20' ELSE network END AS network, MIN(height) AS height FROM native_chain_holds GROUP BY 1")
        .fetch_all(c)
        .await?;
    let mut v = json!({});
    for r in rows {
        v[r.get::<&str, _>("network")] = json!(r.get::<i64, _>("height"));
    }
    Ok(v)
}
pub async fn status(app: &App, c: &mut SqliteConnection) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for n in nodes::NETWORKS {
        let r=sqlx::query("SELECT (SELECT height FROM native_block_cursor WHERE network=?) last_block,
            (SELECT MAX(height) FROM native_deposit_receipts WHERE network=?1) last_deposit,
            CASE WHEN ?1='ERC20' THEN (SELECT count(*) FROM eth_address_backfill) ELSE 0 END pending_addresses,
            (SELECT COUNT(DISTINCT uid) FROM native_account_holds WHERE network=?1 OR (?1='BTC' AND network='BTC-PAYOUT')) affected,h.height,h.expected,h.observed,h.detected
            FROM (SELECT 1) a LEFT JOIN native_chain_holds h ON h.network=?1 OR (?1='BTC' AND h.network='BTC-PAYOUT') ORDER BY h.height LIMIT 1")
            .bind(n).fetch_one(&mut *c).await?;
        rows.push(json!({"network":n,"asset":nodes::asset(n),"enabled":app.chains.enabled(n),"lastBlock":r.get::<Option<i64>,_>("last_block"),
            "lastDeposit":r.get::<Option<i64>,_>("last_deposit"),"affected":r.get::<i64,_>("affected"),"pendingAddresses":r.get::<i64,_>("pending_addresses"),"conflictHeight":r.get::<Option<i64>,_>("height"),
            "expected":r.get::<Option<String>,_>("expected"),"observed":r.get::<Option<String>,_>("observed"),"detected":r.get::<Option<i64>,_>("detected")}));
    }
    Ok(rows)
}
pub fn native_amount(n: &str, units: u128) -> String {
    let decimals = match n {
        "BSC" | "ERC20" => 18,
        "SOL" => 9,
        _ => 8,
    };
    let power = 10u128.pow(decimals);
    let fraction = format!("{:0width$}", units % power, width = decimals as usize);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        (units / power).to_string()
    } else {
        format!("{}.{fraction}", units / power)
    }
}
async fn latest_block(c: &mut SqliteConnection, n: &str) -> Result<Option<(i64, String)>> {
    Ok(sqlx::query_as("SELECT height,block_hash FROM native_chain_blocks WHERE network=? ORDER BY height DESC LIMIT 1").bind(n).fetch_optional(c).await?)
}
// Prove that a late/manual transfer shares the canonical history of the highest
// already credited block. Read the higher hash last. If another writer advanced
// that boundary while RPC ran, release the writer and verify the new boundary.
pub(super) async fn guarded_writer(
    app: &App,
    n: &str,
    p: &Proof,
) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
    anchored_writer(app, n, p.block, &p.hash).await
}

pub(crate) async fn anchored_writer(
    app: &App,
    n: &str,
    height: i64,
    hash: &str,
) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
    loop {
        let previous = {
            let mut c = app.db.acquire().await?;
            latest_block(&mut c, n).await?
        };
        let check_previous = async {
            if let Some((h, expected)) = &previous {
                let seen = crate::native_scan::canonical_hash(app, n, *h).await?;
                if seen != *expected {
                    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
                    hold(&mut tx, n, *h, expected, &seen).await?;
                    tx.commit().await?;
                    return Err(unavailable("已入账区块正在复核"));
                }
            }
            Ok(())
        };
        let check_new = async {
            ensure(
                crate::native_scan::canonical_hash(app, n, height).await? == hash,
                "充值交易的规范区块已变化，请重新核验",
            )
        };
        match &previous {
            Some((h, prior)) if *h == height => {
                check_previous.await?;
                ensure(prior == hash, "充值证明与已入账区块不符")?;
            }
            Some((h, _)) if *h > height => {
                check_new.await?;
                check_previous.await?;
            }
            _ => {
                check_previous.await?;
                check_new.await?;
            }
        }
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        if latest_block(&mut tx, n).await? == previous {
            let prior: Option<String> = sqlx::query_scalar(
                "SELECT block_hash FROM native_chain_blocks WHERE network=? AND height=? LIMIT 1",
            )
            .bind(n)
            .bind(height)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(old) = prior.filter(|old| old != hash) {
                hold(&mut tx, n, height, &old, hash).await?;
                tx.commit().await?;
                return Err(unavailable("已入账高度的区块哈希发生变化，等待核对"));
            }
            return Ok(tx);
        }
        tx.rollback().await?;
    }
}
pub async fn post(
    app: &App,
    n: &str,
    address: &str,
    p: &Proof,
    caller: Option<&HeaderMap>,
) -> Result<Option<Value>> {
    if p.parts.is_empty() {
        return Ok(None);
    }
    let mut tx = guarded_writer(app, n, p).await?;
    let result = post_in_tx(app, &mut tx, n, address, p, caller).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn post_in_tx(
    app: &App,
    c: &mut SqliteConnection,
    n: &str,
    address: &str,
    p: &Proof,
    caller: Option<&HeaderMap>,
) -> Result<Option<Value>> {
    let (uid,start,assigned):(String,i64,i64)=sqlx::query_as("SELECT a.uid,n.start_height,a.assigned FROM native_deposit_addresses n JOIN addresses a USING(network,address) WHERE n.network=? AND n.address=?")
        .bind(n).bind(address).fetch_one(&mut *c).await?;
    if let Some(h) = caller {
        ensure(
            auth::user(&mut *c, h).await?.id == uid,
            "收款地址与登录设备不符",
        )?;
    }
    if p.block < start || (n == "ERC20" && p.time < assigned) {
        return Ok(None);
    }
    let coin = nodes::asset(n);
    asset_available(&mut *c, coin).await?;
    // A UTXO's change has no identifiable external payer. For SOL the system
    // instructions identify each payer and the account delta caps the total.
    let addresses: Vec<&str> = match &p.origins {
        nodes::Origins::Inputs(inputs) => inputs.iter().map(String::as_str).collect(),
        nodes::Origins::SolanaTransfers(items) => items.iter().map(|(a, _)| a.as_str()).collect(),
    };
    let mut managed:std::collections::HashSet<String>=sqlx::query_scalar::<_,String>(
        "SELECT address FROM addresses WHERE network=? AND address IN (SELECT value FROM json_each(?))")
        .bind(n).bind(json!(addresses).to_string()).fetch_all(&mut *c).await?.into_iter().collect();
    if n == "ERC20" {
        for origin in &addresses {
            if crate::chain::managed_evm_origin(app, c, origin).await? {
                return Ok(None);
            }
        }
    }
    if n == "BTC" {
        if let Ok(lane) = app.payout.lane(n) {
            managed.insert(lane.address.clone());
        }
        let sources:Vec<String>=sqlx::query_scalar("SELECT DISTINCT source FROM withdrawals WHERE network='BTC' AND revision>0 AND source IN (SELECT value FROM json_each(?))")
            .bind(json!(&addresses).to_string()).fetch_all(&mut *c).await?;
        managed.extend(sources);
    }
    if n == "SOL" {
        let custody:Vec<String>=sqlx::query_scalar("SELECT address FROM sol_custody_accounts WHERE address IN (SELECT value FROM json_each(?))")
            .bind(json!(&addresses).to_string()).fetch_all(&mut *c).await?;
        managed.extend(custody);
    }
    let internal = match &p.origins {
        nodes::Origins::Inputs(inputs) if inputs.iter().any(|s| managed.contains(s)) => {
            return Ok(None);
        }
        nodes::Origins::SolanaTransfers(items) => items
            .iter()
            .filter(|(a, _)| managed.contains(a))
            .map(|(_, q)| u128::from(*q))
            .sum(),
        _ => 0,
    };
    ensure(!p.immature, "挖矿交易尚未达到 101 次确认")?;
    let factor = nodes::factor(n);
    let mut remainder: i64 =
        sqlx::query_scalar("SELECT units FROM native_remainders WHERE uid=? AND asset=?")
            .bind(&uid)
            .bind(coin)
            .fetch_optional(&mut *c)
            .await?
            .unwrap_or(0);
    if p.parts.iter().any(|(_, raw)| *raw <= internal) {
        return Ok(None);
    }
    let (mut added, mut records, mut total) = (0u32, 0u32, 0i128);
    for &(idx, raw) in &p.parts {
        let raw = raw - internal;
        let value = raw
            .checked_add(remainder as u128)
            .ok_or_else(|| bad("充值金额超出范围"))?;
        let amount = i64::try_from(value / factor).map_err(|_| bad("充值金额超出账本范围"))?;
        let left = (value % factor) as i64;
        let inserted=sqlx::query("INSERT INTO native_deposit_receipts(network,txid,idx,uid,address,asset,raw_units,height,block_hash,block_time,amount,remainder,created)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(network,txid,idx) DO NOTHING")
            .bind(n).bind(&p.txid).bind(idx).bind(&uid).bind(address).bind(coin).bind(raw.to_string()).bind(p.block)
            .bind(&p.hash).bind(p.time).bind(amount).bind(left).bind(now()).execute(&mut *c).await?.rows_affected();
        if inserted == 0 {
            continue;
        }
        records += 1;
        remainder = left;
        // Before the ETH scanner, manual claims credited the eight-decimal principal.
        // Preserve that journal entry and restore only a whole atom carried by proven wei.
        let legacy: Option<(String, String, i64, i64)> = if n == "ERC20" {
            sqlx::query_as("SELECT uid,address,amount,height FROM deposits WHERE network=? AND txid=? AND idx=? AND asset='ETH'")
                .bind(n).bind(&p.txid).bind(idx).fetch_optional(&mut *c).await?
        } else {
            None
        };
        if let Some((owner, paid_to, principal, height)) = legacy {
            ensure(
                owner == uid
                    && paid_to == address
                    && height == p.block
                    && i128::from(principal) == (raw / factor) as i128,
                "原 ETH 入账凭证与链上交易不一致",
            )?;
            let carry = amount - principal;
            if carry > 0 {
                change(
                    c,
                    &uid,
                    "funding",
                    coin,
                    (carry, 0),
                    &format!("{n}:{}:{idx}:wei", p.txid),
                    "ETH 历史尾数结转",
                )
                .await?;
                total += i128::from(carry);
                added += 1;
            }
        } else if amount > 0 {
            sqlx::query("INSERT INTO deposits(network,txid,idx,uid,address,asset,amount,height,created) VALUES(?,?,?,?,?,?,?,?,?)")
                .bind(n).bind(&p.txid).bind(idx).bind(&uid).bind(address).bind(coin).bind(amount).bind(p.block).bind(now()).execute(&mut *c).await?;
            change(
                &mut *c,
                &uid,
                "funding",
                coin,
                (amount, 0),
                &format!("{n}:{}:{idx}", p.txid),
                if n == "ERC20" {
                    "链上充值确认"
                } else {
                    "原生币链上充值确认"
                },
            )
            .await?;
            total += i128::from(amount);
            added += 1;
        }
    }
    if records > 0 {
        sqlx::query("INSERT INTO native_remainders(uid,asset,units) VALUES(?,?,?) ON CONFLICT(uid,asset) DO UPDATE SET units=excluded.units")
            .bind(uid).bind(coin).bind(remainder).execute(&mut *c).await?;
    }
    Ok(Some(
        json!({"network":n,"asset":coin,"txid":p.txid,"new":added,"recorded":records,"amount":fmt_wide(total),
        "remainder":native_amount(n,remainder as u128),"events":p.parts.len()}),
    ))
}
pub async fn claim(app: &App, n: &str, address: &str, txid: &str, h: &HeaderMap) -> Result<Value> {
    nodes::txid(n, txid)?;
    let _permit = MANUAL_LOOKUPS
        .acquire()
        .await
        .map_err(|_| unavailable("充值核验暂不可用"))?;
    nodes::identity(app, n).await?;
    if !crate::native_scan::check_anchor(app, n).await? {
        return Err(unavailable("已入账区块正在复核"));
    }
    let proof = nodes::verify(app, n, address, txid, None).await?;
    post(app, n, address, &proof, Some(h))
        .await?
        .ok_or_else(|| bad("没有本地址分配后来自外部的受支持原生币转账"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    network: String,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    query: std::result::Result<Query<Page>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>> {
    let Query(q) = query.map_err(|_| bad("充值记录查询参数无效"))?;
    let n = q.network.as_str();
    let limit = q.limit.unwrap_or(20);
    ensure(
        nodes::NETWORKS.contains(&n)
            && (1..=100).contains(&limit)
            && q.before.is_none_or(|x| x > 0),
        "充值记录查询参数无效",
    )?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let rows=sqlx::query("SELECT * FROM native_deposit_receipts WHERE uid=? AND network=? AND seq<? ORDER BY seq DESC LIMIT ?")
        .bind(&u.id).bind(n).bind(q.before.unwrap_or(i64::MAX)).bind(limit as i64+1).fetch_all(&mut *tx).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let mut items = Vec::new();
    for r in rows.iter().take(limit) {
        let units = r
            .get::<&str, _>("raw_units")
            .parse::<u128>()
            .map_err(|_| unavailable("充值账本金额无效"))?;
        items.push(json!({"seq":r.get::<i64,_>("seq").to_string(),"txid":r.get::<&str,_>("txid"),"index":r.get::<i64,_>("idx"),
            "native":native_amount(n,units),"amount":fmt(r.get("amount")),"remainder":native_amount(n,r.get::<i64,_>("remainder") as u128),
            "height":r.get::<i64,_>("height"),"blockHash":r.get::<&str,_>("block_hash"),"created":r.get::<i64,_>("created")}));
    }
    Ok(Json(
        json!({"owner":u.id,"network":n,"asset":nodes::asset(n),"items":items,"next":next}),
    ))
}

pub(super) fn supports_asset(network: &str, asset: &str) -> bool {
    match network {
        "ERC20" => matches!(asset, "ETH" | "USDT"),
        "TRC20" => asset == "USDT",
        n => nodes::NETWORKS.contains(&n) && asset == nodes::asset(n),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetPage {
    network: String,
    asset: String,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn asset_history(
    State(app): State<App>,
    h: HeaderMap,
    q: std::result::Result<Query<AssetPage>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>> {
    let Query(q) = q.map_err(|_| bad("充值记录查询参数无效"))?;
    let limit = q.limit.unwrap_or(20);
    ensure(
        supports_asset(&q.network, &q.asset)
            && (1..=100).contains(&limit)
            && q.before.is_none_or(|i| i > 0),
        "请选择有效的充值币种、网络和页码",
    )?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let predicate = match (q.network.as_str(), q.asset.as_str()) {
        ("ERC20", "ETH") => "s.network='ERC20' AND s.entry=-1",
        ("ERC20", "USDT") => "s.network='ERC20' AND s.entry>=0",
        _ => "s.network=?2",
    };
    let sql = format!(
        "{RECEIPT_SQL} WHERE s.owner=?1 AND {predicate} AND s.seq<?3 AND COALESCE(n.asset,d.asset)=?4 ORDER BY s.seq DESC LIMIT ?5"
    );
    let rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(&q.network)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind(&q.asset)
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(limit)
        .map(receipt_facts)
        .collect::<Result<Vec<_>>>()?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"network":q.network,"asset":q.asset,"items":items,"next":next}),
    ))
}

pub(crate) const RECEIPT_SQL: &str = "SELECT s.seq,s.reference,s.entry,s.network,COALESCE(n.asset,d.asset) asset,COALESCE(n.amount,d.amount) amount,COALESCE(n.height,d.height) height,
        COALESCE(d.created,n.created) created,n.raw_units,n.remainder,COALESCE(n.block_hash,eb.block_hash,tp.block_hash) block_hash,COALESCE(n.block_time,ep.block_time,tp.block_time) block_time,
        CASE WHEN n.amount>d.amount THEN n.amount-d.amount ELSE 0 END carried,
        CASE WHEN s.network='TRC20' THEN CASE
            WHEN qr.conflict=1 OR d.height>=guard.height THEN 'review'
            WHEN qr.txid IS NOT NULL OR tb.height IS NULL THEN 'pending' ELSE 'verified' END END solid_status
        FROM support_deposits s
        LEFT JOIN native_deposit_receipts n ON n.network=s.network AND n.txid=s.reference AND n.idx=s.entry AND n.uid=s.owner
        LEFT JOIN deposits d ON d.network=s.network AND d.txid=s.reference AND d.idx=s.entry AND d.uid=s.owner
        LEFT JOIN ethereum_token_proofs ep ON s.network='ERC20' AND s.entry>=0 AND ep.txid=s.reference AND ep.idx=s.entry
        LEFT JOIN ethereum_credited_blocks eb ON eb.height=ep.height
        LEFT JOIN tron_token_proofs tp ON s.network='TRC20' AND tp.txid=s.reference AND tp.idx=s.entry
        LEFT JOIN tron_credited_blocks tb ON tb.height=tp.height AND tb.block_hash=tp.block_hash
        LEFT JOIN tron_deposit_rechecks qr ON s.network='TRC20' AND qr.txid=s.reference
        LEFT JOIN native_chain_holds guard ON s.network='TRC20' AND guard.network='TRC20'";

pub(crate) fn receipt_facts(r: &sqlx::sqlite::SqliteRow) -> Result<Value> {
    let network = r.get::<&str, _>("network");
    let asset = r.get::<&str, _>("asset");
    let amount = fmt(r.get("amount"));
    let exact = if let Some(raw) = r.get::<Option<&str>, _>("raw_units") {
        Some(native_amount(
            network,
            raw.parse().map_err(|_| unavailable("链上原币数量无效"))?,
        ))
    } else if asset == "USDT" {
        Some(amount.clone())
    } else {
        None
    };
    let remainder = r
        .get::<Option<i64>, _>("remainder")
        .map(|v| native_amount(network, v as u128));
    let mut result = json!({"asset":asset,"state":if r.get::<i64,_>("amount")>0 {"credited"} else {"remainder"},"seq":r.get::<i64,_>("seq").to_string(),"txid":r.get::<&str,_>("reference"),"index":r.get::<i64,_>("entry"),
            "native":exact,"amount":amount,"remainder":remainder,"carried":fmt(r.get("carried")),"height":r.get::<i64,_>("height"),
            "blockHash":r.get::<Option<String>,_>("block_hash"),"blockTime":r.get::<Option<i64>,_>("block_time"),"created":r.get::<i64,_>("created")});
    if let Some(status) = r.get::<Option<&str>, _>("solid_status") {
        result["solidStatus"] = json!(status);
    }
    Ok(result)
}
pub(super) async fn owner_receipt(
    c: &mut SqliteConnection,
    owner: &str,
    network: &str,
    txid: &str,
    index: i64,
) -> Result<Option<Value>> {
    let sql = format!(
        "{RECEIPT_SQL} WHERE s.owner=? AND s.network=? AND s.reference=? AND s.entry=? AND COALESCE(n.asset,d.asset) IS NOT NULL"
    );
    sqlx::query(&sql)
        .bind(owner)
        .bind(network)
        .bind(txid)
        .bind(index)
        .fetch_optional(c)
        .await?
        .as_ref()
        .map(receipt_facts)
        .transpose()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressQr {
    network: String,
    asset: String,
}
pub async fn address_qr(
    State(app): State<App>,
    h: HeaderMap,
    q: std::result::Result<Query<AddressQr>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>> {
    let Query(q) = q.map_err(|_| bad("收款码查询参数无效"))?;
    ensure(supports_asset(&q.network, &q.asset), "充值币种与网络不符")?;
    let (owner, address) = {
        let mut tx = app.db.begin().await?;
        let user = auth::user(&mut tx, &h).await?;
        network_available(&mut tx, &q.network).await?;
        ensure(
            !app.sandbox && app.chains.enabled(&q.network),
            "此网络的充值核验节点尚未配置",
        )?;
        let address: String =
            sqlx::query_scalar("SELECT address FROM addresses WHERE uid=? AND network=?")
                .bind(&user.id)
                .bind(&q.network)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| bad("请先领取本网络的专属收款地址"))?;
        tx.commit().await?;
        (user.id, address)
    };
    let png = crate::c2c_payees::qr::picture(address.clone()).await?;
    let mut tx = app.db.begin().await?;
    ensure(
        auth::user(&mut tx, &h).await?.id == owner,
        "请重新核对收款账户",
    )?;
    network_available(&mut tx, &q.network).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":owner,"network":q.network,"asset":q.asset,"address":address,"mime":"image/png","base64":png}),
    ))
}
