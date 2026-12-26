use crate::{
    btc_payout as payout,
    btc_wire::{self as wire, Intent},
    core::*,
    native_nodes::{self as node, ReadNode},
    withdrawals as book,
};
use futures_util::{StreamExt, stream};
use serde_json::json;
use sqlx::{
    Connection, Row, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteRow},
};
use std::{path::Path, time::Duration};

struct Seen {
    depth: i64,
    height: Option<i64>,
    block: String,
    raw: Vec<u8>,
    merkle: Vec<u8>,
    position: Option<u32>,
}
async fn observe(peer: &impl ReadNode, i: &Intent, tip: i64) -> Result<Option<Seen>> {
    let txid = i.txid()?;
    let row = node::btc_lookup(peer, json!([txid, true])).await?;
    if row.is_null() {
        return Ok(None);
    }
    ensure(row["txid"] == txid, "BTC 节点返回其他交易")?;
    let raw = hex::decode(row["hex"].as_str().unwrap_or_default())
        .map_err(|_| unavailable("BTC 交易原文无效"))?;
    i.verify_signed(&raw)?;
    let mut s = Seen {
        depth: 0,
        height: None,
        block: String::new(),
        raw,
        merkle: vec![],
        position: None,
    };
    let Some(hash) = row["blockhash"].as_str() else {
        return Ok(Some(s));
    };
    let header = node::rpc(peer, "BTC", "getblockheader", json!([hash, true])).await?;
    let height = node::num(&header["height"])?;
    if header["hash"] != hash
        || header["confirmations"].as_i64().unwrap_or(-1) <= 0
        || tip < height
        || node::block_hash(peer, "BTC", height).await? != hash
    {
        return Ok(None);
    }
    s.depth = (tip - height + 1).min(header["confirmations"].as_i64().unwrap_or(0));
    s.height = Some(height);
    s.block = hash.into();
    if s.depth >= node::BTC_CONFIRMATIONS {
        let record = node::rpc(peer, "BTC", "getrawtransaction", json!([txid, true, hash])).await?;
        ensure(
            record["in_active_chain"] == true
                && record["txid"] == txid
                && record["hex"] == row["hex"],
            "BTC 规范区块交易与原文不符",
        )?;
        let proof = node::rpc(peer, "BTC", "gettxoutproof", json!([[txid], hash])).await?;
        s.merkle = hex::decode(proof.as_str().unwrap_or_default())
            .map_err(|_| unavailable("BTC 区块证明编码无效"))?;
        s.position = Some(wire::inclusion(&s.merkle, hash, &txid)?);
        let height_now = node::num(&node::rpc(peer, "BTC", "getblockcount", json!([])).await?)?;
        ensure(
            height_now - height + 1 >= node::BTC_CONFIRMATIONS
                && node::block_hash(peer, "BTC", height).await? == hash,
            "BTC 核验期间确认链已变化",
        )?;
    }
    Ok(Some(s))
}
async fn retain_proof(c: &mut SqliteConnection, i: &Intent, s: &Seen) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO btc_payout_proofs(wid,revision,height,block_hash,tx_position,merkle,raw,recorded) VALUES(?,?,?,?,?,?,?,?)")
        .bind(&i.withdrawal).bind(i.revision).bind(s.height).bind(&s.block)
        .bind(s.position.map(i64::from)).bind(&s.merkle).bind(&s.raw).bind(now()).execute(c).await?;
    Ok(())
}
async fn finish(app: &App, wid: &str, i: &Intent, s: &Seen) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let w = book::get(&mut tx, wid).await?;
    if !matches!(w.get::<&str, _>("state"), "sign" | "broadcast") {
        return Ok(());
    }
    crate::native_deposits::asset_available(&mut tx, "BTC").await?;
    let pay = i.action == "pay";
    let hash = i.txid()?;
    let altered=sqlx::query("UPDATE btc_payout_watch SET final_revision=?,observed_revision=?,confirmations=?,seen_height=?,seen_hash=?,network_fee_sat=?,merkle=?,tx_position=? WHERE wid=? AND final_revision IS NULL")
        .bind(i.revision).bind(i.revision).bind(s.depth).bind(s.height).bind(&s.block).bind(i.miner_fee_sat).bind(&s.merkle).bind(s.position.map(i64::from)).bind(wid).execute(&mut *tx).await?.rows_affected();
    if altered == 1 {
        retain_proof(&mut tx, i, s).await?;
        sqlx::query(
            "UPDATE btc_payout_versions SET signed=?,note='' WHERE wid=? AND revision=? AND txid=?",
        )
        .bind(&s.raw)
        .bind(wid)
        .bind(i.revision)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE withdrawals SET state=?,reason=?,tx_hash=?,block_height=?,block_hash=?,updated=? WHERE id=?")
            .bind(if pay{"done"}else{"refunded"}).bind(if pay{"已核实 BTC 规范区块收款输出"}else{"同组输入已确认退回托管钱包，已全额退款"})
            .bind(&hash).bind(s.height).bind(&s.block).bind(now()).bind(wid).execute(&mut *tx).await?;
        // Inputs added only to a losing replacement were never spent by the winning transaction.
        sqlx::query("UPDATE btc_payout_inputs SET active=0 WHERE wid=? AND NOT EXISTS(SELECT 1 FROM json_each(?) WHERE json_extract(value,'$.txid')=btc_payout_inputs.txid AND json_extract(value,'$.vout')=btc_payout_inputs.vout)")
            .bind(wid).bind(json!(i.inputs).to_string()).execute(&mut *tx).await?;
        crate::payout_worker::settle_money(&mut tx, &w, wid, pay).await?;
        audit(&mut tx, POOL, "withdraw_final", wid, &hash).await?;
    }
    tx.commit().await?;
    Ok(())
}
async fn send(app: &App, wid: &str, i: &Intent, raw: &[u8]) -> Result<()> {
    if raw.is_empty() {
        return Ok(());
    }
    i.verify_signed(raw)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let w = book::get(&mut tx, wid).await?;
    if w.get::<i64, _>("revision") != i.revision
        || !matches!(w.get::<&str, _>("state"), "sign" | "broadcast")
    {
        return Ok(());
    }
    if i.action == "pay" {
        crate::payout_worker::payment_allowed(app, &mut tx, &w).await?;
    }
    let lane = app.payout.lane("BTC")?;
    ensure(
        lane.address == i.source && i.miner_fee_sat <= lane.cap,
        "BTC 当前出款策略与原指令不符",
    )?;
    let claim = sqlx::query(
        "UPDATE btc_payout_versions SET last_send=?,note='' WHERE wid=? AND revision=? AND last_send<=?",
    )
    .bind(now())
    .bind(wid)
    .bind(i.revision)
    .bind(now() - 30)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if claim != 0 {
        let id = node::rpc(app, "BTC", "sendrawtransaction", json!([hex::encode(raw)])).await?;
        ensure(id == i.txid()?, "BTC 广播节点返回其他交易标识")?;
    }
    Ok(())
}
async fn process(app: &App, wid: &str, tip: i64) -> Result<()> {
    let rows=sqlx::query("SELECT v.terms,v.signed,v.last_send,v.note,w.observed_revision,w.confirmations,w.seen_hash FROM btc_payout_versions v JOIN btc_payout_watch w USING(wid) WHERE v.wid=? AND w.final_revision IS NULL ORDER BY v.revision DESC")
        .bind(wid).fetch_all(&app.db).await?;
    let Some(first) = rows.first() else {
        return Ok(());
    };
    let mut known = None;
    let mut latest = None;
    let mut in_pool = false;
    for r in &rows {
        let i: Intent =
            serde_json::from_str(r.get("terms")).map_err(|_| bad("BTC 审批记录无效"))?;
        if let Some(s) = observe(app, &i, tip).await? {
            if !r.get::<&str, _>("note").is_empty() {
                sqlx::query("UPDATE btc_payout_versions SET note='' WHERE wid=? AND revision=? AND note<>''")
                    .bind(wid).bind(i.revision).execute(&app.writer).await?;
            }
            if s.position.is_some() {
                return finish(app, wid, &i, &s).await;
            }
            if latest.is_none() {
                in_pool = true
            }
            if known
                .as_ref()
                .is_none_or(|(_, k): &(i64, Seen)| s.depth > k.depth)
            {
                known = Some((i.revision, s));
            }
        }
        if latest.is_none() {
            latest = Some(i)
        }
    }
    let (rev, depth, height, hash) = known
        .as_ref()
        .map(|(rev, s)| (Some(*rev), s.depth, s.height, s.block.as_str()))
        .unwrap_or((None, 0, None, ""));
    if first.get::<Option<i64>, _>("observed_revision") != rev
        || first.get::<i64, _>("confirmations") != depth
        || first.get::<&str, _>("seen_hash") != hash
    {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let changed=sqlx::query("UPDATE btc_payout_watch SET observed_revision=?,confirmations=?,seen_height=?,seen_hash=? WHERE wid=? AND final_revision IS NULL")
            .bind(rev).bind(depth).bind(height).bind(hash).bind(wid).execute(&mut *tx).await?.rows_affected();
        if rev == latest.as_ref().map(|i| i.revision) && changed > 0 {
            sqlx::query("UPDATE withdrawals SET state='broadcast',updated=? WHERE id=? AND revision=? AND state='sign'").bind(now()).bind(wid).bind(rev).execute(&mut *tx).await?;
        }
        tx.commit().await?;
    }
    if !in_pool && first.get::<i64, _>("last_send") <= now() - 30 {
        send(app, wid, &latest.unwrap(), first.get::<&[u8], _>("signed")).await?;
    }
    Ok(())
}
const HOLD: &str = "BTC-PAYOUT";
async fn mark_hold(app: &App, height: i64, expected: &str, observed: &str) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("INSERT INTO native_chain_holds(network,height,expected,observed,detected) VALUES(?,?,?,?,?) ON CONFLICT(network) DO UPDATE SET height=MIN(height,excluded.height),expected=CASE WHEN excluded.height<=height THEN excluded.expected ELSE expected END,observed=excluded.observed")
        .bind(HOLD).bind(height).bind(expected).bind(observed).bind(now()).execute(&mut *tx).await?;
    sqlx::query("UPDATE btc_payout_watch SET held=1,confirmations=0 WHERE final_revision IS NOT NULL AND seen_height>=? AND held=0").bind(height).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO native_account_holds(network,uid,height) SELECT ?,w.uid,MIN(b.seen_height) FROM btc_payout_watch b JOIN withdrawals w ON w.id=b.wid WHERE b.held=1 GROUP BY w.uid ON CONFLICT(network,uid) DO UPDATE SET height=MIN(height,excluded.height)")
        .bind(HOLD).execute(&mut *tx).await?;
    crate::native_deposits::freeze_owners(&mut tx, HOLD).await?;
    tx.commit().await?;
    Ok(())
}
async fn canonical(app: &App, height: i64, expected: &str, tip: i64) -> Result<(bool, String)> {
    let actual = if height <= tip {
        node::block_hash(app, "BTC", height).await?
    } else {
        String::new()
    };
    Ok((
        actual == expected && tip - height + 1 >= node::BTC_CONFIRMATIONS,
        actual,
    ))
}
async fn guard(app: &App, tip: i64) -> Result<()> {
    let last: Option<(i64,String)> = sqlx::query_as("SELECT seen_height,seen_hash FROM btc_payout_watch WHERE final_revision IS NOT NULL AND held=0 ORDER BY seen_height DESC LIMIT 1")
        .fetch_optional(&app.db).await?;
    let Some((h, hash)) = last else {
        return Ok(());
    };
    let (valid, actual) = canonical(app, h, &hash, tip).await?;
    if valid {
        return Ok(());
    }
    mark_hold(app, h, &hash, &actual).await?;
    // Earlier settlements share this chain's prefix. Find the first affected saved height.
    let (mut low, mut high) = (0, h);
    let mut earliest = None;
    while low < high {
        let mid = low + (high - low) / 2;
        let previous: Option<(i64,String)> = sqlx::query_as("SELECT seen_height,seen_hash FROM btc_payout_watch WHERE final_revision IS NOT NULL AND held=0 AND seen_height BETWEEN ? AND ? ORDER BY seen_height DESC LIMIT 1")
            .bind(low).bind(mid).fetch_optional(&app.db).await?;
        if let Some((height, expected)) = previous {
            let (valid, observed) = canonical(app, height, &expected, tip).await?;
            if !valid {
                high = height;
                earliest = Some((height, expected, observed));
                continue;
            }
        }
        low = mid + 1;
    }
    if let Some((height, expected, observed)) = earliest {
        mark_hold(app, height, &expected, &observed).await?;
    }
    Ok(())
}
async fn restore(app: &App, wid: &str, tip: i64) -> Result<()> {
    let rows=sqlx::query("SELECT v.terms,b.final_revision,w.state FROM btc_payout_watch b JOIN withdrawals w ON w.id=b.wid JOIN btc_payout_versions v ON v.wid=b.wid WHERE b.wid=? AND b.held=1 ORDER BY (v.revision=b.final_revision) DESC,v.revision DESC")
        .bind(wid).fetch_all(&app.db).await?;
    for row in rows {
        let i: Intent =
            serde_json::from_str(row.get("terms")).map_err(|_| bad("BTC 审批记录无效"))?;
        let Some(s) = observe(app, &i, tip).await? else {
            continue;
        };
        if s.position.is_none() {
            continue;
        }
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let prior: i64 = row.get("final_revision");
        let held:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM btc_payout_watch WHERE wid=? AND held=1 AND final_revision=?)")
            .bind(wid).bind(prior).fetch_one(&mut *tx).await?;
        if !held {
            return Ok(());
        }
        retain_proof(&mut tx, &i, &s).await?;
        let inputs = json!(i.inputs).to_string();
        let overlaps:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM json_each(?) j JOIN btc_payout_inputs b ON b.txid=json_extract(j.value,'$.txid') AND b.vout=json_extract(j.value,'$.vout') AND b.active=1 WHERE b.wid<>?)")
            .bind(&inputs).bind(wid).fetch_one(&mut *tx).await?;
        let different_outcome = (row.get::<&str, _>("state") == "done") != (i.action == "pay");
        if overlaps || different_outcome {
            let note = if different_outcome {
                "重组后的付款或退款结果与原账本相反，资金保持冻结，须人工核账"
            } else {
                "重组后的输入已被其他出款占用，资金保持冻结，须人工核账"
            };
            let updated = sqlx::query(
                "UPDATE btc_payout_versions SET note=? WHERE wid=? AND revision=? AND note<>?",
            )
            .bind(note)
            .bind(wid)
            .bind(i.revision)
            .bind(note)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if updated > 0 {
                audit(&mut tx, POOL, "withdraw_reorg_conflict", wid, &i.txid()?).await?;
            }
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query("UPDATE btc_payout_inputs SET active=EXISTS(SELECT 1 FROM json_each(?) WHERE json_extract(value,'$.txid')=btc_payout_inputs.txid AND json_extract(value,'$.vout')=btc_payout_inputs.vout) WHERE wid=?")
            .bind(&inputs).bind(wid).execute(&mut *tx).await?;
        sqlx::query("UPDATE btc_payout_watch SET held=0,final_revision=?,observed_revision=?,seen_height=?,seen_hash=?,confirmations=?,network_fee_sat=?,merkle=?,tx_position=? WHERE wid=?")
            .bind(i.revision).bind(i.revision).bind(s.height).bind(&s.block).bind(s.depth).bind(i.miner_fee_sat)
            .bind(&s.merkle).bind(s.position.map(i64::from)).bind(wid).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE withdrawals SET tx_hash=?,block_height=?,block_hash=?,updated=? WHERE id=?",
        )
        .bind(i.txid()?)
        .bind(s.height)
        .bind(&s.block)
        .bind(now())
        .bind(wid)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE btc_payout_versions SET signed=?,note='' WHERE wid=? AND revision=?")
            .bind(&s.raw)
            .bind(wid)
            .bind(i.revision)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM native_account_holds WHERE network=? AND uid=(SELECT uid FROM withdrawals WHERE id=?) AND NOT EXISTS(SELECT 1 FROM btc_payout_watch b JOIN withdrawals w ON b.wid=w.id WHERE b.held=1 AND w.uid=native_account_holds.uid)")
            .bind(HOLD).bind(wid).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM native_chain_holds WHERE network=? AND NOT EXISTS(SELECT 1 FROM btc_payout_watch WHERE held=1)").bind(HOLD).execute(&mut *tx).await?;
        crate::native_deposits::restore_guards(&mut tx).await?;
        audit(&mut tx, POOL, "withdraw_reconfirmed", wid, &s.block).await?;
        tx.commit().await?;
        return Ok(());
    }
    Ok(())
}
pub async fn worker(app: App) {
    if !app.chains.enabled("BTC") {
        return;
    }
    let mut after = String::new();
    let mut held_after = String::new();
    loop {
        let result:Result<bool>=async{
            let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM btc_payout_watch)").fetch_one(&app.db).await?;
            if !active{return Ok(false)}
            let tip=node::tip(&app,"BTC",false).await?;guard(&app,tip).await?;
            let ids:Vec<String>=sqlx::query_scalar("SELECT wid FROM btc_payout_watch WHERE final_revision IS NULL AND wid>? ORDER BY wid LIMIT 48").bind(&after).fetch_all(&app.db).await?;
            let full=ids.len()==48;after=if full{ids.last().cloned().unwrap_or_default()}else{String::new()};
            let shared=&app;
            let mut jobs=stream::iter(ids.into_iter().map(|id|async move{
                if let Err(e)=process(shared,&id,tip).await{
                    let _=sqlx::query("UPDATE btc_payout_versions SET note=? WHERE wid=? AND revision=(SELECT revision FROM withdrawals WHERE id=?) AND note<>?")
                        .bind(&e.1).bind(&id).bind(&id).bind(&e.1).execute(&shared.writer).await;
                }
            })).buffer_unordered(8);while jobs.next().await.is_some(){}
            let held:Vec<String>=sqlx::query_scalar("SELECT wid FROM btc_payout_watch WHERE held=1 AND wid>? ORDER BY wid LIMIT 24").bind(&held_after).fetch_all(&app.db).await?;
            let more=held.len()==24;held_after=if more{held.last().cloned().unwrap_or_default()}else{String::new()};
            for id in held{restore(&app,&id,tip).await?;}
            Ok(full||more)
        }.await;
        match result {
            Ok(true) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(e) => eprintln!("BTC 提币核验: {}", e.1),
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
pub async fn evidence(c: &mut SqliteConnection, w: &SqliteRow) -> Result<bool> {
    let wid = w.get::<&str, _>("id");
    let r=sqlx::query("SELECT b.*,v.terms,v.signed,v.txid FROM btc_payout_watch b JOIN btc_payout_versions v ON v.wid=b.wid AND v.revision=b.final_revision WHERE b.wid=?")
        .bind(wid).fetch_one(&mut *c).await?;
    let i: Intent = serde_json::from_str(r.get("terms")).map_err(|_| bad("BTC 结算条款无效"))?;
    let id = i.txid()?;
    let parents = payout::saved_parents(c, &i).await?;
    i.package(&parents)?;
    i.verify_signed(r.get::<&[u8], _>("signed"))?;
    let hash = w.get::<&str, _>("block_hash");
    let pos = wire::inclusion(r.get::<&[u8], _>("merkle"), hash, &id)?;
    Ok(!r.get::<bool, _>("held")
        && r.get::<i64, _>("confirmations") >= node::BTC_CONFIRMATIONS
        && id == r.get::<&str, _>("txid")
        && id == w.get::<&str, _>("tx_hash")
        && i.withdrawal == wid
        && i.revision == r.get::<i64, _>("final_revision")
        && i.amount == fmt(w.get("amount"))
        && i.fee == fmt(w.get("fee"))
        && i.address == w.get::<&str, _>("address")
        && i.source == w.get::<&str, _>("source")
        && i.miner_fee_sat == r.get::<i64, _>("network_fee_sat")
        && w.get::<Option<i64>, _>("block_height") == r.get::<Option<i64>, _>("seen_height")
        && hash == r.get::<&str, _>("seen_hash")
        && r.get::<i64, _>("tx_position") == i64::from(pos)
        && ((i.action == "pay" && w.get::<&str, _>("state") == "done")
            || (i.action == "void" && w.get::<&str, _>("state") == "refunded")))
}
pub async fn replay(path: &Path, wid: &str) -> Result<()> {
    let mut db = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut snap = db.begin().await?;
    let w = book::get(&mut snap, wid).await?;
    ensure(
        w.get::<&str, _>("network") == "BTC" && evidence(&mut snap, &w).await?,
        "BTC 本地账本或签名凭据不符，或交易尚在复核",
    )?;
    let rev: i64 = w.get("btc_final");
    let i = payout::terms(&mut snap, wid, rev).await?;
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT signed FROM btc_payout_versions WHERE wid=? AND revision=?")
            .bind(wid)
            .bind(rev)
            .fetch_one(&mut *snap)
            .await?;
    snap.commit().await?;
    let anchor = if i.anchor.is_empty() {
        None
    } else {
        let a = wire::regtest_anchor()?;
        ensure(a == i.anchor, "BTC 回归链锚点不符")?;
        Some(a)
    };
    let peer = node::Probe::bitcoin(anchor)?;
    let tip = node::tip(&peer, "BTC", false).await?;
    let s = observe(&peer, &i, tip)
        .await?
        .ok_or_else(|| bad("规范链尚未找到结算交易"))?;
    ensure(
        s.position.is_some()
            && s.raw == raw
            && s.block == w.get::<&str, _>("block_hash")
            && s.height == w.get::<Option<i64>, _>("block_height"),
        "规范链、签名原文或结算区块不符",
    )?;
    println!(
        "{}",
        json!({"withdrawal":wid,"txid":i.txid()?,"revision":rev,"action":i.action,"confirmations":s.depth,"block":s.block,"index":s.position,"networkFeeSat":i.miner_fee_sat})
    );
    Ok(())
}
