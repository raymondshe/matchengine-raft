use crate::{
    auth,
    core::*,
    payout_evm,
    tron_wire::{self as wire, Intent, WireTx},
    withdrawals::{self as book, Reply},
};
use axum::{Json, http::HeaderMap};
use prost::Message;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub fn aliases(network: &str, s: &str) -> Result<(String, String)> {
    let tron = if network == "TRC20" {
        wire::address(s)?
    } else {
        let e = payout_evm::address(s)?;
        let mut b = vec![0x41];
        b.extend(hex::decode(&e[2..]).map_err(|_| bad("地址无效"))?);
        b
    };
    let evm = format!("0x{}", hex::encode(&tron[1..]));
    let mut b = tron.clone();
    b.extend_from_slice(&wire::hash(&wire::hash(&tron))[..4]);
    Ok((evm, bs58::encode(b).into_string()))
}
pub async fn check_import(
    c: &mut SqliteConnection,
    cfg: &book::Config,
    n: &str,
    a: &str,
) -> Result<()> {
    let (evm, tron) = aliases(n, a)?;
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawals WHERE network IN ('ERC20','BSC','TRC20') AND address IN (?,?) AND state NOT IN ('verify','cancelled','declined')) OR EXISTS(SELECT 1 FROM withdrawals WHERE network IN ('ERC20','BSC','TRC20') AND source IN (?,?) AND revision>0)")
        .bind(&evm).bind(&tron).bind(&evm).bind(&tron).fetch_one(c).await?;
    ensure(
        !used && !cfg.is_source(&evm) && !cfg.is_source(&tron),
        "出款钱包或已登记的外部收款地址不能加入充值池",
    )
}
pub async fn check_external(
    c: &mut SqliteConnection,
    cfg: &book::Config,
    n: &str,
    source: Option<&str>,
    to: &str,
    token: &str,
) -> Result<()> {
    let (te, tt) = aliases(n, to)?;
    let source_aliases = source.map(|s| aliases(n, s)).transpose()?;
    let se = source_aliases.as_ref().map(|v| v.0.as_str());
    let st = source_aliases.as_ref().map(|v| v.1.as_str());
    let managed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM addresses WHERE network IN ('ERC20','BSC','TRC20') AND address IN (?,?,?,?)) OR EXISTS(SELECT 1 FROM withdrawals WHERE network IN ('ERC20','BSC','TRC20') AND source IN (?,?))")
        .bind(&te).bind(&tt).bind(se).bind(st).bind(&te).bind(&tt).fetch_one(c).await?;
    ensure(
        !managed
            && Some(te.as_str()) != se
            && te != payout_evm::TOKEN
            && tt != token
            && !cfg.is_source(&te)
            && !cfg.is_source(&tt),
        "请使用外部收款地址，出款钱包须与充值地址池分开",
    )
}
pub async fn http(app: &App, method: &str, body: Value) -> Result<Value> {
    let url = &app.chains.tron;
    let mut req = app
        .upstream(url)
        .post(format!("{url}/wallet/{method}"))
        .json(&body);
    if !app.chains.key.is_empty() {
        req = req.header("TRON-PRO-API-KEY", &app.chains.key);
    }
    req.send()
        .await
        .map_err(|_| unavailable("TRON 广播节点连接失败"))?
        .error_for_status()
        .map_err(|_| unavailable("TRON 广播节点暂不可用"))?
        .json()
        .await
        .map_err(|_| unavailable("TRON 广播节点响应无效"))
}
pub async fn broadcast_identity(app: &App) -> Result<()> {
    let g = http(app, "getblockbynum", json!({"num":0})).await?;
    ensure(
        g["blockID"] == app.chains.tron_policy.genesis,
        "TRON 广播节点创世区块与签名网络不符",
    )
}
pub fn terms(w: &SqliteRow, t: &SqliteRow) -> Intent {
    Intent {
        withdrawal: w.get("id"),
        revision: 1,
        action: "pay".into(),
        network: w.get("network"),
        asset: w.get("asset"),
        source: w.get("source"),
        address: w.get("address"),
        amount: fmt(w.get("amount")),
        fee: fmt(w.get("fee")),
        genesis: t.get("genesis"),
        token: t.get("token"),
        ref_height: t.get("ref_height"),
        ref_block: t.get("ref_block"),
        timestamp_ms: t.get("timestamp_ms"),
        expires_ms: t.get("expiration_ms"),
        fee_limit_sun: t.get("fee_limit_sun"),
    }
}
pub async fn intent_row(c: &mut SqliteConnection, wid: &str) -> Result<SqliteRow> {
    sqlx::query("SELECT * FROM tron_payout_intents WHERE wid=?")
        .bind(wid)
        .fetch_one(c)
        .await
        .map_err(Into::into)
}
pub async fn package(app: &App, c: &mut SqliteConnection, w: &SqliteRow) -> Reply {
    let t = intent_row(c, w.get("id")).await?;
    let i = terms(w, &t);
    ensure(i.txid()? == t.get::<&str, _>("txid"), "TRON 指令摘要不符")?;
    Ok(Json(payout_evm::approved_value(app, i.package()?)?))
}
pub async fn prepare(
    app: &App,
    h: &HeaderMap,
    wid: &str,
    cmd: &str,
    prior: i64,
    v: &Value,
) -> Reply {
    if cmd == "void" {
        return stop(app, h, wid, prior, text(v, "reason", 240)?).await;
    }
    ensure(
        cmd == "approve" && prior == 0,
        "TRON 指令已确定，请使用原签名或停止广播并等待固化核验",
    )?;
    let mut db = app.db.acquire().await?;
    let admin = auth::user(&mut db, h).await?;
    admin.admin()?;
    let w = book::get(&mut db, wid).await?;
    ensure(
        w.get::<&str, _>("state") == "review" && w.get::<&str, _>("uid") != admin.id,
        "本单当前不可审核",
    )?;
    crate::payout_worker::payment_allowed(app, &mut db, &w).await?;
    drop(db);
    let node = app
        .payout
        .tron
        .as_ref()
        .ok_or_else(|| unavailable("尚未配置 TRON 固化 gRPC 节点"))?;
    let policy = &app.chains.tron_policy;
    node.identity(policy).await?;
    broadcast_identity(app).await?;
    let head = node.head().await?;
    let clock = now_ms();
    ensure(
        head.height > 0 && head.time >= clock - 300000 && head.time <= clock + 30000,
        "TRON 固化区块时间滞后或与本机时钟不符",
    )?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let admin = auth::user(&mut tx, h).await?;
    admin.admin()?;
    let w = book::get(&mut tx, wid).await?;
    ensure(
        w.get::<&str, _>("state") == "review"
            && w.get::<i64, _>("revision") == 0
            && w.get::<&str, _>("uid") != admin.id,
        "本单已处理或无权审核本人出款",
    )?;
    crate::payout_worker::payment_allowed(app, &mut tx, &w).await?;
    let lane = app.payout.lane("TRC20")?;
    let last: Option<i64> =
        sqlx::query_scalar("SELECT MAX(timestamp_ms) FROM tron_payout_intents WHERE source=?")
            .bind(&lane.address)
            .fetch_one(&mut *tx)
            .await?;
    let stamp = clock.max(head.time).max(
        last.unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| bad("出款时间超限"))?,
    );
    ensure(
        stamp <= now_ms() + 30000,
        "同一出款钱包时间窗口已满，请稍后重试",
    )?;
    let i = Intent {
        withdrawal: wid.into(),
        revision: 1,
        action: "pay".into(),
        network: "TRC20".into(),
        asset: "USDT".into(),
        source: lane.address.clone(),
        address: w.get("address"),
        amount: fmt(w.get("amount")),
        fee: fmt(w.get("fee")),
        genesis: policy.genesis.clone(),
        token: policy.token.clone(),
        ref_height: head.height,
        ref_block: head.id.clone(),
        timestamp_ms: stamp,
        expires_ms: stamp + app.payout.tron_ttl * 1000,
        fee_limit_sun: lane.cap,
    };
    let txid = i.txid()?;
    sqlx::query("INSERT INTO tron_payout_intents(wid,genesis,token,source,ref_height,ref_block,ref_ms,timestamp_ms,expiration_ms,fee_limit_sun,txid,stage,scan_height,scan_hash,scan_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,'scan',?,?,?)")
        .bind(wid).bind(&i.genesis).bind(&i.token).bind(&i.source).bind(head.height).bind(&head.id).bind(head.time).bind(stamp).bind(i.expires_ms).bind(i.fee_limit_sun).bind(&txid).bind(head.height).bind(&head.id).bind(head.time).execute(&mut *tx).await?;
    // The TRON worker watches the known txID from issuance, including transactions signed elsewhere.
    sqlx::query("UPDATE withdrawals SET state='sign',revision=1,tx_hash=?,updated=? WHERE id=?")
        .bind(&txid)
        .bind(now())
        .bind(wid)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        &admin.id,
        "withdraw_approve",
        wid,
        "已绑定 TRON 引用区块、唯一交易 ID 和到期时间",
    )
    .await?;
    tx.commit().await?;
    Ok(Json(payout_evm::approved_value(app, i.package()?)?))
}
async fn stop(app: &App, h: &HeaderMap, wid: &str, prior: i64, reason: &str) -> Reply {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let admin = auth::user(&mut tx, h).await?;
    admin.admin()?;
    let w = book::get(&mut tx, wid).await?;
    ensure(
        w.get::<&str, _>("uid") != admin.id
            && prior == 1
            && matches!(w.get::<&str, _>("state"), "sign" | "broadcast"),
        "本单当前不可停止广播",
    )?;
    let changed = sqlx::query("UPDATE tron_payout_intents SET stop=1 WHERE wid=? AND stop=0")
        .bind(wid)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if changed > 0 {
        sqlx::query("UPDATE withdrawals SET reason=?,updated=? WHERE id=?")
            .bind(reason)
            .bind(now())
            .bind(wid)
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, &admin.id, "withdraw_stop_broadcast", wid, reason).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"stopped":true})))
}
pub async fn attach(
    app: &App,
    c: &mut SqliteConnection,
    w: &SqliteRow,
    admin: &User,
    v: &Value,
) -> Result<Value> {
    ensure(
        v["revision"] == 1 && admin.id != w.get::<&str, _>("uid"),
        "提币版本或审核人无效",
    )?;
    let wid = w.get::<&str, _>("id");
    let t = intent_row(c, wid).await?;
    let i = terms(w, &t);
    let signed = i.signed_bytes(text(v, "raw", 4096)?)?;
    ensure(i.txid()? == t.get::<&str, _>("txid"), "TRON 出款凭据不一致")?;
    let stored = t.get::<Vec<u8>, _>("signed");
    if stored == signed {
        return Ok(book::describe(w));
    }
    ensure(
        stored.is_empty()
            && t.get::<&str, _>("stage") == "scan"
            && !t.get::<bool, _>("stop")
            && i.expires_ms > now_ms(),
        "本单已签名、已停止广播或已到期",
    )?;
    crate::payout_worker::payment_allowed(app, c, w).await?;
    ensure(
        app.payout.lane("TRC20")?.cap >= i.fee_limit_sun,
        "指令超过当前能量费上限",
    )?;
    sqlx::query("UPDATE tron_payout_intents SET signed=? WHERE wid=?")
        .bind(signed)
        .bind(wid)
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE withdrawals SET state='broadcast',updated=? WHERE id=?")
        .bind(now())
        .bind(wid)
        .execute(&mut *c)
        .await?;
    audit(c, &admin.id, "withdraw_signed", wid, t.get("txid")).await?;
    Ok(book::describe(&book::get(c, wid).await?))
}
pub fn onchain(raw: &[u8]) -> Result<WireTx> {
    WireTx::decode(raw).map_err(|_| unavailable("TRON 固化交易无法解码"))
}

pub async fn sign_offline(package: &Value, keystore: &str) -> Result<()> {
    let i: Intent =
        serde_json::from_value(package["intent"].clone()).map_err(|_| bad("TRON 签名条款无效"))?;
    ensure(
        i.package()? == *package && now_ms() < i.expires_ms,
        "TRON 审批包已到期或显示条款与原文不同",
    )?;
    let path = keystore.to_owned();
    let key = tokio::task::spawn_blocking(move || decrypt_keystore(&path))
        .await
        .map_err(|_| bad("离线签名机读取密钥失败"))??;
    ensure(now_ms() < i.expires_ms, "TRON 指令已到期")?;
    let mut sk = secp256k1::SecretKey::from_slice(&key)
        .map_err(|_| bad("密钥库未包含有效 secp256k1 私钥"))?;
    let signed = i.sign(&sk);
    sk.non_secure_erase();
    let raw = signed?;
    println!(
        "{}",
        json!({"withdrawal":i.withdrawal,"revision":i.revision,"txHash":i.txid()?,"raw":hex::encode(raw)})
    );
    Ok(())
}
fn read_bounded(path: &std::path::Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let f = std::fs::File::open(path).map_err(|_| bad("无法打开离线密钥库或口令文件"))?;
    ensure(
        f.metadata().is_ok_and(|m| m.is_file()),
        "请选择本地普通文件",
    )?;
    f.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| bad("无法读取离线文件"))?;
    ensure(bytes.len() as u64 <= limit, "离线文件过大")?;
    Ok(bytes)
}
fn decrypt_keystore(path: &str) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    use aes::cipher::{KeyIvInit, StreamCipher};
    use subtle::ConstantTimeEq;
    use zeroize::Zeroizing;
    let data = read_bounded(std::path::Path::new(path), 65536)?;
    let doc: Value =
        serde_json::from_slice(&data).map_err(|_| bad("需要 Web3 Secret Storage V3 加密密钥库"))?;
    let c = doc
        .get("crypto")
        .or_else(|| doc.get("Crypto"))
        .ok_or_else(|| bad("缺少加密密钥库字段"))?;
    ensure(
        doc["version"] == 3 && c["cipher"] == "aes-128-ctr",
        "需要 AES-128-CTR 的 V3 加密密钥库",
    )?;
    let bytes =
        |v: &Value| hex::decode(v.as_str().unwrap_or("")).map_err(|_| bad("密钥库字段编码无效"));
    let mut secret = Zeroizing::new(bytes(&c["ciphertext"])?);
    let iv = bytes(&c["cipherparams"]["iv"])?;
    let mac = bytes(&c["mac"])?;
    let k = &c["kdfparams"];
    let salt = bytes(&k["salt"])?;
    ensure(
        secret.len() == 32
            && iv.len() == 16
            && mac.len() == 32
            && k["dklen"] == 32
            && (8..=128).contains(&salt.len()),
        "密钥库字段长度无效",
    )?;
    let password = if let Some(p) = std::env::var_os("EXCHANGE_SIGNER_PASSWORD_FILE") {
        let path = std::path::Path::new(&p);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure(
                std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 == 0),
                "请将离线口令文件权限设为 0600",
            )?;
        }
        let mut p = Zeroizing::new(read_bounded(path, 4096)?);
        while matches!(p.last(), Some(b'\r' | b'\n')) {
            p.pop();
        }
        p
    } else {
        Zeroizing::new(
            rpassword::prompt_password("TRON 离线密钥库口令 ")
                .map_err(|_| bad("无法读取签名机口令"))?
                .into_bytes(),
        )
    };
    let mut derived = Zeroizing::new([0u8; 32]);
    match c["kdf"].as_str() {
        Some("scrypt") => {
            let n = k["n"].as_u64().unwrap_or(0);
            let r = k["r"].as_u64().unwrap_or(0);
            let p = k["p"].as_u64().unwrap_or(0);
            ensure(
                n.is_power_of_two()
                    && (2..=1048576).contains(&n)
                    && (1..=32).contains(&r)
                    && (1..=32).contains(&p)
                    && n * r <= 4_194_304
                    && n * r * p <= 33_554_432,
                "密钥库 scrypt 参数超出支持范围",
            )?;
            let params = scrypt::Params::new(n.ilog2() as u8, r as u32, p as u32)
                .map_err(|_| bad("scrypt 参数无效"))?;
            scrypt::scrypt(&password, &salt, &params, &mut *derived)
                .map_err(|_| bad("密钥推导失败"))?;
        }
        Some("pbkdf2") => {
            let count = k["c"]
                .as_u64()
                .filter(|n| (1..=10_000_000).contains(n))
                .ok_or_else(|| bad("PBKDF2 迭代次数无效"))?;
            ensure(k["prf"] == "hmac-sha256", "密钥库 PBKDF2 算法不受支持")?;
            ring::pbkdf2::derive(
                ring::pbkdf2::PBKDF2_HMAC_SHA256,
                std::num::NonZeroU32::new(count as u32).unwrap(),
                &salt,
                &password,
                &mut *derived,
            )
        }
        _ => return Err(bad("密钥库 KDF 不受支持")),
    }
    let mut auth = Zeroizing::new(Vec::with_capacity(48));
    auth.extend_from_slice(&derived[16..]);
    auth.extend_from_slice(&secret);
    ensure(
        bool::from(payout_evm::keccak(&auth).ct_eq(mac.as_slice())),
        "密钥库口令或完整性校验失败",
    )?;
    ctr::Ctr128BE::<aes::Aes128>::new_from_slices(&derived[..16], &iv)
        .map_err(|_| bad("密钥库 IV 无效"))?
        .apply_keystream(&mut secret);
    Ok(secret)
}
