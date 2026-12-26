//! Explicit, ledger-bound perpetual reference. No automatic provider failover.
use super::{
    references::{self, Feed},
    sandbox_perp,
};
use crate::core::*;
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
mod feed;
pub mod review;
mod store;
use feed::Input;
pub(super) use feed::Quote;
pub use feed::SOURCE;
pub use store::audit;
pub(super) use store::record;

pub async fn configure(app: &App) -> Result<Option<reqwest::Client>> {
    let setting = std::env::var("EXCHANGE_PERP_REFERENCE").unwrap_or_default();
    ensure(
        matches!(setting.as_str(), "" | "default" | "dual-v1"),
        "不支持的合约行情配置",
    )?;
    let requested = setting == "dual-v1";
    let bound = store::bound(&mut *app.writer.acquire().await?)
        .await?
        .is_some();
    if !bound && !requested {
        return Ok(None);
    }
    ensure(
        matches!(app.environment(), "platform" | "c2c-sandbox")
            && setting != "default"
            && std::env::var("EXCHANGE_SANDBOX_PERP_PROVIDER")
                .unwrap_or_default()
                .is_empty(),
        "双源行情不能混用其他来源或环境",
    )?;
    let http = feed::client()?;
    if !bound {
        let legacy = {
            let mut tx = app.trade_reads.begin().await?;
            store::empty(&mut tx).await?;
            let history = review::archive(&mut tx).await?;
            tx.commit().await?;
            history
        };
        // No network I/O under the ledger writer. First activation requires
        // observed agreement in all four markets. Reboots work offline.
        let preview = feed::read(&http).await;
        ensure(
            preview.iter().all(|q| q.is_ok()),
            "双源行情预检未通过，尚未绑定，请运行 check-perp-reference",
        )?;
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        if store::bound(&mut tx).await?.is_none() {
            store::install(&mut tx, app.environment(), &preview, &legacy).await?
        }
        tx.commit().await?;
    }
    let mut tx = app.trade_reads.begin().await?;
    let start = store::bound(&mut tx)
        .await?
        .ok_or_else(|| bad("缺少双源行情约束"))?;
    store::check_heads(&mut tx, start).await?;
    review::validate(&mut tx, start, true).await?;
    tx.commit().await?;
    Ok(Some(http))
}
fn rules() -> Value {
    json!({"maxSpreadPpm":feed::SPREAD,"maxBasisPpm":feed::BASIS,"maxSkewMs":feed::SKEW,"maxLagMs":feed::LAG,"validMs":90_000})
}
pub async fn preflight() -> Result<()> {
    let quotes = feed::read(&feed::client()?).await;
    let mut ok = true;
    for (symbol, item) in BASES.into_iter().zip(quotes) {
        match item {
            Ok(q) => println!("{}", q.view(symbol)),
            Err(e) => {
                ok = false;
                println!("{}", json!({"symbol":symbol,"status":e}))
            }
        }
    }
    println!("{}", json!({"source":SOURCE,"ok":ok,"rules":rules()}));
    ensure(ok, "双源预检失败")
}
pub(super) async fn poll(app: &App) {
    let Some(http) = app.dual_http.as_ref() else {
        return;
    };
    let batch = feed::read(http).await;
    for (symbol, item) in BASES.into_iter().zip(batch) {
        let status = match item {
            Err(reason) => reason,
            Ok(q) => match references::dual_observation(app, symbol, &q).await {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("双源行情 {symbol} 写入失败 {}", e.1);
                    "unavailable"
                }
            },
        };
        app.reference_status
            .record(Feed::Dual, symbol, status, now_ms());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    symbol: String,
    before: Option<i64>,
    at: Option<i64>,
    limit: Option<i64>,
}
pub async fn evidence(State(a): State<App>, Query(q): Query<Page>) -> Result<Json<Value>> {
    ensure(a.dual_http.is_some(), "此账本未启用双源行情")?;
    let limit = q.limit.unwrap_or(15);
    ensure(
        BASES.contains(&q.symbol.as_str())
            && (1..=50).contains(&limit)
            && q.before.is_none_or(|n| n > 0)
            && q.at.is_none_or(|n| n > 0 && q.before.is_none()),
        "请核对合约和时间范围",
    )?;
    let mut tx = a.trade_reads.begin().await?;
    let (bound, items, next) = store::page(&mut tx, &q.symbol, q.before, q.at, limit).await?;
    Ok(Json(
        json!({"source":SOURCE,"symbol":q.symbol,"boundMs":bound,"serverMs":now_ms(),"items":items,"next":next,
        "rules":rules(),"feed":a.reference_status.json(Feed::Dual,&q.symbol)}),
    ))
}
