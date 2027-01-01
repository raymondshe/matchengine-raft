use super::*;
use crate::tron_wire::{self, Node};

// Self-hosted java-tron has no TronGrid account index. Walk finalized block bodies
// from the receiving address's allocation and verify their transaction Merkle roots.
async fn first(node: &Node, assigned: i64, tip: i64) -> Result<i64> {
    let (mut low, mut high) = (0, tip + 1);
    while low < high {
        let mid = low + (high - low) / 2;
        let head = node.block(mid).await?.head(false)?;
        ensure(head.height == mid, "TRON 固化历史高度不符")?;
        if head.time / 1000 < assigned {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    Ok(low)
}

pub(super) async fn scan(app: &App, address: &str, assigned: i64) -> Result<()> {
    let node = app
        .payout
        .tron
        .as_ref()
        .ok_or_else(|| unavailable("TRON 自建节点自动充币需要配置固化 gRPC 地址"))?;
    node.identity(&app.chains.tron_policy).await?;
    let tip = node.head().await?;
    let prior: Option<(i64, String)> =
        sqlx::query_as("SELECT height,block_hash FROM tron_solid_deposit_cursor WHERE address=?")
            .bind(address)
            .fetch_optional(&app.db)
            .await?;
    let start = if let Some((height, id)) = &prior {
        ensure(
            tip.height >= *height && node.block(*height).await?.head(false)?.id == *id,
            "TRON 已扫描的固化区块发生冲突",
        )?;
        height + 1
    } else {
        first(node, assigned, tip.height).await?
    };
    let mut parent = prior.map(|p| p.1);
    let dest = tron_hex(address)?;
    let token = tron_hex(&app.chains.tron_policy.token)?;
    for h in start..=tip.height.min(start + 31) {
        let block = node.block(h).await?;
        let head = block.head(true)?;
        ensure(
            head.height == h
                && parent.as_ref().is_none_or(|p| p == &head.parent)
                && (h != tip.height || head.id == tip.id),
            "TRON 固化区块无法衔接",
        )?;
        for bytes in &block.transactions {
            let tx = crate::tron_payout::onchain(bytes)?;
            let Some(status) = tx.smart_execution()? else {
                continue;
            };
            let id = tron_wire::hash(&tx.raw);
            let txid = hex::encode(id);
            let logs = node.info(&txid).await?.deposit_logs(&id, &head, status)?;
            let events = token_logs(&logs, &dest, &token, false)?;
            if !events.is_empty() {
                let r = Receipt {
                    txid,
                    block: h,
                    time: head.time / 1000,
                    events,
                    evm: None,
                    tron_hash: Some(head.id.clone()),
                };
                credit(app, "TRC20", address, &r, None).await?;
            }
        }
        let changed = sqlx::query("INSERT INTO tron_solid_deposit_cursor(address,height,block_hash) VALUES(?,?,?) ON CONFLICT(address) DO UPDATE SET height=excluded.height,block_hash=excluded.block_hash
            WHERE tron_solid_deposit_cursor.height=excluded.height-1 AND tron_solid_deposit_cursor.block_hash=?")
            .bind(address).bind(h).bind(&head.id).bind(&head.parent).execute(&app.writer).await?;
        if changed.rows_affected() == 0 {
            break;
        }
        parent = Some(head.id);
    }
    Ok(())
}
