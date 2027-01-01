use crate::{core::*, native_deposits as ledger, native_nodes as node};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeSet, HashSet};

pub(crate) async fn canonical_hash(app: &App, network: &str, height: i64) -> Result<String> {
    if network == "TRC20" {
        crate::chain::tron_finality::block_id(app, height).await
    } else {
        node::block_hash(app, network, height).await
    }
}

async fn conflict(app: &App, n: &str, height: i64, wanted: &str, seen: &str) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    ledger::hold(&mut tx, n, height, wanted, seen).await?;
    tx.commit().await?;
    Ok(())
}
// A changed checkpoint triggers a full check of posted blocks. Previously posted
// money stays traceable while a disagreeing node is kept out of settlement.
async fn audit_blocks(app: &App, n: &str) -> Result<bool> {
    let mut before = i64::MAX;
    loop {
        let rows:Vec<(i64,String)>=sqlx::query_as("SELECT DISTINCT height,block_hash FROM native_chain_blocks WHERE network=? AND height<? ORDER BY height DESC LIMIT 128")
            .bind(n).bind(before).fetch_all(&app.db).await?;
        for (h, hash) in &rows {
            let seen = canonical_hash(app, n, *h).await?;
            if seen != *hash {
                conflict(app, n, *h, hash, &seen).await?;
                return Ok(false);
            }
        }
        if rows.len() < 128 {
            return Ok(true);
        }
        before = rows.last().unwrap().0;
    }
}
// Search older posted heights for the first divergent credit. This also protects
// an account whose coin was already sold and whose remaining balance is USDT.
async fn extend_hold(app: &App, n: &str, mut height: i64) -> Result<()> {
    for _ in 0..32 {
        let previous:Option<(i64,String)>=sqlx::query_as("SELECT height,block_hash FROM native_chain_blocks WHERE network=? AND height<? ORDER BY height DESC LIMIT 1")
            .bind(n).bind(height).fetch_optional(&app.db).await?;
        let Some((h, wanted)) = previous else { break };
        let seen = canonical_hash(app, n, h).await?;
        if wanted == seen {
            break;
        }
        conflict(app, n, h, &wanted, &seen).await?;
        height = h;
    }
    Ok(())
}
pub async fn check_anchor(app: &App, n: &str) -> Result<bool> {
    let hold: Option<(i64, String)> =
        sqlx::query_as("SELECT height,expected FROM native_chain_holds WHERE network=?")
            .bind(n)
            .fetch_optional(&app.db)
            .await?;
    if let Some((h, wanted)) = hold {
        if canonical_hash(app, n, h).await? != wanted {
            extend_hold(app, n, h).await?;
            return Ok(false);
        }
        if !audit_blocks(app, n).await? {
            return Ok(false);
        }
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM native_chain_holds WHERE network=? AND height=? AND expected=?")
            .bind(n)
            .bind(h)
            .bind(wanted)
            .execute(&mut *tx)
            .await?;
        ledger::restore_guards(&mut tx).await?;
        tx.commit().await?;
    }
    let last:Option<(i64,String)>=sqlx::query_as("SELECT height,block_hash FROM native_chain_blocks WHERE network=? ORDER BY height DESC LIMIT 1").bind(n).fetch_optional(&app.db).await?;
    if let Some((h, expected)) = last {
        let seen = canonical_hash(app, n, h).await?;
        if seen != expected {
            conflict(app, n, h, &expected, &seen).await?;
            extend_hold(app, n, h).await?;
            return Ok(false);
        }
    }
    Ok(true)
}
struct Block {
    height: i64,
    hash: String,
    parent: String,
    outputs: BTreeSet<(String, String)>,
}
async fn block(app: &App, n: &str, height: i64) -> Result<Block> {
    let mut outputs = BTreeSet::new();
    let (hash, parent) = if n == "BTC" {
        let hash = node::block_hash(app, n, height).await?;
        let b = node::rpc(app, n, "getblock", json!([hash, 2])).await?;
        ensure(
            b["hash"] == hash && node::num(&b["height"])? == height,
            "BTC 区块索引不一致",
        )?;
        for tx in b["tx"]
            .as_array()
            .ok_or_else(|| unavailable("BTC 区块交易缺失"))?
        {
            let id = node::txid(n, tx["txid"].as_str().unwrap_or(""))?;
            for out in tx["vout"]
                .as_array()
                .ok_or_else(|| unavailable("BTC 区块输出缺失"))?
            {
                if let Some(address) = out["scriptPubKey"]["address"].as_str() {
                    outputs.insert((address.to_owned(), id.clone()));
                }
            }
        }
        (
            hash,
            b["previousblockhash"].as_str().unwrap_or("").to_owned(),
        )
    } else {
        let b = node::rpc(
            app,
            n,
            "eth_getBlockByNumber",
            json!([format!("0x{height:x}"), true]),
        )
        .await?;
        ensure(node::hexint(&b["number"])? == height, "EVM 区块高度不符")?;
        for tx in b["transactions"]
            .as_array()
            .ok_or_else(|| unavailable("EVM 区块交易缺失"))?
        {
            if node::hex_amount(&tx["value"])? == 0 {
                continue;
            }
            if let Some(to) = tx["to"].as_str() {
                outputs.insert((
                    to.to_ascii_lowercase(),
                    node::txid(n, tx["hash"].as_str().unwrap_or(""))?,
                ));
            }
        }
        (
            node::txid(n, b["hash"].as_str().unwrap_or(""))?,
            b["parentHash"].as_str().unwrap_or("").to_ascii_lowercase(),
        )
    };
    Ok(Block {
        height,
        hash,
        parent,
        outputs,
    })
}
async fn inspect(app: &App, n: &str, b: &Block) -> Result<()> {
    if b.outputs.is_empty() {
        return Ok(());
    }
    let addrs: BTreeSet<_> = b.outputs.iter().map(|(a, _)| a.as_str()).collect();
    let owners:HashSet<String>=sqlx::query_scalar::<_,String>("SELECT address FROM native_deposit_addresses WHERE network=? AND address IN (SELECT value FROM json_each(?)) AND start_height<=?")
        .bind(n).bind(json!(addrs).to_string()).bind(b.height).fetch_all(&app.db).await?.into_iter().collect();
    for (address, id) in &b.outputs {
        if !owners.contains(address) {
            continue;
        }
        let proof = node::verify(app, n, address, id, Some(&b.hash)).await?;
        ensure(
            proof.block == b.height && proof.hash == b.hash,
            "扫描区块与交易证明不一致",
        )?;
        if proof.immature {
            sqlx::query("INSERT INTO native_coinbase_pending(txid,address,height,block_hash) VALUES(?,?,?,?) ON CONFLICT(txid,address) DO UPDATE SET height=excluded.height,block_hash=excluded.block_hash")
                .bind(id).bind(address).bind(b.height).bind(&b.hash).execute(&app.writer).await?;
        } else {
            ledger::post(app, n, address, &proof, None).await?;
        }
    }
    Ok(())
}
async fn mature(app: &App, finalized: i64) -> Result<()> {
    let max = finalized + node::BTC_CONFIRMATIONS - node::COINBASE_CONFIRMATIONS;
    let rows=sqlx::query("SELECT txid,address,height,block_hash FROM native_coinbase_pending WHERE height<=? ORDER BY height LIMIT 128").bind(max).fetch_all(&app.db).await?;
    for r in rows {
        let (txid, address, hash) = (
            r.get::<&str, _>("txid"),
            r.get::<&str, _>("address"),
            r.get::<&str, _>("block_hash"),
        );
        if node::block_hash(app, "BTC", r.get("height")).await? == hash {
            let p = node::verify(app, "BTC", address, txid, Some(hash)).await?;
            if p.immature {
                continue;
            }
            ledger::post(app, "BTC", address, &p, None).await?;
        }
        sqlx::query(
            "DELETE FROM native_coinbase_pending WHERE txid=? AND address=? AND block_hash=?",
        )
        .bind(txid)
        .bind(address)
        .bind(hash)
        .execute(&app.writer)
        .await?;
    }
    Ok(())
}
// Old Ethereum addresses only stored an assignment timestamp. Find the first eligible
// finalized height, independent of the USDT event cursor, before posting or scanning ETH.
pub(super) async fn ensure_eth_address(app: &App, address: &str) -> Result<()> {
    let assigned:Option<i64>=sqlx::query_scalar("SELECT assigned FROM addresses a WHERE network='ERC20' AND address=? AND uid IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM native_deposit_addresses n WHERE n.network=a.network AND n.address=a.address)")
        .bind(address).fetch_optional(&app.db).await?;
    let Some(at) = assigned else { return Ok(()) };
    let tip = node::tip(app, "ERC20", true).await?;
    let first = crate::chain::first_eth_block(app, at, tip).await?;
    let parent = if first > 0 {
        Some(node::block_hash(app, "ERC20", first - 1).await?)
    } else {
        None
    };
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let added=sqlx::query("INSERT OR IGNORE INTO native_deposit_addresses(network,address,start_height)
        SELECT network,address,? FROM addresses WHERE network='ERC20' AND address=? AND uid IS NOT NULL AND assigned=?")
        .bind(first).bind(address).bind(at).execute(&mut *tx).await?.rows_affected();
    if added > 0 {
        if let Some(hash) = parent {
            sqlx::query("UPDATE native_block_cursor SET height=?,block_hash=? WHERE network='ERC20' AND height>=?")
                .bind(first-1).bind(hash).bind(first).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM native_block_cursor WHERE network='ERC20'")
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
async fn register_old_eth(app: &App) -> Result<bool> {
    let addresses:Vec<String>=sqlx::query_scalar("SELECT address FROM eth_address_backfill WHERE retry_after<=? ORDER BY retry_after,assigned,address LIMIT 8")
        .bind(now()).fetch_all(&app.db).await?;
    let full = addresses.len() == 8;
    let mut jobs = stream::iter(addresses)
        .map(|address| async move {
            if let Err(e) = ensure_eth_address(app, &address).await {
                sqlx::query("UPDATE eth_address_backfill SET retry_after=? WHERE address=?")
                    .bind(now() + 60)
                    .bind(address)
                    .execute(&app.writer)
                    .await?;
                eprintln!("Ethereum address backfill: {}", e.1);
            }
            Ok::<(), Error>(())
        })
        .buffer_unordered(2);
    while let Some(job) = jobs.next().await {
        job?;
    }
    Ok(full)
}
async fn scan_blocks(app: &App, n: &str) -> Result<bool> {
    let tip = node::tip(app, n, true).await?;
    if !check_anchor(app, n).await? {
        return Ok(false);
    }
    if n == "BTC" {
        mature(app, tip).await?
    }
    let mut cursor: Option<(i64, String)> =
        sqlx::query_as("SELECT height,block_hash FROM native_block_cursor WHERE network=?")
            .bind(n)
            .fetch_optional(&app.db)
            .await?;
    if let Some((height, hash)) = &cursor {
        if *height > tip {
            return Ok(false);
        }
        if node::block_hash(app, n, *height).await? != *hash {
            if !audit_blocks(app, n).await? {
                return Ok(false);
            }
            sqlx::query(
                "DELETE FROM native_block_cursor WHERE network=? AND height=? AND block_hash=?",
            )
            .bind(n)
            .bind(height)
            .bind(hash)
            .execute(&app.writer)
            .await?;
            return Ok(true);
        }
    }
    let (start,version):(Option<i64>,i64)=sqlx::query_as("SELECT MIN(start_height),
        COALESCE((SELECT version FROM native_address_versions WHERE network=?1),0) FROM native_deposit_addresses WHERE network=?1")
        .bind(n).fetch_one(&app.db).await?;
    let Some(start) = start else { return Ok(false) };
    let first = cursor.as_ref().map_or(start, |(h, _)| h + 1);
    if first > tip {
        return Ok(false);
    }
    let last = tip.min(first + 31);
    let mut pending = stream::iter(first..=last)
        .map(|h| block(app, n, h))
        .buffered(4);
    while let Some(next) = pending.next().await {
        let b = next?;
        if let Some((_, prior)) = &cursor {
            ensure(prior == &b.parent, "规范链发生变化，重新核对扫描位置")?;
        }
        inspect(app, n, &b).await?;
        let changed = if let Some((h, prior)) = &cursor {
            sqlx::query("UPDATE native_block_cursor SET height=?,block_hash=? WHERE network=?3 AND height=?4 AND block_hash=?5 AND COALESCE((SELECT version FROM native_address_versions WHERE network=?3),0)=?6")
                .bind(b.height).bind(&b.hash).bind(n).bind(h).bind(prior).bind(version).execute(&app.writer).await?.rows_affected()
        } else {
            sqlx::query(
                "INSERT INTO native_block_cursor SELECT ?1,?2,?3 WHERE COALESCE((SELECT version FROM native_address_versions WHERE network=?1),0)=?4 ON CONFLICT(network) DO NOTHING",
            )
            .bind(n)
            .bind(b.height)
            .bind(&b.hash)
            .bind(version)
            .execute(&app.writer)
            .await?
            .rows_affected()
        };
        if changed == 0 {
            return Ok(true);
        }
        cursor = Some((b.height, b.hash));
    }
    Ok(last < tip)
}

async fn signatures(app: &App, address: &str, start: i64) -> Result<bool> {
    let old: Option<(String, String, String)> = sqlx::query_as(
        "SELECT settled,page_before,head FROM native_signature_cursor WHERE address=?",
    )
    .bind(address)
    .fetch_optional(&app.db)
    .await?;
    let (settled, before, head) = old.clone().unwrap_or_default();
    let mut options = json!({"commitment":"finalized","limit":100});
    if !settled.is_empty() {
        options["until"] = json!(settled)
    }
    if !before.is_empty() {
        options["before"] = json!(before)
    }
    let page = node::rpc(
        app,
        "SOL",
        "getSignaturesForAddress",
        json!([address, options]),
    )
    .await?;
    let rows = page
        .as_array()
        .ok_or_else(|| unavailable("SOL 签名索引格式无效"))?;
    ensure(rows.len() <= 100, "SOL 签名分页过长")?;
    let mut newest = head;
    let mut last = String::new();
    let mut previous = i64::MAX;
    let mut ended = rows.len() < 100;
    let mut unique = HashSet::new();
    for row in rows {
        let slot = node::num(&row["slot"])?;
        ensure(slot <= previous, "SOL 签名时间顺序无效")?;
        previous = slot;
        if slot < start {
            ended = true;
            break;
        }
        let sig = node::txid("SOL", row["signature"].as_str().unwrap_or(""))?;
        ensure(
            sig != before && sig != settled && unique.insert(sig.clone()),
            "SOL 签名分页边界无效",
        )?;
        if newest.is_empty() {
            newest = sig.clone()
        }
        last = sig.clone();
        if row["confirmationStatus"].is_string() {
            ensure(
                row["confirmationStatus"] == "finalized",
                "SOL 签名尚未最终确认",
            )?;
        }
        if row.get("err") == Some(&Value::Null) {
            let p = node::verify(app, "SOL", address, &sig, None).await?;
            ensure(p.block == slot, "SOL 索引与交易槽位不一致")?;
            ledger::post(app, "SOL", address, &p, None).await?;
        } else {
            ensure(row.get("err").is_some(), "SOL 签名执行状态缺失")?;
        }
    }
    if newest.is_empty() {
        return Ok(false);
    }
    let (done, next, head) = if ended {
        (newest, String::new(), String::new())
    } else {
        (settled, last, newest)
    };
    let old = old.unwrap_or_default();
    sqlx::query("INSERT INTO native_signature_cursor(address,settled,page_before,head) VALUES(?,?,?,?)
        ON CONFLICT(address) DO UPDATE SET settled=excluded.settled,page_before=excluded.page_before,head=excluded.head
        WHERE native_signature_cursor.settled=? AND native_signature_cursor.page_before=? AND native_signature_cursor.head=?")
        .bind(address).bind(done).bind(next).bind(head).bind(old.0).bind(old.1).bind(old.2).execute(&app.writer).await?;
    Ok(!ended)
}
async fn scan_sol(app: &App) -> Result<bool> {
    node::identity(app, "SOL").await?;
    if !check_anchor(app, "SOL").await? {
        return Ok(false);
    }
    let mut after = String::new();
    let mut more = false;
    loop {
        let rows:Vec<(String,i64)>=sqlx::query_as("SELECT address,start_height FROM native_deposit_addresses WHERE network='SOL' AND address>? ORDER BY address LIMIT 128")
            .bind(&after).fetch_all(&app.db).await?;
        let next = (rows.len() == 128).then(|| rows.last().unwrap().0.clone());
        let mut pages = stream::iter(rows.into_iter())
            .map(|(a, h)| async move { signatures(app, &a, h).await })
            .buffer_unordered(6);
        while let Some(result) = pages.next().await {
            match result {
                Ok(backlog) => more |= backlog,
                Err(e) => eprintln!("SOL address scan: {}", e.1),
            }
        }
        if let Some(address) = next {
            after = address
        } else {
            return Ok(more);
        }
    }
}
pub async fn worker(app: App, n: &'static str) {
    if !app.chains.enabled(n) {
        return;
    }
    loop {
        let result: Result<bool> = async {
            let backlog = n == "ERC20" && register_old_eth(&app).await?;
            let first: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(start_height) FROM native_deposit_addresses WHERE network=?",
            )
            .bind(n)
            .fetch_one(&app.db)
            .await?;
            if first.is_none() {
                return Ok(backlog);
            }
            if n == "SOL" {
                scan_sol(&app).await
            } else {
                Ok(scan_blocks(&app, n).await? || backlog)
            }
        }
        .await;
        let delay = match result {
            Ok(true) => 100,
            Ok(false) => 3000,
            Err(e) => {
                eprintln!("native deposit scanner {n}: {}", e.1);
                5000
            }
        };
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }
}
