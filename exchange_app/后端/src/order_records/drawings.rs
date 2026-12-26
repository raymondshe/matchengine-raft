use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub(super) struct Anchor<'a> {
    tool: &'a str,
    point: i64,
    at: i64,
}
impl<'a> Anchor<'a> {
    pub(super) fn read(v: &'a Value, open: i64, interval: &str) -> Result<Self> {
        ensure(
            v.as_object().is_some_and(|o| o.len() == 3),
            "画线锚点字段无效",
        )?;
        let tool = text(v, "tool", 32)?;
        let count = match tool {
            "horizontalStraightLine" | "verticalStraightLine" => 1,
            "priceChannelLine" | "parallelStraightLine" => 3,
            "exchangeRangeRuler" | "segment" | "fibonacciLine" | "rayLine" | "straightLine"
            | "horizontalRayLine" => 2,
            _ => return Err(bad("未知画线工具")),
        };
        let point = v["point"]
            .as_i64()
            .filter(|i| (0..count).contains(i))
            .ok_or_else(|| bad("锚点编号无效"))?;
        let (_, end) = crate::candle_trades::window(open, interval)?;
        let at = v["atMs"]
            .as_i64()
            .filter(|at| *at % 1000 == 0 && (open..end * 1000).contains(at) && *at <= now_ms())
            .ok_or_else(|| bad("锚点时间与取价 K 线不符"))?;
        Ok(Self { tool, point, at })
    }
    pub(super) fn json(&self) -> Value {
        json!({"tool":self.tool,"point":self.point,"atMs":self.at})
    }
    pub(super) async fn save(self, c: &mut SqliteConnection, order: &str) -> Result<()> {
        sqlx::query("INSERT INTO order_chart_drawings(order_id,tool,point,at_ms) VALUES(?,?,?,?)")
            .bind(order)
            .bind(self.tool)
            .bind(self.point)
            .bind(self.at)
            .execute(c)
            .await?;
        Ok(())
    }
}

const RECORD:&str="SELECT p.source,p.interval,p.open_ms,p.price,o.symbol,d.tool,d.point,d.at_ms
    FROM order_chart_drawings d JOIN order_chart_origins p USING(order_id) JOIN orders o ON o.id=d.order_id WHERE d.order_id=?";
fn receipt(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({"source":r.get::<&str,_>("source"),"interval":r.get::<&str,_>("interval"),"openTime":r.get::<i64,_>("open_ms"),
    "field":"drawing","price":fmt(r.get("price")),"symbol":format!("{}USDT",r.get::<&str,_>("symbol")),
    "drawing":{"tool":r.get::<&str,_>("tool"),"point":r.get::<i64,_>("point"),"atMs":r.get::<i64,_>("at_ms")}})
}
pub(crate) async fn detail(c: &mut SqliteConnection, order: &str) -> Result<Option<Value>> {
    match sqlx::query(RECORD).bind(order).fetch_optional(c).await {
        Ok(row) => Ok(row.as_ref().map(receipt)),
        Err(sqlx::Error::Database(e)) if e.message() == "no such table: order_chart_drawings" => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
pub(crate) async fn inspect(c: &mut SqliteConnection) -> Result<(i64, i64)> {
    let signed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM commands WHERE json_extract(result,'$.chartPrice.field')='drawing'",
    )
    .fetch_one(&mut *c)
    .await?;
    let schema:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('order_chart_drawings','chart_drawing_insert','chart_drawing_no_update','chart_drawing_no_delete','chart_drawing_keep_origin','chart_drawing_retain_origin','chart_drawing_no_replace_origin','chart_drawing_receipts')").fetch_one(&mut *c).await?;
    if schema == 0 {
        return Ok((0, signed));
    }
    if schema != 8 {
        return Ok((0, 1));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM order_chart_drawings")
        .fetch_one(&mut *c)
        .await?;
    let mut errors = (count - signed).abs();
    let mut rows = sqlx::query(include_str!("drawing_receipts.sql")).fetch(c);
    while let Some(r) = rows.try_next().await? {
        let origin = receipt(&r);
        let signed = r
            .get::<Option<&str>, _>("result")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if r.get::<&str, _>("field") != "cursor"
            || r.get::<Option<&str>, _>("signer") != Some(r.get("uid"))
            || signed.as_ref().map(|v| &v["chartPrice"]) != Some(&origin)
            || Anchor::read(&origin["drawing"], r.get("open_ms"), r.get("interval")).is_err()
        {
            errors += 1
        }
    }
    Ok((count, errors))
}
