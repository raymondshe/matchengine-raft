use crate::{chain, core::*};
use rlp::{Rlp, RlpStream};
use secp256k1::{
    Message, Secp256k1,
    ecdsa::{RecoverableSignature, RecoveryId},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tiny_keccak::{Hasher, Keccak};

pub const TOKEN: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
pub const MAX_GAS: u64 = 250_000;
pub fn keccak(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    let mut hash = Keccak::v256();
    hash.update(data);
    hash.finalize(&mut out);
    out
}
pub fn address(s: &str) -> Result<String> {
    let lower = chain::normalize("ERC20", s)?;
    let body = &s[2..];
    if body.bytes().any(|c| c.is_ascii_lowercase()) && body.bytes().any(|c| c.is_ascii_uppercase())
    {
        let hash = hex::encode(keccak(&lower.as_bytes()[2..])).into_bytes();
        ensure(
            body.bytes().enumerate().all(|(i, c)| {
                !c.is_ascii_alphabetic() || c.is_ascii_uppercase() == (hash[i] >= b'8')
            }),
            "EVM 地址大小写校验失败",
        )?;
    }
    Ok(lower)
}
pub fn chain_id(network: &str) -> Result<u64> {
    match network {
        "ERC20" => Ok(1),
        "BSC" => Ok(56),
        _ => Err(bad("尚未开放此网络的提币")),
    }
}
pub fn validate_asset(network: &str, asset: &str, amount: i64) -> Result<()> {
    ensure(
        matches!((network, asset), ("ERC20", "ETH" | "USDT") | ("BSC", "BNB")),
        "该币种与提币网络不匹配",
    )?;
    ensure(
        amount > 0 && (asset != "USDT" || amount % 100 == 0),
        "USDT 链上数量最多六位小数",
    )
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Intent {
    pub withdrawal: String,
    pub revision: i64,
    pub action: String,
    pub network: String,
    pub asset: String,
    pub source: String,
    pub address: String,
    pub amount: String,
    pub fee: String,
    pub nonce: i64,
    pub gas_limit: i64,
    pub gas_price_wei: String,
}
impl Intent {
    fn call(&self) -> Result<(String, u128, Vec<u8>)> {
        let recipient = address(&self.address)?;
        let source = address(&self.source)?;
        let amount = fixed(&self.amount)?;
        validate_asset(&self.network, &self.asset, amount)?;
        ensure(
            recipient != source
                && recipient != TOKEN
                && matches!(self.action.as_str(), "pay" | "void"),
            "提币指令无效",
        )?;
        if self.action == "void" {
            return Ok((source, 0, vec![]));
        }
        if self.asset == "USDT" {
            let data = format!("a9059cbb{:0>64}{:064x}", &recipient[2..], amount / 100);
            Ok((
                TOKEN.to_owned(),
                0,
                hex::decode(data).map_err(|_| bad("代币调用编码无效"))?,
            ))
        } else {
            Ok((recipient, amount as u128 * 10_000_000_000, vec![]))
        }
    }
    fn gas_price(&self) -> Result<u64> {
        let price = self
            .gas_price_wei
            .parse::<u64>()
            .map_err(|_| bad("Gas 价格无效"))?;
        ensure(
            price > 0 && self.nonce >= 0 && (21000..=MAX_GAS).contains(&(self.gas_limit as u64)),
            "Gas 或交易序号无效",
        )?;
        Ok(price)
    }
    pub fn transaction(&self) -> Result<Value> {
        let (to, value, data) = self.call()?;
        Ok(
            json!({"from":address(&self.source)?,"to":to,"nonce":format!("0x{:x}",self.nonce),"gas":format!("0x{:x}",self.gas_limit),
          "gasPrice":format!("0x{:x}",self.gas_price()?),"value":format!("0x{value:x}"),"data":format!("0x{}",hex::encode(data)),"chainId":format!("0x{:x}",chain_id(&self.network)?)}),
        )
    }
    fn envelope(&self, sig: Option<(u64, &[u8], &[u8])>) -> Result<Vec<u8>> {
        let mut e = RlpStream::new_list(9);
        let (to, value, data) = self.call()?;
        e.append(&(self.nonce as u64));
        e.append(&self.gas_price()?);
        e.append(&(self.gas_limit as u64));
        e.append(&hex::decode(&to[2..]).map_err(|_| bad("收款地址无效"))?);
        e.append(&value);
        e.append(&data);
        if let Some((v, r, s)) = sig {
            e.append(&v);
            e.append(&r);
            e.append(&s);
        } else {
            e.append(&chain_id(&self.network)?);
            e.append_empty_data();
            e.append_empty_data();
        }
        Ok(e.out().to_vec())
    }
    pub fn digest(&self) -> Result<String> {
        Ok(format!("0x{}", hex::encode(keccak(&self.envelope(None)?))))
    }
    pub fn package(&self) -> Result<Value> {
        Ok(json!({"intent":self,"signingHash":self.digest()?,"transaction":self.transaction()?}))
    }
    pub fn signed(&self, raw: &str) -> Result<String> {
        ensure(
            raw.starts_with("0x") && raw.len() <= 2048,
            "请输入完整的 EIP-155 已签名交易",
        )?;
        let bytes = hex::decode(&raw[2..]).map_err(|_| bad("已签名交易不是十六进制"))?;
        let list = Rlp::new(&bytes);
        ensure(
            list.item_count().ok() == Some(9),
            "需要九字段的 EIP-155 签名交易",
        )?;
        let v: u64 = list.val_at(6).map_err(|_| bad("签名网络无效"))?;
        let base = chain_id(&self.network)? * 2 + 35;
        ensure(v == base || v == base + 1, "签名网络与提币网络不同")?;
        let part = |i| -> Result<Vec<u8>> {
            let v: Vec<u8> = list.val_at(i).map_err(|_| bad("签名标量无效"))?;
            ensure(
                !v.is_empty() && v.len() <= 32 && v[0] != 0,
                "签名标量编码无效",
            )?;
            Ok(v)
        };
        let (r, s) = (part(7)?, part(8)?);
        ensure(
            self.envelope(Some((v, &r, &s)))? == bytes,
            "签名交易的金额、地址、序号或费用与审核指令不同",
        )?;
        let mut compact = [0; 64];
        compact[32 - r.len()..32].copy_from_slice(&r);
        compact[64 - s.len()..].copy_from_slice(&s);
        let sig = RecoverableSignature::from_compact(
            &compact,
            RecoveryId::from_i32((v - base) as i32).map_err(|_| bad("签名无效"))?,
        )
        .map_err(|_| bad("签名无效"))?;
        let standard = sig.to_standard();
        let mut normalized = standard;
        normalized.normalize_s();
        ensure(standard == normalized, "签名不符合 low-s 规范")?;
        let message = Message::from_digest(keccak(&self.envelope(None)?));
        let key = Secp256k1::verification_only()
            .recover_ecdsa(&message, &sig)
            .map_err(|_| bad("无法恢复签名公钥"))?;
        let hash = keccak(&key.serialize_uncompressed()[1..]);
        ensure(
            format!("0x{}", hex::encode(&hash[12..])) == self.source,
            "签名不属于本单托管出款地址",
        )?;
        Ok(format!("0x{}", hex::encode(keccak(&bytes))))
    }
}
// Approval verification precedes any call to the signing device.
pub async fn sign_cli(args: Vec<String>) -> Result<()> {
    use std::io::Read;
    ensure(
        args.len() == 3,
        "用法 sign-withdrawal 已审核指令.json 本地签名端 固定审批公钥文件",
    )?;
    let file = std::fs::File::open(&args[0]).map_err(|_| bad("无法读取签名指令"))?;
    let mut input = Vec::new();
    file.take((crate::btc_wire::MAX_PACKAGE + 1) as u64)
        .read_to_end(&mut input)
        .map_err(|_| bad("读取签名指令失败"))?;
    ensure(input.len() <= crate::btc_wire::MAX_PACKAGE, "签名指令过大")?;
    let mut package: Value =
        serde_json::from_slice(&input).map_err(|_| bad("签名指令 JSON 无效"))?;
    let encoded = package
        .as_object_mut()
        .and_then(|p| p.remove("approval"))
        .and_then(|s| s.as_str().map(str::to_owned))
        .ok_or_else(|| bad("缺少平台审批签名"))?;
    let signature = hex::decode(encoded).map_err(|_| bad("审批签名格式无效"))?;
    let pin = std::fs::read_to_string(&args[2]).map_err(|_| bad("无法读取独立安装的审批公钥"))?;
    let pubkey = hex::decode(pin.trim()).map_err(|_| bad("审批公钥格式无效"))?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &pubkey)
        .verify(&approval_message(&package)?, &signature)
        .map_err(|_| bad("指令未通过固定审批公钥验证"))?;
    if package["intent"]["network"] == "BTC" {
        return crate::btc_payout::sign(&package, &args[1]).await;
    }
    ensure(input.len() <= 16384, "签名指令过大")?;
    if package["intent"]["network"] == "SOL" {
        return crate::sol_wire::sign_offline(&package, &args[1]);
    }
    if package["intent"]["network"] == "TRC20" {
        return crate::tron_payout::sign_offline(&package, &args[1]).await;
    }
    let intent: Intent =
        serde_json::from_value(package["intent"].clone()).map_err(|_| bad("签名条款无效"))?;
    ensure(intent.package()? == package, "显示的交易与实际签名指令不同")?;
    let tx = intent.transaction()?;
    let reply = if args[1].starts_with("http://") || args[1].starts_with("https://") {
        let url = reqwest::Url::parse(&args[1]).map_err(|_| bad("签名端 URL 无效"))?;
        let host = url
            .host_str()
            .unwrap_or("")
            .trim_matches(|c| c == '[' || c == ']');
        ensure(
            host.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "签名端须使用本机回环 IP",
        )?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .map_err(|_| bad("无法初始化本地签名连接"))?;
        let mut response = client
            .post(url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_signTransaction","params":[tx]}))
            .send()
            .await
            .map_err(|_| bad("本地签名端连接失败"))?;
        ensure(response.status().is_success(), "本地签名端拒绝请求")?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| bad("签名端响应中断"))? {
            ensure(bytes.len() + chunk.len() <= 65536, "签名端响应过大")?;
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&bytes).map_err(|_| bad("签名端响应无效"))?
    } else {
        #[cfg(unix)]
        {
            clef(&args[1], tx)?
        }
        #[cfg(not(unix))]
        {
            return Err(bad("请使用本机 HTTP 签名端"));
        }
    };
    ensure(
        reply["id"] == 1 && reply["jsonrpc"] == "2.0" && reply.get("error").is_none(),
        "签名端未批准本次交易",
    )?;
    let raw = reply["result"]
        .as_str()
        .or_else(|| reply["result"]["raw"].as_str())
        .ok_or_else(|| bad("签名端未返回已签名交易"))?;
    let hash = intent.signed(raw)?;
    println!(
        "{}",
        json!({"withdrawal":intent.withdrawal,"revision":intent.revision,"raw":raw,"txHash":hash})
    );
    Ok(())
}

#[cfg(unix)]
fn clef(path: &str, tx: Value) -> Result<Value> {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };
    let mut stream = UnixStream::connect(path).map_err(|_| bad("无法连接本地 Clef 签名端"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(180)))
        .map_err(|_| bad("无法设置签名超时"))?;
    writeln!(
        stream,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"account_signTransaction","params":[tx]})
    )
    .map_err(|_| bad("发送给签名端失败"))?;
    serde_json::Deserializer::from_reader(stream.take(65536))
        .into_iter::<Value>()
        .next()
        .and_then(|v| v.ok())
        .ok_or_else(|| bad("签名端响应无效"))
}
pub fn authority(seed: &[u8]) -> Result<ring::signature::Ed25519KeyPair> {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| bad("出款审批密钥无效"))
}
fn approval_message(package: &Value) -> Result<Vec<u8>> {
    let mut bytes = b"exchange-payout-approval-v1\0".to_vec();
    bytes.extend(serde_json::to_vec(package).map_err(|_| bad("审批包编码无效"))?);
    Ok(bytes)
}
pub fn approved(app: &App, i: &Intent) -> Result<Value> {
    approved_value(app, i.package()?)
}
pub fn approved_value(app: &App, mut package: Value) -> Result<Value> {
    let signature = app.payout_authority.sign(&approval_message(&package)?);
    package["approval"] = json!(hex::encode(signature.as_ref()));
    Ok(package)
}
pub async fn public_key(path: &std::path::Path) -> Result<()> {
    use ring::signature::KeyPair;
    use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
    let mut db = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let seed: Vec<u8> =
        sqlx::query_scalar("SELECT seed FROM payout_approval_authority WHERE singleton=1")
            .fetch_one(&mut db)
            .await?;
    println!("{}", hex::encode(authority(&seed)?.public_key().as_ref()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signing_preimage_matches_the_eip155_reference_transaction() {
        let i = Intent {
            withdrawal: "reference".into(),
            revision: 1,
            action: "pay".into(),
            network: "ERC20".into(),
            asset: "ETH".into(),
            source: "0x9d8a62f656a8d1615c1294fd71e9cfb3e4855a4f".into(),
            address: "0x3535353535353535353535353535353535353535".into(),
            amount: "1".into(),
            fee: "0".into(),
            nonce: 9,
            gas_limit: 21000,
            gas_price_wei: "20000000000".into(),
        };
        assert_eq!(
            i.digest().unwrap(),
            "0xdaf5a779ae972f972197303d7b574746c7ef83eadac0f2791ad23db92e4c8e53"
        );
    }
    #[test]
    fn ethereum_mixed_case_addresses_preserve_checksum_validation() {
        assert_eq!(
            address("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").unwrap(),
            "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"
        );
        assert!(address("0x5AAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").is_err());
    }
}
