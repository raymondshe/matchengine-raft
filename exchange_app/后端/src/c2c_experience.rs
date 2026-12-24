use crate::core::*;
use axum::http::StatusCode;
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_experience_epoch','c2c_experience','c2c_ad_limits','c2c_order_eligibility')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_experience_ad_receipts') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.orderLimits')='object' OR json_type(result,'$.offerQuote.orderLimits')='object')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    let intact = match tables {
        0 => !sqlx::query_scalar::<_, bool>(USED).fetch_one(&mut *c).await?,
        4 => sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM c2c_experience_epoch WHERE singleton=1 AND through_event<=(SELECT COALESCE(max(seq),0) FROM c2c_order_events))")
            .fetch_one(&mut *c).await?,
        _ => false,
    };
    ensure(intact, "C2C 成交条件数据不完整，请核对备份")?;
    sqlx::raw_sql(include_str!("../c2c_experience.sql"))
        .execute(&mut *c)
        .await?;
    if tables == 0 {
        sqlx::query(
            "INSERT INTO c2c_experience_epoch SELECT 1,COALESCE(MAX(seq),0) FROM c2c_order_events",
        )
        .execute(&mut *c)
        .await?;
        sqlx::query("INSERT INTO c2c_experience(uid,event,completed) SELECT uid,0,count(*) FROM (
            SELECT buyer uid FROM p2p_orders WHERE state='filled' UNION ALL SELECT seller FROM p2p_orders WHERE state='filled') GROUP BY uid")
            .execute(c).await?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}
impl Limits {
    pub fn read(value: Option<&Value>, previous: Option<Self>) -> Result<Self> {
        let Some(v) = value else {
            return Ok(previous.unwrap_or_default());
        };
        let parsed: Self = serde_json::from_value(v.clone())
            .map_err(|_| bad("成交单数须为非负整数，可留空上限"))?;
        ensure(
            parsed.max.is_none_or(|max| max >= parsed.min),
            "最高成交单数须大于或等于最低单数",
        )?;
        Ok(parsed)
    }
    pub fn from_row(row: &SqliteRow) -> Self {
        Self {
            min: row
                .get::<Option<u32>, _>("min_completed")
                .unwrap_or_default(),
            max: row.get("max_completed"),
        }
    }
    pub fn restricted(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
    pub fn accepts(self, completed: i64) -> bool {
        completed >= i64::from(self.min) && self.max.is_none_or(|max| completed <= i64::from(max))
    }
    pub fn attach(self, target: &mut Value) {
        if self.restricted().is_some() {
            target["orderLimits"] = json!(self);
        }
    }
    pub fn format_ad(ad: &mut Value) {
        if let Some(fields) = ad.as_object_mut() {
            let bound = |v: Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
            let min = fields.remove("min_completed").and_then(bound).unwrap_or(0);
            let max = fields.remove("max_completed").and_then(bound);
            Self { min, max }.attach(ad);
        }
    }
}
pub async fn completed(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT completed FROM c2c_experience_now WHERE uid=?")
            .bind(uid)
            .fetch_one(c)
            .await?,
    )
}
pub async fn check(c: &mut SqliteConnection, taker: &str, limits: Limits) -> Result<()> {
    if limits.restricted().is_some() && !limits.accepts(completed(c, taker).await?) {
        return Err(Error(
            StatusCode::CONFLICT,
            "当前累计完成的 C2C 单数不符合此广告条件，请重新选择报价".into(),
        ));
    }
    Ok(())
}
pub async fn receipt(c: &mut SqliteConnection, id: &str, viewer: &User) -> Result<Option<Value>> {
    let row=sqlx::query("SELECT taker,completed,min_completed,max_completed FROM c2c_order_eligibility WHERE order_id=?").bind(id).fetch_optional(c).await?;
    Ok(row.map(|r| {
        let mut approved = json!({"limits":Limits::from_row(&r),"eligible":true});
        if viewer.role == "admin" || viewer.id == r.get::<&str, _>("taker") {
            approved["completed"] = json!(r.get::<i64, _>("completed").to_string());
        }
        approved
    }))
}
pub async fn audit(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let tables: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if tables == 0 {
        let needed: bool = sqlx::query_scalar(USED).fetch_one(&mut *c).await?;
        if needed {
            emit(json!({"checks":["experience_schema"]}));
        }
        return Ok((0, 0, i64::from(needed)));
    }
    if tables != 4 {
        emit(json!({"checks":["experience_schema"]}));
        return Ok((0, 0, 1));
    }
    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM c2c_ad_limits WHERE min_completed>0 OR max_completed IS NOT NULL),(SELECT count(*) FROM c2c_order_eligibility)").fetch_one(&mut *c).await?;
    let mut rows = sqlx::query(include_str!("c2c_experience_checks.sql")).fetch(c);
    let mut differences = 0;
    while let Some(row) = rows.try_next().await? {
        emit(
            json!({"checks":[row.get::<&str,_>("issue")],"user":row.get::<Option<&str>,_>("uid"),"order":row.get::<Option<&str>,_>("order_id")}),
        );
        differences += 1;
    }
    Ok((counts.0, counts.1, differences))
}
