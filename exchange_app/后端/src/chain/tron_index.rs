use super::*;
use std::collections::BTreeSet;

#[derive(Clone, PartialEq)]
struct Window {
    checkpoint: i64,
    start_ms: i64,
    end_ms: i64,
    target_ms: i64,
    fingerprint: String,
}

async fn saved(c: &mut SqliteConnection, address: &str) -> Result<Option<Window>> {
    let row = sqlx::query("SELECT checkpoint,start_ms,end_ms,target_ms,fingerprint FROM tron_index_progress WHERE address=?")
        .bind(address).fetch_optional(c).await?;
    Ok(row.map(|r| Window {
        checkpoint: r.get(0),
        start_ms: r.get(1),
        end_ms: r.get(2),
        target_ms: r.get(3),
        fingerprint: r.get(4),
    }))
}
async fn completed(c: &mut SqliteConnection, address: &str) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT value FROM cursors WHERE network='TRC20' AND address=?")
            .bind(address)
            .fetch_optional(c)
            .await?,
    )
}

enum Page {
    Complete,
    Next(String),
    Restart,
}

// The link is metadata. Only its opaque cursor is used, on the configured origin and
// with the original date, contract and recipient filters.
fn continuation(page: &Value, rows: usize) -> Result<Page> {
    let meta = &page["meta"];
    let link = meta["links"]["next"].as_str().filter(|s| !s.is_empty());
    let from_link = link
        .and_then(|s| reqwest::Url::parse(s).ok())
        .and_then(|u| {
            u.query_pairs()
                .find(|(name, _)| name == "fingerprint")
                .map(|(_, v)| v.into_owned())
        });
    let fp = meta["fingerprint"].as_str().filter(|v| !v.is_empty());
    if !meta["links"]["next"].is_null() && link.is_none() {
        return Ok(Page::Restart);
    }
    if link.is_none() && fp.is_none() && rows < 200 {
        return Ok(Page::Complete);
    }
    if let (Some(a), Some(b)) = (fp, from_link.as_deref())
        && a != b
    {
        return Ok(Page::Restart);
    }
    let Some(next) = fp.or(from_link.as_deref()) else {
        return Ok(Page::Restart);
    };
    ensure(
        next.len() <= 4096 && !next.chars().any(char::is_control),
        "TRON 索引游标无效",
    )?;
    Ok(Page::Next(next.to_owned()))
}

async fn fetch(app: &App, address: &str, w: &Window) -> Result<(BTreeSet<String>, Page)> {
    let mut req = app
        .upstream(&app.chains.tron)
        .get(format!(
            "{}/v1/accounts/{address}/transactions/trc20",
            app.chains.tron
        ))
        .query(&[
            ("only_confirmed", "true"),
            ("only_to", "true"),
            ("contract_address", app.chains.tron_policy.token.as_str()),
            ("limit", "200"),
            ("order_by", "block_timestamp,asc"),
        ])
        .query(&[("min_timestamp", w.start_ms), ("max_timestamp", w.end_ms)]);
    if !w.fingerprint.is_empty() {
        req = req.query(&[("fingerprint", &w.fingerprint)]);
    }
    if !app.chains.key.is_empty() {
        req = req.header("TRON-PRO-API-KEY", &app.chains.key);
    }
    let response = req
        .send()
        .await
        .map_err(|_| unavailable("TRON 索引连接失败"))?;
    if response.status() == 400 && !w.fingerprint.is_empty() {
        return Ok((BTreeSet::new(), Page::Restart));
    }
    ensure(response.status().is_success(), "TRON 索引暂不可用")?;
    let p: Value = serde_json::from_slice(&limited_body(response, 2 * 1024 * 1024).await?)
        .map_err(|_| unavailable("TRON 索引数据无效"))?;
    ensure(p["success"] == true, "TRON 索引请求失败")?;
    let rows = p["data"]
        .as_array()
        .ok_or_else(|| unavailable("缺少 TRC20 转账列表"))?;
    ensure(rows.len() <= 200, "TRON 索引页超过请求数量")?;
    let next = continuation(&p, rows.len())?;
    let mut hashes = BTreeSet::new();
    for row in rows {
        if row["type"] == "Transfer" && row["to"] == address {
            let id = row["transaction_id"]
                .as_str()
                .ok_or_else(|| unavailable("TRON 索引缺少交易哈希"))?;
            ensure(hexstr(id, 64), "TRON 索引交易哈希无效")?;
            hashes.insert(id.to_ascii_lowercase());
        }
    }
    Ok((hashes, next))
}

// Persist the next page only after the verified transfers from this page committed.
// A second worker or a restart can safely replay the current page.
async fn page(app: &App, address: &str, assigned: i64) -> Result<bool> {
    let mut reader = app.db.begin().await?;
    let after = completed(&mut reader, address).await?;
    let prior = saved(&mut reader, address).await?;
    reader.commit().await?;
    let from = after.unwrap_or(assigned * 1000);
    let cutoff = (now() - 90) * 1000;
    if cutoff <= from {
        return Ok(false);
    }
    let target = (from + 3600000).min(cutoff);
    let mut w = prior
        .clone()
        .filter(|p| p.checkpoint == from)
        .unwrap_or_else(|| Window {
            checkpoint: from,
            start_ms: (from - 300000).max(assigned * 1000),
            end_ms: target,
            target_ms: target,
            fingerprint: String::new(),
        });
    let (hashes, mut next) = fetch(app, address, &w).await?;
    for id in hashes {
        let receipt = verify(app, "TRC20", address, &id).await?;
        if receipt.time >= assigned && !receipt.events.is_empty() {
            credit(app, "TRC20", address, &receipt, None).await?;
        }
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    if completed(&mut tx, address).await? != after || saved(&mut tx, address).await? != prior {
        return Ok(true);
    }
    if prior.as_ref().is_some_and(|old| old.checkpoint != from) {
        sqlx::query("DELETE FROM tron_index_progress WHERE address=?")
            .bind(address)
            .execute(&mut *tx)
            .await?;
    }
    if let Page::Next(fp) = &next {
        let repeated: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tron_index_fingerprints WHERE address=? AND digest=?)",
        )
        .bind(address)
        .bind(digest(fp.as_bytes()))
        .fetch_one(&mut *tx)
        .await?;
        if repeated || *fp == w.fingerprint {
            next = Page::Restart;
        }
    }
    match next {
        Page::Complete if w.end_ms == w.target_ms => {
            sqlx::query("INSERT INTO cursors VALUES('TRC20',?,?) ON CONFLICT(network,address) DO UPDATE SET value=MAX(value,excluded.value)")
                .bind(address).bind(w.target_ms).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM tron_index_progress WHERE address=?")
                .bind(address)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(w.target_ms < cutoff);
        }
        Page::Next(fp) => {
            w.fingerprint = fp;
        }
        state => {
            // Preserve the full original coverage, including the publication-delay overlap.
            // Amounts from re-read pages are deduplicated by the on-chain event index.
            if matches!(state, Page::Complete) {
                w.start_ms = w.end_ms + 1;
                w.end_ms = w.target_ms;
            } else {
                if w.start_ms == w.end_ms && w.fingerprint.is_empty() {
                    return Err(unavailable(
                        "TRON 索引在同一毫秒内缺少可核对的后续页，等待节点恢复",
                    ));
                }
                w.end_ms = w.start_ms + (w.end_ms - w.start_ms) / 2;
            }
            w.fingerprint.clear();
            sqlx::query("DELETE FROM tron_index_fingerprints WHERE address=?")
                .bind(address)
                .execute(&mut *tx)
                .await?;
        }
    }
    sqlx::query("INSERT INTO tron_index_progress(address,checkpoint,start_ms,end_ms,target_ms,fingerprint) VALUES(?,?,?,?,?,?) ON CONFLICT(address) DO UPDATE SET
        checkpoint=excluded.checkpoint,start_ms=excluded.start_ms,end_ms=excluded.end_ms,target_ms=excluded.target_ms,fingerprint=excluded.fingerprint")
        .bind(address).bind(w.checkpoint).bind(w.start_ms).bind(w.end_ms).bind(w.target_ms).bind(&w.fingerprint).execute(&mut *tx).await?;
    if !w.fingerprint.is_empty() {
        sqlx::query("INSERT INTO tron_index_fingerprints VALUES(?,?) ON CONFLICT DO NOTHING")
            .bind(address)
            .bind(digest(w.fingerprint.as_bytes()))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}
pub(super) async fn scan(app: &App, address: &str, assigned: i64) -> Result<()> {
    for _ in 0..8 {
        if !page(app, address, assigned).await? {
            break;
        }
    }
    Ok(())
}
