use crate::core::*;
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqliteConnection;

pub const MODES: [&str; 8] = [
    "OPPONENT",
    "OPPONENT_5",
    "OPPONENT_10",
    "OPPONENT_20",
    "QUEUE",
    "QUEUE_5",
    "QUEUE_10",
    "QUEUE_20",
];

#[derive(Clone, Copy)]
pub struct Mode(&'static str);

impl Mode {
    fn parse(name: &str) -> Result<Self> {
        MODES
            .iter()
            .copied()
            .find(|m| *m == name)
            .map(Self)
            .ok_or_else(|| bad("请选择对手价或排队价的第 1、5、10 或 20 档"))
    }
    pub fn name(self) -> &'static str {
        self.0
    }
    pub fn read(v: &Value, venue: &str, kind: &str) -> Result<Option<Self>> {
        if v.get("priceMatch").is_none() {
            return Ok(None);
        }
        ensure(
            venue == "perp" && kind == "limit",
            "盘口取价仅支持合约限价委托",
        )?;
        ensure(
            v.get("price").is_none() && v.get("chartPrice").is_none(),
            "盘口取价和指定价格不能同时提交",
        )?;
        Ok(Some(Self::parse(text(v, "priceMatch", 16)?)?))
    }
    async fn quote(self, c: &mut SqliteConnection, symbol: &str, side: &str) -> Result<Quote> {
        let opponent = self.0.starts_with("OPPONENT");
        let book_side = if (side == "buy") == opponent {
            "sell"
        } else {
            "buy"
        };
        let level = match self.0.split_once('_').map(|(_, n)| n) {
            Some("20") => 20,
            Some("10") => 10,
            Some("5") => 5,
            _ => 1,
        };
        let (prices, revision, at) = book_prices(c, "perp", symbol, book_side, level, None).await?;
        let price = *prices.last().unwrap();
        let snapshot = json!({"source":"venue-perp","symbol":symbol,"side":side,"bookSide":book_side,
            "priceMatch":self.name(),"level":level,"price":fmt(price),"atMs":at,"bookRevision":revision.to_string(),
            "levels":prices.into_iter().map(fmt).collect::<Vec<_>>()});
        Ok(Quote { price, snapshot })
    }
}
/// Read distinct occupied prices and the corresponding revision in the caller's transaction.
pub(super) async fn book_prices(
    c: &mut SqliteConnection,
    venue: &str,
    symbol: &str,
    side: &str,
    level: usize,
    replacing: Option<(&str, i64)>,
) -> Result<(Vec<i64>, i64, i64)> {
    let at = now_ms();
    let overdue = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM order_deadlines WHERE active=1 AND good_till_ms<=?)",
    )
    .bind(at)
    .fetch_one(&mut *c)
    .await?;
    let sort = if side == "buy" { "DESC" } else { "ASC" };
    let live = "SELECT 1 FROM orders o JOIN users u ON u.id=o.uid WHERE o.venue=l.venue
        AND o.symbol=l.symbol AND o.side=l.side AND o.state='open' AND o.price=l.price
        AND o.remaining>0 AND u.frozen=0 AND u.banned=0";
    let filter = if overdue {
        let omit = if replacing.is_some() {
            " AND o.id<>?6"
        } else {
            ""
        };
        format!(
            " AND EXISTS({live}{omit} AND NOT EXISTS(SELECT 1 FROM order_deadlines d
            WHERE d.order_id=o.id AND d.active=1 AND d.good_till_ms<=?5))"
        )
    } else if replacing.is_some() {
        format!(" AND (l.price<>?5 OR EXISTS({live} AND o.id<>?6))")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT l.price FROM depth_levels l WHERE l.venue=?1 AND l.symbol=?2
        AND l.side=?3{filter} ORDER BY l.price {sort} LIMIT ?4"
    );
    let mut query = sqlx::query_scalar::<_, i64>(&sql)
        .bind(venue)
        .bind(symbol)
        .bind(side)
        .bind(level as i64);
    if overdue {
        query = query.bind(at);
        if let Some((id, _)) = replacing {
            query = query.bind(id);
        }
    } else if let Some((id, price)) = replacing {
        query = query.bind(price).bind(id);
    }
    let prices = query.fetch_all(&mut *c).await?;
    ensure(
        prices.len() == level,
        &format!(
            "本站{}{}盘只有 {} 档，无法按第 {level} 档取价",
            if venue == "spot" { "现货" } else { "合约" },
            if side == "buy" { "买" } else { "卖" },
            prices.len()
        ),
    )?;
    let revision =
        sqlx::query_scalar("SELECT revision FROM depth_books WHERE venue=? AND symbol=?")
            .bind(venue)
            .bind(symbol)
            .fetch_one(c)
            .await?;
    Ok((prices, revision, at))
}
pub struct Quote {
    pub price: i64,
    pub snapshot: Value,
}
pub fn read_snapshot(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).map_err(|_| unavailable("盘口快照暂不可读取"))
}
impl Quote {
    pub async fn save(&self, c: &mut SqliteConnection, id: &str, revision: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO order_price_matches(order_id,revision,mode,snapshot) VALUES(?,?,?,?)",
        )
        .bind(id)
        .bind(revision)
        .bind(self.snapshot["priceMatch"].as_str())
        .bind(self.snapshot.to_string())
        .execute(c)
        .await?;
        Ok(())
    }
}
pub async fn resolve(
    c: &mut SqliteConnection,
    v: &Value,
    venue: &str,
    kind: &str,
    symbol: &str,
    side: &str,
) -> Result<(i64, Option<Quote>)> {
    if let Some(mode) = Mode::read(v, venue, kind)? {
        let quote = mode.quote(c, symbol, side).await?;
        Ok((quote.price, Some(quote)))
    } else {
        Ok((number(v, "price")?, None))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Preview {
    symbol: String,
    side: String,
    price_match: String,
}
pub async fn preview(State(a): State<App>, Query(q): Query<Preview>) -> Result<Json<Value>> {
    ensure(
        BASES.contains(&q.symbol.as_str()) && matches!(q.side.as_str(), "buy" | "sell"),
        "合约市场或委托方向无效",
    )?;
    let mode = Mode::parse(&q.price_match)?;
    let mut tx = a.db.begin().await?;
    let quote = mode.quote(&mut tx, &q.symbol, &q.side).await?;
    tx.commit().await?;
    Ok(Json(quote.snapshot))
}

pub async fn audit(path: &std::path::Path) -> Result<()> {
    use futures_util::TryStreamExt;
    use sqlx::{Row, sqlite::SqliteConnectOptions};
    let pool =
        sqlx::SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = pool.begin().await?;
    let has_conditional: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='perp_conditional_orders')",
    )
    .fetch_one(&mut *tx)
    .await?;
    let children = if has_conditional {
        "UNION ALL SELECT uid,child,price_match FROM perp_conditional_orders WHERE child IS NOT NULL AND price_match IS NOT NULL"
    } else {
        ""
    };
    let reconciliation = include_str!("price_match_audit.sql")
        .replace("/* additional approved children */", children);
    let mut mismatches: i64 = sqlx::query_scalar(&reconciliation)
        .fetch_one(&mut *tx)
        .await?;
    let mut count = 0;
    let mut rows=sqlx::query("SELECT m.*,o.side,o.symbol,o.venue,o.kind,b.revision AS book_revision,
        CASE WHEN m.revision=0 THEN COALESCE((SELECT old_price FROM order_amendments WHERE uid=o.uid AND original=o.id ORDER BY seq LIMIT 1),o.price)
        ELSE a.new_price END accepted_price FROM order_price_matches m LEFT JOIN orders o ON o.id=m.order_id
        LEFT JOIN order_amendments a ON a.seq=m.revision AND a.result_order=o.id
        LEFT JOIN depth_books b ON b.venue=o.venue AND b.symbol=o.symbol").fetch(&mut *tx);
    while let Some(row) = rows.try_next().await? {
        count += 1;
        let mode: &str = row.get("mode");
        let q: Value =
            serde_json::from_str(row.get("snapshot")).map_err(|_| bad("盘口快照损坏"))?;
        let side = row.get::<Option<&str>, _>("side");
        let asks = (side == Some("buy")) == mode.starts_with("OPPONENT");
        let rank = mode
            .split_once('_')
            .map_or(Some(1), |(_, n)| n.parse::<usize>().ok());
        let levels = q["levels"].as_array().and_then(|xs| {
            xs.iter()
                .map(|x| fixed(x.as_str()?).ok())
                .collect::<Option<Vec<_>>>()
        });
        let valid = levels.is_some_and(|xs| {
            !xs.is_empty()
                && Some(xs.len()) == rank
                && xs.iter().all(|p| p % 1_000_000 == 0)
                && xs
                    .windows(2)
                    .all(|p| if asks { p[0] < p[1] } else { p[0] > p[1] })
                && xs.last().copied() == row.get::<Option<i64>, _>("accepted_price")
                && q["price"] == fmt(*xs.last().unwrap())
        });
        if !valid
            || q["source"] != "venue-perp"
            || row.get::<Option<&str>, _>("venue") != Some("perp")
            || row.get::<Option<&str>, _>("kind") != Some("limit")
            || q["side"].as_str() != side
            || q["symbol"].as_str() != row.get::<Option<&str>, _>("symbol")
            || q["priceMatch"] != mode
            || q["bookSide"] != if asks { "sell" } else { "buy" }
            || q["level"].as_u64() != rank.map(|r| r as u64)
            || q["atMs"].as_i64().is_none_or(|t| t <= 0)
            || q["bookRevision"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .is_none_or(|r| {
                    r < 1 || r > row.get::<Option<i64>, _>("book_revision").unwrap_or(0)
                })
        {
            mismatches += 1;
        }
    }
    println!("{}", json!({"snapshots":count,"mismatches":mismatches}));
    ensure(mismatches == 0, "盘口快照、委托限价与受理回执不一致")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn unswept_deadlines_exclude_only_levels_without_a_live_order() {
        let mut c = SqliteConnection::connect(":memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE orders(id,uid,venue,symbol,side,state,price,remaining);
            CREATE TABLE users(id,frozen,banned);
            CREATE TABLE order_deadlines(order_id,good_till_ms,active);
            CREATE TABLE depth_levels(venue,symbol,side,price INTEGER);
            CREATE TABLE depth_books(venue,symbol,revision);
            INSERT INTO depth_books VALUES('perp','SOL',9);
            INSERT INTO users VALUES('maker',0,0);
            INSERT INTO depth_levels VALUES('perp','SOL','sell',10000000000),('perp','SOL','sell',10100000000);
            INSERT INTO orders VALUES('a','maker','perp','SOL','sell','open',10000000000,1),
                ('b','maker','perp','SOL','sell','open',10100000000,1),('c','maker','perp','SOL','sell','open',10100000000,1);
            INSERT INTO order_deadlines VALUES('a',1000,1),('b',1000,1);").execute(&mut c).await.unwrap();
        let mode = Mode::parse("OPPONENT").unwrap();
        assert_eq!(
            mode.quote(&mut c, "SOL", "buy").await.unwrap().price,
            101 * SCALE
        );
        sqlx::query("UPDATE users SET frozen=1")
            .execute(&mut c)
            .await
            .unwrap();
        assert!(mode.quote(&mut c, "SOL", "buy").await.is_err());
    }
}
