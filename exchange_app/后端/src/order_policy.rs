use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::SqliteConnection;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Rest,
    Immediate,
    Full,
    Maker,
}

impl Policy {
    pub fn read(venue: &str, kind: &str, order: &Value) -> Result<Self> {
        let tif = order.get("timeInForce");
        match (kind, tif) {
            ("market", None) => Ok(Self::Immediate),
            ("limit_maker", None) if venue == "spot" => Ok(Self::Maker),
            ("limit", None) => Ok(Self::Rest),
            ("limit", Some(v)) => match v.as_str() {
                Some("GTC") => Ok(Self::Rest),
                Some("GTD") if matches!(venue, "spot" | "perp") => Ok(Self::Rest),
                Some("IOC") => Ok(Self::Immediate),
                Some("FOK") => Ok(Self::Full),
                Some("GTX") if venue == "perp" => Ok(Self::Maker),
                _ => Err(bad("当前市场不支持此限价委托有效方式")),
            },
            _ => Err(bad("委托类型与有效方式不匹配")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Rest => "GTC",
            Self::Immediate => "IOC",
            Self::Full => "FOK",
            Self::Maker => "POST_ONLY",
        }
    }
}

/// Indexed upper bound only. Own or ineligible makers can still invalidate an FOK
/// during matching, so successful preflight never authorizes a partial settlement.
pub async fn sufficient_depth(
    c: &mut SqliteConnection,
    venue: &str,
    symbol: &str,
    side: &str,
    low: i64,
    high: i64,
    quantity: i64,
) -> Result<bool> {
    // Public levels omit hidden reserves. Use the transactional FOK trial
    // in any range where an iceberg might replenish during this order.
    if venue == "spot" && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM orders WHERE state='open' AND iceberg_qty>0 AND symbol=? AND side=? AND price BETWEEN ? AND ?)"
    ).bind(symbol).bind(side).bind(low).bind(high).fetch_one(&mut *c).await? {
        return Ok(true);
    }
    let mut rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT units,atoms FROM depth_levels WHERE venue=? AND symbol=? AND side=? AND price BETWEEN ? AND ?",
    ).bind(venue).bind(symbol).bind(side).bind(low).bind(high).fetch(c);
    let mut needed = i128::from(quantity);
    while let Some((units, atoms)) = rows.try_next().await? {
        needed -= i128::from(units) * i128::from(SCALE) + i128::from(atoms);
        if needed <= 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
