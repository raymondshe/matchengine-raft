use super::{REPORT, details};
use crate::{auth, core::*, order_fills};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct History {
    account: Option<String>,
    symbol: Option<String>,
    side: Option<String>,
    status: Option<String>,
    role: Option<String>,
    order: Option<String>,
    start_sec: Option<i64>,
    end_sec: Option<i64>,
    before: Option<String>,
    limit: Option<usize>,
}

fn sequence(raw: &str) -> Result<i64> {
    raw.parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == raw)
        .ok_or_else(|| bad("记录分页位置无效"))
}

impl History {
    fn size(&self) -> Result<usize> {
        let limit = self.limit.unwrap_or(20);
        ensure((1..=100).contains(&limit), "每页 1 至 100 笔")?;
        ensure(
            [self.start_sec, self.end_sec]
                .into_iter()
                .flatten()
                .all(|v| (0..=253402300800).contains(&v))
                && self
                    .start_sec
                    .zip(self.end_sec)
                    .is_none_or(|(start, end)| start < end),
            "日期范围无效",
        )?;
        Ok(limit)
    }

    fn apply<'a>(&'a self, query: &mut QueryBuilder<'a, Sqlite>, fills: bool) -> Result<()> {
        let source = if fills { "t" } else { "o" };
        if let Some(account) = self.account.as_deref() {
            query.push(" AND ").push(source).push(".wallet");
            match account {
                "margin" => {
                    query.push(" GLOB 'margin:*'");
                }
                "spot" | "futures" => {
                    query.push("=").push_bind(account);
                }
                _ => return Err(bad("交易账户无效")),
            }
        }
        if let Some(symbol) = self.symbol.as_deref() {
            ensure(BASES.contains(&symbol), "交易对无效")?;
            query
                .push(" AND ")
                .push(source)
                .push(".symbol=")
                .push_bind(symbol);
        }
        if let Some(side) = self.side.as_deref() {
            ensure(matches!(side, "buy" | "sell"), "买卖方向无效")?;
            query
                .push(" AND ")
                .push(source)
                .push(".side=")
                .push_bind(side);
        }
        if let Some(id) = self.order.as_deref() {
            ensure(
                !id.is_empty() && id.len() <= 64 && id.trim() == id,
                "委托编号无效",
            )?;
            query.push(" AND o.id=").push_bind(id);
        }
        if let Some(start) = self.start_sec {
            query
                .push(" AND ")
                .push(source)
                .push(".created>=")
                .push_bind(start);
        }
        if let Some(end) = self.end_sec {
            query
                .push(" AND ")
                .push(source)
                .push(".created<")
                .push_bind(end);
        }
        if let Some(status) = self.status.as_deref() {
            ensure(!fills, "逐笔成交请按成交角色筛选")?;
            match status {
                "partial" => {
                    query.push(" AND o.state='open' AND o.quantity-o.remaining>o.stp_prevented");
                }
                "has_fill" => {
                    query.push(" AND o.quantity-o.remaining>o.stp_prevented");
                }
                "open" | "filled" | "cancelled" | "expired" | "expired_in_match" => {
                    query.push(" AND o.state=").push_bind(status);
                }
                _ => return Err(bad("委托状态无效")),
            }
        }
        if let Some(role) = self.role.as_deref() {
            ensure(fills, "委托记录请按委托状态筛选")?;
            query.push(match role {
                "maker" => " AND f.taker_side<>t.side",
                "taker" => " AND f.taker_side=t.side",
                _ => return Err(bad("成交角色无效")),
            });
        }
        Ok(())
    }
}

pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let limit = q.size()?;
    let mut tx = app.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let mut query = QueryBuilder::<Sqlite>::new(REPORT);
    query.push(" WHERE o.uid=").push_bind(&u.id);
    q.apply(&mut query, false)?;
    if let Some(cursor) = &q.before {
        query.push(" AND o.seq<").push_bind(sequence(cursor)?);
    }
    query
        .push(" ORDER BY o.seq DESC LIMIT ")
        .push_bind((limit + 1) as i64);
    let rows = query.build().fetch_all(&mut *tx).await?;
    let mut items = rows
        .iter()
        .take(limit)
        .map(details)
        .collect::<Result<Vec<_>>>()?;
    crate::trade::quote_market::attach_page(&mut tx, &mut items).await?;
    tx.commit().await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Json(json!({"owner":u.id,"items":items,"next":next})))
}

pub async fn executions(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let limit = q.size()?;
    let mut tx = app.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let mut query = QueryBuilder::<Sqlite>::new("SELECT ");
    query
        .push(order_fills::ACCOUNT_COLUMNS)
        .push(order_fills::ACCOUNT_CLOSE_COLUMNS);
    let position = if let Some(id) = q.order.as_deref() {
        // Seek a single order's fill index even when the account has years of newer trades.
        let side: Option<String> =
            sqlx::query_scalar("SELECT side FROM orders WHERE id=? AND uid=?")
                .bind(id)
                .bind(&u.id)
                .fetch_optional(&mut *tx)
                .await?;
        let column = if side.as_deref() == Some("sell") {
            "f.sell"
        } else {
            "f.buy"
        };
        query
            .push(" FROM orders o CROSS JOIN fills f ON ")
            .push(column)
            .push(
                "=o.id CROSS JOIN account_ticks t ON t.seq=f.seq AND t.uid=o.uid AND t.side=o.side",
            );
        "f.seq"
    } else {
        query.push(order_fills::ACCOUNT_SOURCE);
        "t.seq"
    };
    query
        .push(order_fills::ACCOUNT_FEES)
        .push(" WHERE t.uid=")
        .push_bind(&u.id);
    q.apply(&mut query, true)?;
    if let Some(cursor) = &q.before {
        // Old imported fills may have both sides in the same account. Keep the second side
        // reachable when the first lies exactly at a page boundary.
        let (seq, side) = cursor
            .split_once(':')
            .ok_or_else(|| bad("成交分页位置无效"))?;
        let seq = sequence(seq)?;
        match side {
            "buy" => {
                query
                    .push(" AND ")
                    .push(position)
                    .push("<=")
                    .push_bind(seq)
                    .push(" AND (")
                    .push(position)
                    .push("<")
                    .push_bind(seq)
                    .push(" OR t.side='sell')");
            }
            "sell" => {
                query.push(" AND ").push(position).push("<").push_bind(seq);
            }
            _ => return Err(bad("成交分页位置无效")),
        }
    }
    query
        .push(" ORDER BY ")
        .push(position)
        .push(if q.order.is_some() {
            " DESC LIMIT "
        } else {
            " DESC,t.side LIMIT "
        })
        .push_bind((limit + 1) as i64);
    let rows = query.build().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let items: Vec<_> = rows
        .iter()
        .take(limit)
        .map(order_fills::account_detail)
        .collect();
    let next = (rows.len() > limit).then(|| {
        let row = &rows[limit - 1];
        format!(
            "{}:{}",
            row.get::<i64, _>("seq"),
            row.get::<&str, _>("side")
        )
    });
    Ok(Json(json!({"owner":u.id,"items":items,"next":next})))
}
