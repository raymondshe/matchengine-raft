use crate::core::*;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod feed;
pub const TTL: i64 = 180;
const TABLES: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('c2c_price_samples','c2c_float_ads','c2c_float_dispatch','c2c_float_orders','c2c_float_change_rates','c2c_float_fixed_editions')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_floating_ad_command') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.floatingPrice')='object')";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let count: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if count != 6 {
        ensure(
            count == 0
                && !sqlx::query_scalar::<_, bool>(EVIDENCE)
                    .fetch_one(&mut *c)
                    .await?,
            "浮动广告定价凭证缺失",
        )?;
    }
    sqlx::raw_sql(include_str!("../c2c_floating.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn changed() -> Error {
    Error(
        StatusCode::CONFLICT,
        "浮动广告报价或参考价已变化，请刷新后重新核对".into(),
    )
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Price {
    pub basis_points: i64,
    pub as_of: i64,
    rate: String,
    source: String,
}
impl Price {
    pub fn from_row(r: &SqliteRow) -> Self {
        Self {
            basis_points: r.get("bps"),
            as_of: r.get("asof"),
            rate: fmt(r.get("rate")),
            source: r.get("source"),
        }
    }
    pub fn price(&self) -> Result<i64> {
        ensure(
            (1..=100000).contains(&self.basis_points),
            "浮动比例须在 0.01% 至 1000% 之间",
        )?;
        let rate = fixed(&self.rate)?;
        ensure(rate <= 10_000_000_000_000, "参考汇率超出可计价范围")?;
        let cent =
            (i128::from(rate) * i128::from(self.basis_points) + 5_000_000_000) / 10_000_000_000;
        ensure(cent > 0, "参考价与浮动比例不足以形成一分钱的报价")?;
        Ok((cent as i64) * crate::c2c_pricing::CENT)
    }
    pub fn attach(&self, value: &mut Value) {
        value["floatingPrice"] = json!(self);
    }
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Rule {
    Fixed,
    Floating {
        #[serde(rename = "basisPoints")]
        bps: i64,
        #[serde(rename = "asOf")]
        asof: i64,
    },
}
pub async fn rule(
    c: &mut SqliteConnection,
    v: &Value,
    previous: Option<&Price>,
) -> Result<Option<Price>> {
    let Some(input) = v.get("pricing") else {
        if previous.is_some() {
            return Err(changed());
        }
        return Ok(None);
    };
    let rule =
        serde_json::from_value::<Rule>(input.clone()).map_err(|_| bad("广告定价参数无效"))?;
    let Rule::Floating { bps, asof } = rule else {
        return Ok(None);
    };
    ensure(v.get("price").is_none(), "浮动广告由参考价和比例计算单价")?;
    let row=sqlx::query("SELECT ? AS bps,s.* FROM c2c_latest_reference s WHERE s.asof=? AND unixepoch()>=s.asof AND unixepoch()<s.asof+180")
        .bind(bps).bind(asof).fetch_optional(c).await?.ok_or_else(changed)?;
    let terms = Price::from_row(&row);
    terms.price()?;
    Ok(Some(terms))
}
pub async fn stored(c: &mut SqliteConnection, ad: &str) -> Result<Option<Price>> {
    Ok(sqlx::query("SELECT f.bps,s.* FROM c2c_float_ads f JOIN c2c_price_samples s ON s.asof=f.applied WHERE f.ad=?")
        .bind(ad).fetch_optional(c).await?.as_ref().map(Price::from_row))
}
pub async fn issue(c: &mut SqliteConnection, ad: &str, price: i64) -> Result<Option<Price>> {
    // Keep the ad lookup on its unique index. Materializing all live ads for
    // each displayed price pins a reader snapshot even on a short market page.
    let row = sqlx::query(
        "SELECT f.bps,s.asof,s.rate,s.source FROM c2c_float_ads f
         LEFT JOIN c2c_latest_reference s ON unixepoch() BETWEEN s.asof AND s.asof+179
         WHERE f.ad=?",
    )
    .bind(ad)
    .fetch_optional(c)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<Option<i64>, _>("asof").is_none() {
        return Err(changed());
    }
    let terms = Price::from_row(&row);
    if terms.price().ok() != Some(price) {
        return Err(changed());
    }
    Ok(Some(terms))
}
pub async fn book(
    c: &mut SqliteConnection,
    order: &str,
    ad: &str,
    price: i64,
    approved: Option<&Price>,
) -> Result<Option<i64>> {
    let current = issue(&mut *c, ad, price).await?;
    match (current, approved) {
        (None, None) => Ok(None),
        (Some(now_price), Some(q))
            if q.basis_points == now_price.basis_points
                && q.price()? == price
                && q.source == now_price.source =>
        {
            let at=sqlx::query_scalar::<_,i64>("INSERT INTO c2c_float_orders(order_id,ad,quoted,accepted,at) SELECT ?,?,?,?,unixepoch() FROM c2c_price_samples
                WHERE asof=? AND rate=? AND source=? AND asof<=? AND unixepoch()>=asof AND unixepoch()<asof+180 RETURNING at")
                .bind(order).bind(ad).bind(q.as_of).bind(now_price.as_of).bind(q.as_of).bind(fixed(&q.rate)?).bind(&q.source).bind(now_price.as_of)
                .fetch_optional(c).await?;
            at.map(Some).ok_or_else(changed)
        }
        _ => Err(changed()),
    }
}
const ORDER_PRICE: &str = "SELECT f.bps,s.asof,s.rate,s.source,p.id order_id,k.result,
  (SELECT e.price FROM c2c_order_events e WHERE e.order_id=p.id ORDER BY e.seq LIMIT 1) booked
  FROM c2c_float_ads f JOIN p2p_orders p ON p.ad=f.ad LEFT JOIN c2c_float_orders o ON o.order_id=p.id AND o.ad=p.ad
  LEFT JOIN c2c_price_samples s ON s.asof=o.quoted
  LEFT JOIN c2c_express_approvals x ON x.order_id=p.id LEFT JOIN c2c_offer_receipts z ON z.order_id=p.id
  LEFT JOIN commands k ON k.uid=coalesce(x.taker,z.taker) AND k.nonce=coalesce(x.nonce,z.nonce)";
fn checked_receipt(row: &SqliteRow) -> Option<Price> {
    row.get::<Option<i64>, _>("asof")?;
    let p = Price::from_row(row);
    let ack = serde_json::from_str::<Value>(row.get::<Option<&str>, _>("result")?).ok()?;
    (ack["id"] == row.get::<&str, _>("order_id")
        && ack["floatingPrice"] == json!(p)
        && row.get::<Option<i64>, _>("booked") == Some(p.price().ok()?))
    .then_some(p)
}
pub async fn receipt(c: &mut SqliteConnection, order: &str) -> Result<Option<Price>> {
    let row = sqlx::query(&format!("{ORDER_PRICE} WHERE p.id=?"))
        .bind(order)
        .fetch_optional(c)
        .await?;
    row.map(|r| checked_receipt(&r).ok_or_else(|| unavailable("浮动成交单价与原报价回执不一致")))
        .transpose()
}
