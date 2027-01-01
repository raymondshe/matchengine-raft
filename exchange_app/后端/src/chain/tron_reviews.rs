use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Filter {
    state: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
}

pub(crate) async fn page(
    State(app): State<App>,
    h: HeaderMap,
    Query(f): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    crate::auth::user(&mut tx, &h).await?.admin()?;
    let state = f.state.as_deref().unwrap_or("all");
    let limit = f.limit.unwrap_or(20);
    ensure(
        matches!(state, "all" | "pending" | "review" | "history") && (1..=100).contains(&limit),
        "复核筛选或页大小无效",
    )?;
    let after = f
        .after
        .as_deref()
        .map(|s| {
            s.split_once('.')
                .filter(|(scope, _)| *scope == state)
                .map(|(_, value)| value)
                .ok_or_else(|| bad("该页码不属于当前复核筛选"))
        })
        .transpose()?;
    let mut items = Vec::new();
    let mut next = None;
    if state == "history" {
        let before = after
            .map(|v| {
                v.parse::<i64>()
                    .ok()
                    .filter(|i| *i > 0 && i.to_string() == v)
                    .ok_or_else(|| bad("复核记录页码无效"))
            })
            .transpose()?;
        let rows=sqlx::query("SELECT seq,scope,first_height,height,expected,observed,reason,opened,closed FROM tron_deposit_incidents
            WHERE seq<=? ORDER BY seq DESC LIMIT ?").bind(before.map_or(i64::MAX,|s|s-1)).bind((limit+1) as i64).fetch_all(&mut *tx).await?;
        for r in rows.iter().take(limit) {
            let scope = r.get::<&str, _>("scope");
            items.push(json!({"seq":r.get::<i64,_>("seq").to_string(),"txid":scope.strip_prefix("TRC20-HISTORY:"),
                "firstHeight":r.get::<i64,_>("first_height"),"height":r.get::<i64,_>("height"),"expected":r.get::<&str,_>("expected"),
                "observed":r.get::<&str,_>("observed"),"reason":r.get::<&str,_>("reason"),
                "opened":r.get::<i64,_>("opened"),"closed":r.get::<Option<i64>,_>("closed")}));
        }
        if rows.len() > limit {
            next = Some(format!("history.{}", rows[limit - 1].get::<i64, _>("seq")));
        }
    } else {
        let (id, index) = match after {
            None => ("", -1),
            Some(v) => {
                let (id, n) = v.split_once('.').ok_or_else(|| bad("充值凭证页码无效"))?;
                let idx = n
                    .parse::<i64>()
                    .ok()
                    .filter(|i| *i >= 0 && i.to_string() == n)
                    .ok_or_else(|| bad("充值日志序号无效"))?;
                ensure(
                    hexstr(id, 64) && !id.bytes().any(|b| b.is_ascii_uppercase()),
                    "充值交易页码无效",
                )?;
                (id, idx)
            }
        };
        let rows=sqlx::query("WITH candidates(txid,idx) AS (
            SELECT d.txid,d.idx FROM tron_deposit_rechecks q JOIN deposits d ON d.network='TRC20' AND d.txid=q.txid
              WHERE q.txid>=?1 AND (d.txid,d.idx)>(?1,?2) UNION ALL
            SELECT d.txid,d.idx FROM native_chain_holds h JOIN deposits d ON d.network=h.network AND d.height>=h.height
              WHERE h.network='TRC20' AND (d.txid,d.idx)>(?1,?2) AND NOT EXISTS(SELECT 1 FROM tron_deposit_rechecks q WHERE q.txid=d.txid)
        ), records AS (SELECT d.*,q.retry_at,q.checked_at,
            CASE WHEN q.conflict=1 OR d.height>=h.height THEN 'review' ELSE 'pending' END state,
            CASE WHEN q.conflict=1 THEN q.reason WHEN d.height>=h.height THEN '已入账固化区块的哈希发生变化' ELSE q.reason END reason
            FROM candidates k JOIN deposits d ON d.network='TRC20' AND d.txid=k.txid AND d.idx=k.idx
            LEFT JOIN tron_deposit_rechecks q ON q.txid=k.txid LEFT JOIN native_chain_holds h ON h.network='TRC20')
            SELECT * FROM records WHERE ?3='all' OR state=?3 ORDER BY txid,idx LIMIT ?4")
            .bind(id).bind(index).bind(state).bind((limit+1) as i64).fetch_all(&mut *tx).await?;
        for r in rows.iter().take(limit) {
            items.push(json!({"txid":r.get::<&str,_>("txid"),"index":r.get::<i64,_>("idx"),"owner":r.get::<&str,_>("uid"),
                "address":r.get::<&str,_>("address"),"amount":fmt(r.get("amount")),"height":r.get::<i64,_>("height"),
                "state":r.get::<&str,_>("state"),"reason":r.get::<Option<String>,_>("reason"),
                "checked":r.get::<Option<i64>,_>("checked_at"),"retry":r.get::<Option<i64>,_>("retry_at")}));
        }
        if rows.len() > limit {
            let last = &rows[limit - 1];
            next = Some(format!(
                "{state}.{}.{}",
                last.get::<&str, _>("txid"),
                last.get::<i64, _>("idx")
            ));
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"state":state,"items":items,"next":next})))
}
