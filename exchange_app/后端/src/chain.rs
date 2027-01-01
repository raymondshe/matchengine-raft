use crate::core::*;
pub(crate) mod tron_finality;
mod tron_history;
mod tron_index;
mod tron_solid_scan;
pub(crate) use tron_history::worker as tron_history_worker;
mod tron_reviews;
use num_bigint::BigUint;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeSet;
pub(crate) use tron_reviews::page as tron_review_page;
const ETH_USDT: &str = "dac17f958d2ee523a2206206994597c13d831ec7";
const TRANSFER: &str = "ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
const B58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
#[derive(Clone)]
pub struct Config {
    pub tron: String,
    pub(super) key: String,
    pub(super) tron_solid: String,
    pub(super) tron_jsonrpc: String,
    pub(super) tron_policy: crate::tron_wire::Policy,
    pub native: crate::native_nodes::Nodes,
}
impl Config {
    pub fn disabled() -> Self {
        Self {
            tron: String::new(),
            key: String::new(),
            tron_solid: String::new(),
            tron_jsonrpc: String::new(),
            tron_policy: Default::default(),
            native: Default::default(),
        }
    }
    pub fn load() -> Self {
        let tron = std::env::var("TRON_API_URL")
            .unwrap_or_else(|_| "https://api.trongrid.io".into())
            .trim_end_matches('/')
            .to_owned();
        Self {
            tron_solid: std::env::var("TRON_SOLIDITY_API_URL")
                .unwrap_or_else(|_| tron.clone())
                .trim_end_matches('/')
                .into(),
            tron_jsonrpc: std::env::var("TRON_JSONRPC_URL")
                .unwrap_or_else(|_| format!("{tron}/jsonrpc")),
            tron_policy: Default::default(),
            tron,
            key: std::env::var("TRON_PRO_API_KEY").unwrap_or_default(),
            native: crate::native_nodes::Nodes::load(),
        }
    }
    pub fn local_tron(policy: crate::tron_wire::Policy) -> Result<Self> {
        let mut c = Self::load();
        ensure(
            [&c.tron, &c.tron_solid, &c.tron_jsonrpc]
                .iter()
                .all(|u| crate::tron_wire::local_url(u)),
            "私链节点必须绑定本机回环地址",
        )?;
        c.native = Default::default();
        c.tron_policy = policy;
        Ok(c)
    }
    pub fn enabled(&self, n: &str) -> bool {
        match n {
            "TRC20" => !self.tron.is_empty(),
            n => self.native.url(n).is_some(),
        }
    }
}
fn strip(s: &str) -> &str {
    s.strip_prefix("0x").unwrap_or(s)
}
fn hexstr(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn tron_hex(s: &str) -> Result<String> {
    ensure(s.len() == 34 && s.starts_with('T'), "TRON 地址格式无效")?;
    let mut n = BigUint::from(0u8);
    for ch in s.bytes() {
        let d = B58
            .iter()
            .position(|c| *c == ch)
            .ok_or_else(|| bad("TRON 地址字符无效"))?;
        n = n * 58u8 + BigUint::from(d)
    }
    let b = n.to_bytes_be();
    ensure(
        b.len() == 25 && b[0] == 0x41 && Sha256::digest(Sha256::digest(&b[..21]))[..4] == b[21..],
        "TRON 地址校验失败",
    )?;
    Ok(hex::encode(&b[1..21]))
}
pub fn normalize(n: &str, a: &str) -> Result<String> {
    match n {
        "ERC20" => {
            ensure(
                a.starts_with("0x") && hexstr(strip(a), 40) && strip(a).bytes().any(|b| b != b'0'),
                "无效或零地址",
            )?;
            Ok(a.to_ascii_lowercase())
        }
        "TRC20" => {
            let h = tron_hex(a)?;
            ensure(h.bytes().any(|b| b != b'0'), "不能使用零地址")?;
            Ok(a.into())
        }
        n => crate::native_nodes::address(n, a),
    }
}
pub async fn allocate(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    n: &str,
    start: Option<i64>,
) -> Result<Value> {
    u.active()?;
    ensure(app.chains.enabled(n), "该网络的核验节点尚未配置")?;
    crate::native_deposits::network_available(c, n).await?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT address FROM addresses WHERE uid=? AND network=?")
            .bind(&u.id)
            .bind(n)
            .fetch_optional(&mut *c)
            .await?;
    let a = match existing {
        Some(a) => a,
        None => {
            let a:String=sqlx::query_scalar("SELECT address FROM addresses WHERE network=? AND uid IS NULL ORDER BY rowid LIMIT 1").bind(n).fetch_optional(&mut *c).await?.ok_or_else(||unavailable("该网络尚无可分配的托管收款地址，请联系平台"))?;
            sqlx::query("UPDATE addresses SET uid=?,assigned=? WHERE network=? AND address=? AND uid IS NULL").bind(&u.id).bind(now()).bind(n).bind(&a).execute(&mut *c).await?;
            if crate::native_nodes::NETWORKS.contains(&n) {
                let height = start.ok_or_else(|| unavailable("未获得新地址的链高度，请重试"))?;
                sqlx::query("INSERT INTO native_deposit_addresses(network,address,start_height) VALUES(?,?,?)")
                    .bind(n).bind(&a).bind(height).execute(&mut *c).await?;
            }
            a
        }
    };
    Ok(json!({"network":n,"address":a}))
}
async fn request(b: reqwest::RequestBuilder) -> Result<Value> {
    b.send()
        .await
        .map_err(|_| unavailable("链节点连接失败"))?
        .error_for_status()
        .map_err(|_| unavailable("链节点暂不可用"))?
        .json()
        .await
        .map_err(|_| unavailable("节点响应格式无效"))
}
pub(super) async fn rpc(
    app: &App,
    url: &str,
    method: &str,
    params: Value,
    tron: bool,
) -> Result<Value> {
    ensure(!url.is_empty(), "该网络尚未配置 RPC")?;
    let mut b = app
        .upstream(url)
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
    if tron && !app.chains.key.is_empty() {
        b = b.header("TRON-PRO-API-KEY", &app.chains.key)
    }
    let v = request(b).await?;
    if v.get("error").is_some() {
        return Err(unavailable("RPC 调用失败"));
    }
    v.get("result").cloned().ok_or_else(|| bad("无 RPC 结果"))
}
async fn eth(app: &App, m: &str, p: Value) -> Result<Value> {
    crate::native_nodes::rpc(app, "ERC20", m, p).await
}
pub(super) async fn network(app: &App, n: &str) -> Result<()> {
    let v = if n == "ERC20" {
        eth(app, "eth_chainId", json!([])).await?
    } else {
        rpc(
            app,
            &app.chains.tron_jsonrpc,
            "eth_chainId",
            json!([]),
            true,
        )
        .await?
    };
    let matches = if n == "ERC20" {
        v == "0x1"
    } else {
        // java-tron returns the last four genesis bytes, including leading zeroes.
        // Some RPC gateways encode the same chain identifier as an integer.
        let expected = &app.chains.tron_policy.genesis[56..];
        v.as_str()
            .and_then(|s| s.strip_prefix("0x"))
            .is_some_and(|raw| {
                (1..=8).contains(&raw.len())
                    && raw.bytes().all(|b| b.is_ascii_hexdigit())
                    && raw
                        .trim_start_matches('0')
                        .eq_ignore_ascii_case(expected.trim_start_matches('0'))
            })
    };
    ensure(matches, "节点网络与配置不符")?;
    if n == "TRC20" {
        let genesis = tron_solid(app, "getblockbynum", json!({"num":0})).await?;
        ensure(
            genesis["blockID"] == app.chains.tron_policy.genesis,
            "TRON 固化节点的创世区块不符",
        )?;
    }
    Ok(())
}
async fn tron_solid(app: &App, method: &str, body: Value) -> Result<Value> {
    let url = &app.chains.tron_solid;
    let mut req = app
        .upstream(url)
        .post(format!("{url}/walletsolidity/{method}"))
        .json(&body);
    if !app.chains.key.is_empty() {
        req = req.header("TRON-PRO-API-KEY", &app.chains.key);
    }
    let response = req
        .send()
        .await
        .map_err(|_| unavailable("TRON 固化节点连接失败"))?
        .error_for_status()
        .map_err(|_| unavailable("TRON 固化节点暂不可用"))?;
    serde_json::from_slice(&limited_body(response, 16 * 1024 * 1024).await?)
        .map_err(|_| unavailable("TRON 固化节点响应格式无效"))
}
fn hex_i(v: &Value) -> Result<i64> {
    i64::from_str_radix(strip(v.as_str().unwrap_or("")), 16).map_err(|_| bad("区块数据无效"))
}
fn token_units(data: &str) -> Result<i64> {
    let n = u128::from_str_radix(strip(data).trim_start_matches('0'), 16)
        .map_err(|_| bad("转账金额无效或超限"))?;
    let v = n.checked_mul(100).ok_or_else(|| bad("金额超限"))?;
    i64::try_from(v).map_err(|_| bad("金额超限"))
}
pub struct Event {
    pub idx: i64,
    pub asset: &'static str,
    pub qty: i64,
    // Canonical 20-byte sender encoded as 0x hex. Mint events have no sender.
    origin: Option<String>,
}
pub struct Receipt {
    pub txid: String,
    pub block: i64,
    pub time: i64,
    pub events: Vec<Event>,
    pub evm: Option<crate::native_nodes::Proof>,
    tron_hash: Option<String>,
}
fn token_logs(logs: &Value, to: &str, contract: &str, evm: bool) -> Result<Vec<Event>> {
    let mut out = vec![];
    for (i, l) in logs
        .as_array()
        .ok_or_else(|| bad("缺少回执日志"))?
        .iter()
        .enumerate()
    {
        let Some(topics) = l["topics"].as_array() else {
            continue;
        };
        if topics.len() != 3
            || l["removed"] == true
            || !strip(l["address"].as_str().unwrap_or("")).eq_ignore_ascii_case(contract)
            || !strip(topics[0].as_str().unwrap_or("")).eq_ignore_ascii_case(TRANSFER)
        {
            continue;
        }
        if !strip(topics[2].as_str().unwrap_or("")).eq_ignore_ascii_case(&format!(
            "{}{}",
            "0".repeat(24),
            to
        )) {
            continue;
        }
        let data = strip(l["data"].as_str().unwrap_or(""));
        ensure(hexstr(data, 64), "Transfer 金额编码无效")?;
        if data.bytes().all(|b| b == b'0') {
            continue;
        }
        let from = strip(topics[1].as_str().unwrap_or(""));
        ensure(
            hexstr(from, 64) && from.starts_with("000000000000000000000000"),
            "Transfer 付款地址编码无效",
        )?;
        let sender = &from[24..];
        out.push(Event {
            idx: if evm {
                hex_i(&l["logIndex"])?
            } else {
                i as i64
            },
            qty: token_units(data)?,
            asset: "USDT",
            origin: sender
                .bytes()
                .any(|b| b != b'0')
                .then(|| format!("0x{}", sender.to_ascii_lowercase())),
        })
    }
    Ok(out)
}
pub async fn verify(app: &App, n: &str, a: &str, txid: &str) -> Result<Receipt> {
    let raw = strip(txid).to_ascii_lowercase();
    ensure(hexstr(&raw, 64), "交易哈希应为 64 位十六进制")?;
    network(app, n).await?;
    if n == "ERC20" {
        let txid = format!("0x{raw}");
        let (proof, rc) = crate::native_nodes::evm_transfer(app, n, a, txid.clone()).await?;
        ensure(hex_i(&rc["status"])? == 1, "交易尚未确认或执行失败")?;
        let events = token_logs(&rc["logs"], strip(a), ETH_USDT, true)?;
        Ok(Receipt {
            txid,
            block: proof.block,
            time: proof.time,
            events,
            evm: Some(proof),
            tron_hash: None,
        })
    } else {
        let proof = match tron_finality::observe(app, &raw, None).await? {
            tron_finality::Observation::Confirmed(p) => p,
            tron_finality::Observation::Disagrees { reason, .. } => {
                tron_history::check_recorded(app, &raw, None).await?;
                return Err(bad(reason));
            }
        };
        tron_history::check_recorded(app, &raw, Some(&proof)).await?;
        Ok(Receipt {
            txid: raw,
            evm: None,
            tron_hash: Some(proof.hash),
            block: proof.height,
            time: proof.time,
            events: token_logs(
                &proof.logs,
                &tron_hex(a)?,
                &tron_hex(&app.chains.tron_policy.token)?,
                false,
            )?,
        })
    }
}
pub(super) async fn managed_evm_origin(
    app: &App,
    c: &mut SqliteConnection,
    origin: &str,
) -> Result<bool> {
    let (evm, tron) = crate::tron_payout::aliases("ERC20", origin)?;
    Ok(app.payout.is_source(&evm) || app.payout.is_source(&tron) ||
                    sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM addresses WHERE network IN ('ERC20','BSC','TRC20') AND address IN (?,?))
                            OR EXISTS(SELECT 1 FROM withdrawals WHERE network IN ('ERC20','BSC','TRC20') AND source IN (?,?) AND revision>0)")
                        .bind(&evm).bind(&tron).bind(&evm).bind(&tron).fetch_one(&mut *c).await?)
}
pub async fn credit(
    app: &App,
    n: &str,
    a: &str,
    receipt: &Receipt,
    caller: Option<&axum::http::HeaderMap>,
) -> Result<Value> {
    let mut tx = if let Some(proof) = &receipt.evm {
        crate::native_scan::ensure_eth_address(app, a).await?;
        crate::native_deposits::guarded_writer(app, n, proof).await?
    } else if n == "TRC20" {
        let hash = receipt
            .tron_hash
            .as_deref()
            .ok_or_else(|| bad("TRON 充值缺少固化区块凭证"))?;
        tron_history::recheck(app, &receipt.txid).await?;
        crate::native_deposits::anchored_writer(app, n, receipt.block, hash).await?
    } else {
        app.writer.begin_with("BEGIN IMMEDIATE").await?
    };
    let (uid, assigned, start): (String, i64, Option<i64>) = sqlx::query_as(
        "SELECT a.uid,a.assigned,n.start_height FROM addresses a LEFT JOIN native_deposit_addresses n USING(network,address)
         WHERE a.network=? AND a.address=? AND a.uid IS NOT NULL",
    )
    .bind(n)
    .bind(a)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(h) = caller {
        ensure(
            crate::auth::user(&mut tx, h).await?.id == uid,
            "收款地址与登录账户不符",
        )?;
    }
    if receipt.time < assigned
        || (n == "ERC20" && start.is_some_and(|height| receipt.block < height))
    {
        if caller.is_some() {
            return Err(bad("转账早于收款地址分配时间"));
        }
        return Ok(json!({"new":0,"txid":receipt.txid,"events":0}));
    }
    crate::native_deposits::network_available(&mut tx, n).await?;
    let has_native = receipt.evm.as_ref().is_some_and(|p| !p.parts.is_empty());
    ensure(
        !receipt.events.is_empty() || has_native,
        "该交易没有向本账户转入受支持资产",
    )?;
    let native = if let Some(proof) = receipt.evm.as_ref().filter(|p| !p.parts.is_empty()) {
        crate::native_deposits::post_in_tx(app, &mut tx, n, a, proof, caller).await?
    } else {
        None
    };
    let native_added = native.as_ref().and_then(|r| r["new"].as_u64()).unwrap_or(0);
    let mut added = native_added;
    let mut external = native.is_some();
    let mut custody = std::collections::HashMap::new();
    for e in &receipt.events {
        if let Some(origin) = &e.origin {
            let internal = if let Some(&prior) = custody.get(origin) {
                prior
            } else {
                let owned = managed_evm_origin(app, &mut tx, origin).await?;
                custody.insert(origin, owned);
                owned
            };
            if internal {
                continue;
            }
        }
        external = true;
        let ins=sqlx::query("INSERT INTO deposits(network,txid,idx,uid,address,asset,amount,height,created) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(network,txid,idx) DO NOTHING").bind(n).bind(&receipt.txid).bind(e.idx).bind(&uid).bind(a).bind(e.asset).bind(e.qty).bind(receipt.block).bind(now()).execute(&mut *tx).await?;
        if ins.rows_affected() == 1 {
            change(
                &mut tx,
                &uid,
                "funding",
                e.asset,
                (e.qty, 0),
                &format!("{n}:{}:{}", receipt.txid, e.idx),
                "链上充值确认",
            )
            .await?;
            added += 1
        }
        if ins.rows_affected() == 0 {
            let same:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM deposits WHERE network=? AND txid=? AND idx=? AND uid=? AND address=? AND asset=? AND amount=? AND height=?)")
                    .bind(n).bind(&receipt.txid).bind(e.idx).bind(&uid).bind(a).bind(e.asset).bind(e.qty).bind(receipt.block).fetch_one(&mut *tx).await?;
            ensure(same, "链上事件与已有充值凭证不一致")?;
        }
        if n == "TRC20" {
            sqlx::query("INSERT INTO tron_credited_blocks(height,block_hash) VALUES(?,?) ON CONFLICT(height) DO NOTHING")
                .bind(receipt.block).bind(&receipt.tron_hash).execute(&mut *tx).await?;
            let rows = sqlx::query("INSERT INTO tron_token_proofs(txid,idx,height,block_time,block_hash,verified_address,verified_amount)
                VALUES(?,?,?,?,?,?,?) ON CONFLICT(txid,idx) DO UPDATE SET block_hash=excluded.block_hash,
                verified_address=excluded.verified_address,verified_amount=excluded.verified_amount
                WHERE tron_token_proofs.height=excluded.height AND tron_token_proofs.block_time=excluded.block_time AND
                (tron_token_proofs.block_hash IS NULL OR tron_token_proofs.block_hash=excluded.block_hash)")
                .bind(&receipt.txid).bind(e.idx).bind(receipt.block).bind(receipt.time).bind(&receipt.tron_hash)
                .bind(a).bind(e.qty).execute(&mut *tx).await?;
            ensure(rows.rows_affected() == 1, "TRON 固化凭证与已入账区块不符")?;
        }
        if let Some(proof) = &receipt.evm {
            sqlx::query("INSERT OR IGNORE INTO ethereum_credited_blocks VALUES(?,?)")
                .bind(proof.block)
                .bind(&proof.hash)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT OR IGNORE INTO ethereum_token_proofs VALUES(?,?,?,?)")
                .bind(&proof.txid)
                .bind(e.idx)
                .bind(proof.block)
                .bind(proof.time)
                .execute(&mut *tx)
                .await?;
        }
    }
    ensure(external || caller.is_none(), "此笔为平台托管地址间划拨")?;
    tx.commit().await?;
    let mut result = native.unwrap_or_else(|| json!({}));
    result["new"] = json!(added);
    result["txid"] = json!(receipt.txid);
    result["events"] = json!(receipt.events.len() + usize::from(has_native));
    Ok(result)
}
async fn cursor(app: &App, n: &str, a: &str) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT value FROM cursors WHERE network=? AND address=?")
            .bind(n)
            .bind(a)
            .fetch_optional(&app.db)
            .await?,
    )
}
async fn checkpoint(app: &App, n: &str, a: &str, v: i64) -> Result<()> {
    sqlx::query("INSERT INTO cursors VALUES(?,?,?) ON CONFLICT(network,address) DO UPDATE SET value=MAX(value,excluded.value)").bind(n).bind(a).bind(v).execute(&app.writer).await?;
    Ok(())
}
pub(super) async fn first_eth_block(app: &App, assigned: i64, tip: i64) -> Result<i64> {
    let (mut l, mut h) = (0, tip.checked_add(1).ok_or_else(|| bad("链高度无效"))?);
    while l < h {
        let m = l + (h - l) / 2;
        let b = eth(
            app,
            "eth_getBlockByNumber",
            json!([format!("0x{m:x}"), false]),
        )
        .await?;
        if hex_i(&b["timestamp"])? < assigned {
            l = m + 1
        } else {
            h = m
        }
    }
    Ok(l)
}
async fn scan_address(app: &App, n: &str, a: &str, assigned: i64) -> Result<()> {
    network(app, n).await?;
    if n == "TRC20" && app.chains.tron_policy.private() {
        return tron_solid_scan::scan(app, a, assigned).await;
    }
    if n == "TRC20" {
        return tron_index::scan(app, a, assigned).await;
    }
    let previous = cursor(app, n, a).await?;
    let mut hashes = BTreeSet::new();
    let next = {
        let head = eth(app, "eth_getBlockByNumber", json!(["finalized", false])).await?;
        let tip = hex_i(&head["number"])?;
        let start = if let Some(c) = previous {
            c
        } else {
            first_eth_block(app, assigned, tip).await?
        };
        if start > tip {
            return Ok(());
        }
        let end = (start + 499).min(tip);
        let logs=eth(app,"eth_getLogs",json!([{"fromBlock":format!("0x{start:x}"),"toBlock":format!("0x{end:x}"),"address":format!("0x{ETH_USDT}"),"topics":[format!("0x{TRANSFER}"),Value::Null,format!("0x{}{}","0".repeat(24),strip(a))]}])).await?;
        for l in logs.as_array().ok_or_else(|| bad("无事件列表"))? {
            hashes.insert(
                l["transactionHash"]
                    .as_str()
                    .ok_or_else(|| bad("缺少交易哈希"))?
                    .to_string(),
            );
        }
        end + 1
    };
    for hash in hashes {
        let r = verify(app, n, a, &hash).await?;
        if r.time >= assigned && !r.events.is_empty() {
            credit(app, n, a, &r, None).await?;
        }
    }
    checkpoint(app, n, a, next).await
}
pub async fn tron_status(app: &App, c: &mut SqliteConnection) -> Result<Value> {
    let solid = app.chains.tron_policy.private();
    let state = sqlx::query("SELECT COUNT(*) addresses, COUNT(i.value) indexed_count, MIN(i.value) checked_ms,
        COUNT(b.height) solid_count, MIN(b.height) lowest_block, COUNT(p.address) pending_pages
        FROM addresses a LEFT JOIN cursors i ON i.network='TRC20' AND i.address=a.address
        LEFT JOIN tron_solid_deposit_cursor b ON b.address=a.address LEFT JOIN tron_index_progress p ON p.address=a.address
        WHERE a.network='TRC20' AND a.uid IS NOT NULL").fetch_one(&mut *c).await?;
    let latest: Option<i64> =
        sqlx::query_scalar("SELECT MAX(height) FROM deposits WHERE network='TRC20'")
            .fetch_one(&mut *c)
            .await?;
    let controls=sqlx::query("SELECT (SELECT MAX(height) FROM tron_credited_blocks) anchored,
        (SELECT COUNT(*) FROM tron_deposit_rechecks) pending,(SELECT COUNT(*) FROM tron_deposit_rechecks WHERE conflict=1) conflicts,
        (SELECT MIN(height) FROM native_chain_holds WHERE network='TRC20' OR network GLOB 'TRC20-HISTORY:*') blocked,
        (SELECT COUNT(DISTINCT uid) FROM native_account_holds WHERE network='TRC20' OR network GLOB 'TRC20-HISTORY:*') affected")
        .fetch_one(c).await?;
    Ok(json!({"source":if solid {"solidBlocks"} else {"trongrid"},
        "enabled":app.chains.enabled("TRC20") && (!solid || app.payout.tron.is_some()),
        "addresses":state.get::<i64,_>("addresses"),"checkedAddresses":state.get::<i64,_>(if solid {"solid_count"} else {"indexed_count"}),
        "pendingPages":state.get::<i64,_>("pending_pages"),"checkedThroughMs":state.get::<Option<i64>,_>("checked_ms"),
        "lowestBlock":state.get::<Option<i64>,_>("lowest_block"),"lastReceiptHeight":latest,
        "lastVerifiedBlock":controls.get::<Option<i64>,_>("anchored"),"pendingReceipts":controls.get::<i64,_>("pending"),
        "conflictingReceipts":controls.get::<i64,_>("conflicts"),"conflictHeight":controls.get::<Option<i64>,_>("blocked"),
        "affectedAccounts":controls.get::<i64,_>("affected")}))
}

pub async fn scan(app: &App) -> Result<()> {
    use futures_util::{StreamExt, stream};
    let mut key = (String::new(), String::new());
    loop {
        let rows: Vec<(String,String,i64)> = sqlx::query_as("SELECT network,address,assigned FROM addresses WHERE uid IS NOT NULL AND network IN ('ERC20','TRC20')
            AND (network,address)>(?,?) ORDER BY network,address LIMIT 64").bind(&key.0).bind(&key.1).fetch_all(&app.db).await?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        key = (last.0.clone(), last.1.clone());
        stream::iter(rows)
            .for_each_concurrent(4, |(n, a, assigned)| async move {
                if let Err(e) = scan_address(app, &n, &a, assigned).await {
                    eprintln!("deposit scanner {n}: {}", e.1);
                }
            })
            .await;
    }
}
