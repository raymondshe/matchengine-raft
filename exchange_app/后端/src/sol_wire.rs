use crate::core::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{self, KeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

pub const MAINNET: &str = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d";
pub const SYSTEM: &str = "11111111111111111111111111111111";
const RECENT: &str = "SysvarRecentB1ockHashes11111111111111111111";
pub fn key(s: &str) -> Result<[u8; 32]> {
    let mut b = [0; 32];
    ensure(
        (32..=44).contains(&s.len()) && bs58::decode(s).onto(&mut b).ok() == Some(32),
        "Solana 公钥或哈希格式无效",
    )?;
    Ok(b)
}
pub fn account(s: &str) -> Result<&str> {
    key(s)?;
    ensure(
        s != SYSTEM && s != RECENT && s != "1nc1nerator11111111111111111111111111111111",
        "请选择可接收 SOL 的普通地址",
    )?;
    Ok(s)
}
pub fn local_genesis(s: &str) -> Result<String> {
    key(s)?;
    ensure(
        s != MAINNET
            && s != "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG"
            && s != "4uhcVJyU9pJkvQyS88uRDiswHXSCkY3zQawwpjk2NsNY"
            && s != SYSTEM,
        "本地验证链须使用独立创世哈希",
    )?;
    Ok(s.into())
}
pub fn decode(raw: &str) -> Result<Vec<u8>> {
    ensure(raw.len() <= 1644, "Solana 交易过大")?;
    STANDARD
        .decode(raw)
        .map_err(|_| bad("Solana 交易 Base64 无效"))
}
pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Intent {
    pub withdrawal: String,
    pub network: String,
    pub asset: String,
    pub action: String,
    pub revision: i64,
    pub genesis: String,
    pub source: String,
    pub address: String,
    pub amount: String,
    pub nonce_account: String,
    pub durable_nonce: String,
    pub anchor_slot: i64,
    pub fee_lamports: String,
    pub max_fee_lamports: String,
}
impl Intent {
    pub fn payment(&self) -> bool {
        self.action == "pay"
    }
    pub fn amount_lamports(&self) -> Result<u64> {
        Ok(fixed(&self.amount)? as u64 * 10)
    }
    pub fn keys(&self) -> Result<Vec<[u8; 32]>> {
        for addr in [&self.source, &self.nonce_account, &self.address] {
            account(addr)?;
        }
        ensure(
            self.source != self.nonce_account
                && self.source != self.address
                && self.nonce_account != self.address,
            "出款、接收和 nonce 账户须各自独立",
        )?;
        let mut keys = vec![key(&self.source)?, key(&self.nonce_account)?];
        if self.payment() {
            keys.push(key(&self.address)?);
        }
        keys.push(key(RECENT)?);
        keys.push([0; 32]);
        Ok(keys)
    }
    pub fn message(&self) -> Result<Vec<u8>> {
        let fee = self
            .fee_lamports
            .parse::<i64>()
            .map_err(|_| bad("网络费用无效"))?;
        let cap = self
            .max_fee_lamports
            .parse::<i64>()
            .map_err(|_| bad("费用上限无效"))?;
        key(&self.genesis)?;
        ensure(
            uuid::Uuid::parse_str(&self.withdrawal).is_ok()
                && self.network == "SOL"
                && self.asset == "SOL"
                && matches!(
                    (self.action.as_str(), self.revision),
                    ("pay", 1) | ("void", 2)
                )
                && self.anchor_slot >= 0
                && fee >= 0
                && fee <= cap,
            "Solana 提币指令内容无效",
        )?;
        let amount = self.amount_lamports()?;
        let keys = self.keys()?;
        let system = (keys.len() - 1) as u8;
        // This fixed legacy message needs one signature, two read-only unsigned keys,
        // no lookup tables and no variable-length fields of 128 bytes or more.
        let mut m = vec![1, 0, 2, keys.len() as u8];
        for k in keys {
            m.extend_from_slice(&k);
        }
        m.extend_from_slice(&key(&self.durable_nonce)?);
        m.push(if self.payment() { 2 } else { 1 });
        m.extend_from_slice(&[system, 3, 1, system - 1, 0, 4]);
        m.extend_from_slice(&4u32.to_le_bytes()); // SystemInstruction::AdvanceNonceAccount
        if self.payment() {
            m.extend_from_slice(&[system, 2, 0, 2, 12]);
            m.extend_from_slice(&2u32.to_le_bytes()); // SystemInstruction::Transfer
            m.extend_from_slice(&amount.to_le_bytes());
        }
        Ok(m)
    }
    pub fn package(&self) -> Result<Value> {
        let message = self.message()?;
        Ok(
            json!({"intent":self,"unsignedMessage":encode(&message),"signingHash":hex::encode(Sha256::digest(&message))}),
        )
    }
    pub fn signed(&self, raw: &str) -> Result<String> {
        let tx = decode(raw)?;
        let msg = self.message()?;
        ensure(
            tx.len() == 65 + msg.len() && tx[0] == 1 && tx[65..] == msg,
            "签名交易与批准的 Solana 指令不一致",
        )?;
        signature::UnparsedPublicKey::new(&signature::ED25519, key(&self.source)?)
            .verify(&msg, &tx[1..65])
            .map_err(|_| bad("Solana 出款签名未通过验证"))?;
        Ok(bs58::encode(&tx[1..65]).into_string())
    }
}
pub fn sign_offline(package: &Value, path: &str) -> Result<()> {
    let i: Intent = serde_json::from_value(package["intent"].clone())
        .map_err(|_| bad("Solana 审批条款无效"))?;
    ensure(i.package()? == *package, "显示条款与待签名消息不一致")?;
    let genesis = std::env::var("EXCHANGE_SOL_SIGNER_GENESIS").unwrap_or_else(|_| MAINNET.into());
    ensure(
        i.genesis == genesis,
        "指令与签名端独立固定的 Solana 创世哈希不符",
    )?;
    let file =
        std::fs::File::open(Path::new(path)).map_err(|_| bad("无法读取离线 Solana CLI keypair"))?;
    let meta = file.metadata().map_err(|_| bad("无法读取签名文件属性"))?;
    ensure(
        meta.is_file() && meta.len() <= 2048,
        "Solana 签名文件格式无效",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure(
            meta.permissions().mode() & 0o077 == 0,
            "Solana 私钥文件须仅限所有者读取",
        )?;
    }
    let mut input = Zeroizing::new(Vec::new());
    file.take(2049)
        .read_to_end(&mut input)
        .map_err(|_| bad("读取 Solana keypair 失败"))?;
    let sk: Zeroizing<Vec<u8>> = Zeroizing::new(
        serde_json::from_slice(&input)
            .map_err(|_| bad("需要 Solana CLI 的 64 字节 keypair 文件"))?,
    );
    ensure(sk.len() == 64, "Solana keypair 长度错误")?;
    let pair = signature::Ed25519KeyPair::from_seed_and_public_key(&sk[..32], &sk[32..])
        .map_err(|_| bad("Solana keypair 的公私钥不匹配"))?;
    ensure(
        pair.public_key().as_ref() == key(&i.source)?,
        "本地签名公钥与审核出款方不符",
    )?;
    let msg = i.message()?;
    let sig = pair.sign(&msg);
    let mut raw = vec![1];
    raw.extend_from_slice(sig.as_ref());
    raw.extend_from_slice(&msg);
    let wire = encode(&raw);
    println!(
        "{}",
        json!({"withdrawal":i.withdrawal,"revision":i.revision,"txHash":i.signed(&wire)?,"raw":wire})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key_string(x: u8) -> String {
        bs58::encode([x; 32]).into_string()
    }
    fn sample(pair: &signature::Ed25519KeyPair) -> Intent {
        Intent {
            withdrawal: "00000000-0000-4000-8000-000000000001".into(),
            network: "SOL".into(),
            asset: "SOL".into(),
            revision: 1,
            action: "pay".into(),
            genesis: MAINNET.into(),
            source: bs58::encode(pair.public_key().as_ref()).into_string(),
            address: key_string(8),
            amount: "0.12345678".into(),
            nonce_account: key_string(9),
            durable_nonce: key_string(10),
            anchor_slot: 100,
            fee_lamports: "5000".into(),
            max_fee_lamports: "10000".into(),
        }
    }
    #[test]
    fn legacy_message_signs_only_nonce_advance_and_exact_lamports() {
        let pair = signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let i = sample(&pair);
        let msg = i.message().unwrap();
        assert_eq!(&msg[..4], &[1, 0, 2, 5]);
        assert_eq!(&msg[4 + 32 * 5..4 + 32 * 6], &[10; 32]);
        let ins = &msg[4 + 32 * 6..];
        assert_eq!(
            &ins[..16],
            &[2, 4, 3, 1, 3, 0, 4, 4, 0, 0, 0, 4, 2, 0, 2, 12]
        );
        assert_eq!(&ins[16..20], &2u32.to_le_bytes());
        assert_eq!(&ins[20..], &123456780u64.to_le_bytes());
        let mut tx = vec![1];
        tx.extend_from_slice(pair.sign(&msg).as_ref());
        tx.extend_from_slice(&msg);
        let raw = encode(&tx);
        assert!(i.signed(&raw).is_ok());
        for altered in [
            Intent {
                address: key_string(11),
                ..i.clone()
            },
            Intent {
                amount: "0.12345677".into(),
                ..i.clone()
            },
            Intent {
                durable_nonce: key_string(3),
                ..i.clone()
            },
        ] {
            assert!(altered.signed(&raw).is_err());
        }
        tx[4] ^= 1;
        assert!(i.signed(&encode(&tx)).is_err());
        tx[4] ^= 1;
        tx.push(0);
        assert!(i.signed(&encode(&tx)).is_err());
    }
    #[test]
    fn void_only_advances_the_identical_nonce_and_cannot_authorize_a_transfer() {
        let pair = signature::Ed25519KeyPair::from_seed_unchecked(&[13; 32]).unwrap();
        let i = sample(&pair);
        let v = Intent {
            revision: 2,
            action: "void".into(),
            ..i.clone()
        };
        assert_eq!(&v.message().unwrap()[..4], &[1, 0, 2, 4]);
        assert_eq!(
            &v.message().unwrap()[4 + 32 * 5..],
            &[1, 3, 3, 1, 2, 0, 4, 4, 0, 0, 0]
        );
        assert_eq!(i.durable_nonce, v.durable_nonce);
        assert_ne!(
            i.package().unwrap()["signingHash"],
            v.package().unwrap()["signingHash"]
        );
        assert!(
            Intent {
                nonce_account: i.source.clone(),
                ..v.clone()
            }
            .message()
            .is_err()
        );
        assert!(
            Intent {
                fee_lamports: "10001".into(),
                ..v.clone()
            }
            .message()
            .is_err()
        );
        assert!(Intent { revision: 1, ..v }.message().is_err());
        assert!(local_genesis(MAINNET).is_err());
    }
}
