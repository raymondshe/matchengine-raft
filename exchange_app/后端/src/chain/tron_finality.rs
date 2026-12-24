use super::*;

pub(super) struct Transaction {
    pub height: i64,
    pub hash: String,
    pub time: i64,
    pub logs: Value,
}

pub(super) enum Observation {
    Confirmed(Transaction),
    Disagrees { hash: String, reason: &'static str },
}

async fn block(app: &App, height: i64) -> Result<(String, i64, Value)> {
    ensure(height > 0, "TRON 固化高度无效")?;
    let body = tron_solid(app, "getblockbynum", json!({"num":height})).await?;
    let h = &body["block_header"]["raw_data"];
    let id = body["blockID"].as_str().unwrap_or("");
    let millis = h["timestamp"]
        .as_i64()
        .filter(|t| *t > 0)
        .ok_or_else(|| unavailable("尚未取得该高度的 TRON 固化区块"))?;
    ensure(
        h["number"].as_i64() == Some(height)
            && hexstr(id, 64)
            && id[..16].eq_ignore_ascii_case(&format!("{height:016x}")),
        "TRON 固化区块标识与高度不符",
    )?;
    Ok((id.to_ascii_lowercase(), millis, body))
}

pub(crate) async fn block_id(app: &App, height: i64) -> Result<String> {
    Ok(block(app, height).await?.0)
}

// The account index only discovers candidates. Compare the event receipt with
// the transaction actually included at that height in the SolidityNode view.
pub(super) async fn observe(app: &App, txid: &str, historical: Option<i64>) -> Result<Observation> {
    let rc = tron_solid(app, "gettransactioninfobyid", json!({"value":txid})).await?;
    let height = historical
        .or_else(|| rc["blockNumber"].as_i64())
        .ok_or_else(|| bad("尚无该交易的 TRON 固化回执"))?;
    let (hash, millis, body) = block(app, height).await?;
    let transactions = match body.get("transactions") {
        Some(value) => value
            .as_array()
            .ok_or_else(|| unavailable("TRON 固化区块的交易列表不完整"))?
            .as_slice(),
        None if body["block_header"]["raw_data"]["txTrieRoot"]
            .as_str()
            .is_none_or(|root| root.bytes().all(|c| c == b'0')) =>
        {
            &[]
        }
        None => return Err(unavailable("TRON 固化区块缺少交易列表")),
    };
    let mut found = None;
    for tx in transactions {
        let id = tx["txID"]
            .as_str()
            .filter(|s| hexstr(s, 64))
            .ok_or_else(|| unavailable("TRON 固化区块缺少完整交易编号"))?;
        if id.eq_ignore_ascii_case(txid) {
            ensure(found.is_none(), "TRON 固化区块包含重复的交易编号")?;
            found = Some(tx);
        }
    }
    let Some(tx) = found else {
        return Ok(Observation::Disagrees {
            hash,
            reason: "原入账高度的固化区块未包含该交易",
        });
    };
    let bytes = tx["raw_data_hex"]
        .as_str()
        .and_then(|s| hex::decode(s).ok())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| unavailable("TRON 固化区块缺少原始交易"))?;
    ensure(digest(&bytes) == txid, "TRON 固化区块的原始交易摘要不符")?;
    ensure(
        rc["id"].as_str() == Some(txid)
            && rc["blockNumber"].as_i64() == Some(height)
            && rc["blockTimeStamp"].as_i64() == Some(millis),
        "TRON 固化回执与区块高度或时间不符",
    )?;
    let execution = tx["ret"]
        .as_array()
        .filter(|v| v.len() == 1)
        .and_then(|v| v[0]["contractRet"].as_str())
        .ok_or_else(|| unavailable("TRON 固化区块缺少交易执行结果"))?;
    let result = rc["receipt"]["result"]
        .as_str()
        .ok_or_else(|| unavailable("TRON 固化回执缺少执行结果"))?;
    ensure(execution == result, "TRON 固化区块与回执的执行结果不一致")?;
    if execution != "SUCCESS" {
        return Ok(Observation::Disagrees {
            hash,
            reason: "TRON 固化交易执行失败",
        });
    }
    ensure(
        rc["result"] != "FAILED" && rc["log"].is_array(),
        "TRON 固化回执日志不完整",
    )?;
    let mut rc = rc;
    Ok(Observation::Confirmed(Transaction {
        height,
        hash,
        time: millis / 1000,
        logs: rc["log"].take(),
    }))
}
