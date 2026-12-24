use crate::{core::*, payout_evm::keccak};
use prost::Message;
use secp256k1::{
    Secp256k1, SecretKey,
    ecdsa::{RecoverableSignature, RecoveryId},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tonic::{
    Request,
    transport::{Channel, ClientTlsConfig, Endpoint},
};

pub const GENESIS: &str = "00000000000000001ebf88508a03865c71d452e25f4d51194196a1d22b6653dc";
pub const USDT: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
pub fn hash(v: &[u8]) -> [u8; 32] {
    Sha256::digest(v).into()
}
pub fn hash32(s: &str) -> Result<[u8; 32]> {
    hex::decode(s)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| bad("TRON 哈希必须是 64 位十六进制"))
}
pub fn address(s: &str) -> Result<Vec<u8>> {
    ensure(
        s.len() == 34 && s.starts_with('T'),
        "请输入 TRON Base58Check 收款地址",
    )?;
    let b = bs58::decode(s)
        .into_vec()
        .map_err(|_| bad("TRON 地址格式无效"))?;
    ensure(
        b.len() == 25
            && b[0] == 0x41
            && hash(&hash(&b[..21]))[..4] == b[21..]
            && b[1..21].iter().any(|v| *v != 0),
        "TRON 地址校验失败",
    )?;
    Ok(b[..21].to_vec())
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub genesis: String,
    pub token: String,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            genesis: GENESIS.into(),
            token: USDT.into(),
        }
    }
}
impl Policy {
    pub fn lab() -> Result<Self> {
        let genesis = std::env::var("EXCHANGE_TRON_LAB_GENESIS")
            .unwrap_or_default()
            .to_lowercase();
        let token = std::env::var("EXCHANGE_TRON_LAB_CONTRACT").unwrap_or_default();
        let block = hash32(&genesis)?;
        ensure(
            block[..8] == [0u8; 8] && genesis != GENESIS && token != USDT,
            "私链联调需要独立创世区块和测试合约",
        )?;
        address(&token)?;
        Ok(Self { genesis, token })
    }
    pub fn private(&self) -> bool {
        self.genesis != GENESIS
    }
}
#[derive(Clone, PartialEq, Message)]
pub struct Empty {}
#[derive(Clone, PartialEq, Message)]
pub struct Height {
    #[prost(int64, tag = "1")]
    pub num: i64,
}
#[derive(Clone, PartialEq, Message)]
pub struct BytesId {
    #[prost(bytes = "vec", tag = "1")]
    pub value: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct AnyContract {
    #[prost(string, tag = "1")]
    url: String,
    #[prost(bytes = "vec", tag = "2")]
    payload: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct Contract {
    #[prost(int32, tag = "1")]
    kind: i32,
    #[prost(message, optional, tag = "2")]
    parameter: Option<AnyContract>,
}
#[derive(Clone, PartialEq, Message)]
struct Trigger {
    #[prost(bytes = "vec", tag = "1")]
    owner: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    token: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    data: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct Raw {
    #[prost(bytes = "vec", tag = "1")]
    ref_bytes: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    ref_hash: Vec<u8>,
    #[prost(int64, tag = "8")]
    expires: i64,
    #[prost(message, repeated, tag = "11")]
    contracts: Vec<Contract>,
    #[prost(int64, tag = "14")]
    timestamp: i64,
    #[prost(int64, tag = "18")]
    fee_limit: i64,
}
#[derive(Clone, PartialEq, Message)]
pub struct WireTx {
    #[prost(bytes = "vec", tag = "1")]
    pub raw: Vec<u8>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    pub signatures: Vec<Vec<u8>>,
    #[prost(message, repeated, tag = "5")]
    pub results: Vec<Exec>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Exec {
    #[prost(int32, tag = "3")]
    pub status: i32,
}
impl WireTx {
    pub fn smart_execution(&self) -> Result<Option<i32>> {
        let raw: Raw = decode(&self.raw)?;
        ensure(!raw.contracts.is_empty(), "TRON 区块交易缺少合约")?;
        if !raw.contracts.iter().any(|c| matches!(c.kind, 30 | 31)) {
            return Ok(None);
        }
        ensure(
            raw.contracts.len() == 1 && self.results.len() == 1,
            "TRON 智能合约缺少唯一固化结果",
        )?;
        Ok(Some(self.results[0].status))
    }
}
#[derive(Clone, PartialEq, Message)]
pub struct Block {
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub transactions: Vec<Vec<u8>>,
    #[prost(bytes = "vec", tag = "2")]
    header: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct Header {
    #[prost(bytes = "vec", tag = "1")]
    raw: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct Meta {
    #[prost(int64, tag = "1")]
    time: i64,
    #[prost(bytes = "vec", tag = "2")]
    root: Vec<u8>,
    #[prost(bytes = "vec", tag = "3")]
    parent: Vec<u8>,
    #[prost(int64, tag = "7")]
    height: i64,
}
#[derive(Clone, PartialEq, Message)]
pub struct Log {
    #[prost(bytes = "vec", tag = "1")]
    address: Vec<u8>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    topics: Vec<Vec<u8>>,
    #[prost(bytes = "vec", tag = "3")]
    data: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct Energy {
    #[prost(int32, tag = "7")]
    status: i32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Info {
    #[prost(bytes = "vec", tag = "1")]
    id: Vec<u8>,
    #[prost(int64, tag = "2")]
    fee: i64,
    #[prost(int64, tag = "3")]
    height: i64,
    #[prost(int64, tag = "4")]
    time: i64,
    #[prost(bytes = "vec", repeated, tag = "5")]
    output: Vec<Vec<u8>>,
    #[prost(message, optional, tag = "7")]
    receipt: Option<Energy>,
    #[prost(message, repeated, tag = "8")]
    logs: Vec<Log>,
    #[prost(int32, tag = "9")]
    status: i32,
}
fn decode<T: Message + Default>(b: &[u8]) -> Result<T> {
    T::decode(b).map_err(|_| unavailable("TRON 节点返回的 Protobuf 记录不完整"))
}
#[derive(Clone, Debug)]
pub struct Head {
    pub height: i64,
    pub id: String,
    pub parent: String,
    pub time: i64,
}
pub fn merkle(mut leaves: Vec<[u8; 32]>) -> [u8; 32] {
    if leaves.is_empty() {
        return [0; 32];
    }
    while leaves.len() > 1 {
        for i in 0..leaves.len().div_ceil(2) {
            leaves[i] = if i * 2 + 1 < leaves.len() {
                let mut pair = [0; 64];
                pair[..32].copy_from_slice(&leaves[i * 2]);
                pair[32..].copy_from_slice(&leaves[i * 2 + 1]);
                hash(&pair)
            } else {
                leaves[i * 2]
            };
        }
        leaves.truncate(leaves.len().div_ceil(2));
    }
    leaves[0]
}
impl Block {
    pub fn head(&self, check_body: bool) -> Result<Head> {
        let h: Header = decode(&self.header)?;
        ensure(!h.raw.is_empty(), "TRON 固化区块缺少区块头")?;
        let m: Meta = decode(&h.raw)?;
        ensure(
            m.height >= 0 && (m.height == 0 || (m.time > 0 && m.parent.len() == 32)),
            "TRON 区块头无效",
        )?;
        if check_body {
            let root = merkle(self.transactions.iter().map(|t| hash(t)).collect());
            ensure(
                m.root.as_slice() == root,
                "TRON 固化区块的完整交易树无法核对",
            )?;
        }
        let mut id = hash(&h.raw);
        id[..8].copy_from_slice(&m.height.to_be_bytes());
        Ok(Head {
            height: m.height,
            id: hex::encode(id),
            parent: hex::encode(m.parent),
            time: m.time,
        })
    }
}
#[derive(Clone)]
pub struct Node {
    channel: Channel,
    key: Option<tonic::metadata::MetadataValue<tonic::metadata::Ascii>>,
}
pub fn local_url(s: &str) -> bool {
    reqwest::Url::parse(s).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.username().is_empty()
            && u.password().is_none()
            && u.host_str().is_some_and(|h| {
                h.trim_matches(|c| c == '[' || c == ']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            })
    })
}
impl Node {
    pub fn load(lab: bool) -> Result<Option<Self>> {
        let Ok(url) = std::env::var("TRON_SOLIDITY_GRPC_URL") else {
            return Ok(None);
        };
        if url.is_empty() {
            return Ok(None);
        }
        ensure(!lab || local_url(&url), "私链 gRPC 需要本机回环节点")?;
        let mut endpoint = Endpoint::from_shared(url.clone())
            .map_err(|_| bad("TRON 固化节点地址无效"))?
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8));
        if url.starts_with("https://") {
            endpoint = endpoint
                .tls_config(ClientTlsConfig::new().with_webpki_roots())
                .map_err(|_| bad("TRON 节点 TLS 配置无效"))?;
        }
        let key = std::env::var("TRON_PRO_API_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().map_err(|_| bad("TRON 节点 API 凭证格式无效")))
            .transpose()?;
        Ok(Some(Self {
            channel: endpoint.connect_lazy(),
            key,
        }))
    }
    async fn rpc<Q, A>(&self, path: &'static str, body: Q) -> Result<A>
    where
        Q: Message + Default + Send + Sync + 'static,
        A: Message + Default + Send + Sync + 'static,
    {
        let mut grpc = tonic::client::Grpc::new(self.channel.clone())
            .max_decoding_message_size(12 * 1024 * 1024);
        grpc.ready()
            .await
            .map_err(|_| unavailable("TRON 固化节点暂不可用"))?;
        let mut q = Request::new(body);
        if let Some(k) = &self.key {
            q.metadata_mut().insert("tron-pro-api-key", k.clone());
        }
        grpc.unary(
            q,
            axum::http::uri::PathAndQuery::from_static(path),
            tonic_prost::ProstCodec::default(),
        )
        .await
        .map(tonic::Response::into_inner)
        .map_err(|_| unavailable("TRON 固化节点未返回所需历史记录"))
    }
    pub async fn block(&self, num: i64) -> Result<Block> {
        self.rpc("/protocol.WalletSolidity/GetBlockByNum", Height { num })
            .await
    }
    pub async fn head(&self) -> Result<Head> {
        self.rpc::<_, Block>("/protocol.WalletSolidity/GetNowBlock", Empty {})
            .await?
            .head(false)
    }
    pub async fn identity(&self, p: &Policy) -> Result<()> {
        let h = self.block(0).await?.head(false)?;
        ensure(
            h.height == 0 && h.id == p.genesis,
            "TRON 固化节点创世区块不符",
        )
    }
    pub async fn info(&self, txid: &str) -> Result<Info> {
        self.rpc(
            "/protocol.WalletSolidity/GetTransactionInfoById",
            BytesId {
                value: hash32(txid)?.to_vec(),
            },
        )
        .await
    }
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
    pub genesis: String,
    pub token: String,
    pub ref_height: i64,
    pub ref_block: String,
    pub timestamp_ms: i64,
    pub expires_ms: i64,
    pub fee_limit_sun: i64,
}
impl Intent {
    pub fn raw(&self) -> Result<Vec<u8>> {
        ensure(
            self.network == "TRC20"
                && self.asset == "USDT"
                && self.action == "pay"
                && self.revision == 1,
            "TRON 提币条款无效",
        )?;
        ensure(
            hash32(&self.genesis)?[..8] == [0; 8]
                && (self.genesis == GENESIS) == (self.token == USDT),
            "主网资产和创世区块不一致",
        )?;
        let id = hash32(&self.ref_block)?;
        ensure(
            self.ref_height >= 0
                && id[..8] == self.ref_height.to_be_bytes()
                && self.timestamp_ms > 0
                && self.expires_ms > self.timestamp_ms
                && self.expires_ms - self.timestamp_ms <= 86400000
                && self.fee_limit_sun > 0,
            "TRON 有效期、引用区块或能量费上限无效",
        )?;
        let qty = fixed(&self.amount)?;
        ensure(qty % 100 == 0, "USDT 链上数量最多六位小数")?;
        let to = address(&self.address)?;
        let owner = address(&self.source)?;
        let token = address(&self.token)?;
        ensure(
            to != owner && to != token && owner != token,
            "TRON 地址与托管钱包或合约冲突",
        )?;
        let mut data = vec![0xa9, 0x05, 0x9c, 0xbb];
        data.extend_from_slice(&[0; 12]);
        data.extend_from_slice(&to[1..]);
        data.extend_from_slice(&[0; 24]);
        data.extend_from_slice(&(qty / 100).to_be_bytes());
        let trigger = Trigger { owner, token, data };
        let contract = Contract {
            kind: 31,
            parameter: Some(AnyContract {
                url: "type.googleapis.com/protocol.TriggerSmartContract".into(),
                payload: trigger.encode_to_vec(),
            }),
        };
        Ok(Raw {
            ref_bytes: id[6..8].to_vec(),
            ref_hash: id[8..16].to_vec(),
            expires: self.expires_ms,
            contracts: vec![contract],
            timestamp: self.timestamp_ms,
            fee_limit: self.fee_limit_sun,
        }
        .encode_to_vec())
    }
    pub fn txid(&self) -> Result<String> {
        Ok(hex::encode(hash(&self.raw()?)))
    }
    pub fn package(&self) -> Result<Value> {
        let raw = self.raw()?;
        Ok(
            json!({"intent":self,"signingHash":hex::encode(hash(&raw)),"rawDataHex":hex::encode(raw)}),
        )
    }
    pub fn validate_signed(&self, w: &WireTx) -> Result<Vec<u8>> {
        ensure(
            w.raw == self.raw()? && w.signatures.len() == 1 && w.signatures[0].len() == 65,
            "TRON 签名交易与审核的完整条款不符",
        )?;
        let sig = &w.signatures[0];
        ensure(sig[64] <= 1, "TRON 签名恢复标志无效")?;
        let s = RecoverableSignature::from_compact(
            &sig[..64],
            RecoveryId::from_i32(i32::from(sig[64])).map_err(|_| bad("TRON 签名无效"))?,
        )
        .map_err(|_| bad("TRON 签名无效"))?;
        let standard = s.to_standard();
        let mut normal = standard;
        normal.normalize_s();
        ensure(standard == normal, "TRON 签名不符合 low-s 规范")?;
        let p = Secp256k1::verification_only()
            .recover_ecdsa(&secp256k1::Message::from_digest(hash(&w.raw)), &s)
            .map_err(|_| bad("无法恢复 TRON 签名公钥"))?;
        ensure(
            address(&self.source)?[1..] == keccak(&p.serialize_uncompressed()[1..])[12..],
            "签名不属于本单出款地址",
        )?;
        Ok(WireTx {
            raw: w.raw.clone(),
            signatures: w.signatures.clone(),
            results: vec![],
        }
        .encode_to_vec())
    }
    pub fn signed_bytes(&self, s: &str) -> Result<Vec<u8>> {
        ensure(s.len() <= 4096, "TRON 签名交易过大")?;
        let bytes = hex::decode(s).map_err(|_| bad("请输入十六进制签名交易"))?;
        let w = WireTx::decode(bytes.as_slice()).map_err(|_| bad("TRON 签名交易编码无效"))?;
        ensure(self.validate_signed(&w)? == bytes, "签名交易包含额外字段")?;
        Ok(bytes)
    }
    pub fn sign(&self, sk: &SecretKey) -> Result<Vec<u8>> {
        let raw = self.raw()?;
        let (rec, s) = Secp256k1::signing_only()
            .sign_ecdsa_recoverable(&secp256k1::Message::from_digest(hash(&raw)), sk)
            .serialize_compact();
        let mut sig = s.to_vec();
        sig.push(rec.to_i32() as u8);
        self.validate_signed(&WireTx {
            raw,
            signatures: vec![sig],
            results: vec![],
        })
    }
}
impl Info {
    fn execution(&self, txid: &[u8], head: i64, time: i64, contract_status: i32) -> Result<bool> {
        ensure(
            self.id == txid && self.height == head && self.time == time && self.fee >= 0,
            "TRON 固化回执与区块不符",
        )?;
        let rc = self
            .receipt
            .as_ref()
            .ok_or_else(|| unavailable("TRON 固化执行结果尚未就绪"))?
            .status;
        ensure(
            contract_status == rc
                && ((rc == 1 && self.status == 0)
                    || ((2..=15).contains(&rc) && rc != 13 && self.status == 1)),
            "TRON 链上执行状态正在复核",
        )?;
        ensure(
            rc == 1 || self.logs.is_empty(),
            "TRON 失败回执含合约事件，款项待复核",
        )?;
        Ok(rc == 1)
    }

    pub fn deposit_logs(&self, txid: &[u8], head: &Head, contract_status: i32) -> Result<Value> {
        if !self.execution(txid, head.height, head.time, contract_status)? {
            return Ok(json!([]));
        }
        Ok(Value::Array(self.logs.iter().map(|l| json!({
            "address":hex::encode(&l.address), "topics":l.topics.iter().map(hex::encode).collect::<Vec<_>>(), "data":hex::encode(&l.data)
        })).collect()))
    }

    pub fn outcome(
        &self,
        i: &Intent,
        head: i64,
        time: i64,
        contract_status: i32,
    ) -> Result<(bool, i64)> {
        if !self.execution(&hash(&i.raw()?), head, time, contract_status)? {
            return Ok((false, self.fee));
        }
        ensure(
            self.output.len() <= 1
                && self
                    .output
                    .iter()
                    .all(|x| x.is_empty() || (x.len() == 32 && x[..31] == [0; 31] && x[31] == 1)),
            "TRC20 合约返回值异常，款项待复核",
        )?;
        let token = address(&i.token)?;
        let from = address(&i.source)?;
        let to = address(&i.address)?;
        let topic = keccak(b"Transfer(address,address,uint256)");
        let account = |t: &[u8], a: &[u8]| t.len() == 32 && t[..12] == [0; 12] && t[12..] == a[1..];
        let mut sum = 0u128;
        for log in &self.logs {
            if log.address == token[1..]
                && log.topics.len() == 3
                && log.topics[0] == topic
                && account(&log.topics[1], &to)
                && log.data.iter().any(|v| *v != 0)
            {
                return Err(bad("同笔交易中收款地址还有代币转出，款项待复核"));
            }
            if log.address == token[1..]
                && log.topics.len() == 3
                && log.topics[0] == topic
                && account(&log.topics[1], &from)
                && account(&log.topics[2], &to)
            {
                ensure(
                    log.data.len() == 32 && log.data[..16] == [0; 16],
                    "TRC20 事件金额超限",
                )?;
                sum = sum
                    .checked_add(u128::from_be_bytes(log.data[16..].try_into().unwrap()))
                    .ok_or_else(|| bad("TRC20 总到账额超限"))?;
            }
        }
        ensure(
            sum == (fixed(&i.amount)? / 100) as u128,
            "TRC20 收款地址实际到账数量不符，款项待复核",
        )?;
        Ok((true, self.fee))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn vector() -> (Value, Intent, Block, Info) {
        let file: Value =
            serde_json::from_str(include_str!("../tests/fixtures/tron-solid-withdrawal.json"))
                .unwrap();
        let intent = serde_json::from_value(file["intent"].clone()).unwrap();
        let bytes = |key: &str| hex::decode(file[key].as_str().unwrap()).unwrap();
        let block = Block::decode(bytes("block").as_slice()).unwrap();
        let info = Info::decode(bytes("info").as_slice()).unwrap();
        (file, intent, block, info)
    }
    #[test]
    fn java_tron_solid_signature_merkle_and_transfer_agree() {
        let (v, i, mut b, info) = vector();
        let h = b.head(true).unwrap();
        assert_eq!(h.id, v["blockId"]);
        assert_eq!(i.txid().unwrap(), v["txId"]);
        assert_eq!(hex::encode(i.raw().unwrap()), v["rawData"]);
        let signed = WireTx::decode(b.transactions[0].as_slice()).unwrap();
        let seal = i.validate_signed(&signed).unwrap();
        assert_eq!(i.signed_bytes(&hex::encode(&seal)).unwrap(), seal);
        assert!(i.signed_bytes(&hex::encode(&b.transactions[0])).is_err());
        assert_eq!(
            info.outcome(&i, h.height, h.time, signed.results[0].status)
                .unwrap(),
            (true, info.fee)
        );
        b.transactions.clear();
        assert!(b.head(true).is_err());
        let (a, b, c) = (hash(b"a"), hash(b"b"), hash(b"c"));
        assert_eq!(
            merkle(vec![a, b, c]),
            hash(&[hash(&[a, b].concat()), c].concat())
        );
        assert_eq!(merkle(vec![]), [0u8; 32]);
    }
    #[test]
    fn inconsistent_transfers_and_uncertain_reverts_never_authorize_settlement() {
        let (_, i, b, info) = vector();
        let h = b.head(true).unwrap();
        let verify = |r: &Info| r.outcome(&i, h.height, h.time, 1);
        let mut changed = info.clone();
        changed.logs[0].data[31] ^= 1;
        assert!(verify(&changed).is_err());
        changed = info.clone();
        changed.logs[0].topics.swap(1, 2);
        assert!(verify(&changed).is_err());
        changed = info.clone();
        changed.output = vec![vec![0; 32]];
        assert!(verify(&changed).is_err());
        let mut failed = info;
        failed.status = 1;
        failed.receipt.as_mut().unwrap().status = 2;
        assert!(failed.outcome(&i, h.height, h.time, 2).is_err());
        failed.logs.clear();
        assert_eq!(
            failed.outcome(&i, h.height, h.time, 2).unwrap(),
            (false, failed.fee)
        );
        assert!(failed.outcome(&i, h.height + 1, h.time, 2).is_err());
    }
}
