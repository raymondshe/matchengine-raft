use crate::{api, auth, core::*, payout_evm as evm};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use rand::{Rng, rngs::OsRng};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::HashMap;
pub type Reply = Result<Json<Value>>;
pub struct Lane {
    pub address: String,
    pub cap: i64,
}
#[derive(Default)]
pub struct Config {
    lanes: HashMap<String, Lane>,
    fees: HashMap<String, i64>,
    pub tron: Option<crate::tron_wire::Node>,
    pub tron_ttl: i64,
    pub btc: Option<crate::btc_payout::Funding>,
    pub sol_nonces: Vec<String>,
}
const ROUTES: [(&str, &str, &str); 6] = [
    ("ERC20", "USDT", "USDT_ERC20"),
    ("TRC20", "USDT", "USDT_TRC20"),
    ("ERC20", "ETH", "ETH"),
    ("BSC", "BNB", "BNB"),
    ("BTC", "BTC", "BTC"),
    ("SOL", "SOL", "SOL"),
];
fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|s| !s.is_empty())
}
fn fee_value(s: &str) -> Result<i64> {
    if s == "0" { Ok(0) } else { fixed(s) }
}
impl Config {
    fn configure_sol(&mut self) -> Result<()> {
        if let Some(source) = env("EXCHANGE_SOL_PAYOUT_ADDRESS") {
            crate::sol_wire::account(&source)?;
            let cap = env("EXCHANGE_SOL_PAYOUT_MAX_FEE_LAMPORTS")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| bad("请配置 SOL 每笔网络费上限，单位 lamports"))?;
            let list = env("EXCHANGE_SOL_PAYOUT_NONCE_ACCOUNTS")
                .ok_or_else(|| bad("请配置 SOL 持久 nonce 账户公钥"))?;
            let mut seen = std::collections::HashSet::new();
            for addr in list.split(',').map(str::trim) {
                crate::sol_wire::account(addr)?;
                ensure(
                    addr != source && seen.insert(addr),
                    "SOL nonce 账户须独立且各不重复",
                )?;
                self.sol_nonces.push(addr.into());
            }
            self.lanes.insert(
                "SOL".into(),
                Lane {
                    address: source,
                    cap,
                },
            );
        }
        Ok(())
    }
    pub fn sol_only() -> Result<Self> {
        let mut cfg = Self::default();
        cfg.configure_sol()?;
        if let Some(v) = env("EXCHANGE_WITHDRAW_SOL_FEE") {
            cfg.fees.insert("SOL/SOL".into(), fee_value(&v)?);
        }
        Ok(cfg)
    }
    pub fn load(sandbox: bool, lab: bool, btc_lab: bool) -> Result<Self> {
        let mut cfg = Self::default();
        if sandbox {
            return Ok(cfg);
        }
        for (network, tag) in [("ERC20", "ETH"), ("BSC", "BSC")] {
            if let Some(source) = env(&format!("EXCHANGE_{tag}_PAYOUT_ADDRESS")) {
                let address = evm::address(&source)?;
                ensure(address != evm::TOKEN, "代币合约不能用作出款地址")?;
                let cap = env(&format!("EXCHANGE_{tag}_PAYOUT_MAX_GAS_PRICE_WEI"))
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|i| *i > 0)
                    .ok_or_else(|| bad("配置出款地址时需要设置该网络的正整数 Gas 单价上限"))?;
                cfg.lanes.insert(network.into(), Lane { address, cap });
            }
        }
        cfg.tron = crate::tron_wire::Node::load(lab)?;
        cfg.tron_ttl = match env("EXCHANGE_TRON_PAYOUT_TTL_SECONDS") {
            Some(s) => s
                .parse::<i64>()
                .ok()
                .filter(|v| (60..=82800).contains(v))
                .ok_or_else(|| bad("TRON 提币有效期须在 60 至 82800 秒内"))?,
            None => 1800,
        };
        if let Some(source) = env("EXCHANGE_TRON_PAYOUT_ADDRESS") {
            crate::tron_wire::address(&source)?;
            let cap = env("EXCHANGE_TRON_PAYOUT_MAX_FEE_SUN")
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| bad("请配置 TRON 提币能量费上限，单位 SUN"))?;
            cfg.lanes.insert(
                "TRC20".into(),
                Lane {
                    address: source,
                    cap,
                },
            );
        }
        if let Some(source) = env("EXCHANGE_BTC_PAYOUT_ADDRESS").filter(|_| !lab) {
            let n = if btc_lab {
                bitcoin::Network::Regtest
            } else {
                bitcoin::Network::Bitcoin
            };
            let address = crate::btc_wire::hot(&source, n)?.to_string();
            let cap = env("EXCHANGE_BTC_PAYOUT_MAX_FEE_SAT")
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| *n > 0 && *n <= 2100000000000000)
                .ok_or_else(|| bad("BTC 出款须设置每笔矿工费上限，单位 sat"))?;
            let rate = env("EXCHANGE_BTC_PAYOUT_FEE_RATE_SAT_VB")
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| *n > 0 && *n <= cap)
                .ok_or_else(|| bad("BTC 出款须设置正整数费率，单位 sat/vB"))?;
            cfg.btc = Some(crate::btc_payout::Funding::new(rate));
            cfg.lanes.insert("BTC".into(), Lane { address, cap });
        }
        if !lab && !btc_lab {
            cfg.configure_sol()?;
        }
        for (n, a, tag) in ROUTES {
            if let Some(s) = env(&format!("EXCHANGE_WITHDRAW_{tag}_FEE")) {
                let fee = fee_value(&s)?;
                ensure(a != "USDT" || fee % 100 == 0, "USDT 手续费最多六位小数")?;
                cfg.fees.insert(format!("{n}/{a}"), fee);
            }
        }
        Ok(cfg)
    }
    pub fn is_source(&self, address: &str) -> bool {
        self.lanes.values().any(|l| l.address == address)
    }
    pub fn lane(&self, n: &str) -> Result<&Lane> {
        self.lanes
            .get(n)
            .ok_or_else(|| unavailable("该网络提币托管尚未配置"))
    }
    fn fee(&self, n: &str, a: &str) -> Result<i64> {
        self.fees
            .get(&format!("{n}/{a}"))
            .copied()
            .ok_or_else(|| unavailable("该币种的提币手续费尚未配置"))
    }
}
pub(super) fn options(app: &App) -> Vec<Value> {
    ROUTES.into_iter().map(|(n,a,_)|{
        let fee=app.payout.fee(n,a).ok();
        json!({"network":n,"asset":a,"enabled":!app.sandbox && app.chains.enabled(n) && (n!="TRC20" || app.payout.tron.is_some()) && app.payout.lane(n).is_ok() && fee.is_some(),"fee":fee.map(fmt),"decimals":if a=="USDT"{6}else{8}})
    }).collect()
}
fn route<'a>(app: &'a App, n: &str, a: &str) -> Result<(&'a Lane, i64)> {
    ensure(
        !app.sandbox && app.chains.enabled(n) && (n != "TRC20" || app.payout.tron.is_some()),
        "该网络的主网提币尚未配置",
    )?;
    Ok((app.payout.lane(n)?, app.payout.fee(n, a)?))
}
pub async fn cooldown(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    let outbound = auth::protection::outbound_until(c, uid).await?;
    let t:Option<i64>=sqlx::query_scalar("SELECT MAX(at_ms) FROM device_audit WHERE uid=? AND action IN ('device','recover','migrate','password')")
        .bind(uid).fetch_one(c).await?;
    Ok(t.map(|ms| ms.div_euclid(1000) + 86400)
        .filter(|t| *t > now())
        .unwrap_or(0)
        .max(outbound))
}
pub async fn eligible(c: &mut SqliteConnection, uid: &str, network: &str) -> Result<()> {
    let active: bool = sqlx::query_scalar("SELECT NOT(banned OR frozen) FROM users WHERE id=?")
        .bind(uid)
        .fetch_one(&mut *c)
        .await?;
    if !active {
        return Err(denied("账户资金受限，提币已暂停"));
    }
    ensure(
        cooldown(c, uid).await? == 0,
        "提币仍在安全保护期，请查看可再次提交的时间",
    )?;
    crate::outbound::unlocked(c, uid).await?;
    crate::native_deposits::network_available(c, network).await
}
pub(super) fn normalized_address(app: &App, network: &str, raw: &str) -> Result<String> {
    match network {
        "SOL" => Ok(crate::sol_wire::account(raw)?.to_string()),
        "BTC" => {
            Ok(crate::btc_wire::destination(raw, app.chains.native.btc_network())?.to_string())
        }
        "TRC20" => crate::chain::normalize(network, raw),
        "BSC" | "ERC20" => evm::address(raw),
        _ => Err(bad("不支持的提币网络")),
    }
}
pub async fn destination(
    c: &mut SqliteConnection,
    app: &App,
    n: &str,
    source: &str,
    to: &str,
) -> Result<()> {
    app.payout.lane(n)?;
    external_address(c, app, n, Some(source), to).await
}
pub(super) async fn external_address(
    c: &mut SqliteConnection,
    app: &App,
    n: &str,
    source: Option<&str>,
    to: &str,
) -> Result<()> {
    if n == "SOL" {
        return crate::sol_payout::external(c, &app.payout, source.unwrap_or(""), to).await;
    }
    if n == "BTC" {
        return crate::btc_payout::external(c, source.unwrap_or(""), to).await;
    }
    crate::tron_payout::check_external(c, &app.payout, n, source, to, &app.chains.tron_policy.token)
        .await
}
const RECORD: &str = "SELECT w.*,t.expiration_ms tron_expires,t.stop tron_stop,t.stage tron_stage,t.scan_height tron_height,t.burned_sun tron_fee,b.confirmations btc_depth,b.held btc_held,b.network_fee_sat btc_fee,b.observed_revision btc_seen,b.seen_height btc_seen_height,b.final_revision btc_final,s.nonce_account sol_nonce,s.final_revision sol_final,s.network_fee sol_fee,s.held sol_hold,s.note sol_note, j.revision book_revision,j.enabled book_enabled,j.lock_hours book_hours,j.entry book_entry,j.asset_scope book_asset,j.label book_label,j.listed_at book_listed,j.checked_at book_checked FROM withdrawals w LEFT JOIN withdrawal_book_receipts j ON j.wid=w.id LEFT JOIN tron_payout_intents t ON t.wid=w.id LEFT JOIN btc_payout_watch b ON b.wid=w.id LEFT JOIN sol_payouts s ON s.wid=w.id";
pub async fn get(c: &mut SqliteConnection, wid: &str) -> Result<SqliteRow> {
    ensure(wid.len() == 36, "提币编号无效")?;
    sqlx::query(&format!("{RECORD} WHERE w.id=?"))
        .bind(wid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| bad("提币记录不存在"))
}
pub fn describe(r: &SqliteRow) -> Value {
    let amount: i64 = r.get("amount");
    let fee: i64 = r.get("fee");
    let mut value = json!({"seq":r.get::<i64,_>("seq"),"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"network":r.get::<&str,_>("network"),"asset":r.get::<&str,_>("asset"),"address":r.get::<&str,_>("address"),"amount":fmt(amount),"fee":fmt(fee),"total":fmt(amount+fee),"state":r.get::<&str,_>("state"),"revision":r.get::<i64,_>("revision"),"reason":r.get::<&str,_>("reason"),"txHash":r.get::<&str,_>("tx_hash"),"block":r.get::<Option<i64>,_>("block_height"),"blockHash":r.get::<&str,_>("block_hash"),"networkFeeWei":r.get::<&str,_>("network_fee_wei"),"created":r.get::<i64,_>("created"),"updated":r.get::<i64,_>("updated")});
    if let Some(rev) = r.get::<Option<i64>, _>("book_revision") {
        value["addressAuthorization"] = json!({"revision":rev,"enabled":r.get::<bool,_>("book_enabled"),"lockHours":r.get::<i64,_>("book_hours"),"entry":r.get::<Option<String>,_>("book_entry"),"assetScope":r.get::<Option<String>,_>("book_asset"),"label":r.get::<Option<String>,_>("book_label"),"listedAt":r.get::<Option<i64>,_>("book_listed"),"checkedAt":r.get::<i64,_>("book_checked")});
    }
    if r.get::<&str, _>("network") == "TRC20" {
        value["expiresMs"] = json!(r.get::<Option<i64>, _>("tron_expires"));
        value["broadcastStopped"] = json!(r.get::<Option<bool>, _>("tron_stop").unwrap_or(false));
        value["tronStage"] = json!(r.get::<Option<String>, _>("tron_stage"));
        value["verifiedThrough"] = json!(r.get::<Option<i64>, _>("tron_height"));
        value["networkFee"] = json!(r.get::<Option<i64>, _>("tron_fee").map(|x| x.to_string()));
        value["networkFeeUnit"] = json!("SUN");
    } else if r.get::<&str, _>("network") == "SOL" {
        value["networkFee"] = json!(r.get::<Option<i64>, _>("sol_fee").map(|v| v.to_string()));
        value["networkFeeUnit"] = json!("lamports");
        value["finalRevision"] = json!(r.get::<Option<i64>, _>("sol_final"));
        value["chainHold"] = json!(r.get::<Option<bool>, _>("sol_hold").unwrap_or(false));
    } else if r.get::<&str, _>("network") == "BTC" {
        value["confirmations"] = json!(r.get::<Option<i64>, _>("btc_depth").unwrap_or(0));
        value["requiredConfirmations"] = json!(crate::native_nodes::BTC_CONFIRMATIONS);
        value["chainHold"] = json!(r.get::<Option<bool>, _>("btc_held").unwrap_or(false));
        value["seenHeight"] = json!(r.get::<Option<i64>, _>("btc_seen_height"));
        value["observedRevision"] = json!(r.get::<Option<i64>, _>("btc_seen"));
        value["finalRevision"] = json!(r.get::<Option<i64>, _>("btc_final"));
        value["networkFee"] = json!(r.get::<Option<i64>, _>("btc_fee").map(|v| v.to_string()));
        value["networkFeeUnit"] = json!("sat");
    } else {
        value["networkFee"] = value["networkFeeWei"].clone();
        value["networkFeeUnit"] = json!("wei");
    }
    value
}
#[derive(Deserialize, Default)]
pub struct Page {
    before: Option<i64>,
    state: Option<String>,
    reference: Option<String>,
}
async fn listing(app: App, h: HeaderMap, q: Page, staff: bool) -> Reply {
    let mut db = app.db.begin().await?;
    let u = auth::user(&mut db, &h).await?;
    let mut query = sqlx::QueryBuilder::new(RECORD);
    query.push(" WHERE ");
    if staff {
        u.admin()?;
        query.push("1=1");
    } else {
        query.push("w.uid=").push_bind(&u.id);
    }
    query
        .push(" AND state<>'verify' AND seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(s) = &q.state {
        ensure(
            [
                "review",
                "sign",
                "broadcast",
                "done",
                "refunded",
                "cancelled",
                "declined",
            ]
            .contains(&s.as_str()),
            "状态无效",
        )?;
        query.push(" AND state=").push_bind(s);
    }
    if let Some(reference) = q.reference.as_deref().filter(|r| !r.is_empty()) {
        let id = if reference.starts_with("0x") {
            let hash = crate::native_nodes::txid("BSC", reference)?;
            sqlx::query_scalar::<_, String>("SELECT wid FROM withdrawal_intents WHERE tx_hash=?")
                .bind(hash)
                .fetch_optional(&mut *db)
                .await?
                .unwrap_or_default()
        } else if reference.len() == 64 && reference.bytes().all(|x| x.is_ascii_hexdigit()) {
            let hash = hex::encode(crate::tron_wire::hash32(reference)?);
            sqlx::query_scalar::<_, String>("SELECT wid FROM tron_payout_intents WHERE txid=?1 UNION ALL SELECT wid FROM btc_payout_versions WHERE txid=?1 LIMIT 1")
                .bind(hash)
                .fetch_optional(&mut *db)
                .await?
                .unwrap_or_default()
        } else if (64..=88).contains(&reference.len()) {
            let signature = crate::native_nodes::txid("SOL", reference)?;
            sqlx::query_scalar::<_, String>("SELECT wid FROM sol_payout_versions WHERE signature=?")
                .bind(signature)
                .fetch_optional(&mut *db)
                .await?
                .unwrap_or_default()
        } else {
            uuid::Uuid::parse_str(reference)
                .map_err(|_| bad("请输入完整的提币编号或交易哈希"))?
                .to_string()
        };
        query.push(" AND id=").push_bind(id);
    }
    let mut rows = query
        .push(" ORDER BY seq DESC LIMIT 31")
        .build()
        .fetch_all(&mut *db)
        .await?;
    let more = rows.len() > 30;
    rows.truncate(30);
    let next = if more {
        rows.last().map(|r| r.get::<i64, _>("seq"))
    } else {
        None
    };
    let mut out = json!({"owner":u.id,"options":options(&app),"cooldownUntil":cooldown(&mut db,&u.id).await?,"environment":app.environment(),"items":rows.iter().map(describe).collect::<Vec<_>>(),"next":next,"serverNow":now()});
    if !staff {
        out["addressPolicy"] = json!(crate::withdrawal_book::policy(&mut db, &u.id).await?);
    }
    Ok(Json(out))
}
pub async fn history(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    listing(app, h, q, false).await
}
pub async fn staff(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    listing(app, h, q, true).await
}

fn signed_code(r: &SqliteRow, session: &str, id: &str, code: &str) -> String {
    json!([
        "withdrawal-code-v1",
        r.get::<&str, _>("id"),
        r.get::<&str, _>("uid"),
        r.get::<&str, _>("network"),
        r.get::<&str, _>("source"),
        r.get::<&str, _>("asset"),
        r.get::<&str, _>("address"),
        r.get::<i64, _>("amount"),
        r.get::<i64, _>("fee"),
        session,
        id,
        code
    ])
    .to_string()
}
fn challenge_output(r: &SqliteRow, cid: &str, t: i64, factor: bool) -> Json<Value> {
    Json(
        json!({"item":describe(r),"challenge":cid,"expires":t+600,"resendAt":t+45,"serverNow":now(),"authenticatorRequired":factor}),
    )
}
pub async fn challenge(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let key = api::command_nonce(&h)?;
    let n = text(&v, "network", 8)?;
    let asset = text(&v, "asset", 8)?;
    let (lane, fee) = route(&app, n, asset)?;
    let to = normalized_address(&app, n, text(&v, "address", 90)?)?;
    let amount = number(&v, "amount")?;
    if n == "BTC" {
        let a = crate::btc_wire::destination(&to, app.chains.native.btc_network())?;
        ensure(
            asset == "BTC" && amount >= a.script_pubkey().minimal_non_dust().to_sat() as i64,
            "BTC 到账数量低于该地址的粉尘门槛",
        )?;
    } else if n == "TRC20" {
        ensure(
            asset == "USDT" && amount % 100 == 0,
            "TRON USDT 最多支持六位小数",
        )?
    } else {
        if n == "SOL" {
            ensure(asset == "SOL", "Solana 提币资产须为 SOL")?;
        } else {
            evm::validate_asset(n, asset, amount)?;
        }
    }
    ensure(
        fee_value(text(&v, "fee", 32)?)? == fee,
        "手续费已变化，请重新确认",
    )?;
    let total = amount.checked_add(fee).ok_or_else(|| bad("提币金额超限"))?;
    if n == "SOL" {
        crate::sol_payout::check_request(&app, &h, key, &lane.address, &to, amount).await?;
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    eligible(&mut tx, &u.id, n).await?;
    destination(&mut tx, &app, n, &lane.address, &to).await?;
    let wid:String=sqlx::query_scalar("INSERT INTO withdrawals(id,uid,request_key,network,asset,address,amount,fee,source,state,created,updated) VALUES(?,?,?,?,?,?,?,?,?,'verify',?,?) ON CONFLICT(uid,request_key) DO UPDATE SET request_key=excluded.request_key RETURNING id")
        .bind(id()).bind(&u.id).bind(key).bind(n).bind(asset).bind(&to).bind(amount).bind(fee).bind(&lane.address).bind(now()).bind(now()).fetch_one(&mut *tx).await?;
    let r = get(&mut tx, &wid).await?;
    ensure(
        r.get::<&str, _>("network") == n
            && r.get::<&str, _>("asset") == asset
            && r.get::<&str, _>("address") == to
            && r.get::<i64, _>("amount") == amount
            && r.get::<i64, _>("fee") == fee
            && r.get::<&str, _>("source") == lane.address,
        "操作编号已用于另一笔提币",
    )?;
    if r.get::<&str, _>("state") != "verify" {
        return Ok(Json(json!({"item":describe(&r)})));
    }
    crate::withdrawal_book::allowed(&mut tx, &u.id, n, asset, &to).await?;
    ensure(
        balance(&mut tx, &u.id, "funding", asset).await?.0 >= total,
        "资金账户可用余额不足",
    )?;
    crate::outbound::allow(&mut tx, &u.id, asset, total).await?;
    let (email, session): (String, String) =
        sqlx::query_as("SELECT email,session_hash FROM account_devices WHERE uid=?")
            .bind(&u.id)
            .fetch_one(&mut *tx)
            .await?;
    if let Some(prior)=sqlx::query("SELECT id,issued,state,session_hash,attempts FROM withdrawal_codes WHERE uid=? AND issued>? ORDER BY issued DESC,rowid DESC LIMIT 1").bind(&u.id).bind(now()-45).fetch_optional(&mut *tx).await?{
        let cid=prior.get::<&str,_>("id");
        let same:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawal_codes WHERE id=? AND wid=?)").bind(cid).bind(&wid).fetch_one(&mut *tx).await?;
        if same && prior.get::<&str,_>("session_hash")==session && prior.get::<&str,_>("state")=="ready" && prior.get::<i64,_>("attempts")<5{return Ok(challenge_output(&r,cid,prior.get("issued"),factor))}
        return Err(Error(StatusCode::TOO_MANY_REQUESTS,"提币邮件发送过于频繁，请稍后重试".into()))
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM withdrawal_codes WHERE uid=? AND issued>?")
            .bind(&u.id)
            .bind(now() - 3600)
            .fetch_one(&mut *tx)
            .await?;
    if count >= 10 {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "本小时提币验证邮件已达上限".into(),
        ));
    }
    let t = now();
    let cid = id();
    let code = format!("{:08}", OsRng.gen_range(0..100_000_000u32));
    let mac = hmac::sign(
        &app.market_cursor_key,
        signed_code(&r, &session, &cid, &code).as_bytes(),
    );
    sqlx::query("INSERT INTO withdrawal_codes(id,wid,uid,session_hash,mac,issued,expires,state) VALUES(?,?,?,?,?,?,?,'sending')").bind(&cid).bind(&wid).bind(&u.id).bind(&session).bind(mac.as_ref()).bind(t).bind(t+600).execute(&mut *tx).await?;
    tx.commit().await?;
    let summary = format!(
        "提币编号 {}\r\n网络 {}\r\n收款地址 {}\r\n到账 {} {}\r\n手续费 {} {}\r\n总扣款 {} {}",
        wid,
        n,
        to,
        fmt(amount),
        asset,
        fmt(fee),
        asset,
        fmt(total),
        asset
    );
    let mail = app
        .mail
        .withdrawal(&app, &cid, &email, &summary, &code)
        .await;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let check = async {
        mail?;
        let current = auth::user(&mut tx, &h).await?;
        eligible(&mut tx, &current.id, n).await?;
        crate::outbound::allow(&mut tx, &current.id, asset, total).await?;
        crate::withdrawal_book::allowed(&mut tx, &current.id, n, asset, &to).await?;
        ensure(
            get(&mut tx, &wid).await?.get::<&str, _>("state") == "verify",
            "本次提币验证已结束",
        )
    }
    .await;
    if let Err(e) = check {
        sqlx::query("UPDATE withdrawal_codes SET state='failed' WHERE id=? AND state='sending'")
            .bind(&cid)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(e);
    }
    let changed=sqlx::query("UPDATE withdrawal_codes SET state='ready' WHERE id=? AND expires>? AND state='sending'
         AND NOT EXISTS(SELECT 1 FROM withdrawal_codes WHERE wid=? AND rowid>(SELECT rowid FROM withdrawal_codes WHERE id=?) AND state='ready')")
        .bind(&cid).bind(now()).bind(&wid).bind(&cid).execute(&mut *tx).await?.rows_affected();
    ensure(changed == 1, "请使用最近一次送达的提币验证码")?;
    sqlx::query("UPDATE withdrawal_codes SET state='replaced' WHERE wid=? AND id<>? AND state IN ('ready','sending') AND rowid<(SELECT rowid FROM withdrawal_codes WHERE id=?)")
        .bind(&wid).bind(&cid).bind(&cid).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(challenge_output(&r, &cid, t, factor))
}
pub async fn confirm(
    State(app): State<App>,
    Path(wid): Path<String>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = get(&mut tx, &wid).await?;
    ensure(r.get::<&str, _>("uid") == u.id, "提币记录不存在")?;
    if r.get::<&str, _>("state") != "verify" {
        return Ok(Json(describe(&r)));
    }
    let (n, asset) = (r.get::<&str, _>("network"), r.get::<&str, _>("asset"));
    let (lane, fee) = route(&app, n, asset)?;
    ensure(
        r.get::<&str, _>("source") == lane.address && r.get::<i64, _>("fee") == fee,
        "提币通道或费用已更新，请重新创建",
    )?;
    eligible(&mut tx, &u.id, n).await?;
    destination(&mut tx, &app, n, &lane.address, r.get("address")).await?;
    let permission =
        crate::withdrawal_book::allowed(&mut tx, &u.id, n, asset, r.get("address")).await?;
    crate::outbound::allow(&mut tx, &u.id, asset, r.get::<i64, _>("amount") + fee).await?;
    let cid = text(&v, "challenge", 36)?;
    let code = v["code"].as_str().unwrap_or("");
    let proof=sqlx::query("SELECT c.mac,c.session_hash,d.generation FROM withdrawal_codes c JOIN account_devices d ON d.uid=c.uid AND d.session_hash=c.session_hash WHERE c.wid=? AND c.id=? AND c.state='ready' AND c.expires>? AND c.attempts<5").bind(&wid).bind(cid).bind(now()).fetch_optional(&mut *tx).await?.ok_or_else(||bad("验证码无效或已过期"))?;
    if code.len() != 8
        || !code.bytes().all(|c| c.is_ascii_digit())
        || hmac::verify(
            &app.market_cursor_key,
            signed_code(&r, proof.get("session_hash"), cid, code).as_bytes(),
            proof.get("mac"),
        )
        .is_err()
    {
        sqlx::query("UPDATE withdrawal_codes SET attempts=attempts+1 WHERE id=?")
            .bind(cid)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(bad("验证码无效或已过期"));
    }
    if let Some(e) = auth::authenticator::check(
        &mut tx,
        &app,
        &u.id,
        v["authenticatorCode"].as_str().unwrap_or(""),
    )
    .await?
    {
        tx.commit().await?;
        return Err(e);
    }
    let total = r.get::<i64, _>("amount") + fee;
    change(
        &mut tx,
        &u.id,
        "funding",
        asset,
        (-total, 0),
        &wid,
        "链上提币申请",
    )
    .await?;
    change(
        &mut tx,
        &u.id,
        "withdrawal",
        asset,
        (0, total),
        &wid,
        "提币待核销",
    )
    .await?;
    sqlx::query("UPDATE withdrawal_codes SET state='used' WHERE id=?")
        .bind(cid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE withdrawals SET state='review',updated=? WHERE id=?")
        .bind(now())
        .bind(&wid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO withdrawal_email_receipts(wid,challenge,device_generation,verified_at) VALUES(?,?,?,?)")
        .bind(&wid).bind(cid).bind(proof.get::<i64,_>("generation")).bind(now()).execute(&mut *tx).await?;
    audit(
        &mut tx,
        &u.id,
        "withdraw_requested",
        &wid,
        "邮箱验证码已核对，资金转入提币冻结",
    )
    .await?;
    permission.record(&mut tx, &u.id, &wid).await?;
    let out = describe(&get(&mut tx, &wid).await?);
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn refund(c: &mut SqliteConnection, r: &SqliteRow) -> Result<()> {
    let (uid, asset, wid) = (
        r.get::<&str, _>("uid"),
        r.get::<&str, _>("asset"),
        r.get::<&str, _>("id"),
    );
    let total = r.get::<i64, _>("amount") + r.get::<i64, _>("fee");
    change(
        c,
        uid,
        "withdrawal",
        asset,
        (0, -total),
        wid,
        "解除提币占用",
    )
    .await?;
    change(
        c,
        uid,
        "funding",
        asset,
        (total, 0),
        wid,
        "提币退回资金账户",
    )
    .await
}
pub async fn decision(
    State(app): State<App>,
    Path(wid): Path<String>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    let cmd = choice(&v, "action", &["cancel", "decline"])?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = get(&mut tx, &wid).await?;
    let (target, note) = if cmd == "decline" {
        u.admin()?;
        ("declined", text(&v, "reason", 240)?)
    } else {
        ensure(r.get::<&str, _>("uid") == u.id, "提币记录不存在")?;
        ("cancelled", "用户撤销申请")
    };
    let state = r.get::<&str, _>("state");
    if state == target {
        return Ok(Json(describe(&r)));
    }
    ensure(
        state == "review",
        "已出具签名指令，请在提币审核中按网络规则处理",
    )?;
    refund(&mut tx, &r).await?;
    sqlx::query("UPDATE withdrawals SET state=?,reason=?,updated=? WHERE id=?")
        .bind(target)
        .bind(note)
        .bind(now())
        .bind(&wid)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &u.id, target, &wid, note).await?;
    let out = describe(&get(&mut tx, &wid).await?);
    tx.commit().await?;
    Ok(Json(out))
}

pub async fn detail(State(app): State<App>, Path(wid): Path<String>, h: HeaderMap) -> Reply {
    let mut db = app.db.begin().await?;
    let u = auth::user(&mut db, &h).await?;
    let r = get(&mut db, &wid).await?;
    let staff = u.admin().is_ok();
    if r.get::<&str, _>("uid") != u.id && !staff {
        return Err(denied("无权查看此笔提币"));
    }
    if r.get::<&str, _>("network") == "SOL" {
        return Ok(Json(
            json!({"item":describe(&r),"attempts":crate::sol_payout::attempts(&mut db,&wid,staff).await?,"rechecks":crate::sol_payout::rechecks(&mut db,&wid).await?}),
        ));
    }
    if r.get::<&str, _>("network") == "BTC" {
        return Ok(Json(
            json!({"item":describe(&r),"attempts":crate::btc_payout::attempts(&mut db,&wid,staff).await?}),
        ));
    }
    if r.get::<&str, _>("network") == "TRC20" {
        let mut attempts = vec![];
        if r.get::<i64, _>("revision") > 0 {
            let t = crate::tron_payout::intent_row(&mut db, &wid).await?;
            let mut a = json!({"revision":1,"action":"pay","txHash":t.get::<&str,_>("txid"),"sentAt":t.get::<i64,_>("last_send")});
            if staff {
                a["nodeNote"] = json!(t.get::<&str, _>("note"));
                a["feeLimitSun"] = json!(t.get::<i64, _>("fee_limit_sun"));
            }
            attempts.push(a);
        }
        return Ok(Json(json!({"item":describe(&r),"attempts":attempts})));
    }
    let rows=sqlx::query("SELECT revision,action,gas_price,gas_limit,tx_hash,last_send,note FROM withdrawal_intents WHERE wid=? ORDER BY revision DESC")
        .bind(&wid).fetch_all(&mut *db).await?;
    let attempts=rows.iter().map(|x|{let mut a=json!({"revision":x.get::<i64,_>("revision"),"action":x.get::<&str,_>("action"),"txHash":x.get::<Option<String>,_>("tx_hash"),"sentAt":x.get::<i64,_>("last_send")});
        if staff{a["nodeNote"]=json!(x.get::<&str,_>("note"));a["gasPriceWei"]=json!(x.get::<i64,_>("gas_price").to_string());a["gasLimit"]=json!(x.get::<i64,_>("gas_limit"));}a}).collect::<Vec<_>>();
    Ok(Json(json!({"item":describe(&r),"attempts":attempts})))
}

pub async fn prune(app: &App) -> Result<()> {
    let cutoff = now() - 86400;
    let stale:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawal_codes WHERE expires<?) OR EXISTS(SELECT 1 FROM withdrawals WHERE state='verify' AND created<?)")
        .bind(cutoff).bind(cutoff).fetch_one(&app.db).await?;
    if stale {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM withdrawal_codes WHERE id IN (SELECT id FROM withdrawal_codes WHERE expires<? ORDER BY expires LIMIT 256)").bind(cutoff).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM withdrawals WHERE id IN (SELECT w.id FROM withdrawals w WHERE w.state='verify' AND w.created<? AND NOT EXISTS(SELECT 1 FROM withdrawal_codes c WHERE c.wid=w.id) ORDER BY w.created LIMIT 256)").bind(cutoff).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}
