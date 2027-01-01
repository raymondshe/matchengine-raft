use crate::{
    core::*,
    tron_payout as payout,
    tron_wire::{self as wire, Head, Node},
    withdrawals as book,
};
use futures_util::{StreamExt, stream};
use serde_json::json;
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::{collections::HashMap, time::Duration};
struct Verified {
    head: Head,
    ids: HashMap<String, usize>,
    wire: Vec<Vec<u8>>,
}
async fn verified(node: &Node, height: i64, tip: &Head) -> Result<Verified> {
    let block = node.block(height).await?;
    let head = block.head(true)?;
    ensure(
        head.height == height && (height != tip.height || head.id == tip.id),
        "TRON 固化块的高度或末端哈希不符",
    )?;
    let mut ids = HashMap::with_capacity(block.transactions.len());
    for (k, raw) in block.transactions.iter().enumerate() {
        let wire = payout::onchain(raw)?;
        ensure(!wire.raw.is_empty(), "TRON 交易缺少原文")?;
        ensure(
            ids.insert(hex::encode(wire::hash(&wire.raw)), k).is_none(),
            "TRON 区块含重复交易 ID",
        )?;
    }
    Ok(Verified {
        head,
        ids,
        wire: block.transactions,
    })
}
async fn finish(
    c: &mut SqliteConnection,
    wid: &str,
    stage: &str,
    paid: bool,
    fee: i64,
    note: &str,
) -> Result<()> {
    let w = book::get(c, wid).await?;
    let t = payout::intent_row(c, wid).await?;
    let changed=sqlx::query("UPDATE withdrawals SET state=?,reason=?,block_height=?,block_hash=?,updated=? WHERE id=? AND state IN ('sign','broadcast')")
        .bind(if paid{"done"}else{"refunded"}).bind(note).bind(t.get::<i64,_>("scan_height")).bind(t.get::<&str,_>("scan_hash")).bind(now()).bind(wid).execute(&mut *c).await?.rows_affected();
    ensure(changed == 1, "提币状态已改变")?;
    crate::payout_worker::settle_money(c, &w, wid, paid).await?;
    sqlx::query("UPDATE tron_payout_intents SET stage=?,burned_sun=?,note='' WHERE wid=?")
        .bind(stage)
        .bind(fee)
        .bind(wid)
        .execute(&mut *c)
        .await?;
    audit(c, POOL, "withdraw_final", wid, note).await
}
async fn advance(app: &App, v: &Verified) -> Result<()> {
    let b = &v.head;
    let prev = b.height - 1;
    loop {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let rows=sqlx::query("SELECT wid,txid,scan_hash,scan_ms,expiration_ms FROM tron_payout_intents WHERE stage='scan' AND genesis=? AND scan_height=? ORDER BY wid LIMIT 64")
            .bind(&app.chains.tron_policy.genesis).bind(prev).fetch_all(&mut *tx).await?;
        let len = rows.len();
        if len == 0 {
            return Ok(());
        }
        sqlx::query("INSERT OR IGNORE INTO tron_payout_blocks(genesis,height,block_id,parent,at_ms,tx_count) VALUES(?,?,?,?,?,?)")
            .bind(&app.chains.tron_policy.genesis).bind(b.height).bind(&b.id).bind(&b.parent).bind(b.time).bind(v.wire.len() as i64).execute(&mut *tx).await?;
        for r in rows {
            let wid = r.get::<&str, _>("wid");
            if r.get::<&str, _>("scan_hash") != b.parent || r.get::<i64, _>("scan_ms") >= b.time {
                sqlx::query("UPDATE tron_payout_intents SET stage='conflict',note='固化区块与已核验记录不连续，保留冻结款复核' WHERE wid=?").bind(wid).execute(&mut *tx).await?;
                continue;
            }
            let seen = v.ids.get(r.get::<&str, _>("txid"));
            sqlx::query("UPDATE tron_payout_intents SET scan_height=?,scan_hash=?,scan_ms=?,stage=? WHERE wid=?")
                .bind(b.height).bind(&b.id).bind(b.time).bind(if seen.is_some(){"found"}else{"scan"}).bind(wid).execute(&mut *tx).await?;
            if let Some(pos) = seen {
                sqlx::query("INSERT INTO tron_payout_inclusions(wid,wire,position) VALUES(?,?,?)")
                    .bind(wid)
                    .bind(&v.wire[*pos])
                    .bind(*pos as i64)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE withdrawals SET state='broadcast',updated=? WHERE id=? AND state='sign'").bind(now()).bind(wid).execute(&mut *tx).await?;
            } else if b.time > r.get::<i64, _>("expiration_ms") {
                // The first block after expiry can contain a transfer admitted against its parent.
                // Check membership in that block before refunding; node lookup misses prove nothing.
                finish(
                    &mut tx,
                    wid,
                    "expired",
                    false,
                    0,
                    "有效期内固化区块核对完毕，交易未上链，已退回全额",
                )
                .await?;
            }
        }
        tx.commit().await?;
        if len < 64 {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
}
async fn scan(app: &App, node: &Node, tip: &Head) -> Result<bool> {
    let first: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(scan_height) FROM tron_payout_intents WHERE stage='scan' AND genesis=?",
    )
    .bind(&app.chains.tron_policy.genesis)
    .fetch_one(&app.db)
    .await?;
    let Some(prev) = first else { return Ok(false) };
    if prev >= tip.height {
        return Ok(false);
    }
    let end = (prev + 8).min(tip.height);
    let mut blocks = stream::iter((prev + 1..=end).map(|h| verified(node, h, tip))).buffered(4);
    while let Some(block) = blocks.next().await {
        advance(app, &block?).await?;
    }
    Ok(end < tip.height)
}
async fn confirm(app: &App, node: &Node, wid: &str) -> Result<()> {
    let mut db = app.db.begin().await?;
    let w = book::get(&mut db, wid).await?;
    let t = payout::intent_row(&mut db, wid).await?;
    if t.get::<&str, _>("stage") != "found" {
        return Ok(());
    }
    let raw: Vec<u8> = sqlx::query_scalar("SELECT wire FROM tron_payout_inclusions WHERE wid=?")
        .bind(wid)
        .fetch_one(&mut *db)
        .await?;
    db.commit().await?;
    let i = payout::terms(&w, &t);
    let seal = payout::onchain(&raw)?;
    let signed = i.validate_signed(&seal)?;
    ensure(seal.results.len() == 1, "TRON 区块中的合约执行结果不完整")?;
    let h = t.get::<i64, _>("scan_height");
    let b = node.block(h).await?.head(false)?;
    ensure(
        b.height == h
            && b.id == t.get::<&str, _>("scan_hash")
            && b.time == t.get::<i64, _>("scan_ms"),
        "已观察到的 TRON 转账区块正在复核",
    )?;
    let info = node.info(&i.txid()?).await?;
    let (paid, fee) = info.outcome(&i, h, b.time, seal.results[0].status)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let n=sqlx::query("UPDATE tron_payout_intents SET contract_ret=?,signed=? WHERE wid=? AND stage='found' AND scan_hash=?")
        .bind(seal.results[0].status).bind(signed).bind(wid).bind(&b.id).execute(&mut *tx).await?.rows_affected();
    if n == 1 {
        finish(
            &mut tx,
            wid,
            if paid { "paid" } else { "failed" },
            paid,
            fee,
            if paid {
                "已核实 TRON 固化到账"
            } else {
                "TRON 合约执行失败，已退回全额"
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
async fn send(app: &App, wid: &str) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let w = book::get(&mut tx, wid).await?;
    let t = payout::intent_row(&mut tx, wid).await?;
    if t.get::<&str, _>("stage") != "scan"
        || t.get::<bool, _>("stop")
        || now_ms() >= t.get::<i64, _>("expiration_ms")
    {
        return Ok(());
    }
    crate::payout_worker::payment_allowed(app, &mut tx, &w).await?;
    let i = payout::terms(&w, &t);
    ensure(
        app.payout.lane("TRC20")?.cap >= i.fee_limit_sun,
        "TRON 指令超过当前平台费上限",
    )?;
    let bytes = t.get::<Vec<u8>, _>("signed");
    let signed = i.validate_signed(&payout::onchain(&bytes)?)?;
    ensure(signed == bytes, "TRON 已签名字节不一致")?;
    let changed = sqlx::query(
        "UPDATE tron_payout_intents SET last_send=? WHERE wid=? AND last_send<=? AND stop=0",
    )
    .bind(now())
    .bind(wid)
    .bind(now() - 30)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if changed == 0 {
        return Ok(());
    }
    let r = payout::http(
        app,
        "broadcasthex",
        json!({"transaction":hex::encode(&signed)}),
    )
    .await?;
    ensure(
        r["result"] == true || r["code"] == "DUP_TRANSACTION_ERROR",
        "TRON 节点尚未确认接收，将继续核对原交易",
    )?;
    ensure(
        !r["txid"].is_string() || r["txid"] == i.txid()?,
        "节点返回其他 TRON 交易 ID",
    )?;
    Ok(())
}
async fn note(app: &App, wid: &str, e: Error) {
    let _=sqlx::query("UPDATE tron_payout_intents SET note=? WHERE wid=? AND stage IN ('found','scan') AND note<>?").bind(&e.1).bind(wid).bind(&e.1).execute(&app.writer).await;
}
async fn recover(app: &App, node: &Node) -> Result<()> {
    // Group owners at the same checkpoint. All remain reserved until their original anchor returns.
    let rows=sqlx::query("SELECT DISTINCT scan_height,scan_hash FROM tron_payout_intents WHERE stage='conflict' AND genesis=? ORDER BY scan_height")
        .bind(&app.chains.tron_policy.genesis).fetch_all(&app.db).await?;
    for r in rows {
        let h = r.get::<i64, _>("scan_height");
        if let Ok(b) = node.block(h).await.and_then(|b| b.head(false))
            && b.id == r.get::<&str, _>("scan_hash")
        {
            sqlx::query("UPDATE tron_payout_intents SET stage='scan',note='' WHERE stage='conflict' AND scan_height=? AND scan_hash=?").bind(h).bind(&b.id).execute(&app.writer).await?;
        }
    }
    Ok(())
}
async fn dispatch(app: &App) -> Result<()> {
    let due: Vec<String> = sqlx::query_scalar(
        "SELECT wid FROM tron_payout_intents WHERE stage='scan' AND stop=0 AND length(signed)>0
         AND last_send<=? AND expiration_ms>? ORDER BY last_send,wid LIMIT 32",
    )
    .bind(now() - 30)
    .bind(now_ms())
    .fetch_all(&app.db)
    .await?;
    if due.is_empty() {
        return Ok(());
    }
    let identity = payout::broadcast_identity(app).await;
    let mut jobs = stream::iter(due.into_iter().map(|wid| {
        let checked = identity.clone();
        async move {
            let result = match checked { Ok(()) => send(app,&wid).await, Err(e) => Err(e) };
            if let Err(e) = result {
                // Rotate failures too. A frozen account or unavailable node must not
                // monopolize the send queue while other signed requests approach expiry.
                sqlx::query("UPDATE tron_payout_intents SET note=?,last_send=MAX(last_send,?) WHERE wid=? AND stage='scan'")
                    .bind(e.1).bind(now()).bind(wid).execute(&app.writer).await?;
            }
            Ok::<(),Error>(())
        }
    })).buffer_unordered(4);
    while let Some(result) = jobs.next().await {
        result?;
    }
    Ok(())
}
pub async fn worker(app: App) {
    let Some(node) = &app.payout.tron else { return };
    let mut found_after = String::new();
    let mut last_recover = 0;
    loop {
        let result: Result<bool> = async {
            let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tron_payout_intents WHERE stage='scan') OR EXISTS(SELECT 1 FROM tron_payout_intents WHERE stage='found') OR EXISTS(SELECT 1 FROM tron_payout_intents WHERE stage='conflict')")
                .fetch_one(&app.db).await?;
            if !active { return Ok(false) }
            node.identity(&app.chains.tron_policy).await?;
            let tip = node.head().await?;
            if now()-last_recover >= 30 {
                recover(&app,node).await?;
                last_recover=now();
            }
            let ids: Vec<String> = sqlx::query_scalar("SELECT wid FROM tron_payout_intents WHERE stage='found' AND wid>? ORDER BY wid LIMIT 32")
                .bind(&found_after).fetch_all(&app.db).await?;
            let full = ids.len()==32;
            found_after = if full { ids.last().cloned().unwrap_or_default() } else { String::new() };
            let shared = &app;
            let receipts = async {
                let mut jobs=stream::iter(ids.into_iter().map(|wid| async move {
                    if let Err(e)=confirm(shared,node,&wid).await { note(shared,&wid,e).await }
                })).buffer_unordered(4);
                while jobs.next().await.is_some() {}
            };
            let (scanned,sent,())=tokio::join!(scan(&app,node,&tip),dispatch(&app),receipts);
            sent?;
            Ok(scanned? || full)
        }.await;
        match result {
            Ok(true) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(e) => eprintln!("TRON 提币核验: {}", e.1),
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
pub async fn evidence(c: &mut SqliteConnection, w: &SqliteRow) -> Result<bool> {
    let t = payout::intent_row(c, w.get("id")).await?;
    let i = payout::terms(w, &t);
    let h = t.get::<i64, _>("scan_height");
    let hash = t.get::<&str, _>("scan_hash");
    if i.txid()? != w.get::<&str, _>("tx_hash")
        || h <= i.ref_height
        || w.get::<Option<i64>, _>("block_height") != Some(h)
        || hash != w.get::<&str, _>("block_hash")
    {
        return Ok(false);
    }
    let logged:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tron_payout_blocks WHERE genesis=? AND height=? AND block_id=? AND at_ms=?)").bind(&i.genesis).bind(h).bind(hash).bind(t.get::<i64,_>("scan_ms")).fetch_one(&mut *c).await?;
    if !logged {
        return Ok(false);
    }
    let stage = t.get::<&str, _>("stage");
    let state = w.get::<&str, _>("state");
    if stage == "expired" {
        return Ok(state == "refunded"
            && t.get::<i64, _>("scan_ms") > i.expires_ms
            && t.get::<Option<i64>, _>("burned_sun") == Some(0));
    }
    let raw: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT wire FROM tron_payout_inclusions WHERE wid=?")
            .bind(&i.withdrawal)
            .fetch_optional(c)
            .await?;
    let Some(raw) = raw else { return Ok(false) };
    let sealed = payout::onchain(&raw)?;
    let valid = i.validate_signed(&sealed)? == t.get::<Vec<u8>, _>("signed")
        && sealed.results.len() == 1
        && Some(sealed.results[0].status) == t.get::<Option<i32>, _>("contract_ret");
    Ok(valid
        && t.get::<Option<i64>, _>("burned_sun")
            .is_some_and(|n| n >= 0)
        && ((stage == "paid" && state == "done" && sealed.results[0].status == 1)
            || (stage == "failed" && state == "refunded" && sealed.results[0].status > 1)))
}

pub async fn replay(path: &std::path::Path, wid: &str) -> Result<()> {
    use sqlx::{Connection, sqlite::SqliteConnectOptions};
    let mut db = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut snapshot = db.begin().await?;
    let w = book::get(&mut snapshot, wid).await?;
    ensure(
        w.get::<&str, _>("network") == "TRC20",
        "请选择 TRC20 提币编号",
    )?;
    ensure(
        evidence(&mut snapshot, &w).await?,
        "本地提币结算凭据尚未齐备或存在差异",
    )?;
    let t = payout::intent_row(&mut snapshot, wid).await?;
    let i = payout::terms(&w, &t);
    let policy = wire::Policy {
        genesis: i.genesis.clone(),
        token: i.token.clone(),
    };
    let pinned = if policy.private() {
        wire::Policy::lab()?
    } else {
        wire::Policy::default()
    };
    ensure(policy == pinned, "待复核资产与本机独立配置不符")?;
    let inclusion: Option<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT position,wire FROM tron_payout_inclusions WHERE wid=?")
            .bind(wid)
            .fetch_optional(&mut *snapshot)
            .await?;
    snapshot.commit().await?;
    let node =
        Node::load(policy.private())?.ok_or_else(|| unavailable("请配置 TRON 固化 gRPC 节点"))?;
    node.identity(&policy).await?;
    let tip = node.head().await?;
    let mut parent = node.block(i.ref_height).await?.head(false)?;
    ensure(
        parent.height == i.ref_height
            && parent.id == i.ref_block
            && parent.time == t.get::<i64, _>("ref_ms"),
        "审批引用区块无法重现",
    )?;
    let end: i64 = t.get("scan_height");
    ensure(end <= tip.height, "节点尚未固化到结算区块")?;
    let txid = i.txid()?;
    let stage = t.get::<&str, _>("stage");
    let mut blocks =
        stream::iter((parent.height + 1..=end).map(|h| verified(&node, h, &tip))).buffered(4);
    while let Some(b) = blocks.next().await {
        let b = b?;
        ensure(
            b.head.parent == parent.id && b.head.time > parent.time && parent.time <= i.expires_ms,
            "引用区块至结算区块之间不连续，或交易已过期",
        )?;
        let member = b.ids.get(&txid).copied();
        if b.head.height < end {
            ensure(member.is_none(), "检测到更早的同一笔链上交易")?;
        } else {
            ensure(
                b.head.id == t.get::<&str, _>("scan_hash")
                    && b.head.time == t.get::<i64, _>("scan_ms"),
                "固化区块与本地结算区块不同",
            )?;
            match (member, &inclusion) {
                (None, None) => ensure(
                    stage == "expired" && b.head.time > i.expires_ms,
                    "尚未证明该交易过期未上链",
                )?,
                (Some(pos), Some((stored, raw))) => {
                    ensure(
                        pos as i64 == *stored && b.wire[pos] == *raw,
                        "区块交易与本地留存原文不同",
                    )?;
                    let signed = payout::onchain(raw)?;
                    ensure(
                        signed.results.len() == 1
                            && i.validate_signed(&signed)? == t.get::<Vec<u8>, _>("signed"),
                        "已签名交易与审批指令不同",
                    )?;
                    let (paid, fee) = node.info(&txid).await?.outcome(
                        &i,
                        end,
                        b.head.time,
                        signed.results[0].status,
                    )?;
                    ensure(
                        stage == if paid { "paid" } else { "failed" }
                            && t.get::<Option<i64>, _>("burned_sun") == Some(fee),
                        "实际到账或链上费用与账本不同",
                    )?;
                }
                _ => return Err(bad("实际区块收录情况与账本不同")),
            }
        }
        parent = b.head;
    }
    println!(
        "{}",
        json!({"withdrawal":wid,"network":"TRC20","genesis":policy.genesis,"txHash":txid,"outcome":stage,
        "checkedBlocks":end-i.ref_height,"solidHeight":end,"solidHash":parent.id,"feeSun":t.get::<i64,_>("burned_sun")})
    );
    Ok(())
}
