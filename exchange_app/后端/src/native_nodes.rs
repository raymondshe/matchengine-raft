use crate::core::*;
use bitcoin::{Address, Network, ScriptBuf, Transaction, consensus::deserialize};
use serde_json::{Value, json};
use std::{path::PathBuf, str::FromStr};

pub const NETWORKS: [&str; 4] = ["BTC", "BSC", "SOL", "ERC20"];
pub const ALL: [&str; 5] = ["TRC20", "ERC20", "BTC", "BSC", "SOL"];
const SOL_TX_VERSION: u8 = 1;
const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";
pub const BTC_CONFIRMATIONS: i64 = 6;
pub const COINBASE_CONFIRMATIONS: i64 = 101;

#[derive(Clone, Default)]
pub struct Nodes {
    eth: String,
    btc: String,
    pub btc_anchor: Option<String>,
    pub sol_anchor: Option<String>,
    bsc: String,
    sol: String,
    btc_user: String,
    btc_password: String,
    btc_cookie: Option<PathBuf>,
}
impl Nodes {
    pub fn load() -> Self {
        let env = |name| std::env::var(name).unwrap_or_default();
        Self {
            eth: env("ETH_RPC_URL"),
            btc: env("BTC_RPC_URL"),
            btc_anchor: None,
            sol_anchor: None,
            bsc: env("BSC_RPC_URL"),
            sol: env("SOL_RPC_URL"),
            btc_user: env("BTC_RPC_USER"),
            btc_password: env("BTC_RPC_PASSWORD"),
            btc_cookie: std::env::var_os("BTC_RPC_COOKIE_FILE")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        }
    }
    pub fn regtest(anchor: String) -> Result<Self> {
        let mut n = Self::load();
        ensure(
            crate::tron_wire::local_url(&n.btc),
            "BTC 回归链的节点必须使用本机回环地址",
        )?;
        n.btc_anchor = Some(anchor);
        n.eth.clear();
        n.sol.clear();
        n.bsc.clear();
        Ok(n)
    }
    pub fn sol_lab(genesis: String) -> Result<Self> {
        let sol = std::env::var("SOL_RPC_URL").unwrap_or_default();
        ensure(
            crate::tron_wire::local_url(&sol),
            "SOL 私链节点须使用本机回环地址",
        )?;
        Ok(Self {
            sol,
            sol_anchor: Some(crate::sol_wire::local_genesis(&genesis)?),
            ..Default::default()
        })
    }
    pub fn sol_genesis(&self) -> &str {
        self.sol_anchor
            .as_deref()
            .unwrap_or(crate::sol_wire::MAINNET)
    }
    pub fn btc_network(&self) -> Network {
        if self.btc_anchor.is_some() {
            Network::Regtest
        } else {
            Network::Bitcoin
        }
    }
    pub fn url(&self, n: &str) -> Option<&str> {
        let value = match n {
            "ERC20" => &self.eth,
            "BTC" => &self.btc,
            "BSC" => &self.bsc,
            "SOL" => &self.sol,
            _ => return None,
        };
        (!value.is_empty()).then_some(value.as_str())
    }
}
pub fn asset(n: &str) -> &str {
    match n {
        "BSC" => "BNB",
        "ERC20" => "ETH",
        _ => n,
    }
}
pub fn network_for(coin: &str) -> Option<&'static str> {
    match coin {
        "BTC" => Some("BTC"),
        "BNB" => Some("BSC"),
        "ETH" => Some("ERC20"),
        "SOL" => Some("SOL"),
        _ => None,
    }
}
pub fn factor(n: &str) -> u128 {
    match n {
        "BSC" | "ERC20" => 10_000_000_000,
        "SOL" => 10,
        _ => 1,
    }
}
pub fn capabilities(app: &App) -> Value {
    let mut v = json!({});
    for n in ALL {
        v[n] = json!(app.chains.enabled(n));
    }
    v
}
fn base58(s: &str, bytes: usize) -> Result<&str> {
    ensure(s.len() <= 88 && !s.is_empty(), "Base58 格式无效")?;
    let value = bs58::decode(s)
        .into_vec()
        .map_err(|_| bad("Base58 格式无效"))?;
    ensure(
        value.len() == bytes && value.iter().any(|b| *b != 0),
        "公钥或签名长度无效",
    )?;
    Ok(s)
}
fn btc_address(s: &str) -> Result<Address> {
    Address::from_str(s)
        .map_err(|_| bad("比特币地址校验失败"))?
        .require_network(Network::Bitcoin)
        .map_err(|_| bad("需要比特币主网地址"))
}
pub fn address(n: &str, s: &str) -> Result<String> {
    match n {
        "BTC" => Ok(btc_address(s)?.to_string()),
        "BSC" | "ERC20" => crate::chain::normalize("ERC20", s),
        "SOL" => Ok(base58(s, 32)?.to_owned()),
        _ => Err(bad("不支持的网络")),
    }
}
fn hash32(s: &str, prefix: bool) -> Result<String> {
    let raw = if prefix {
        s.strip_prefix("0x")
            .ok_or_else(|| bad("哈希缺少 0x 前缀"))?
    } else {
        s
    };
    ensure(
        raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()),
        "交易或区块哈希格式无效",
    )?;
    Ok(s.to_ascii_lowercase())
}
pub fn txid(n: &str, s: &str) -> Result<String> {
    match n {
        "BTC" => hash32(s, false),
        "BSC" | "ERC20" => hash32(s, true),
        "SOL" => Ok(base58(s, 64)?.into()),
        _ => Err(bad("网络不存在")),
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .ok_or_else(|| unavailable("链节点缺少必要字段"))
}
pub fn num(v: &Value) -> Result<i64> {
    v.as_i64()
        .filter(|v| *v >= 0)
        .ok_or_else(|| unavailable("链节点高度或时间无效"))
}
pub fn hexint(v: &Value) -> Result<i64> {
    i64::try_from(hex_amount(v)?).map_err(|_| unavailable("区块高度无效"))
}
pub fn hex_amount(v: &Value) -> Result<u128> {
    let raw = v
        .as_str()
        .and_then(|x| x.strip_prefix("0x"))
        .ok_or_else(|| unavailable("链节点金额或高度格式无效"))?;
    u128::from_str_radix(raw, 16).map_err(|_| unavailable("链节点金额或高度超出范围"))
}
pub trait ReadNode: Sync {
    fn nodes(&self) -> &Nodes;
    fn transport(&self, url: &str) -> &reqwest::Client;
}
impl ReadNode for App {
    fn nodes(&self) -> &Nodes {
        &self.chains.native
    }
    fn transport(&self, url: &str) -> &reqwest::Client {
        self.upstream(url)
    }
}
pub(super) struct Probe {
    nodes: Nodes,
    remote: reqwest::Client,
    lan: reqwest::Client,
}
impl Probe {
    pub(super) fn solana(genesis: &str) -> Result<Self> {
        let nodes = if genesis == crate::sol_wire::MAINNET {
            Nodes::load()
        } else {
            Nodes::sol_lab(genesis.into())?
        };
        let (remote, lan) = upstream_clients()?;
        Ok(Self { nodes, remote, lan })
    }
    pub(super) fn bitcoin(anchor: Option<String>) -> Result<Self> {
        let nodes = match anchor {
            Some(a) => Nodes::regtest(a)?,
            None => Nodes::load(),
        };
        let (remote, lan) = upstream_clients()?;
        Ok(Self { nodes, remote, lan })
    }
    pub(super) fn signer(endpoint: &str) -> Result<Self> {
        ensure(
            crate::tron_wire::local_url(endpoint),
            "BTC 签名 RPC 必须位于本机回环地址",
        )?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .map_err(|_| bad("无法建立本机签名连接"))?;
        let nodes = Nodes {
            btc: endpoint.into(),
            btc_cookie: std::env::var_os("EXCHANGE_BTC_SIGNER_COOKIE_FILE").map(PathBuf::from),
            btc_user: std::env::var("EXCHANGE_BTC_SIGNER_RPC_USER").unwrap_or_default(),
            btc_password: std::env::var("EXCHANGE_BTC_SIGNER_RPC_PASSWORD").unwrap_or_default(),
            ..Nodes::default()
        };
        Ok(Self {
            nodes,
            remote: client.clone(),
            lan: client,
        })
    }
}
impl ReadNode for Probe {
    fn nodes(&self) -> &Nodes {
        &self.nodes
    }
    fn transport(&self, url: &str) -> &reqwest::Client {
        upstream_client(url, &self.remote, &self.lan)
    }
}
pub async fn proof_cli(args: Vec<String>) -> Result<()> {
    ensure(
        args.len() == 3,
        "用法 verify-native-proof ERC20|BTC|BSC|SOL 收款地址 交易标识",
    )?;
    let n = &args[0];
    let recipient = address(n, &args[1])?;
    let (remote, lan) = upstream_clients()?;
    let probe = Probe {
        nodes: Nodes::load(),
        remote,
        lan,
    };
    identity(&probe, n).await?;
    let p = verify(&probe, n, &recipient, &args[2], None).await?;
    ensure(
        block_hash(&probe, n, p.block).await? == p.hash,
        "核验期间规范区块已变化",
    )?;
    let outputs:Vec<_>=p.parts.iter().map(|(idx,raw)|json!({"index":idx,"native":crate::native_deposits::native_amount(n,*raw)})).collect();
    println!(
        "{}",
        json!({"network":n,"asset":asset(n),"txid":p.txid,"address":recipient,"height":p.block,"blockHash":p.hash,
        "blockTime":p.time,"immatureCoinbase":p.immature,"outputs":outputs})
    );
    Ok(())
}
pub async fn rpc(app: &impl ReadNode, n: &str, method: &str, params: Value) -> Result<Value> {
    rpc_inner(app, n, method, params, false).await
}
pub(super) async fn btc_lookup(app: &impl ReadNode, params: Value) -> Result<Value> {
    rpc_inner(app, "BTC", "getrawtransaction", params, true).await
}
async fn rpc_inner(
    app: &impl ReadNode,
    n: &str,
    method: &str,
    params: Value,
    missing_ok: bool,
) -> Result<Value> {
    let nodes = app.nodes();
    let endpoint = nodes
        .url(n)
        .ok_or_else(|| unavailable("该原生网络的核验节点尚未配置"))?;
    let mut request = app
        .transport(endpoint)
        .post(endpoint)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
    if n == "BTC" {
        if let Some(path) = &nodes.btc_cookie {
            let cookie = tokio::fs::read_to_string(path)
                .await
                .map_err(|_| unavailable("无法读取 Bitcoin Core RPC cookie"))?;
            let (u, p) = cookie
                .trim_end()
                .split_once(':')
                .ok_or_else(|| unavailable("Bitcoin Core RPC cookie 格式无效"))?;
            request = request.basic_auth(u, Some(p));
        } else if !nodes.btc_user.is_empty() {
            request = request.basic_auth(&nodes.btc_user, Some(&nodes.btc_password));
        }
    }
    let response = request
        .send()
        .await
        .map_err(|_| unavailable("链节点连接失败"))?;
    let status = response.status();
    let max = if matches!(
        method,
        "getblock" | "eth_getBlockByNumber" | "walletprocesspsbt" | "finalizepsbt"
    ) {
        64 * 1024 * 1024
    } else {
        8 * 1024 * 1024
    };
    let bytes = limited_body(response, max)
        .await
        .map_err(|_| unavailable("链节点响应过大或传输中断"))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| unavailable("链节点响应格式无效"))?;
    if value["id"] == 1
        && n == "BTC"
        && method == "getrawtransaction"
        && value["error"]["code"] == -5
    {
        if missing_ok {
            return Ok(Value::Null);
        }
        return Err(bad("未找到比特币交易，请核对 TXID、确认状态与节点交易索引"));
    }
    if !status.is_success() || value["id"] != 1 || !value["error"].is_null() {
        return Err(unavailable("链节点未能提供指定记录"));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| unavailable("链节点缺少结果"))
}
pub async fn identity(app: &impl ReadNode, n: &str) -> Result<()> {
    let ok = match n {
        "BTC" => {
            let net = app.nodes().btc_network();
            rpc(app, n, "getblockhash", json!([0])).await? == crate::btc_wire::chain_genesis(net)
                && match &app.nodes().btc_anchor {
                    Some(anchor) => {
                        rpc(app, n, "getblockhash", json!([1])).await? == anchor.as_str()
                    }
                    None => true,
                }
        }
        "ERC20" | "BSC" => {
            hexint(&rpc(app, n, "eth_chainId", json!([])).await?)?
                == if n == "ERC20" { 1 } else { 56 }
        }
        "SOL" => rpc(app, n, "getGenesisHash", json!([])).await? == app.nodes().sol_genesis(),
        _ => false,
    };
    if !ok {
        return Err(unavailable("核验节点与指定主网不符"));
    }
    Ok(())
}
pub async fn tip(app: &impl ReadNode, n: &str, finalized: bool) -> Result<i64> {
    identity(app, n).await?;
    match n {
        "BTC" => {
            let h = num(&rpc(app, n, "getblockcount", json!([])).await?)?;
            Ok(if finalized {
                h - BTC_CONFIRMATIONS + 1
            } else {
                h
            })
        }
        "BSC" | "ERC20" => {
            let b = rpc(
                app,
                n,
                "eth_getBlockByNumber",
                json!([if finalized { "finalized" } else { "latest" }, false]),
            )
            .await?;
            hexint(&b["number"])
        }
        "SOL" => num(&rpc(
            app,
            n,
            "getSlot",
            json!([{"commitment":if finalized{"finalized"}else{"confirmed"}}]),
        )
        .await?),
        _ => Err(bad("网络不存在")),
    }
}
pub async fn block_hash(app: &impl ReadNode, n: &str, height: i64) -> Result<String> {
    match n {
        "BTC" => {
            let h = rpc(app, n, "getblockhash", json!([height])).await?;
            hash32(h.as_str().unwrap_or(""), false)
        }
        "BSC" | "ERC20" => {
            let b = rpc(
                app,
                n,
                "eth_getBlockByNumber",
                json!([format!("0x{height:x}"), false]),
            )
            .await?;
            ensure(hexint(&b["number"])? == height, "规范区块高度不符")?;
            hash32(field(&b, "hash")?, true)
        }
        "SOL" => {
            let b=rpc(app,n,"getBlock",json!([height,{"commitment":"finalized","transactionDetails":"none","rewards":false,"maxSupportedTransactionVersion":SOL_TX_VERSION}])).await?;
            Ok(base58(field(&b, "blockhash")?, 32)?.into())
        }
        _ => Err(bad("网络不存在")),
    }
}
pub enum Origins {
    Inputs(Vec<String>),
    SolanaTransfers(Vec<(String, u64)>),
}
pub struct Proof {
    pub txid: String,
    pub block: i64,
    pub hash: String,
    pub time: i64,
    pub origins: Origins,
    pub parts: Vec<(i64, u128)>,
    pub immature: bool,
}
pub async fn verify(
    app: &impl ReadNode,
    n: &str,
    recipient: &str,
    tx: &str,
    at_block: Option<&str>,
) -> Result<Proof> {
    let tx = txid(n, tx)?;
    match n {
        "BTC" => bitcoin_proof(app, recipient, tx, at_block).await,
        "BSC" | "ERC20" => {
            let (proof, _) = evm_transfer(app, n, recipient, tx).await?;
            Ok(proof)
        }
        "SOL" => sol_proof(app, recipient, tx).await,
        _ => Err(bad("网络不存在")),
    }
}
pub(super) fn decode_transaction(raw: &str, txid: &str) -> Result<Transaction> {
    let bytes = hex::decode(raw).map_err(|_| unavailable("Bitcoin Core 原始交易编码无效"))?;
    let tx: Transaction =
        deserialize(&bytes).map_err(|_| unavailable("Bitcoin Core 原始交易无效"))?;
    ensure(
        tx.compute_txid().to_string() == txid,
        "比特币原始交易与 TXID 不符",
    )?;
    Ok(tx)
}
async fn bitcoin_proof(
    app: &impl ReadNode,
    recipient: &str,
    txid: String,
    at_block: Option<&str>,
) -> Result<Proof> {
    let args = match at_block {
        Some(b) => json!([txid, 2, b]),
        None => json!([txid, 2]),
    };
    let row = rpc(app, "BTC", "getrawtransaction", args).await?;
    ensure(
        row["txid"] == txid && row["in_active_chain"] != false,
        "未找到规范链交易",
    )?;
    let hash = hash32(row["blockhash"].as_str().unwrap_or(""), false)?;
    if let Some(b) = at_block {
        ensure(b == hash, "交易不在指定区块")?;
    }
    let header = rpc(app, "BTC", "getblockheader", json!([hash, true])).await?;
    let block = num(&header["height"])?;
    ensure(
        header["hash"] == hash
            && header["confirmations"].as_i64().unwrap_or(-1) >= BTC_CONFIRMATIONS,
        "比特币转账尚未达到 6 次确认",
    )?;
    ensure(
        block_hash(app, "BTC", block).await? == hash,
        "比特币交易不在规范链",
    )?;
    let tx = decode_transaction(field(&row, "hex")?, &txid)?;
    let script = crate::btc_wire::address(recipient, app.nodes().btc_network())?.script_pubkey();
    let parts = tx
        .output
        .iter()
        .enumerate()
        .filter(|(_, o)| o.script_pubkey == script && o.value.to_sat() > 0)
        .map(|(i, o)| (i as i64, u128::from(o.value.to_sat())))
        .collect::<Vec<_>>();
    let mut senders = Vec::new();
    if !parts.is_empty() && !tx.is_coinbase() {
        for (i, vin) in tx.input.iter().enumerate() {
            let out = vin.previous_output;
            let rpc_in = &row["vin"][i];
            let prev = if let Some(hex) = rpc_in["prevout"]["scriptPubKey"]["hex"].as_str() {
                ensure(
                    rpc_in["txid"] == out.txid.to_string()
                        && rpc_in["vout"].as_u64() == Some(out.vout as u64),
                    "输入与原始交易不一致",
                )?;
                ScriptBuf::from_bytes(
                    hex::decode(hex).map_err(|_| unavailable("前序输出锁定脚本无效"))?,
                )
            } else {
                let raw = rpc(
                    app,
                    "BTC",
                    "getrawtransaction",
                    json!([out.txid.to_string(), 0]),
                )
                .await?;
                let previous =
                    decode_transaction(raw.as_str().unwrap_or(""), &out.txid.to_string())?;
                previous
                    .output
                    .get(out.vout as usize)
                    .ok_or_else(|| unavailable("缺少前序输出"))?
                    .script_pubkey
                    .clone()
            };
            if let Ok(sender) = Address::from_script(&prev, app.nodes().btc_network()) {
                senders.push(sender.to_string());
            }
        }
    }
    Ok(Proof {
        txid,
        block,
        hash,
        time: num(&header["time"])?,
        origins: Origins::Inputs(senders),
        parts,
        immature: tx.is_coinbase()
            && header["confirmations"].as_i64().unwrap_or(0) < COINBASE_CONFIRMATIONS,
    })
}
pub(super) async fn evm_transfer(
    app: &impl ReadNode,
    n: &str,
    recipient: &str,
    txid: String,
) -> Result<(Proof, Value)> {
    let rc = rpc(app, n, "eth_getTransactionReceipt", json!([txid])).await?;
    ensure(
        rc["transactionHash"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&txid))
            && matches!(hexint(&rc["status"]).ok(), Some(0 | 1)),
        "原生币交易尚未确认",
    )?;
    let block = hexint(&rc["blockNumber"])?;
    let finalized = rpc(app, n, "eth_getBlockByNumber", json!(["finalized", false])).await?;
    ensure(
        block <= hexint(&finalized["number"])?,
        "交易尚未达到最终确认",
    )?;
    let canonical = rpc(
        app,
        n,
        "eth_getBlockByNumber",
        json!([rc["blockNumber"], false]),
    )
    .await?;
    let hash = hash32(field(&canonical, "hash")?, true)?;
    ensure(
        hexint(&canonical["number"])? == block
            && rc["blockHash"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&hash)),
        "原生转账未进入规范链",
    )?;
    let mut parts = Vec::new();
    let mut senders = Vec::new();
    if hexint(&rc["status"])? == 1
        && rc["to"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(recipient))
    {
        let tx = rpc(app, n, "eth_getTransactionByHash", json!([txid])).await?;
        ensure(
            field(&tx, "hash")?.eq_ignore_ascii_case(&txid)
                && field(&tx, "blockHash")?.eq_ignore_ascii_case(&hash)
                && field(&tx, "to")?.eq_ignore_ascii_case(recipient)
                && hexint(&tx["blockNumber"])? == block,
            "原生转账与回执不一致",
        )?;
        let from = address(n, field(&tx, "from")?)?;
        ensure(
            field(&rc, "from")?.eq_ignore_ascii_case(&from),
            "付款人与交易回执不一致",
        )?;
        let raw = hex_amount(&tx["value"])?;
        if raw > 0 {
            parts.push((-1, raw));
            senders.push(from);
        }
    }
    Ok((
        Proof {
            txid,
            block,
            hash,
            time: hexint(&canonical["timestamp"])?,
            parts,
            origins: Origins::Inputs(senders),
            immature: false,
        },
        rc,
    ))
}

fn transfers(instructions: &[Value], to: &str, senders: &mut Vec<(String, u64)>) -> Result<u128> {
    let mut gross = 0u128;
    for ix in instructions {
        if ix["programId"] != SYSTEM_PROGRAM
            || !matches!(
                ix["parsed"]["type"].as_str(),
                Some("transfer" | "transferWithSeed")
            )
        {
            continue;
        }
        let info = &ix["parsed"]["info"];
        if info["destination"] != to || info["source"] == to {
            continue;
        }
        let raw = info["lamports"]
            .as_u64()
            .ok_or_else(|| unavailable("SOL 指令金额无效"))?;
        if raw > 0 {
            senders.push((base58(field(info, "source")?, 32)?.into(), raw));
            gross += u128::from(raw);
        }
    }
    Ok(gross)
}
async fn sol_proof(app: &impl ReadNode, recipient: &str, txid: String) -> Result<Proof> {
    let row=rpc(app,"SOL","getTransaction",json!([txid,{"encoding":"jsonParsed","commitment":"finalized","maxSupportedTransactionVersion":SOL_TX_VERSION}])).await?;
    ensure(
        row["transaction"]["signatures"][0] == txid && row["meta"].get("err") == Some(&Value::Null),
        "SOL 交易尚未最终确认或执行失败",
    )?;
    if let Some(version) = row.get("version") {
        ensure(
            version == "legacy"
                || version
                    .as_u64()
                    .is_some_and(|v| v <= u64::from(SOL_TX_VERSION)),
            "SOL 交易版本尚未支持",
        )?;
    }
    let block = num(&row["slot"])?;
    let hash = block_hash(app, "SOL", block).await?;
    let message = &row["transaction"]["message"];
    let keys = message["accountKeys"]
        .as_array()
        .ok_or_else(|| unavailable("SOL 账户列表无效"))?;
    let meta = &row["meta"];
    let pre = meta["preBalances"]
        .as_array()
        .ok_or_else(|| unavailable("SOL 前置余额缺失"))?;
    let post = meta["postBalances"]
        .as_array()
        .ok_or_else(|| unavailable("SOL 后置余额缺失"))?;
    ensure(
        keys.len() == pre.len() && pre.len() == post.len(),
        "SOL 交易账户与余额不一致",
    )?;
    let mut parts = Vec::new();
    let mut senders = Vec::new();
    if let Some(i) = keys.iter().position(|k| k["pubkey"] == recipient) {
        let old = pre[i]
            .as_u64()
            .ok_or_else(|| unavailable("SOL 原始余额无效"))?;
        let new = post[i]
            .as_u64()
            .ok_or_else(|| unavailable("SOL 到账余额无效"))?;
        let top = message["instructions"]
            .as_array()
            .ok_or_else(|| unavailable("SOL 交易指令无效"))?;
        let mut gross = transfers(top, recipient, &mut senders)?;
        if let Some(groups) = meta["innerInstructions"].as_array() {
            for group in groups {
                ensure(
                    group["index"]
                        .as_u64()
                        .is_some_and(|n| n < top.len() as u64),
                    "SOL 内层指令索引无效",
                )?;
                gross += transfers(
                    group["instructions"]
                        .as_array()
                        .ok_or_else(|| unavailable("SOL 内层指令缺失"))?,
                    recipient,
                    &mut senders,
                )?;
            }
        }
        let received = gross.min(u128::from(new.saturating_sub(old)));
        if received > 0 {
            parts.push((i as i64, received));
        }
    }
    Ok(Proof {
        txid,
        block,
        hash,
        time: num(&row["blockTime"])?,
        origins: Origins::SolanaTransfers(senders),
        parts,
        immature: false,
    })
}
