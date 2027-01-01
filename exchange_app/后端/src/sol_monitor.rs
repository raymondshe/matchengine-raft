use crate::{
    core::*,
    native_nodes::{self as node, ReadNode},
    payout_worker, sol_payout,
    sol_wire::{self as wire, Intent},
    withdrawals as book,
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{
    Connection, Row, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteRow},
};
use std::{path::Path, time::Duration};

#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proof {
    slot: i64,
    block: String,
    index: usize,
    signature: String,
    raw: String,
    fee: i64,
    execution_error: Value,
    pre: Vec<u64>,
    post: Vec<u64>,
}
impl Proof {
    fn paid(&self, i: &Intent) -> bool {
        i.payment() && self.execution_error.is_null()
    }
    fn verify(&self, i: &Intent) -> Result<()> {
        wire::key(&self.block)?;
        ensure(
            self.slot >= i.anchor_slot
                && self.signature == i.signed(&self.raw)?
                && self.fee.to_string() == i.fee_lamports
                && (self.execution_error.is_null()
                    || self.execution_error.is_object()
                    || self.execution_error.is_string()),
            "最终交易签名、槽位、执行结果或网络费与审批不符",
        )?;
        let keys = i.keys()?;
        ensure(
            self.pre.len() == keys.len() && self.post.len() == keys.len(),
            "Solana 交易余额列表不完整",
        )?;
        let amount = if self.paid(i) {
            i.amount_lamports()?
        } else {
            0
        };
        for (index, (pre, post)) in self.pre.iter().zip(&self.post).enumerate() {
            let expected = match index {
                0 => -i128::from(amount) - i128::from(self.fee),
                2 if self.paid(i) => i128::from(amount),
                _ => 0,
            };
            ensure(
                i128::from(*post) - i128::from(*pre) == expected,
                "最终交易的收款、出款或网络费余额变化不符",
            )?;
        }
        Ok(())
    }
}
async fn transaction(n: &impl ReadNode, sig: &str) -> Result<Value> {
    node::txid("SOL", sig)?;
    node::rpc(n,"SOL","getTransaction",json!([sig,{"commitment":"finalized","encoding":"base64","maxSupportedTransactionVersion":1}])).await
}
fn balances(v: &Value) -> Result<Vec<u64>> {
    v.as_array()
        .filter(|a| a.len() <= 256)
        .ok_or_else(|| unavailable("缺少规范交易余额"))?
        .iter()
        .map(|n| n.as_u64().ok_or_else(|| unavailable("Solana 交易金额无效")))
        .collect()
}
async fn prove(n: &impl ReadNode, i: &Intent, sig: &str, t: &Value) -> Result<Proof> {
    ensure(
        t["transaction"][1] == "base64" && (t["version"] == "legacy" || t["version"].is_null()),
        "需要完整的原始 Solana 普通交易",
    )?;
    let raw = t["transaction"][0]
        .as_str()
        .ok_or_else(|| unavailable("缺少链上原始交易"))?;
    ensure(i.signed(raw)? == sig, "链上签名与登记指令不符")?;
    let slot = node::num(&t["slot"])?;
    let block=node::rpc(n,"SOL","getBlock",json!([slot,{"commitment":"finalized","transactionDetails":"signatures","rewards":false,"maxSupportedTransactionVersion":1}])).await?;
    let hash = block["blockhash"]
        .as_str()
        .ok_or_else(|| unavailable("最终槽位的规范区块不可用"))?;
    let ids = block["signatures"]
        .as_array()
        .ok_or_else(|| unavailable("节点缺少区块签名列表"))?;
    let mut indexes = ids.iter().enumerate().filter(|(_, s)| *s == sig);
    let index = indexes
        .next()
        .ok_or_else(|| unavailable("已报告交易不在最终槽位的规范区块中"))?
        .0;
    ensure(indexes.next().is_none(), "规范区块交易签名重复")?;
    let meta = &t["meta"];
    let err = meta
        .get("err")
        .ok_or_else(|| unavailable("缺少最终执行状态"))?;
    let proof = Proof {
        slot,
        block: hash.into(),
        index,
        signature: sig.into(),
        raw: raw.into(),
        fee: node::num(&meta["fee"])?,
        execution_error: err.clone(),
        pre: balances(&meta["preBalances"])?,
        post: balances(&meta["postBalances"])?,
    };
    proof.verify(i)?;
    // A failed transaction can release the customer's funds only after its
    // durable nonce can no longer authorize a competing payment.
    let account = node::rpc(
        n,
        "SOL",
        "getAccountInfo",
        json!([i.nonce_account,{
            "commitment":"finalized","encoding":"base64","minContextSlot":slot
        }]),
    )
    .await?;
    ensure(
        node::num(&account["context"]["slot"])? >= slot,
        "nonce 核验落后于最终交易",
    )?;
    let value = account
        .get("value")
        .ok_or_else(|| unavailable("节点未返回最终 nonce 状态"))?;
    if !value.is_null() {
        ensure(
            value["owner"] == wire::SYSTEM && value["data"][1] == "base64",
            "nonce 最终状态无法解码",
        )?;
        let bytes = wire::decode(value["data"][0].as_str().unwrap_or(""))?;
        ensure(
            (bytes.is_empty() || bytes.len() == 80)
                && (bytes.len() != 80 || bytes[40..72] != wire::key(&i.durable_nonce)?),
            "原持久 nonce 仍可能授权支付，等待核验",
        )?;
    }
    Ok(proof)
}
async fn finish(app: &App, i: &Intent, p: &Proof) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let w = book::get(&mut tx, &i.withdrawal).await?;
    if !matches!(w.get::<&str, _>("state"), "sign" | "broadcast") {
        return Ok(());
    }
    let stored = sol_payout::terms(&mut tx, &w, i.revision).await?;
    ensure(
        stored.message()? == i.message()? && stored.genesis == i.genesis,
        "SOL 并发核验指令已变",
    )?;
    p.verify(&stored)?;
    let known=sqlx::query("UPDATE sol_payout_versions SET signature=?,raw=? WHERE wid=? AND revision=? AND (signature IS NULL OR (signature=? AND raw=?))")
        .bind(&p.signature).bind(&p.raw).bind(&i.withdrawal).bind(i.revision).bind(&p.signature).bind(&p.raw).execute(&mut *tx).await?;
    ensure(known.rows_affected() == 1, "链上实际交易和已保存签名不符")?;
    let confirmed=sqlx::query("UPDATE sol_payouts SET final_revision=?,final_slot=?,final_block=?,network_fee=?,proof=?,scan_before='',note='' WHERE wid=? AND final_revision IS NULL")
        .bind(i.revision).bind(p.slot).bind(&p.block).bind(p.fee).bind(serde_json::to_string(p).map_err(|_|bad("证据编码失败"))?).bind(&i.withdrawal).execute(&mut *tx).await?;
    ensure(confirmed.rows_affected() == 1, "重复的 SOL 最终结果")?;
    let paid = p.paid(i);
    let reason = if paid {
        "SOL 最终确认到账"
    } else if p.execution_error.is_null() {
        "持久 nonce 撤销已最终确认，已退回冻结款"
    } else {
        "SOL 交易链上执行失败，已退回冻结款"
    };
    sqlx::query("UPDATE withdrawals SET state=?,reason=?,tx_hash=?,block_height=?,block_hash=?,updated=? WHERE id=?")
        .bind(if paid{"done"}else{"refunded"}).bind(reason).bind(&p.signature).bind(p.slot).bind(&p.block).bind(now()).bind(&i.withdrawal).execute(&mut *tx).await?;
    payout_worker::settle_money(&mut tx, &w, &i.withdrawal, paid).await?;
    audit(
        &mut tx,
        POOL,
        "withdraw_sol_final",
        &i.withdrawal,
        &p.signature,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
struct Version {
    i: Intent,
    signature: Option<String>,
    raw: String,
    last_send: i64,
}
async fn scan_history(app: &App, versions: &[Version], before: &str) -> Result<()> {
    let base = &versions[0].i;
    let mut options =
        json!({"commitment":"finalized","limit":24,"minContextSlot":base.anchor_slot});
    if !before.is_empty() {
        options["before"] = json!(before);
    }
    let values = node::rpc(
        app,
        "SOL",
        "getSignaturesForAddress",
        json!([base.nonce_account, options]),
    )
    .await?;
    let history = values
        .as_array()
        .ok_or_else(|| unavailable("无法读取 nonce 账户的已确认交易历史"))?;
    let mut next = "";
    for row in history {
        if node::num(&row["slot"])? < base.anchor_slot {
            next = "";
            break;
        }
        let sig = row["signature"]
            .as_str()
            .ok_or_else(|| unavailable("缺少历史交易签名"))?;
        let t = transaction(app, sig).await?;
        if !t.is_null()
            && let Some(raw) = t["transaction"][0].as_str()
        {
            for version in versions {
                if version.i.signed(raw).is_ok_and(|s| s == sig) {
                    return finish(app, &version.i, &prove(app, &version.i, sig, &t).await?).await;
                }
            }
        }
        next = sig;
    }
    if history.len() < 24 {
        next = "";
    }
    sqlx::query("UPDATE sol_payouts SET scan_before=?,note='nonce 已变化，等待核实原付款或撤销交易' WHERE wid=? AND final_revision IS NULL AND scan_before=?")
        .bind(next).bind(&base.withdrawal).bind(before).execute(&app.writer).await?;
    Ok(())
}
async fn process(app: &App, wid: &str) -> Result<()> {
    let mut read = app.db.begin().await?;
    let w = book::get(&mut read, wid).await?;
    if !matches!(w.get::<&str, _>("state"), "sign" | "broadcast") {
        return Ok(());
    }
    let cursor: String = sqlx::query_scalar("SELECT scan_before FROM sol_payouts WHERE wid=?")
        .bind(wid)
        .fetch_one(&mut *read)
        .await?;
    let rows=sqlx::query("SELECT revision,signature,raw,last_send FROM sol_payout_versions WHERE wid=? ORDER BY revision DESC").bind(wid).fetch_all(&mut *read).await?;
    let mut versions = Vec::with_capacity(rows.len());
    for v in rows {
        versions.push(Version {
            i: sol_payout::terms(&mut read, &w, v.get("revision")).await?,
            signature: v.get("signature"),
            raw: v.get("raw"),
            last_send: v.get("last_send"),
        });
    }
    read.commit().await?;
    let current = versions.first().ok_or_else(|| bad("SOL 缺少审批版本"))?;
    ensure(
        current.i.genesis == app.chains.native.sol_genesis(),
        "出款与节点的创世哈希不符",
    )?;
    for v in &versions {
        if let Some(sig) = &v.signature {
            let t = transaction(app, sig).await?;
            if !t.is_null() {
                return finish(app, &v.i, &prove(app, &v.i, sig, &t).await?).await;
            }
        }
    }
    let a=node::rpc(app,"SOL","getAccountInfo",json!([current.i.nonce_account,{"encoding":"base64","commitment":"finalized","minContextSlot":current.i.anchor_slot}])).await?;
    ensure(
        node::num(&a["context"]["slot"])? >= current.i.anchor_slot,
        "SOL 观察节点落后于审批时刻",
    )?;
    if !sol_payout::nonce_state(&a["value"], &current.i.source)
        .is_ok_and(|(n, _)| n == current.i.durable_nonce)
    {
        return scan_history(app, &versions, &cursor).await;
    }
    let Some(sig) = &current.signature else {
        return Ok(());
    };
    if current.last_send > now() - 15 {
        return Ok(());
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let w = book::get(&mut tx, wid).await?;
    if w.get::<i64, _>("revision") != current.i.revision || w.get::<&str, _>("state") != "broadcast"
    {
        return Ok(());
    }
    if current.i.payment() {
        payout_worker::payment_allowed(app, &mut tx, &w).await?;
    }
    ensure(
        current.i.signed(&current.raw)? == *sig,
        "待广播交易与批准签名不符",
    )?;
    let reserved = sqlx::query(
        "UPDATE sol_payout_versions SET last_send=? WHERE wid=? AND revision=? AND last_send=?",
    )
    .bind(now())
    .bind(wid)
    .bind(current.i.revision)
    .bind(current.last_send)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if reserved.rows_affected() == 1 {
        let sent=node::rpc(app,"SOL","sendTransaction",json!([current.raw,{"encoding":"base64","skipPreflight":false,"preflightCommitment":"confirmed","minContextSlot":current.i.anchor_slot,"maxRetries":3}])).await?;
        ensure(sent == *sig, "广播返回的 Solana 签名与已登记交易不符")?;
    }
    Ok(())
}
async fn restore(app: &App, wid: &str) -> Result<()> {
    let mut read = app.db.begin().await?;
    let w = book::get(&mut read, wid).await?;
    let (old, original) = recorded(&mut read, &w).await?;
    let versions=sqlx::query("SELECT revision,signature FROM sol_payout_versions WHERE wid=? AND signature IS NOT NULL ORDER BY (revision=?) DESC,revision DESC")
        .bind(wid).bind(old.revision).fetch_all(&mut *read).await?;
    let mut signed = vec![];
    for row in versions {
        signed.push((
            sol_payout::terms(&mut read, &w, row.get("revision")).await?,
            row.get::<String, _>("signature"),
        ));
    }
    read.commit().await?;
    for (i, sig) in signed {
        let t = transaction(app, &sig).await?;
        if t.is_null() {
            continue;
        }
        let actual = prove(app, &i, &sig, &t).await?;
        let same = original.paid(&old) == actual.paid(&i);
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let held: bool = sqlx::query_scalar("SELECT held FROM sol_payouts WHERE wid=?")
            .bind(wid)
            .fetch_one(&mut *tx)
            .await?;
        if !held {
            return Ok(());
        }
        let new_proof = serde_json::to_string(&actual).map_err(|_| bad("SOL 复核凭据编码失败"))?;
        // Each new observation is append-only. Repeated polls of the same conflict
        // do not create duplicate history or move any customer funds.
        let changed=sqlx::query("INSERT INTO sol_payout_rechecks(wid,original_revision,original_proof,observed_revision,observed_proof,block,signature,same_outcome,checked)
          SELECT wid,final_revision,proof,?,?,?,?,?,? FROM sol_payouts WHERE wid=? AND
          (? OR NOT EXISTS(SELECT 1 FROM sol_payout_rechecks WHERE seq=(SELECT MAX(seq) FROM sol_payout_rechecks WHERE wid=?)
          AND observed_proof=? AND same_outcome=0))")
            .bind(i.revision).bind(&new_proof).bind(&actual.block).bind(&sig).bind(same).bind(now()).bind(wid).bind(same).bind(wid).bind(&new_proof)
            .execute(&mut *tx).await?.rows_affected();
        if !same {
            if changed > 0 {
                sqlx::query("UPDATE sol_payouts SET note='新最终区块的付款结果与原结算不同，资金等待人工复核' WHERE wid=?").bind(wid).execute(&mut *tx).await?;
                audit(&mut tx, POOL, "withdraw_sol_chain_conflict", wid, &sig).await?;
            }
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query("UPDATE sol_payouts SET held=0,final_revision=?,final_slot=?,final_block=?,network_fee=?,proof=?,note='' WHERE wid=?")
            .bind(i.revision).bind(actual.slot).bind(&actual.block).bind(actual.fee).bind(&new_proof).bind(wid).execute(&mut *tx).await?;
        sqlx::query("UPDATE withdrawals SET tx_hash=?,block_height=?,block_hash=?,reason='已重新核实 Solana 最终槽位及到账结果',updated=? WHERE id=?")
            .bind(&sig).bind(actual.slot).bind(&actual.block).bind(now()).bind(wid).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM native_account_holds WHERE network='SOL-PAYOUT' AND uid=?1 AND NOT EXISTS(SELECT 1 FROM sol_payouts p JOIN withdrawals w ON w.id=p.wid WHERE p.held=1 AND w.uid=?1)")
            .bind(w.get::<&str,_>("uid")).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM native_chain_holds WHERE network='SOL-PAYOUT' AND NOT EXISTS(SELECT 1 FROM sol_payouts WHERE held=1)").execute(&mut *tx).await?;
        crate::native_deposits::restore_guards(&mut tx).await?;
        audit(&mut tx, POOL, "withdraw_sol_chain_restored", wid, &sig).await?;
        tx.commit().await?;
        return Ok(());
    }
    Ok(())
}
async fn guard_record(app: &App, wid: &str, slot: i64, expected: &str, held: bool) -> Result<()> {
    if held {
        return restore(app, wid).await;
    }
    let actual = node::block_hash(app, "SOL", slot).await?;
    if actual != expected {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE sol_payouts SET held=1,note='已结槽位的最终区块发生变化' WHERE final_slot>=? AND held=0").bind(slot).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO native_chain_holds(network,height,expected,observed,detected) VALUES('SOL-PAYOUT',?,?,?,?) ON CONFLICT(network) DO UPDATE SET height=MIN(height,excluded.height),observed=excluded.observed")
            .bind(slot).bind(expected).bind(&actual).bind(now()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO native_account_holds(network,uid,height) SELECT 'SOL-PAYOUT',w.uid,MIN(p.final_slot) FROM sol_payouts p JOIN withdrawals w ON w.id=p.wid WHERE p.held=1 GROUP BY w.uid ON CONFLICT(network,uid) DO UPDATE SET height=MIN(height,excluded.height)").execute(&mut *tx).await?;
        crate::native_deposits::freeze_owners(&mut tx, "SOL-PAYOUT").await?;
        tx.commit().await?;
    }
    Ok(())
}
async fn guard(app: &App, after: &str) -> Result<Option<String>> {
    let genesis = app.chains.native.sol_genesis();
    let latest:Option<(String,i64,String,bool)>=sqlx::query_as("SELECT wid,final_slot,final_block,held FROM sol_payouts WHERE genesis=? AND final_revision IS NOT NULL ORDER BY final_slot DESC LIMIT 1")
        .bind(genesis).fetch_optional(&app.db).await?;
    if let Some((wid, slot, hash, held)) = &latest
        && let Err(err) = guard_record(app, wid, *slot, hash, *held).await
        && *held
    {
        sqlx::query("UPDATE sol_payouts SET note=? WHERE wid=? AND held=1 AND note<>?")
            .bind(&err.1)
            .bind(wid)
            .bind(&err.1)
            .execute(&app.writer)
            .await?;
    }
    let rows:Vec<(String,i64,String,bool)>=sqlx::query_as("SELECT wid,final_slot,final_block,held FROM sol_payouts WHERE final_revision IS NOT NULL AND wid>? ORDER BY wid LIMIT 6").bind(after).fetch_all(&app.db).await?;
    for (wid, slot, hash, held) in &rows {
        if latest.as_ref().is_none_or(|r| r.0 != *wid)
            && let Err(err) = guard_record(app, wid, *slot, hash, *held).await
        {
            sqlx::query("UPDATE sol_payouts SET note=? WHERE wid=? AND held=1 AND note<>?")
                .bind(&err.1)
                .bind(wid)
                .bind(&err.1)
                .execute(&app.writer)
                .await?;
        }
    }
    Ok(rows.last().map(|r| r.0.clone()).filter(|_| rows.len() == 6))
}
pub async fn worker(app: App) {
    if !app.chains.enabled("SOL") {
        return;
    }
    let mut after = String::new();
    let mut guarded = String::new();
    let mut next_guard = 0;
    loop {
        let pending:Result<Vec<String>>=async{Ok(sqlx::query_scalar("SELECT wid FROM sol_payouts WHERE final_revision IS NULL AND wid>? ORDER BY wid LIMIT 32").bind(&after).fetch_all(&app.db).await?)}.await;
        if let Ok(rows) = pending {
            let more = rows.len() == 32;
            after = rows.last().cloned().unwrap_or_default();
            // One network identity check serves the page, including any finality recheck.
            let due = if now() >= next_guard {
                next_guard = now() + 15;
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM sol_payouts WHERE final_revision IS NOT NULL)",
                )
                .fetch_one(&app.db)
                .await
                .unwrap_or(false)
            } else {
                false
            };
            if (!rows.is_empty() || due) && node::identity(&app, "SOL").await.is_ok() {
                let app_ref = &app;
                let mut jobs=stream::iter(rows.into_iter().map(|wid|async move{
                    if let Err(e)=process(app_ref,&wid).await{
                        let _=sqlx::query("UPDATE sol_payouts SET note=? WHERE wid=? AND final_revision IS NULL AND note<>?")
                            .bind(&e.1).bind(&wid).bind(&e.1).execute(&app_ref.writer).await;
                    }
                })).buffer_unordered(6);
                while jobs.next().await.is_some() {}
                if due && let Ok(next) = guard(&app, &guarded).await {
                    guarded = next.unwrap_or_default();
                }
            }
            if more {
                continue;
            }
        }
        after.clear();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
async fn recorded(c: &mut SqliteConnection, w: &SqliteRow) -> Result<(Intent, Proof)> {
    let r = sqlx::query("SELECT * FROM sol_payouts WHERE wid=?")
        .bind(w.get::<&str, _>("id"))
        .fetch_one(&mut *c)
        .await?;
    let rev = r
        .get::<Option<i64>, _>("final_revision")
        .ok_or_else(|| bad("SOL 尚无最终确认凭据"))?;
    let i = sol_payout::terms(c, w, rev).await?;
    let p: Proof =
        serde_json::from_str(r.get::<&str, _>("proof")).map_err(|_| bad("SOL 结算凭据无效"))?;
    p.verify(&i)?;
    let signed: (String, String) =
        sqlx::query_as("SELECT raw,signature FROM sol_payout_versions WHERE wid=? AND revision=?")
            .bind(&i.withdrawal)
            .bind(rev)
            .fetch_one(c)
            .await?;
    ensure(
        p.signature == w.get::<&str, _>("tx_hash")
            && p.slot == w.get::<i64, _>("block_height")
            && p.block == w.get::<&str, _>("block_hash")
            && r.get::<i64, _>("final_slot") == p.slot
            && r.get::<&str, _>("final_block") == p.block
            && r.get::<i64, _>("network_fee") == p.fee
            && signed.0 == p.raw
            && signed.1 == p.signature
            && w.get::<&str, _>("state") == if p.paid(&i) { "done" } else { "refunded" },
        "SOL 链上凭据与结算状态不一致",
    )?;
    Ok((i, p))
}
async fn verified_changes(c: &mut SqliteConnection, w: &SqliteRow, current: &Proof) -> Result<()> {
    let changes = sqlx::query("SELECT * FROM sol_payout_rechecks WHERE wid=? ORDER BY seq")
        .bind(w.get::<&str, _>("id"))
        .fetch_all(&mut *c)
        .await?;
    let mut effective: Option<Proof> = None;
    for r in changes {
        let previous: Proof = serde_json::from_str(r.get("original_proof"))
            .map_err(|_| bad("原始 SOL 复核凭据无效"))?;
        let observed: Proof =
            serde_json::from_str(r.get("observed_proof")).map_err(|_| bad("SOL 新观测凭据无效"))?;
        let original = sol_payout::terms(c, w, r.get("original_revision")).await?;
        let replacement = sol_payout::terms(c, w, r.get("observed_revision")).await?;
        previous.verify(&original)?;
        observed.verify(&replacement)?;
        let same = previous.paid(&original) == observed.paid(&replacement);
        ensure(
            effective.as_ref().is_none_or(|old| *old == previous)
                && same == r.get::<bool, _>("same_outcome")
                && previous.paid(&original) == (w.get::<&str, _>("state") == "done")
                && observed.signature == r.get::<&str, _>("signature")
                && observed.block == r.get::<&str, _>("block"),
            "SOL 复核流水不连续或资金结果不一致",
        )?;
        effective = Some(if same { observed } else { previous });
    }
    ensure(
        effective.as_ref().is_none_or(|last| last == current),
        "SOL 最新凭据与历史复核结果不同",
    )
}
pub async fn evidence(c: &mut SqliteConnection, w: &SqliteRow) -> Result<bool> {
    if sqlx::query_scalar::<_, bool>("SELECT held FROM sol_payouts WHERE wid=?")
        .bind(w.get::<&str, _>("id"))
        .fetch_one(&mut *c)
        .await?
    {
        return Ok(false);
    }
    let (_, receipt) = recorded(c, w).await?;
    verified_changes(c, w, &receipt).await?;
    Ok(true)
}
pub async fn replay(path: &Path, wid: &str) -> Result<()> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let w = book::get(&mut tx, wid).await?;
    ensure(w.get::<&str, _>("network") == "SOL", "需要 Solana 提币编号")?;
    let (i, stored) = recorded(&mut tx, &w).await?;
    verified_changes(&mut tx, &w, &stored).await?;
    let marker: Option<String> =
        sqlx::query_scalar("SELECT genesis FROM sol_lab_identity WHERE singleton=1")
            .fetch_optional(&mut *tx)
            .await?;
    ensure(
        marker.as_deref().unwrap_or(wire::MAINNET) == i.genesis,
        "账本与已签署网络不符",
    )?;
    tx.commit().await?;
    let peer = node::Probe::solana(&i.genesis)?;
    node::identity(&peer, "SOL").await?;
    let live = prove(
        &peer,
        &i,
        &stored.signature,
        &transaction(&peer, &stored.signature).await?,
    )
    .await?;
    ensure(live == stored, "独立 Solana 节点与账户保存的最终凭据不一致")?;
    println!(
        "{}",
        json!({"verified":true,"withdrawal":wid,"slot":live.slot,"txHash":live.signature,"networkFeeLamports":live.fee.to_string(),"paid":live.paid(&i)})
    );
    Ok(())
}
