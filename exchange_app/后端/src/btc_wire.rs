use crate::core::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use bitcoin::{
    Address, Amount, CompressedPublicKey, EcdsaSighashType, MerkleBlock, Network, OutPoint,
    ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Witness, absolute,
    consensus::{deserialize, serialize},
    hashes::Hash,
    psbt::Psbt,
    sighash::SighashCache,
    transaction,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    str::FromStr,
};
pub const MAX_INPUTS: usize = 32;
pub const MAX_PACKAGE: usize = 12 * 1024 * 1024;
pub const MAX_RAW_HEX: usize = 32 * 1024;
pub type Parents = BTreeMap<String, Transaction>;
pub fn chain_genesis(n: Network) -> String {
    bitcoin::blockdata::constants::genesis_block(n)
        .block_hash()
        .to_string()
}
pub fn regtest_anchor() -> Result<String> {
    let s = std::env::var("EXCHANGE_BTC_REGTEST_ANCHOR")
        .unwrap_or_default()
        .to_ascii_lowercase();
    ensure(
        s.len() == 64
            && s.bytes().all(|c| c.is_ascii_hexdigit())
            && s != "0".repeat(64)
            && s != chain_genesis(Network::Regtest),
        "回归链需要固定首个挖出区块的哈希",
    )?;
    Ok(s)
}
pub fn address(s: &str, n: Network) -> Result<Address> {
    ensure(s.len() <= 90, "BTC 地址过长")?;
    Address::from_str(s)
        .map_err(|_| bad("比特币收款地址或校验和无效"))?
        .require_network(n)
        .map_err(|_| bad("BTC 收款地址的网络不符"))
}
pub fn destination(s: &str, n: Network) -> Result<Address> {
    let a = address(s, n)?;
    let spk = a.script_pubkey();
    ensure(
        spk.is_p2pkh() || spk.is_p2sh() || spk.is_p2wpkh() || spk.is_p2wsh() || spk.is_p2tr(),
        "请选择标准 BTC 地址",
    )?;
    Ok(a)
}
pub fn hot(s: &str, n: Network) -> Result<Address> {
    let a = address(s, n)?;
    ensure(
        a.script_pubkey().is_p2wpkh(),
        "BTC 出款钱包需要原生隔离见证 P2WPKH 地址",
    )?;
    Ok(a)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Coin {
    pub txid: String,
    pub vout: u32,
    pub sats: i64,
}
impl Coin {
    pub fn point(&self) -> Result<OutPoint> {
        let txid = Txid::from_str(&self.txid).map_err(|_| bad("BTC 输入交易标识无效"))?;
        ensure(
            txid.to_string() == self.txid
                && self.sats > 0
                && self.sats <= Amount::MAX_MONEY.to_sat() as i64,
            "BTC 输入金额或编号无效",
        )?;
        Ok(OutPoint::new(txid, self.vout))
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
    pub genesis: String,
    pub anchor: String,
    pub source: String,
    pub address: String,
    pub amount: String,
    pub fee: String,
    pub inputs: Vec<Coin>,
    pub miner_fee_sat: i64,
    pub fee_rate_sat_vb: i64,
    pub max_fee_sat: i64,
}
impl Intent {
    pub fn net(&self) -> Result<Network> {
        if self.genesis == chain_genesis(Network::Bitcoin) && self.anchor.is_empty() {
            return Ok(Network::Bitcoin);
        }
        ensure(
            self.genesis == chain_genesis(Network::Regtest)
                && self.anchor.len() == 64
                && self.anchor.bytes().all(|b| b.is_ascii_hexdigit()),
            "BTC 指令的网络标识无效",
        )?;
        Ok(Network::Regtest)
    }
    pub fn unsigned(&self) -> Result<Transaction> {
        let n = self.net()?;
        ensure(
            self.network == "BTC"
                && self.asset == "BTC"
                && matches!(self.action.as_str(), "pay" | "void")
                && self.revision > 0
                && uuid::Uuid::parse_str(&self.withdrawal).is_ok()
                && (1..=MAX_INPUTS).contains(&self.inputs.len()),
            "BTC 提币条款无效",
        )?;
        let src = hot(&self.source, n)?.script_pubkey();
        let dest = destination(&self.address, n)?.script_pubkey();
        let amount = fixed(&self.amount)?;
        let fee = if self.fee == "0" {
            0
        } else {
            fixed(&self.fee)?
        };
        ensure(
            fmt(amount) == self.amount
                && fmt(fee) == self.fee
                && src != dest
                && amount >= dest.minimal_non_dust().to_sat() as i64,
            "BTC 收款金额或地址不符合提币规则",
        )?;
        ensure(
            self.miner_fee_sat > 0
                && self.miner_fee_sat <= self.max_fee_sat
                && self.fee_rate_sat_vb > 0,
            "BTC 挖矿手续费超限",
        )?;
        let mut sum = 0i64;
        let mut inputs = Vec::with_capacity(self.inputs.len());
        let mut seen = HashSet::new();
        for c in &self.inputs {
            let p = c.point()?;
            ensure(seen.insert(p), "BTC 指令重复使用输入")?;
            sum = sum
                .checked_add(c.sats)
                .ok_or_else(|| bad("BTC 输入金额过大"))?;
            inputs.push(TxIn {
                previous_output: p,
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::default(),
            });
        }
        ensure(
            sum <= Amount::MAX_MONEY.to_sat() as i64,
            "BTC 总输入超过货币上限",
        )?;
        let mut remainder = sum - self.miner_fee_sat;
        let mut output = Vec::new();
        if self.action == "pay" {
            ensure(remainder >= amount, "托管输入不足以支付金额和矿工费")?;
            output.push(TxOut {
                value: Amount::from_sat(amount as u64),
                script_pubkey: dest,
            });
            remainder -= amount;
        }
        if remainder > 0 {
            ensure(
                remainder >= src.minimal_non_dust().to_sat() as i64,
                "BTC 找零低于粉尘门槛",
            )?;
            output.push(TxOut {
                value: Amount::from_sat(remainder as u64),
                script_pubkey: src,
            });
        }
        ensure(remainder >= 0 && !output.is_empty(), "BTC 出款输出无效")?;
        Ok(Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: inputs,
            output,
        })
    }
    pub fn txid(&self) -> Result<String> {
        Ok(self.unsigned()?.compute_txid().to_string())
    }
    pub fn package(&self, parents: &Parents) -> Result<Value> {
        let tx = self.unsigned()?;
        let hash = tx.compute_txid().to_string();
        let mut psbt = Psbt::from_unsigned_tx(tx).map_err(|_| bad("无法创建 BTC PSBT"))?;
        let spk = hot(&self.source, self.net()?)?.script_pubkey();
        let mut size = 0usize;
        for (coin, input) in self.inputs.iter().zip(&mut psbt.inputs) {
            let prev = parents
                .get(&coin.txid)
                .ok_or_else(|| bad("缺少 BTC 前序交易原文"))?;
            let out = prev
                .output
                .get(coin.vout as usize)
                .ok_or_else(|| bad("BTC 前序输出编号无效"))?;
            ensure(
                prev.compute_txid().to_string() == coin.txid
                    && out.script_pubkey == spk
                    && out.value.to_sat() == coin.sats as u64,
                "BTC 前序交易与审批金额或脚本不符",
            )?;
            size = size.saturating_add(prev.total_size());
            ensure(
                size <= 6 * 1024 * 1024,
                "前序交易超出签名包容量，请整理托管输入",
            )?;
            input.witness_utxo = Some(out.clone());
            input.non_witness_utxo = Some(prev.clone());
            input.sighash_type = Some(EcdsaSighashType::All.into());
        }
        Ok(json!({"intent":self,"signingHash":hash,"psbt":STANDARD.encode(psbt.serialize())}))
    }
    pub fn verify_signed(&self, raw: &[u8]) -> Result<Transaction> {
        ensure(raw.len() <= MAX_RAW_HEX / 2, "BTC 已签名交易过大")?;
        let t: Transaction = deserialize(raw).map_err(|_| bad("BTC 已签名交易编码无效"))?;
        let mut unsigned = t.clone();
        for i in &mut unsigned.input {
            i.witness.clear();
        }
        ensure(
            unsigned == self.unsigned()? && serialize(&t) == raw,
            "BTC 签名交易的输入、收款、找零或网络费与审批不符",
        )?;
        let spk = hot(&self.source, self.net()?)?.script_pubkey();
        let secp = bitcoin::secp256k1::Secp256k1::verification_only();
        let mut cache = SighashCache::new(&t);
        for (i, (input, coin)) in t.input.iter().zip(&self.inputs).enumerate() {
            let w: Vec<_> = input.witness.iter().collect();
            ensure(w.len() == 2 && w[1].len() == 33, "BTC 输入缺少标准隔离见证")?;
            let pk = CompressedPublicKey::from_slice(w[1]).map_err(|_| bad("BTC 见证公钥无效"))?;
            ensure(
                ScriptBuf::new_p2wpkh(&pk.wpubkey_hash()) == spk,
                "BTC 见证公钥不属于出款地址",
            )?;
            let sig =
                bitcoin::ecdsa::Signature::from_slice(w[0]).map_err(|_| bad("BTC 见证签名无效"))?;
            let mut normal = sig.signature;
            normal.normalize_s();
            ensure(
                normal == sig.signature && sig.sighash_type == EcdsaSighashType::All,
                "BTC 签名必须覆盖全部输入和输出",
            )?;
            let h = cache
                .p2wpkh_signature_hash(
                    i,
                    &spk,
                    Amount::from_sat(coin.sats as u64),
                    EcdsaSighashType::All,
                )
                .map_err(|_| bad("BTC 签名摘要无效"))?;
            secp.verify_ecdsa(
                &bitcoin::secp256k1::Message::from_digest(h.to_byte_array()),
                &sig.signature,
                &pk.0,
            )
            .map_err(|_| bad("BTC 签名未通过核验"))?;
        }
        Ok(t)
    }
}
pub fn miner_fee(inputs: usize, outputs: &[&ScriptBuf], rate: i64, old_fee: i64) -> Result<i64> {
    ensure(
        (1..=MAX_INPUTS).contains(&inputs) && rate > 0,
        "BTC 输入数或费率无效",
    )?;
    // SegWit marker/flag plus worst-case DER witness for each compressed P2WPKH input.
    let bytes: usize = 8 + 2 + inputs * 41 + outputs.iter().map(|s| 8 + 1 + s.len()).sum::<usize>();
    let vsize = (4 * bytes + 2 + inputs * (1 + 1 + 73 + 1 + 33)).div_ceil(4) as i64;
    let fee = vsize.checked_mul(rate).ok_or_else(|| bad("BTC 费率超限"))?;
    Ok(if old_fee > 0 {
        fee.max(
            old_fee
                .checked_add(vsize)
                .ok_or_else(|| bad("BTC 替换手续费超限"))?,
        )
    } else {
        fee
    })
}
pub fn inclusion(proof: &[u8], block: &str, id: &str) -> Result<u32> {
    let p: MerkleBlock = deserialize(proof).map_err(|_| unavailable("BTC 区块收录证明无效"))?;
    let mut ids = vec![];
    let mut positions = vec![];
    p.extract_matches(&mut ids, &mut positions)
        .map_err(|_| unavailable("BTC 区块交易树不符"))?;
    ensure(
        p.header.block_hash().to_string() == block
            && p.header.validate_pow(p.header.target()).is_ok()
            && ids.len() == 1
            && ids[0].to_string() == id
            && positions.len() == 1,
        "BTC 收录证明与交易或区块不符",
    )?;
    Ok(positions[0])
}
pub fn signed_template(package: &Value) -> Result<(Intent, String)> {
    let i: Intent =
        serde_json::from_value(package["intent"].clone()).map_err(|_| bad("BTC 指令字段无效"))?;
    if i.net()? == Network::Regtest {
        ensure(i.anchor == regtest_anchor()?, "BTC 回归链签名锚点不符")?;
    }
    let text = package["psbt"]
        .as_str()
        .ok_or_else(|| bad("缺少 BTC PSBT"))?;
    ensure(text.len() <= MAX_PACKAGE, "BTC 签名包过大")?;
    let raw = STANDARD.decode(text).map_err(|_| bad("PSBT 编码无效"))?;
    let psbt = Psbt::deserialize(&raw).map_err(|_| bad("PSBT 结构无效"))?;
    let mut parents = Parents::new();
    for input in psbt.inputs {
        let prev = input
            .non_witness_utxo
            .ok_or_else(|| bad("签名包缺少完整 BTC 前序交易"))?;
        parents.insert(prev.compute_txid().to_string(), prev);
    }
    ensure(
        i.package(&parents)? == *package,
        "BTC 显示条款、前序输入或完整 PSBT 与审批指令不一致",
    )?;
    Ok((i, text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Value, Intent, Vec<u8>, Parents) {
        let v: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/bitcoin-regtest-withdrawal.json"
        ))
        .unwrap();
        let i: Intent = serde_json::from_value(v["intent"].clone()).unwrap();
        let raw = hex::decode(v["raw"].as_str().unwrap()).unwrap();
        let psbt =
            Psbt::deserialize(&STANDARD.decode(v["psbt"].as_str().unwrap()).unwrap()).unwrap();
        let parents = psbt
            .inputs
            .into_iter()
            .map(|input| {
                let tx = input.non_witness_utxo.unwrap();
                (tx.compute_txid().to_string(), tx)
            })
            .collect();
        (v, i, raw, parents)
    }
    #[test]
    fn core_signature_psbt_and_merkle_proof_reproduce() {
        let (v, i, raw, parents) = fixture();
        let pkg = i.package(&parents).unwrap();
        assert_eq!(pkg["psbt"], v["psbt"]);
        assert_eq!(pkg["signingHash"], v["txid"]);
        let signed = i.verify_signed(&raw).unwrap();
        assert_eq!(signed.output[0].value.to_sat(), 1_234_567);
        let bytes = hex::decode(v["merkle"].as_str().unwrap()).unwrap();
        assert_eq!(
            inclusion(
                &bytes,
                v["block"].as_str().unwrap(),
                v["txid"].as_str().unwrap()
            )
            .unwrap() as u64,
            v["position"]
        );
        let mut corrupt = bytes.clone();
        corrupt[90] ^= 1;
        assert!(
            inclusion(
                &corrupt,
                v["block"].as_str().unwrap(),
                v["txid"].as_str().unwrap()
            )
            .is_err()
        );
        assert!(inclusion(&bytes, &"0".repeat(64), v["txid"].as_str().unwrap()).is_err());
    }
    #[test]
    fn signatures_cover_every_output_input_value_and_witness() {
        let (_, i, raw, parents) = fixture();
        let mut changed = i.clone();
        changed.inputs[0].sats += 1;
        assert!(changed.package(&parents).is_err());
        assert!(changed.verify_signed(&raw).is_err());
        let mut tx: Transaction = deserialize(&raw).unwrap();
        tx.output[0].value += Amount::ONE_SAT;
        tx.output[1].value -= Amount::ONE_SAT;
        assert!(i.verify_signed(&serialize(&tx)).is_err());
        let mut tx: Transaction = deserialize(&raw).unwrap();
        let mut witness = tx.input[0].witness.to_vec();
        let key = witness[1].clone();
        let end = witness[0].len() - 1;
        witness[0][end] = 2;
        tx.input[0].witness = Witness::from_slice(&witness);
        assert!(i.verify_signed(&serialize(&tx)).is_err());
        let mut tx: Transaction = deserialize(&raw).unwrap();
        tx.input[0].witness.push(key);
        assert!(i.verify_signed(&serialize(&tx)).is_err());
        let mut changed = i.clone();
        changed.inputs.push(i.inputs[0].clone());
        assert!(changed.unsigned().is_err());
        let mut changed = i.clone();
        changed.max_fee_sat = i.miner_fee_sat - 1;
        assert!(changed.verify_signed(&raw).is_err());
        let mut changed = i.clone();
        changed.action = "void".into();
        assert!(changed.verify_signed(&raw).is_err());
    }
}
