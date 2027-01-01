//! Customer-provided transaction identifiers are lookup keys, never credit evidence.
//! The only source of a monetary figure is the requesting owner's receipt journal.
use crate::{core::*, native_deposits, native_nodes};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub(super) fn parse(key: &str) -> Result<(&str, &str, &str)> {
    let bad_key = || bad("请核对充值币种、网络和交易哈希");
    let mut fields = key.splitn(3, ':');
    let network = fields.next().ok_or_else(bad_key)?;
    let asset = fields.next().ok_or_else(bad_key)?;
    let hash = fields.next().ok_or_else(bad_key)?;
    ensure(
        native_deposits::supports_asset(network, asset),
        "币种与充值网络不符",
    )?;
    if network == "TRC20" {
        ensure(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "请输入小写的 TRON 交易哈希",
        )?;
    } else {
        ensure(
            native_nodes::txid(network, hash)? == hash,
            "请核对交易哈希的大小写",
        )?;
    }
    Ok((network, asset, hash))
}
const MAX_LINES: usize = 6;
pub(super) async fn card(
    c: &mut SqliteConnection,
    owner: &str,
    key: &str,
) -> Result<Option<Value>> {
    let (network, asset, hash) = parse(key)?;
    let allocated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM addresses WHERE uid=? AND network=? AND assigned IS NOT NULL)",
    )
    .bind(owner)
    .bind(network)
    .fetch_one(&mut *c)
    .await?;
    if !allocated {
        return Ok(None);
    }
    let mut lines = Vec::new();
    let mut amount = 0i128;
    let mut matched = 0usize;
    let mut remainder = 0usize;
    let mut latest = None;
    {
        let sql = format!(
            "{} WHERE s.owner=? AND s.network=? AND s.reference=? AND COALESCE(n.asset,d.asset)=? ORDER BY s.seq DESC",
            native_deposits::RECEIPT_SQL
        );
        let mut rows = sqlx::query(&sql)
            .bind(owner)
            .bind(network)
            .bind(hash)
            .bind(asset)
            .fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            let q: i64 = r.get("amount");
            ensure(q >= 0, "本笔充值记录待核对")?;
            amount += i128::from(q);
            matched += 1;
            remainder += usize::from(q == 0);
            latest = latest.or_else(|| Some(r.get::<i64, _>("created")));
            if lines.len() < MAX_LINES {
                lines.push(native_deposits::receipt_facts(&r)?);
            }
        }
    }
    Ok(Some(
        json!({"asset":asset,"network":network,"txid":hash,"wallet":"funding",
       "amount":fmt_wide(amount),"matched":matched,"remainderCount":remainder,"latest":latest,
       "state":if amount>0 {"credited"} else if matched>0 {"remainder"}else{"unmatched"},
       "lines":lines}),
    ))
}

#[cfg(test)]
mod tests {
    use super::parse;
    #[test]
    fn one_canonical_reference_per_network_asset_and_hash() {
        let hex = "ba".repeat(32);
        for prefix in [
            "ERC20:USDT:0x",
            "ERC20:ETH:0x",
            "BSC:BNB:0x",
            "BTC:BTC:",
            "TRC20:USDT:",
        ] {
            assert!(parse(&format!("{prefix}{hex}")).is_ok());
            assert!(parse(&format!("{prefix}{}", hex.to_uppercase())).is_err());
        }
        for prefix in [
            "ERC20:USDT:",
            "BTC:ETH:",
            "TRC20:USDT:0x",
            "BSC:USDT:0x",
            "ERC20:BTC:0x",
            "SOL:SOL:0x",
            "BTC:BTC:0x",
        ] {
            assert!(parse(&format!("{prefix}{hex}")).is_err());
        }
        assert!(
            parse(&format!(
                "SOL:SOL:{}",
                bs58::encode([7u8; 64]).into_string()
            ))
            .is_ok()
        );
        assert!(parse(&format!("SOL:SOL:{}", "1".repeat(63))).is_err());
    }
}
