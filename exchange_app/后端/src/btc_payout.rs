use crate::{
    auth,
    btc_wire::{self as wire, Coin, Intent, Parents},
    core::*,
    native_nodes as node, payout_evm, withdrawals as book,
};
use axum::{Json, http::HeaderMap};
use bitcoin::{
    Amount, Transaction,
    consensus::{deserialize, serialize},
};
use futures_util::{StreamExt, stream};
use moka::future::Cache;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::{collections::HashSet, sync::Arc, time::Duration};
pub struct Funding {
    pub rate: i64,
    coins: Cache<(), Arc<Vec<Coin>>>,
    parents: Cache<String, Arc<Transaction>>,
}
impl Funding {
    pub fn new(rate: i64) -> Self {
        Self {
            rate,
            coins: Cache::builder()
                .max_capacity(1)
                .time_to_live(Duration::from_secs(2))
                .build(),
            parents: Cache::builder()
                .max_capacity(32 * 1024 * 1024)
                .weigher(|_, t: &Arc<Transaction>| t.total_size().min(u32::MAX as usize) as u32)
                .time_to_live(Duration::from_secs(90))
                .build(),
        }
    }
}
fn sat(v: &Value) -> Result<i64> {
    let s = v
        .as_number()
        .ok_or_else(|| unavailable("Bitcoin Core 缺少金额"))?
        .to_string();
    // Core emits exact decimal BTC; JSON number readers can render sub-mBTC values in exponent form.
    let (base, power) = s.split_once(['E', 'e']).unwrap_or((&s, "0"));
    let exponent = power
        .parse::<i32>()
        .map_err(|_| unavailable("BTC 数量无效"))?;
    let (whole, frac) = base.split_once('.').unwrap_or((base, ""));
    ensure(
        whole.bytes().all(|b| b.is_ascii_digit()) && frac.bytes().all(|b| b.is_ascii_digit()),
        "BTC 数量无效",
    )?;
    let digits = format!("{whole}{frac}")
        .parse::<u128>()
        .map_err(|_| bad("BTC 金额超限"))?;
    let shift = 8 + exponent - frac.len() as i32;
    let unit = 10u128
        .checked_pow(shift.unsigned_abs())
        .ok_or_else(|| bad("BTC 金额精度超限"))?;
    let out = if shift >= 0 {
        digits
            .checked_mul(unit)
            .ok_or_else(|| bad("BTC 金额超限"))?
    } else {
        ensure(digits % unit == 0, "BTC 金额不足一个 sat")?;
        digits / unit
    };
    ensure(
        out <= Amount::MAX_MONEY.to_sat() as u128,
        "BTC 金额超过上限",
    )?;
    Ok(out as i64)
}
pub async fn external(c: &mut SqliteConnection, src: &str, to: &str) -> Result<()> {
    let managed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM addresses WHERE network='BTC' AND address IN (?,?)) OR EXISTS(SELECT 1 FROM withdrawals WHERE network='BTC' AND source=? AND revision>0)")
        .bind(src).bind(to).bind(to).fetch_one(c).await?;
    ensure(
        src != to && !managed,
        "请使用外部 BTC 地址，托管出款与充值地址须分开",
    )
}
pub async fn check_import(c: &mut SqliteConnection, a: &str) -> Result<()> {
    if let Ok(configured) = std::env::var("EXCHANGE_BTC_PAYOUT_ADDRESS") {
        ensure(
            !configured.eq_ignore_ascii_case(a),
            "BTC 出款地址不能加入充值池",
        )?;
    }
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawals WHERE network='BTC' AND ((source=? AND revision>0) OR (address=? AND state NOT IN ('verify','cancelled','declined'))))")
        .bind(a).bind(a).fetch_one(c).await?;
    ensure(!used, "该 BTC 地址已用于提币，不能加入充值池")
}
async fn list(app: &App, source: &str, cfg: &Funding) -> Result<Arc<Vec<Coin>>> {
    cfg.coins
        .try_get_with((), async {
            let info = node::rpc(app, "BTC", "getwalletinfo", json!([])).await?;
            ensure(
                info["private_keys_enabled"] == false && info["external_signer"] != true,
                "平台 BTC RPC 需要独立的只读观察钱包",
            )?;
            let index = node::rpc(app, "BTC", "getindexinfo", json!(["txindex"])).await?;
            ensure(
                index["txindex"]["synced"] == true,
                "BTC 节点交易索引尚未同步",
            )?;
            let script = wire::hot(source, app.chains.native.btc_network())?
                .script_pubkey()
                .to_hex_string();
            let rows = node::rpc(
                app,
                "BTC",
                "listunspent",
                json!([node::BTC_CONFIRMATIONS, 9999999, [source], false]),
            )
            .await?;
            let mut coins = vec![];
            for r in rows
                .as_array()
                .ok_or_else(|| unavailable("BTC 观察钱包未返回 UTXO 列表"))?
            {
                if r["scriptPubKey"] != script
                    || r["safe"] != true
                    || r["confirmations"].as_i64().unwrap_or(0) < node::BTC_CONFIRMATIONS
                {
                    continue;
                }
                let c = Coin {
                    txid: r["txid"].as_str().unwrap_or_default().into(),
                    vout: r["vout"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .ok_or_else(|| bad("BTC 输出编号无效"))?,
                    sats: sat(&r["amount"])?,
                };
                c.point()?;
                coins.push(c);
            }
            coins.sort_by(|a, b| {
                a.sats
                    .cmp(&b.sats)
                    .then(a.txid.cmp(&b.txid))
                    .then(a.vout.cmp(&b.vout))
            });
            Ok::<_, Error>(Arc::new(coins))
        })
        .await
        .map_err(|e| (*e).clone())
}
async fn prove_input(app: &App, cfg: &Funding, c: &Coin, src: &str) -> Result<Option<Transaction>> {
    let out = node::rpc(app, "BTC", "gettxout", json!([c.txid, c.vout, true])).await?;
    let confirmations = if out["coinbase"] == true {
        node::COINBASE_CONFIRMATIONS
    } else {
        node::BTC_CONFIRMATIONS
    };
    let script = wire::hot(src, app.chains.native.btc_network())?.script_pubkey();
    if out.is_null() || out["confirmations"].as_i64().unwrap_or(0) < confirmations {
        return Ok(None);
    }
    ensure(
        out["scriptPubKey"]["hex"] == script.to_hex_string() && sat(&out["value"])? == c.sats,
        "BTC 托管输入已花费、尚未成熟或与观察钱包不符",
    )?;
    let tx = cfg
        .parents
        .try_get_with(c.txid.clone(), async {
            let raw = node::rpc(app, "BTC", "getrawtransaction", json!([c.txid, 0])).await?;
            let mut t = node::decode_transaction(raw.as_str().unwrap_or_default(), &c.txid)?;
            for i in &mut t.input {
                i.witness.clear();
            }
            Ok::<_, Error>(Arc::new(t))
        })
        .await
        .map_err(|e| (*e).clone())?;
    let o = tx
        .output
        .get(c.vout as usize)
        .ok_or_else(|| bad("BTC 前序输出不存在"))?;
    ensure(
        o.script_pubkey == script && o.value.to_sat() == c.sats as u64,
        "BTC 前序交易金额不符",
    )?;
    Ok(Some((*tx).clone()))
}
pub(super) async fn terms(c: &mut SqliteConnection, wid: &str, rev: i64) -> Result<Intent> {
    let s: String =
        sqlx::query_scalar("SELECT terms FROM btc_payout_versions WHERE wid=? AND revision=?")
            .bind(wid)
            .bind(rev)
            .fetch_one(c)
            .await?;
    serde_json::from_str(&s).map_err(|_| bad("BTC 审批条款无法读取"))
}
pub(super) async fn saved_parents(c: &mut SqliteConnection, i: &Intent) -> Result<Parents> {
    let rows=sqlx::query("SELECT txid,raw FROM btc_funding_transactions WHERE txid IN (SELECT json_extract(value,'$.txid') FROM json_each(?))")
        .bind(json!(i.inputs).to_string()).fetch_all(c).await?;
    let mut map = Parents::new();
    for r in rows {
        let id: String = r.get("txid");
        let raw: Vec<u8> = r.get("raw");
        let t = deserialize(&raw).map_err(|_| bad("BTC 留存前序交易无效"))?;
        map.insert(id, t);
    }
    Ok(map)
}
pub async fn package(app: &App, c: &mut SqliteConnection, w: &SqliteRow) -> book::Reply {
    let i = terms(c, w.get("id"), w.get("revision")).await?;
    let parents = saved_parents(c, &i).await?;
    Ok(Json(payout_evm::approved_value(app, i.package(&parents)?)?))
}
struct Fees {
    change: bitcoin::ScriptBuf,
    recipient: Option<bitcoin::ScriptBuf>,
    amount: i64,
    rate: i64,
    cap: i64,
    previous: i64,
}
impl Fees {
    fn new(i: &Intent, previous: i64) -> Result<Self> {
        let network = i.net()?;
        Ok(Self {
            change: wire::hot(&i.source, network)?.script_pubkey(),
            recipient: if i.action == "pay" {
                Some(wire::destination(&i.address, network)?.script_pubkey())
            } else {
                None
            },
            amount: fixed(&i.amount)?,
            rate: i.fee_rate_sat_vb,
            cap: i.max_fee_sat,
            previous,
        })
    }
    fn for_value(&self, n: usize, total: i64) -> Result<Option<i64>> {
        let dust = self.change.minimal_non_dust().to_sat() as i64;
        let Some(dest) = &self.recipient else {
            let fee = wire::miner_fee(n, &[&self.change], self.rate, self.previous)?;
            return Ok((fee <= self.cap && total - fee >= dust).then_some(fee));
        };
        let spare = total - self.amount;
        let normal = wire::miner_fee(n, &[dest, &self.change], self.rate, self.previous)?;
        if spare - normal >= dust {
            return Ok((normal <= self.cap).then_some(normal));
        }
        let single = wire::miner_fee(n, &[dest], self.rate, self.previous)?;
        Ok((spare >= single && spare <= self.cap).then_some(spare))
    }
}
fn select(i: &mut Intent, mut available: Vec<&Coin>, fees: &Fees) -> Result<()> {
    let mut total: i64 = i.inputs.iter().map(|c| c.sats).sum();
    if !i.inputs.is_empty()
        && let Some(f) = fees.for_value(i.inputs.len(), total)?
    {
        i.miner_fee_sat = f;
        return Ok(());
    }
    // Spread concurrent requests over equal-value UTXOs without changing amount priority.
    let seed = uuid::Uuid::parse_str(&i.withdrawal)
        .map_err(|_| bad("BTC 提币编号无效"))?
        .as_u128();
    let mut groups = available.as_mut_slice();
    while !groups.is_empty() {
        let size = groups.partition_point(|c| c.sats == groups[0].sats);
        let (group, next) = groups.split_at_mut(size);
        group.rotate_left((seed % size as u128) as usize);
        if i.inputs.len() < wire::MAX_INPUTS
            && let Some(f) = fees.for_value(i.inputs.len() + 1, total + group[0].sats)?
        {
            i.inputs.push(group[0].clone());
            i.miner_fee_sat = f;
            return Ok(());
        }
        groups = next;
    }
    for coin in available
        .into_iter()
        .rev()
        .take(wire::MAX_INPUTS - i.inputs.len())
    {
        total += coin.sats;
        i.inputs.push(coin.clone());
        if let Some(f) = fees.for_value(i.inputs.len(), total)? {
            i.miner_fee_sat = f;
            return Ok(());
        }
    }
    Err(bad("已确认且未占用的 BTC 托管输入不足，或矿工费超出上限"))
}
async fn allowed(
    app: &App,
    c: &mut SqliteConnection,
    w: &SqliteRow,
    admin: &User,
    action: &str,
    prior: i64,
) -> Result<()> {
    admin.admin()?;
    ensure(
        w.get::<&str, _>("uid") != admin.id
            && w.get::<&str, _>("network") == "BTC"
            && w.get::<i64, _>("revision") == prior
            && if prior == 0 {
                w.get::<&str, _>("state") == "review" && action == "approve"
            } else {
                matches!(w.get::<&str, _>("state"), "sign" | "broadcast")
                    && matches!(action, "bump" | "void")
            },
        "BTC 审批状态或指令版本已变化",
    )?;
    if action == "void" || (prior > 0 && terms(c, w.get("id"), prior).await?.action == "void") {
        Ok(())
    } else {
        crate::payout_worker::payment_allowed(app, c, w).await
    }
}
pub async fn prepare(
    app: &App,
    h: &HeaderMap,
    wid: &str,
    action: &str,
    prior: i64,
    v: &Value,
) -> book::Reply {
    let cfg = app
        .payout
        .btc
        .as_ref()
        .ok_or_else(|| unavailable("BTC 托管未配置"))?;
    let lane = app.payout.lane("BTC")?;
    let reason = if action == "void" {
        text(v, "reason", 240)?
    } else {
        ""
    };
    let mut db = app.db.begin().await?;
    let admin = auth::user(&mut db, h).await?;
    let w = book::get(&mut db, wid).await?;
    allowed(app, &mut db, &w, &admin, action, prior).await?;
    let old = if prior > 0 {
        Some(terms(&mut db, wid, prior).await?)
    } else {
        None
    };
    let parents = if let Some(i) = &old {
        saved_parents(&mut db, i).await?
    } else {
        Parents::new()
    };
    db.commit().await?;
    ensure(
        w.get::<&str, _>("source") == lane.address,
        "BTC 出款钱包已变更，需复核原钱包",
    )?;
    let target = if action == "void" || old.as_ref().is_some_and(|i| i.action == "void") {
        "void"
    } else {
        "pay"
    };
    let old_fee = old.as_ref().map_or(0, |i| i.miner_fee_sat);
    let previous_rate = old.as_ref().map_or(0, |i| i.fee_rate_sat_vb);
    let default_rate = if prior > 0 {
        cfg.rate
            .max(previous_rate.saturating_add((previous_rate / 4).max(1)))
    } else {
        cfg.rate
    };
    let rate = match v.get("feeRateSatVb") {
        Some(x) => x.as_i64().ok_or_else(|| bad("请输入整数 sat/vB 费率"))?,
        None => default_rate,
    };
    ensure(
        rate > previous_rate && rate <= lane.cap,
        "BTC 费率必须为正数，替换费率须高于前版且符合上限",
    )?;
    let n = app.chains.native.btc_network();
    let base = Intent {
        withdrawal: wid.into(),
        revision: prior + 1,
        action: target.into(),
        network: "BTC".into(),
        asset: "BTC".into(),
        genesis: wire::chain_genesis(n),
        anchor: app.chains.native.btc_anchor.clone().unwrap_or_default(),
        source: lane.address.clone(),
        address: w.get("address"),
        amount: fmt(w.get("amount")),
        fee: fmt(w.get("fee")),
        inputs: old.as_ref().map(|i| i.inputs.clone()).unwrap_or_default(),
        miner_fee_sat: 0,
        fee_rate_sat_vb: rate,
        max_fee_sat: lane.cap,
    };
    node::identity(app, "BTC").await?;
    // Existing inputs are still valid replacement candidates if a prior version is in the mempool.
    let fees = Fees::new(&base, old_fee)?;
    let candidates = if !base.inputs.is_empty()
        && fees
            .for_value(base.inputs.len(), base.inputs.iter().map(|c| c.sats).sum())?
            .is_some()
    {
        Arc::new(vec![])
    } else {
        list(app, &lane.address, cfg).await?
    };
    let keys = json!(&*candidates).to_string();
    let mut stale = HashSet::new();
    for _ in 0..32 {
        let locks:Vec<(String,i64)>=sqlx::query_as("SELECT b.txid,b.vout FROM json_each(?) j JOIN btc_payout_inputs b ON b.txid=json_extract(j.value,'$.txid') AND b.vout=json_extract(j.value,'$.vout') AND b.active=1")
            .bind(&keys).fetch_all(&app.db).await?;
        let taken: HashSet<_> = locks.into_iter().collect();
        let mut i = base.clone();
        select(
            &mut i,
            candidates
                .iter()
                .filter(|c| {
                    !taken.contains(&(c.txid.clone(), i64::from(c.vout)))
                        && !stale.contains(&(c.txid.clone(), c.vout))
                })
                .collect(),
            &fees,
        )?;
        let new = &i.inputs[base.inputs.len()..];
        let mut proofs = parents.clone();
        #[expect(
            clippy::redundant_iter_cloned,
            reason = "Each proof future needs an owned coin for the Axum handler to be Send"
        )]
        let mut jobs = stream::iter(new.iter().cloned().map(|coin| {
            let source = lane.address.as_str();
            async move {
                let t = prove_input(app, cfg, &coin, source).await?;
                Ok::<_, Error>((coin, t))
            }
        }))
        .buffer_unordered(6);
        let mut retry = false;
        while let Some(result) = jobs.next().await {
            let (coin, parent) = result?;
            if let Some(t) = parent {
                proofs.insert(coin.txid, t);
            } else {
                stale.insert((coin.txid, coin.vout));
                retry = true;
            }
        }
        if retry {
            continue;
        }
        let package = i.package(&proofs)?;
        let txid = i.txid()?;
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let admin = auth::user(&mut tx, h).await?;
        let current = book::get(&mut tx, wid).await?;
        allowed(app, &mut tx, &current, &admin, action, prior).await?;
        let mut won = true;
        for c in new {
            sqlx::query("INSERT OR IGNORE INTO btc_funding_transactions VALUES(?,?)")
                .bind(&c.txid)
                .bind(serialize(&proofs[&c.txid]))
                .execute(&mut *tx)
                .await?;
            let count=sqlx::query("INSERT OR IGNORE INTO btc_payout_inputs(wid,txid,vout,source,amount_sat) VALUES(?,?,?,?,?)")
                .bind(wid).bind(&c.txid).bind(i64::from(c.vout)).bind(&i.source).bind(c.sats).execute(&mut *tx).await?.rows_affected();
            if count == 0 {
                won = false;
                break;
            }
        }
        if !won {
            tx.rollback().await?;
            continue;
        }
        sqlx::query("INSERT INTO btc_payout_versions(wid,revision,terms,txid) VALUES(?,?,?,?)")
            .bind(wid)
            .bind(i.revision)
            .bind(json!(&i).to_string())
            .bind(&txid)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT OR IGNORE INTO btc_payout_watch(wid) VALUES(?)")
            .bind(wid)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE withdrawals SET state='sign',revision=?,tx_hash=?,reason=?,updated=? WHERE id=?").bind(i.revision).bind(&txid).bind(reason).bind(now()).bind(wid).execute(&mut *tx).await?;
        audit(
            &mut tx,
            &admin.id,
            if target == "void" {
                "withdraw_void"
            } else {
                "withdraw_approve"
            },
            wid,
            &txid,
        )
        .await?;
        tx.commit().await?;
        return Ok(Json(payout_evm::approved_value(app, package)?));
    }
    Err(unavailable("BTC 托管输入正在分配，请刷新审核"))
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
    let i = terms(c, wid, rev).await?;
    let raw = hex::decode(text(v, "raw", wire::MAX_RAW_HEX)?)
        .map_err(|_| bad("BTC 签名交易需要十六进制"))?;
    i.verify_signed(&raw)?;
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT signed FROM btc_payout_versions WHERE wid=? AND revision=?")
            .bind(wid)
            .bind(rev)
            .fetch_one(&mut *c)
            .await?;
    if stored == raw {
        return Ok(book::describe(w));
    }
    ensure(
        stored.is_empty()
            && rev == w.get::<i64, _>("revision")
            && matches!(w.get::<&str, _>("state"), "sign" | "broadcast"),
        "BTC 指令已替换、已签名或已经结算",
    )?;
    if i.action == "pay" {
        crate::payout_worker::payment_allowed(app, c, w).await?;
    }
    ensure(
        i.miner_fee_sat <= app.payout.lane("BTC")?.cap,
        "BTC 手续费超过当前托管上限",
    )?;
    sqlx::query("UPDATE btc_payout_versions SET signed=? WHERE wid=? AND revision=?")
        .bind(raw)
        .bind(wid)
        .bind(rev)
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE withdrawals SET state='broadcast',updated=? WHERE id=?")
        .bind(now())
        .bind(wid)
        .execute(&mut *c)
        .await?;
    audit(c, &admin.id, "withdraw_signed", wid, &i.txid()?).await?;
    Ok(book::describe(&book::get(c, wid).await?))
}
pub async fn attempts(c: &mut SqliteConnection, wid: &str, staff: bool) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT revision,txid,terms,last_send,note FROM btc_payout_versions WHERE wid=? ORDER BY revision DESC").bind(wid).fetch_all(c).await?;
    rows.into_iter().map(|r|{let i:Intent=serde_json::from_str(r.get("terms")).map_err(|_|bad("BTC 指令无效"))?;
        let mut v=json!({"revision":i.revision,"action":i.action,"txHash":r.get::<&str,_>("txid"),"sentAt":r.get::<i64,_>("last_send")});
        if staff{v["nodeNote"]=json!(r.get::<&str,_>("note"));v["minerFeeSat"]=json!(i.miner_fee_sat);v["inputCount"]=json!(i.inputs.len())}Ok(v)}).collect()
}
pub async fn sign(package: &Value, endpoint: &str) -> Result<()> {
    let (i, psbt) = wire::signed_template(package)?;
    let signer = node::Probe::signer(endpoint)?;
    ensure(
        node::rpc(&signer, "BTC", "getblockhash", json!([0])).await? == i.genesis,
        "Bitcoin Core 签名钱包的网络与审批不同",
    )?;
    if !i.anchor.is_empty() {
        ensure(
            node::rpc(&signer, "BTC", "getblockhash", json!([1])).await? == i.anchor,
            "Bitcoin Core 签名钱包的回归链锚点不符",
        )?;
    }
    let reply = node::rpc(
        &signer,
        "BTC",
        "walletprocesspsbt",
        json!([psbt, true, "ALL", false, true]),
    )
    .await?;
    ensure(
        reply["complete"] == true,
        "本机签名钱包未能签完全部 BTC 输入",
    )?;
    let out = node::rpc(&signer, "BTC", "finalizepsbt", json!([reply["psbt"], true])).await?;
    ensure(out["complete"] == true, "BTC PSBT 尚未完成签名")?;
    let raw = hex::decode(out["hex"].as_str().unwrap_or_default())
        .map_err(|_| bad("签名钱包返回的 BTC 交易无效"))?;
    let tx = i.verify_signed(&raw)?;
    println!(
        "{}",
        json!({"withdrawal":i.withdrawal,"revision":i.revision,"txHash":tx.compute_txid().to_string(),"raw":hex::encode(raw)})
    );
    Ok(())
}
