use crate::{
    auth, chain,
    core::*,
    native_nodes,
    payout_evm::{self as evm, Intent},
    withdrawals::{self as book, Reply},
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;
async fn rpc(app: &App, n: &str, method: &str, p: Value) -> Result<Value> {
    let url = match n {
        "ERC20" | "BSC" => app
            .chains
            .native
            .url(n)
            .ok_or_else(|| unavailable("出款节点尚未配置"))?,
        _ => return Err(bad("网络无效")),
    };
    chain::rpc(app, url, method, p, false).await
}
async fn identity(app: &App, n: &str) -> Result<()> {
    ensure(
        native_nodes::hex_amount(&rpc(app, n, "eth_chainId", json!([])).await?)?
            == evm::chain_id(n)? as u128,
        "出款节点网络与签名网络不同",
    )
}
pub(super) async fn intent(c: &mut SqliteConnection, r: &SqliteRow, rev: i64) -> Result<Intent> {
    let i=sqlx::query("SELECT action,gas_limit,gas_price,digest FROM withdrawal_intents WHERE wid=? AND revision=?").bind(r.get::<&str,_>("id")).bind(rev).fetch_one(c).await?;
    let ticket = terms(
        r,
        rev,
        i.get("action"),
        r.get("nonce"),
        i.get("gas_limit"),
        i.get("gas_price"),
    );
    ensure(
        ticket.digest()? == i.get::<&str, _>("digest"),
        "持久化签名指令无法核对",
    )?;
    Ok(ticket)
}
fn terms(
    r: &SqliteRow,
    revision: i64,
    action: &str,
    nonce: i64,
    gas_limit: i64,
    price: i64,
) -> Intent {
    Intent {
        withdrawal: r.get("id"),
        revision,
        action: action.into(),
        network: r.get("network"),
        asset: r.get("asset"),
        source: r.get("source"),
        address: r.get("address"),
        amount: fmt(r.get("amount")),
        fee: fmt(r.get("fee")),
        nonce,
        gas_limit,
        gas_price_wei: price.to_string(),
    }
}
pub async fn package(State(app): State<App>, Path(wid): Path<String>, h: HeaderMap) -> Reply {
    let mut db = app.db.begin().await?;
    auth::user(&mut db, &h).await?.admin()?;
    let r = book::get(&mut db, &wid).await?;
    ensure(r.get::<i64, _>("revision") > 0, "本单尚未出具签名指令")?;
    if r.get::<&str, _>("network") == "SOL" {
        return crate::sol_payout::package(&app, &mut db, &r).await;
    }
    if r.get::<&str, _>("network") == "BTC" {
        return crate::btc_payout::package(&app, &mut db, &r).await;
    }
    if r.get::<&str, _>("network") == "TRC20" {
        return crate::tron_payout::package(&app, &mut db, &r).await;
    }
    let i = intent(&mut db, &r, r.get("revision")).await?;
    Ok(Json(evm::approved(&app, &i)?))
}
fn gas_allowed(app: &App, i: &Intent) -> Result<()> {
    let price = i
        .gas_price_wei
        .parse::<i64>()
        .map_err(|_| bad("签名单价无效"))?;
    ensure(
        price <= app.payout.lane(&i.network)?.cap,
        "签名的 Gas 单价超过当前托管上限",
    )
}
pub(super) async fn payment_allowed(
    app: &App,
    c: &mut SqliteConnection,
    r: &SqliteRow,
) -> Result<()> {
    let n = r.get::<&str, _>("network");
    let source = r.get::<&str, _>("source");
    ensure(
        app.payout.lane(n)?.address == source,
        "本单托管出款地址已变更，需复核原钱包",
    )?;
    book::eligible(c, r.get("uid"), r.get("network")).await?;
    crate::withdrawal_book::allowed(c, r.get("uid"), n, r.get("asset"), r.get("address")).await?;
    book::destination(c, app, n, source, r.get("address")).await
}
pub async fn prepare(
    State(app): State<App>,
    Path(wid): Path<String>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    let cmd = choice(&v, "action", &["approve", "bump", "void"])?;
    let prior = v["revision"]
        .as_i64()
        .filter(|r| *r >= 0 && *r < i64::MAX)
        .ok_or_else(|| bad("请提供当前指令版本"))?;
    let mut db = app.db.begin().await?;
    auth::user(&mut db, &h).await?.admin()?;
    let r = book::get(&mut db, &wid).await?;
    let n = r.get::<&str, _>("network");
    let state = r.get::<&str, _>("state");
    ensure(
        r.get::<i64, _>("revision") == prior,
        "签名指令已更新，请刷新后核对",
    )?;
    if n == "SOL" {
        db.commit().await?;
        return crate::sol_payout::prepare(&app, &h, &wid, cmd, prior, &v).await;
    }
    if n == "BTC" {
        db.commit().await?;
        return crate::btc_payout::prepare(&app, &h, &wid, cmd, prior, &v).await;
    }
    if n == "TRC20" {
        db.commit().await?;
        return crate::tron_payout::prepare(&app, &h, &wid, cmd, prior, &v).await;
    }
    let (action, old_price) = if cmd == "approve" {
        ensure(state == "review" && prior == 0, "本单当前不可审核出款")?;
        ("pay".to_owned(), 0)
    } else {
        ensure(
            matches!(state, "sign" | "broadcast") && prior > 0,
            "本单尚无可替换的出款指令",
        )?;
        let i = intent(&mut db, &r, prior).await?;
        (
            if cmd == "void" {
                "void".into()
            } else {
                i.action
            },
            i.gas_price_wei
                .parse::<i64>()
                .map_err(|_| bad("Gas 单价无效"))?,
        )
    };
    if action == "pay" {
        payment_allowed(&app, &mut db, &r).await?
    }
    let note = if cmd == "void" {
        text(&v, "reason", 240)?
    } else {
        ""
    };
    db.commit().await?;
    // All node calls finish before reserving the nonce under the accounting writer.
    identity(&app, n).await?;
    let lane = app.payout.lane(n)?;
    let nonce = r.get::<Option<i64>, _>("nonce");
    let start = match nonce {
        Some(n) => n,
        None => native_nodes::hexint(
            &rpc(
                &app,
                n,
                "eth_getTransactionCount",
                json!([r.get::<&str, _>("source"), "pending"]),
            )
            .await?,
        )?,
    };
    let suggested = native_nodes::hexint(&rpc(&app, n, "eth_gasPrice", json!([])).await?)?;
    let bumped = if old_price > 0 {
        i64::try_from((old_price as i128 * 9 + 7) / 8).map_err(|_| bad("Gas 单价超限"))?
    } else {
        0
    };
    let price = suggested.max(bumped);
    ensure(
        price > 0 && price <= lane.cap,
        "节点报价或替换 Gas 单价超过出款上限",
    )?;
    let mut call = terms(&r, prior + 1, &action, start, 21000, price).transaction()?;
    // Estimate execution independently of the new nonce and the previous gas limit.
    let o = call.as_object_mut().unwrap();
    o.remove("nonce");
    o.remove("gas");
    o.remove("chainId");
    let estimate = native_nodes::hexint(&rpc(&app, n, "eth_estimateGas", json!([call])).await?)?;
    ensure(
        (21000..=evm::MAX_GAS as i64).contains(&estimate),
        "本次执行所需 Gas 超过托管上限",
    )?;
    let limit = ((estimate * 6 + 4) / 5).min(evm::MAX_GAS as i64);
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let admin = auth::user(&mut tx, &h).await?;
    admin.admin()?;
    ensure(admin.id != r.get::<&str, _>("uid"), "不能审核自己的出款")?;
    let current = book::get(&mut tx, &wid).await?;
    ensure(
        current.get::<i64, _>("revision") == prior
            && (if prior == 0 {
                current.get::<&str, _>("state") == "review"
            } else {
                matches!(current.get::<&str, _>("state"), "sign" | "broadcast")
            }),
        "本单状态已变化，请刷新",
    )?;
    if action == "pay" {
        payment_allowed(&app, &mut tx, &r).await?
    }
    let nonce = match nonce {
        Some(n) => n,
        None => {
            let last:Option<i64>=sqlx::query_scalar("SELECT MAX(nonce) FROM withdrawals WHERE network=? AND source=? AND nonce IS NOT NULL").bind(n).bind(r.get::<&str,_>("source")).fetch_one(&mut *tx).await?;
            start.max(
                last.unwrap_or(-1)
                    .checked_add(1)
                    .ok_or_else(|| bad("交易序号超限"))?,
            )
        }
    };
    let i = terms(&r, prior + 1, &action, nonce, limit, price);
    sqlx::query(
        "UPDATE withdrawals SET nonce=?,revision=?,state='sign',reason=?,updated=? WHERE id=?",
    )
    .bind(nonce)
    .bind(i.revision)
    .bind(note)
    .bind(now())
    .bind(&wid)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO withdrawal_intents(wid,revision,action,gas_price,gas_limit,digest) VALUES(?,?,?,?,?,?)").bind(&wid).bind(i.revision).bind(&action).bind(price).bind(limit).bind(i.digest()?).execute(&mut *tx).await?;
    audit(
        &mut tx,
        &admin.id,
        &format!("withdraw_{cmd}"),
        &wid,
        &format!("指令 {} · {note}", i.revision),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(evm::approved(&app, &i)?))
}
pub async fn attach(
    State(app): State<App>,
    Path(wid): Path<String>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    let rev = v["revision"].as_i64().ok_or_else(|| bad("签名版本无效"))?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let admin = auth::user(&mut tx, &h).await?;
    admin.admin()?;
    let r = book::get(&mut tx, &wid).await?;
    ensure(admin.id != r.get::<&str, _>("uid"), "不能提交本人出款签名")?;
    if r.get::<&str, _>("network") == "SOL" {
        let out = crate::sol_payout::attach(&app, &mut tx, &r, &admin, rev, &v).await?;
        tx.commit().await?;
        return Ok(Json(out));
    }
    if r.get::<&str, _>("network") == "BTC" {
        let out = crate::btc_payout::attach(&app, &mut tx, &r, &admin, rev, &v).await?;
        tx.commit().await?;
        return Ok(Json(out));
    }
    if r.get::<&str, _>("network") == "TRC20" {
        let out = crate::tron_payout::attach(&app, &mut tx, &r, &admin, &v).await?;
        tx.commit().await?;
        return Ok(Json(out));
    }
    let i = intent(&mut tx, &r, rev).await?;
    let raw = text(&v, "raw", 2048)?.to_ascii_lowercase();
    let hash = i.signed(&raw)?;
    let known: Option<String> =
        sqlx::query_scalar("SELECT tx_hash FROM withdrawal_intents WHERE wid=? AND revision=?")
            .bind(&wid)
            .bind(rev)
            .fetch_one(&mut *tx)
            .await?;
    if let Some(h) = known {
        ensure(h == hash, "此版指令已有另一份签名，请查看原交易")?;
        return Ok(Json(book::describe(&r)));
    }
    ensure(
        rev <= r.get::<i64, _>("revision")
            && matches!(r.get::<&str, _>("state"), "sign" | "broadcast"),
        "本单已经结束",
    )?;
    let current = rev == r.get::<i64, _>("revision");
    if current {
        gas_allowed(&app, &i)?;
    }
    if current && i.action == "pay" {
        payment_allowed(&app, &mut tx, &r).await?
    }
    sqlx::query("UPDATE withdrawal_intents SET raw=?,tx_hash=? WHERE wid=? AND revision=?")
        .bind(&raw)
        .bind(&hash)
        .bind(&wid)
        .bind(rev)
        .execute(&mut *tx)
        .await?;
    if current {
        sqlx::query(
            "UPDATE withdrawals SET state='broadcast',watch=1,tx_hash=?,updated=? WHERE id=?",
        )
        .bind(&hash)
        .bind(now())
        .bind(&wid)
        .execute(&mut *tx)
        .await?;
    }
    if !current {
        sqlx::query("UPDATE withdrawals SET watch=1,tx_hash=CASE WHEN tx_hash='' THEN ? ELSE tx_hash END WHERE id=?")
            .bind(&hash).bind(&wid).execute(&mut *tx).await?;
    }
    audit(&mut tx, &admin.id, "withdraw_signed", &wid, &hash).await?;
    let o = book::describe(&book::get(&mut tx, &wid).await?);
    tx.commit().await?;
    Ok(Json(o))
}

struct Settled {
    hash: String,
    height: i64,
    block: String,
    success: bool,
    gas_fee: String,
}
fn same(v: &Value, s: &str) -> bool {
    v.as_str().is_some_and(|v| v.eq_ignore_ascii_case(s))
}
fn token_paid(receipt: &Value, i: &Intent) -> Result<()> {
    const TRANSFER: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
    let from = format!("0x{:0>64}", &i.source[2..]);
    let to = format!("0x{:0>64}", &i.address[2..]);
    let mut sum = 0u128;
    for l in receipt["logs"]
        .as_array()
        .ok_or_else(|| bad("代币回执缺少日志"))?
    {
        let t = &l["topics"];
        if same(&l["address"], evm::TOKEN)
            && l["removed"] != true
            && t.as_array().is_some_and(|v| v.len() == 3)
            && same(&t[0], TRANSFER)
            && same(&t[1], &from)
            && same(&t[2], &to)
        {
            let data = l["data"].as_str().unwrap_or("");
            ensure(data.len() == 66, "代币支付日志精度无效")?;
            sum = sum
                .checked_add(native_nodes::hex_amount(&l["data"])?)
                .ok_or_else(|| bad("代币到账金额超限"))?;
        }
    }
    ensure(
        sum == (fixed(&i.amount)? / 100) as u128,
        "代币回执的实际到账额不符，款项待核对",
    )
}
async fn receipt(app: &App, i: &Intent, hash: &str) -> Result<Option<Settled>> {
    let n = &i.network;
    let r = rpc(app, n, "eth_getTransactionReceipt", json!([hash])).await?;
    if r.is_null() {
        return Ok(None);
    }
    let call = i.transaction()?;
    ensure(
        same(&r["transactionHash"], hash)
            && same(&r["from"], &i.source)
            && same(&r["to"], call["to"].as_str().unwrap()),
        "出款回执与签名交易不符",
    )?;
    let height = native_nodes::hexint(&r["blockNumber"])?;
    let final_block = rpc(app, n, "eth_getBlockByNumber", json!(["finalized", false])).await?;
    if native_nodes::hexint(&final_block["number"])? < height {
        return Ok(None);
    }
    let b = rpc(
        app,
        n,
        "eth_getBlockByNumber",
        json!([format!("0x{height:x}"), false]),
    )
    .await?;
    let idx = usize::try_from(native_nodes::hexint(&r["transactionIndex"])?)
        .map_err(|_| bad("交易索引无效"))?;
    let block = r["blockHash"]
        .as_str()
        .ok_or_else(|| bad("回执缺少区块哈希"))?
        .to_ascii_lowercase();
    ensure(
        block.len() == 66
            && native_nodes::txid("BSC", &block).is_ok()
            && same(&b["hash"], &block)
            && native_nodes::hexint(&b["number"])? == height
            && same(&b["transactions"][idx], hash),
        "回执所在区块或交易索引正在复核",
    )?;
    if native_nodes::hexint(&final_block["number"])? == height {
        ensure(
            same(&final_block["hash"], &block),
            "最终确认节点区块正在复核",
        )?;
    }
    let status = native_nodes::hexint(&r["status"])?;
    ensure(status <= 1, "出款执行状态无效")?;
    let gas = native_nodes::hexint(&r["gasUsed"])?;
    let price = i
        .gas_price_wei
        .parse::<u64>()
        .map_err(|_| bad("指令 Gas 单价无效"))?;
    ensure(
        gas > 0
            && gas <= i.gas_limit
            && (r["effectiveGasPrice"].is_null()
                || native_nodes::hex_amount(&r["effectiveGasPrice"])? == u128::from(price)),
        "链上矿工费与签名指令不符",
    )?;
    if status == 1 && i.action == "pay" && i.asset == "USDT" {
        token_paid(&r, i)?
    }
    Ok(Some(Settled {
        hash: hash.into(),
        height,
        block,
        gas_fee: (gas as u128 * u128::from(price)).to_string(),
        success: status == 1 && i.action == "pay",
    }))
}
async fn finish(app: &App, wid: &str, i: &Intent, s: Settled) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let r = book::get(&mut tx, wid).await?;
    let state = if s.success { "done" } else { "refunded" };
    let note = if s.success {
        "已核实最终到账"
    } else if i.action == "void" {
        "同序号撤销交易已最终确认"
    } else {
        "出款交易链上执行失败，已退回全额"
    };
    let changed=sqlx::query("UPDATE withdrawals SET state=?,reason=?,tx_hash=?,block_height=?,block_hash=?,network_fee_wei=?,updated=? WHERE id=? AND state IN ('sign','broadcast') AND EXISTS(SELECT 1 FROM withdrawal_intents WHERE wid=? AND revision=? AND tx_hash=?)")
        .bind(state).bind(note).bind(&s.hash).bind(s.height).bind(&s.block).bind(&s.gas_fee).bind(now()).bind(wid).bind(wid).bind(i.revision).bind(&s.hash).execute(&mut *tx).await?.rows_affected();
    if changed == 0 {
        return Ok(());
    }
    settle_money(&mut tx, &r, wid, s.success).await?;
    sqlx::query("UPDATE withdrawal_intents SET note='' WHERE wid=? AND revision=?")
        .bind(wid)
        .bind(i.revision)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, POOL, "withdraw_final", wid, &s.hash).await?;
    tx.commit().await?;
    Ok(())
}
pub(super) async fn settle_money(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    wid: &str,
    paid: bool,
) -> Result<()> {
    if paid {
        let total = r.get::<i64, _>("amount") + r.get::<i64, _>("fee");
        let asset = r.get::<&str, _>("asset");
        change(
            c,
            r.get("uid"),
            "withdrawal",
            asset,
            (0, -total),
            wid,
            "链上提币最终到账",
        )
        .await?;
        change(
            c,
            POOL,
            "withdrawal_fees",
            asset,
            (r.get("fee"), 0),
            wid,
            "已结算提币手续费",
        )
        .await?;
    } else {
        book::refund(c, r).await?
    }
    Ok(())
}
async fn process(app: &App, wid: &str) -> Result<()> {
    let mut db = app.db.begin().await?;
    let r = book::get(&mut db, wid).await?;
    let signed=sqlx::query("SELECT revision,tx_hash,raw,last_send FROM withdrawal_intents WHERE wid=? AND tx_hash IS NOT NULL ORDER BY revision DESC")
        .bind(wid).fetch_all(&mut *db).await?;
    let mut attempts = vec![];
    for s in signed {
        attempts.push((intent(&mut db, &r, s.get("revision")).await?, s));
    }
    db.commit().await?;
    if attempts.is_empty() {
        return Ok(());
    }
    let n = r.get::<&str, _>("network");
    identity(app, n).await?;
    let mut current = None;
    for (i, s) in attempts {
        if let Some(proof) = receipt(app, &i, s.get("tx_hash")).await? {
            return finish(app, wid, &i, proof).await;
        }
        if i.revision == r.get::<i64, _>("revision") && s.get::<i64, _>("last_send") <= now() - 30 {
            current = Some((i, s))
        }
    }
    let Some((i, s)) = current else { return Ok(()) };
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let latest = book::get(&mut tx, wid).await?;
    if latest.get::<&str, _>("state") != "broadcast"
        || latest.get::<i64, _>("revision") != i.revision
    {
        return Ok(());
    }
    gas_allowed(app, &i)?;
    if i.action == "pay" {
        payment_allowed(app, &mut tx, &latest).await?
    }
    let changed = sqlx::query(
        "UPDATE withdrawal_intents SET last_send=? WHERE wid=? AND revision=? AND last_send<=?",
    )
    .bind(now())
    .bind(wid)
    .bind(i.revision)
    .bind(now() - 30)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if changed == 0 {
        return Ok(());
    }
    let hash = rpc(
        app,
        n,
        "eth_sendRawTransaction",
        json!([s.get::<&str, _>("raw")]),
    )
    .await?;
    ensure(
        same(&hash, s.get("tx_hash")),
        "节点广播回执与本地交易哈希不同",
    )
}
pub async fn worker(app: App) {
    let mut after = 0i64;
    let mut last_pruned = 0;
    loop {
        if now() - last_pruned >= 60 {
            if let Err(e) = book::prune(&app).await {
                eprintln!("withdrawal cleanup: {}", e.1)
            }
            last_pruned = now();
        }
        let rows:Result<Vec<(i64,String)>>=async{Ok(sqlx::query_as("SELECT seq,id FROM withdrawals INDEXED BY withdrawal_processing WHERE watch=1 AND state IN ('sign','broadcast') AND seq>? ORDER BY seq LIMIT 32")
            .bind(after).fetch_all(&app.db).await?)}.await;
        if let Ok(rows) = rows {
            let more = rows.len() == 32;
            after = rows.last().map(|r| r.0).unwrap_or(0);
            let shared = &app;
            let mut jobs=stream::iter(rows.into_iter().map(|(_,wid)|async move{
                if let Err(e)=process(shared,&wid).await{
                    let _=sqlx::query("UPDATE withdrawal_intents SET note=? WHERE wid=? AND revision=(SELECT revision FROM withdrawals WHERE id=?) AND note<>?")
                        .bind(&e.1).bind(&wid).bind(&wid).bind(&e.1).execute(&shared.writer).await;
                }
            })).buffer_unordered(6);
            while jobs.next().await.is_some() {}
            if more {
                continue;
            }
        }
        after = 0;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
