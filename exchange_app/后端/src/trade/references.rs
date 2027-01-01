// Reference observations are priced and ordered by the source timestamp.
// Publishing a perpetual/index pair only after clearing accepts it keeps the
// public chart, the funding engine, and private risk receipts on the same sample.
use super::*;
use axum::http::StatusCode;
use std::{collections::HashMap, sync::Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feed {
    Spot,
    Perp,
    Bitget,
    Dual,
}

type FeedObservations = HashMap<(Feed, &'static str), (&'static str, i64)>;

#[derive(Default)]
pub struct FeedStatus(Mutex<FeedObservations>);

impl FeedStatus {
    pub(super) fn record(&self, feed: Feed, symbol: &'static str, status: &'static str, at: i64) {
        self.0.lock().unwrap().insert((feed, symbol), (status, at));
    }
    pub fn json(&self, feed: Feed, symbol: &str) -> Value {
        let state = BASES
            .into_iter()
            .find(|&s| s == symbol)
            .and_then(|s| self.0.lock().unwrap().get(&(feed, s)).copied());
        json!({"source":feed.source(), "status":state.map_or("waiting",|s|s.0), "checkedAtMs":state.map(|s|s.1)})
    }
}

impl Feed {
    pub fn perpetual(app: &App) -> Self {
        if app.dual_http.is_some() {
            Self::Dual
        } else if app.sandbox && app.sandbox_bitget {
            Self::Bitget
        } else {
            Self::Perp
        }
    }
    pub fn source(self) -> &'static str {
        match self {
            Self::Spot => "spot-ticker",
            Self::Perp => "usd-m-premium-index",
            Self::Bitget => sandbox_perp::SOURCE,
            Self::Dual => dual::SOURCE,
        }
    }
    async fn fetch(self, app: &App) -> std::result::Result<Vec<Value>, &'static str> {
        let (origin, path, limit) = match self {
            Self::Spot => (
                std::env::var("INDEX_ORIGIN")
                    .unwrap_or_else(|_| "https://data-api.binance.vision".into()),
                "/api/v3/ticker/24hr",
                65536,
            ),
            Self::Dual => return Err("invalid"),
            Self::Bitget => (
                sandbox_perp::ORIGIN.to_owned(),
                sandbox_perp::PATH,
                2 * 1024 * 1024,
            ),
            Self::Perp => (
                std::env::var("FUTURES_MARKET_ORIGIN")
                    .unwrap_or_else(|_| "https://fapi.binance.com".into()),
                "/fapi/v1/premiumIndex",
                2 * 1024 * 1024,
            ),
        };
        let mut req = app
            .upstream(&origin)
            .get(format!("{}{path}", origin.trim_end_matches('/')));
        if self == Self::Spot {
            req = req.query(&[(
                "symbols",
                json!(BASES.map(|s| format!("{s}USDT"))).to_string(),
            )]);
        }
        let response = req.send().await.map_err(|_| "unavailable")?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS => return Err("restricted"),
            StatusCode::TOO_MANY_REQUESTS => return Err("rate_limited"),
            _ => return Err("unavailable"),
        }
        let bytes = limited_body(response, limit).await.map_err(|_| "invalid")?;
        if self == Self::Bitget {
            return sandbox_perp::batch(&bytes).ok_or("invalid");
        }
        let rows: Vec<Value> = serde_json::from_slice(&bytes).map_err(|_| "invalid")?;
        if rows.len()
            > if self == Self::Spot {
                BASES.len()
            } else {
                8192
            }
        {
            return Err("invalid");
        }
        Ok(rows)
    }
    pub async fn poll(self, app: &App) {
        if self == Self::Dual {
            dual::poll(app).await;
            return;
        }
        let data = self.fetch(app).await;
        let arrived = now_ms();
        let received = match (&data, self) {
            (Ok(rows), Self::Bitget) => sandbox_perp::admission_time(rows, arrived).await,
            _ => arrived,
        };
        for symbol in BASES {
            let status = match &data {
                Err(reason) => *reason,
                Ok(rows) => {
                    let pair = format!("{symbol}USDT");
                    let mut candidates = rows
                        .iter()
                        .filter(|row| row["symbol"].as_str() == Some(&pair));
                    match (candidates.next(), candidates.next()) {
                        (Some(row), None) => self.apply(app, symbol, row, arrived, received).await,
                        (None, _) => "missing",
                        _ => "invalid",
                    }
                }
            };
            app.reference_status.record(self, symbol, status, received);
        }
    }
    async fn apply(
        self,
        app: &App,
        symbol: &str,
        row: &Value,
        arrived: i64,
        received: i64,
    ) -> &'static str {
        let result = if self == Self::Bitget {
            if !app.sandbox || !app.sandbox_bitget {
                return "invalid";
            }
            let Some((at, mark, index)) = sandbox_perp::observation(row) else {
                return "invalid";
            };
            if at.saturating_sub(arrived) > sandbox_perp::CLOCK_WAIT_MS
                || !(0..=90_000).contains(&received.saturating_sub(at))
            {
                return "stale";
            }
            store_perp(app, symbol, mark, index, at, received, Origin::Sandbox(row)).await
        } else {
            let (time, price) = if self == Self::Spot {
                ("closeTime", "lastPrice")
            } else {
                ("time", "markPrice")
            };
            let Some(at) = row[time].as_i64().filter(|t| *t > 0) else {
                return "invalid";
            };
            if !(0..=90_000).contains(&received.saturating_sub(at)) {
                return "stale";
            }
            let Some(price) = row[price].as_str().and_then(|v| fixed(v).ok()) else {
                return "invalid";
            };
            if self == Self::Spot {
                store_spot(app, symbol, price, at).await
            } else {
                let Some(index) = row["indexPrice"].as_str().and_then(|v| fixed(v).ok()) else {
                    return "invalid";
                };
                store_perp(app, symbol, price, index, at, received, Origin::Default).await
            }
        };
        match result {
            Ok(status) => status,
            Err(e) => {
                eprintln!("{} {symbol}: {}", self.source(), e.1);
                "storage"
            }
        }
    }
}

async fn store_spot(app: &App, symbol: &str, price: i64, at: i64) -> Result<&'static str> {
    let added=sqlx::query("INSERT INTO spot_reference_samples(symbol,observed_ms,price) SELECT ?1,?2,?3
        WHERE ?2>MAX(COALESCE((SELECT MAX(observed_ms) FROM spot_reference_samples WHERE symbol=?1),0),
        COALESCE((SELECT legacy_ms FROM reference_cutovers WHERE symbol=?1),0))")
        .bind(symbol).bind(at).bind(price).execute(&app.writer).await?.rows_affected();
    if added > 0 {
        app.streams.wake("margin-mark", symbol);
        return Ok("ok");
    }
    let same: Option<bool> = sqlx::query_scalar(
        "SELECT price=?3 FROM spot_reference_samples WHERE symbol=?1 AND observed_ms=?2",
    )
    .bind(symbol)
    .bind(at)
    .bind(price)
    .fetch_optional(&app.trade_reads)
    .await?;
    Ok(match same {
        Some(false) => "conflict",
        None => "out_of_order",
        Some(true) => "ok",
    })
}

enum Origin<'a> {
    Default,
    Sandbox(&'a Value),
    Dual(&'a dual::Quote),
}
pub(super) async fn dual_observation(
    app: &App,
    symbol: &str,
    q: &dual::Quote,
) -> Result<&'static str> {
    ensure(app.dual_http.is_some(), "未启用双源行情")?;
    store_perp(
        app,
        symbol,
        q.mark,
        q.index,
        q.at(),
        q.received,
        Origin::Dual(q),
    )
    .await
}
async fn store_perp(
    app: &App,
    symbol: &str,
    price: i64,
    index: i64,
    at: i64,
    received: i64,
    raw: Origin<'_>,
) -> Result<&'static str> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    match raw {
        Origin::Default => {}
        Origin::Sandbox(row) => {
            sandbox_perp::record(&mut tx, symbol, at, received, row, price, index).await?
        }
        Origin::Dual(q) => {
            if let Some(status) = dual::record(&mut tx, symbol, q).await? {
                tx.rollback().await?;
                return Ok(status);
            }
        }
    }
    let added=sqlx::query("INSERT INTO perp_reference_quotes(symbol,observed_ms,mark_price,index_price,received_ms)
        SELECT ?1,?2,?3,?4,?5 WHERE ?2>COALESCE((SELECT MAX(observed_ms) FROM mark_samples WHERE symbol=?1),0)
        AND ?2>COALESCE((SELECT MAX(observed_ms) FROM perp_risk_waiting_marks WHERE symbol=?1),0)
        ON CONFLICT(symbol,observed_ms) DO NOTHING")
        .bind(symbol).bind(at).bind(price).bind(index).bind(received).execute(&mut *tx).await?.rows_affected();
    if added == 0 {
        let prior: Option<(bool, bool)> = sqlx::query_as(
            "SELECT mark_price=?3 AND index_price=?4,
            EXISTS(SELECT 1 FROM perp_risk_waiting_marks WHERE symbol=?1 AND observed_ms=?2)
            FROM perp_reference_quotes WHERE symbol=?1 AND observed_ms=?2",
        )
        .bind(symbol)
        .bind(at)
        .bind(price)
        .bind(index)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        return Ok(match prior {
            Some((false, _)) => "conflict",
            None => "out_of_order",
            Some((true, true)) => "queued",
            Some((true, false)) => "ok",
        });
    }
    let mut attempt = tx.begin().await?;
    let outcome: Result<bool> = async {
        crate::perp_funding::advance(&mut attempt, received).await?;
        crate::position_risk::index_pending(&mut attempt, None).await?;
        clearing::ingest(&mut attempt, symbol, price, at, received).await
    }
    .await;
    let traded = match outcome {
        Ok(changed) => {
            attempt.commit().await?;
            changed
        }
        Err(err) => {
            attempt.rollback().await?;
            clearing::queue_observation(&mut tx, symbol, price, at, received, now_ms() + 350)
                .await?;
            tx.commit().await?;
            return Err(err);
        }
    };
    let accepted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mark_samples WHERE symbol=? AND observed_ms=?)",
    )
    .bind(symbol)
    .bind(at)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    if traded {
        app.streams.wake("perp", symbol);
    }
    if accepted {
        publish_mark(app, symbol);
    }
    Ok(if accepted { "ok" } else { "queued" })
}

pub async fn perp(c: &mut SqliteConnection, symbol: &str) -> Result<Option<(i64, i64, i64)>> {
    Ok(sqlx::query_as("SELECT m.price,m.observed_ms,q.index_price FROM
        (SELECT symbol,price,observed_ms FROM mark_samples WHERE symbol=? ORDER BY observed_ms DESC LIMIT 1) m
        JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms AND q.mark_price=m.price")
        .bind(symbol).fetch_optional(c).await?)
}
pub async fn spot(c: &mut SqliteConnection, symbol: &str) -> Result<Option<(i64, i64)>> {
    Ok(sqlx::query_as("SELECT price,observed_ms FROM spot_reference_samples WHERE symbol=? ORDER BY observed_ms DESC LIMIT 1")
        .bind(symbol).fetch_optional(c).await?)
}
pub async fn fresh_spot(c: &mut SqliteConnection, symbol: &str) -> Result<(i64, i64)> {
    spot(c, symbol)
        .await?
        .filter(|(_, t)| fresh_mark(*t))
        .ok_or_else(|| unavailable("现货参考行情未更新，暂缓涉及价格风险的操作"))
}
pub async fn fresh_for_venue(
    c: &mut SqliteConnection,
    venue: &str,
    symbol: &str,
) -> Result<(i64, i64)> {
    if venue == "perp" {
        fresh_stored_mark(c, symbol).await
    } else {
        fresh_spot(c, symbol).await
    }
}

// Only values from these fixed relations may be interpolated into chart SQL.
pub fn series_table(source: &str) -> Option<&'static str> {
    match source {
        "venue-mark" => Some("mark_samples"),
        "venue-margin-mark" => Some("spot_reference_history"),
        "venue-index" => Some("perp_index_samples"),
        _ => None,
    }
}

pub async fn settlement_mark(
    c: &mut SqliteConnection,
    symbol: &str,
    end: i64,
    through: i64,
) -> Result<Option<(i64, i64)>> {
    let switched: i64 =
        sqlx::query_scalar("SELECT switched_ms FROM reference_cutovers WHERE symbol=?")
            .bind(symbol)
            .fetch_one(&mut *c)
            .await?;
    let table = if end <= switched {
        "mark_samples"
    } else {
        "accepted_perp_quotes"
    };
    Ok(sqlx::query_as(&format!("SELECT price,observed_ms FROM {table} WHERE symbol=? AND observed_ms BETWEEN ? AND ? ORDER BY observed_ms DESC LIMIT 1"))
        .bind(symbol).bind(end-90_000).bind(end.min(through)).fetch_optional(c).await?)
}
