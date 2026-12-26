use crate::{auth, core::*, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use moka::future::Cache;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ValuationKey {
    owner: String,
    // Contract revisions change in the same SQLite transaction as position quantities or collateral.
    revisions: [i64; 4],
    prices: [Option<i64>; 4],
}
pub type ValuationCache = Cache<ValuationKey, (i64, Option<i128>)>;
pub fn cache() -> ValuationCache {
    Cache::builder()
        .max_capacity(4096)
        .time_to_idle(Duration::from_secs(120))
        .build()
}
pub(crate) async fn prices(c: &mut SqliteConnection) -> Result<[Option<i64>; 4]> {
    let mut result = [None; 4];
    for (i, s) in BASES.iter().enumerate() {
        result[i] = trade::stored_mark(c, s)
            .await?
            .filter(|&(_, t)| trade::fresh_mark(t))
            .map(|(p, _)| p);
    }
    Ok(result)
}
pub(crate) fn mark(quotes: &[Option<i64>; 4], symbol: &str) -> Option<i64> {
    BASES
        .iter()
        .position(|&s| s == symbol)
        .and_then(|i| quotes[i])
}
pub(crate) fn owned_pnl(r: &SqliteRow, uid: &str, price: i64) -> i64 {
    let pnl = trade::collateralized_pnl(
        r.get("quantity"),
        price - r.get::<i64, _>("entry"),
        r.get("long_margin"),
        r.get("short_margin"),
    );
    if r.get::<&str, _>("buyer") == uid {
        pnl
    } else {
        -pnl
    }
}
pub(super) fn describe(r: SqliteRow, uid: &str, mark: Option<i64>) -> Value {
    let quantity = r.get::<i64, _>("quantity");
    let pending = r.try_get::<i64, _>("reserved_to_close").ok();
    let pnl = mark.map(|p| owned_pnl(&r, uid, p));
    let risk = mark.map(|price| {
        crate::position_margin::guard::risk(
            crate::position_risk::Terms::read(&r),
            r.get::<&str, _>("buyer") == uid,
            price,
        )
    });
    let mut v = row(r);
    let is_long = v["buyer"] == uid;
    let data = v.as_object_mut().unwrap();
    let long = data.remove("owner_long_leverage").unwrap_or_default();
    let short = data.remove("owner_short_leverage").unwrap_or_default();
    data.insert("leverage".into(), if is_long { long } else { short });
    if let (Some(p), Some(profit)) = (mark, pnl) {
        v["guardRisk"] = json!(risk);
        v["mark_price"] = json!(fmt(p));
        v["unrealized"] = json!(fmt(profit));
    }
    if let Some(pending) = pending {
        v.as_object_mut().unwrap().remove("reserved_to_close");
        v["pendingClose"] = json!(fmt(pending));
        v["closeable"] = json!(fmt(if v["state"] == "open" {
            (quantity - pending).max(0)
        } else {
            0
        }));
    }
    v
}
pub async fn summary(
    app: &App,
    c: &mut SqliteConnection,
    uid: &str,
    versions: &[Value],
) -> Result<Value> {
    let mut revisions = [0; 4];
    for v in versions.iter().filter(|v| v["wallet"] == "futures") {
        if let Some(i) = BASES.iter().position(|&s| v["symbol"] == s) {
            revisions[i] = v["revision"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| bad("仓位版本无效"))?;
        }
    }
    let quotes = prices(c).await?;
    let key = ValuationKey {
        owner: uid.into(),
        revisions,
        prices: quotes,
    };
    let aggregate = async {
        let sql = "SELECT buyer,symbol,quantity,entry,long_margin,short_margin
                   FROM contracts WHERE state='open' AND buyer=?
                   UNION ALL
                   SELECT buyer,symbol,quantity,entry,long_margin,short_margin
                   FROM contracts WHERE state='open' AND seller=? AND buyer<>?";
        let mut rows = sqlx::query(sql).bind(uid).bind(uid).bind(uid).fetch(c);
        let mut count = 0;
        let mut pnl = Some(0_i128);
        while let Some(position) = rows.try_next().await? {
            count += 1;
            if let Some(total) = pnl {
                pnl = mark(&quotes, position.get("symbol"))
                    .map(|price| total + i128::from(owned_pnl(&position, uid, price)));
            }
        }
        Ok::<_, Error>((count, pnl))
    };
    let (count, unrealized) = app
        .position_values
        .try_get_with(key, aggregate)
        .await
        .map_err(|e| (*e).clone())?;
    Ok(json!({"open":count,"unrealized":unrealized.map(fmt_wide)}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionQuery {
    state: Option<String>,
    before: Option<String>,
    selected: Option<String>,
    limit: Option<usize>,
}
pub(super) const FIELDS: &str = "c.*,
    COALESCE((SELECT CASE WHEN p.mode='auto' AND p.cap<=COALESCE((
        SELECT e.used+e.amount FROM perp_guard_events e WHERE e.uid=p.uid AND e.contract=p.contract ORDER BY e.seq DESC LIMIT 1
      ),0) THEN 'exhausted' ELSE p.mode END
      FROM perp_guard_watch w JOIN perp_guard_rules p ON p.seq=w.rule
      WHERE w.contract=c.id AND w.uid=?),'off') guardMode,
    (SELECT long_leverage FROM position_margin_terms WHERE contract_id=c.id) owner_long_leverage,
    (SELECT short_leverage FROM position_margin_terms WHERE contract_id=c.id) owner_short_leverage,
    COALESCE((SELECT SUM(o.remaining) FROM deadline_orders o WHERE o.contract_id=c.id AND o.uid=? AND o.state='open' AND o.intent='close' AND (o.good_till_ms IS NULL OR o.good_till_ms>?)),0) reserved_to_close";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseQuote {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "timeInForce")]
    tif: Option<String>,
    #[serde(rename = "selfTradePreventionMode")]
    protection: Option<String>,
    #[serde(rename = "goodTillDate")]
    good_till_date: Option<i64>,
    contract: String,
    quantity: String,
    price: String,
}
pub async fn close_quote(
    State(app): State<App>,
    headers: HeaderMap,
    Json(q): Json<CloseQuote>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &headers).await?;
    ensure(
        q.contract.len() <= 64 && q.price.len() <= 32 && q.quantity.len() <= 32,
        "平仓试算参数无效",
    )?;
    let qty = fixed(&q.quantity)?;
    let price = fixed(&q.price)?;
    let r = sqlx::query(
        "SELECT * FROM contracts WHERE id=? AND state='open' AND (buyer=? OR seller=?)",
    )
    .bind(&q.contract)
    .bind(&u.id)
    .bind(&u.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| bad("当前账户无此可平仓位"))?;
    let symbol: &str = r.get("symbol");
    trade::order_steps("perp", symbol, price, qty)?;
    let size = r.get("quantity");
    let available = trade::closeable(&mut tx, &q.contract, &u.id, size).await?;
    ensure(qty <= available, "试算数量超过当前可平仓位")?;
    let (long, short, pnl) = trade::closing_amounts(&r, qty, price)?;
    let (side, margin, pnl) = if r.get::<&str, _>("buyer") == u.id {
        ("sell", long, pnl)
    } else {
        ("buy", short, -pnl)
    };
    let market = trade::stored_mark(&mut tx, symbol).await?;
    let at_ms = now_ms();
    let status = match market {
        Some((mark, at)) if mark > 0 && trade::fresh_mark(at) => {
            let (low, high) = trade::order_price_band(mark);
            let reason = if u.frozen {
                "账户资金已冻结"
            } else if trade::clearing::busy(&mut tx, symbol).await? {
                "市场正在处理强平结算"
            } else if crate::position_risk::Terms::read(&r).triggered(mark) {
                "仓位已触及维持保证金线"
            } else if !(low..=high).contains(&price) {
                "委托价格超出标记价上下 10%"
            } else {
                ""
            };
            let tick = 1_000_000;
            json!({"allowed":reason.is_empty(),"reason":reason,"mark":fmt(mark),"atMs":at,"low":fmt((low+tick-1)/tick*tick),"high":fmt(high/tick*tick)})
        }
        _ => json!({"allowed":false,"reason":"标记行情未更新，暂缓平仓"}),
    };
    let kind = q.kind.as_deref().unwrap_or("limit");
    let mut terms = json!({});
    if let Some(tif) = q.tif {
        terms["timeInForce"] = json!(tif)
    }
    if let Some(mode) = q.protection {
        terms["selfTradePreventionMode"] = json!(mode)
    }
    if let Some(end) = q.good_till_date {
        terms["goodTillDate"] = json!(end);
    }
    let policy = crate::order_policy::Policy::read("perp", kind, &terms)?;
    trade::deadlines::term(&terms, false, at_ms)?;
    let mode = trade::prevention::Mode::read("perp", &terms)?;
    let depth = if let Some((mark, _)) = market.filter(|_| status["allowed"] == true) {
        Some(
            trade::close_depth::preview(
                &mut tx,
                &u,
                &r,
                trade::close_depth::Request {
                    price,
                    qty,
                    mark,
                    at: at_ms,
                    kind,
                    policy,
                    mode,
                },
            )
            .await?,
        )
    } else {
        None
    };
    Ok(Json(
        json!({"depth":depth,"owner":u.id,"contract":q.contract,"symbol":symbol,"side":side,"entry":fmt(r.get("entry")),
        "quantity":fmt(qty),"price":fmt(price),"closeable":fmt(available),"margin":fmt(margin),"pnl":fmt(pnl),
        "return":fmt_wide(i128::from(margin)+i128::from(pnl)),"currency":"USDT","priceBand":status}),
    ))
}
pub async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<PositionQuery>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &headers).await?;
    let state = q.state.as_deref().unwrap_or("open");
    let open = match state {
        "open" => true,
        "closed" => false,
        _ => return Err(bad("请选择持仓中或已结算")),
    };
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "仓位记录每页 1 至 100 笔")?;
    for id in [q.before.as_deref(), q.selected.as_deref()]
        .into_iter()
        .flatten()
    {
        ensure(!id.is_empty() && id.len() <= 64, "仓位编号无效")?;
    }
    let before = if let Some(id) = q.before.as_deref() {
        sqlx::query_scalar("SELECT rowid FROM contracts WHERE id=? AND (buyer=? OR seller=?)")
            .bind(id)
            .bind(&u.id)
            .bind(&u.id)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("持仓分页位置无效"))?
    } else {
        i64::MAX
    };
    let quotes = if open {
        prices(&mut c).await?
    } else {
        [None; 4]
    };
    let at = now_ms();
    let sql=format!("WITH owned AS (
         SELECT rowid rid FROM contracts WHERE buyer=? AND (state='open')=? AND rowid<?
         UNION ALL SELECT rowid rid FROM contracts WHERE seller=? AND (state='open')=? AND rowid<? AND buyer<>?
         ORDER BY rid DESC LIMIT ?)
         SELECT {FIELDS} FROM owned CROSS JOIN contracts c ON c.rowid=owned.rid ORDER BY owned.rid DESC");
    let mut rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(open)
        .bind(before)
        .bind(&u.id)
        .bind(open)
        .bind(before)
        .bind(&u.id)
        .bind((limit + 1) as i64)
        .bind(&u.id)
        .bind(&u.id)
        .bind(at)
        .fetch_all(&mut *c)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<String, _>("id"));
    rows.truncate(limit);
    let item = |r: SqliteRow| {
        let price = mark(&quotes, r.get("symbol"));
        describe(r, &u.id, price)
    };
    let items: Vec<_> = rows.into_iter().map(item).collect();
    let selected = if let Some(id) = q.selected.as_deref() {
        if let Some(v) = items.iter().find(|v| v["id"] == id) {
            Some(v.clone())
        } else {
            let sql = format!(
                "SELECT {FIELDS} FROM contracts c WHERE c.id=? AND (c.state='open')=? AND (c.buyer=? OR c.seller=?)"
            );
            sqlx::query(&sql)
                .bind(&u.id)
                .bind(&u.id)
                .bind(at)
                .bind(id)
                .bind(open)
                .bind(&u.id)
                .bind(&u.id)
                .fetch_optional(&mut *c)
                .await?
                .map(item)
        }
    } else {
        None
    };
    let target = if open {
        crate::position_close_all::targets::plan(&mut c, &u.id).await?
    } else {
        None
    };
    Ok(Json(
        json!({"owner":u.id,"state":state,"items":items,"selected":selected,"next":next,"pnlTarget":target}),
    ))
}
