use crate::{core::*, position_exits::PriceEvent};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::BTreeMap;

const ONE_BASIS_POINT: i64 = SCALE / 100;

pub struct Terms {
    activation: Option<i64>,
    bps: i64,
}
impl Terms {
    pub fn read(body: &Value, long: bool, reference: i64) -> Result<Self> {
        let rate = number(body, "callbackRate")?;
        ensure(
            rate % ONE_BASIS_POINT == 0 && (10..=2000).contains(&(rate / ONE_BASIS_POINT)),
            "回调比例须为 0.1% 至 20%，最多两位小数",
        )?;
        let activation = if body["activationPrice"].is_null() {
            None
        } else {
            let price = number(body, "activationPrice")?;
            ensure(price % 1_000_000 == 0, "激活价最小变动为 0.01 USDT")?;
            ensure(
                if long {
                    price > reference
                } else {
                    price < reference
                },
                "多仓卖出激活价须高于当前参考价，空仓买入激活价须低于当前参考价",
            )?;
            Some(price)
        };
        Ok(Self {
            activation,
            bps: rate / ONE_BASIS_POINT,
        })
    }

    pub async fn enroll(
        &self,
        c: &mut SqliteConnection,
        seq: i64,
        sample: PriceEvent,
        now: i64,
    ) -> Result<()> {
        let (symbol, working, long): (String, String, bool) = sqlx::query_as(
            "SELECT symbol,working,is_long FROM exit_plans WHERE seq=? AND strategy='trailing'",
        )
        .bind(seq)
        .fetch_one(&mut *c)
        .await?;
        let band = if self.activation.is_none() {
            Some(band(c, &symbol, &working, long, self.bps, sample.price).await?)
        } else {
            None
        };
        sqlx::query("INSERT INTO trailing_terms(plan_seq,symbol,working,is_long,bps,activation,reference_price,reference_ms,reference_seq,band,activated_price,activated_ms,activated_seq)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(seq).bind(symbol).bind(working).bind(long).bind(self.bps).bind(self.activation)
            .bind(sample.price).bind(sample.at).bind(sample.seq).bind(band)
            .bind(band.map(|_|sample.price)).bind(band.map(|_|now)).bind(band.and(sample.seq))
            .execute(c).await?;
        Ok(())
    }
}

// The floor for a sell and the ceiling for a buy give the exact comparisons
// against an eight-decimal observation, even when the unrounded threshold is between atoms.
pub(crate) fn stop_price(extreme: i64, long: bool, bps: i64) -> i64 {
    let factor = if long { 10_000 - bps } else { 10_000 + bps };
    let product = i128::from(extreme) * i128::from(factor);
    ((product + if long { 0 } else { 9_999 }) / 10_000) as i64
}

pub(crate) async fn band(
    c: &mut SqliteConnection,
    symbol: &str,
    working: &str,
    long: bool,
    bps: i64,
    price: i64,
) -> Result<i64> {
    if let Some(id)=sqlx::query_scalar("SELECT id FROM trailing_bands WHERE symbol=? AND working=? AND is_long=? AND bps=? AND extreme=?")
        .bind(symbol).bind(working).bind(long).bind(bps).bind(price).fetch_optional(&mut *c).await? {
        return Ok(id)
    }
    Ok(sqlx::query(
        "INSERT INTO trailing_bands(symbol,working,is_long,bps,extreme,stop) VALUES(?,?,?,?,?,?)",
    )
    .bind(symbol)
    .bind(working)
    .bind(long)
    .bind(bps)
    .bind(price)
    .bind(stop_price(price, long, bps))
    .execute(c)
    .await?
    .last_insert_rowid())
}

pub async fn advance(
    c: &mut SqliteConnection,
    symbol: &str,
    working: &str,
    event: &PriceEvent,
) -> Result<()> {
    let rows: Vec<(bool,i64,bool,i64)>=sqlx::query_as("SELECT 0,id,is_long,bps FROM trailing_bands
        WHERE symbol=?1 AND working=?2 AND is_long=1 AND extreme<?3
        UNION ALL SELECT 0,id,is_long,bps FROM trailing_bands WHERE symbol=?1 AND working=?2 AND is_long=0 AND extreme>?3
        UNION ALL SELECT 1,plan_seq,is_long,bps FROM trailing_terms WHERE symbol=?1 AND working=?2 AND is_long=1 AND active=1 AND band IS NULL AND activation<=?3
        UNION ALL SELECT 1,plan_seq,is_long,bps FROM trailing_terms WHERE symbol=?1 AND working=?2 AND is_long=0 AND active=1 AND band IS NULL AND activation>=?3")
        .bind(symbol).bind(working).bind(event.price).fetch_all(&mut *c).await?;
    let mut activations: BTreeMap<(bool, i64), Vec<i64>> = BTreeMap::new();
    for (pending, id, long, bps) in rows {
        if pending {
            activations.entry((long, bps)).or_default().push(id);
            continue;
        }
        // Moving an existing band normally touches one row regardless of its number of owners.
        // A band that catches another band at the same price merges its members exactly once.
        let moved=sqlx::query("UPDATE trailing_bands SET extreme=?1,stop=?2 WHERE id=?3 AND NOT EXISTS(
            SELECT 1 FROM trailing_bands WHERE symbol=?4 AND working=?5 AND is_long=?6 AND bps=?7 AND extreme=?1)")
            .bind(event.price).bind(stop_price(event.price,long,bps)).bind(id).bind(symbol).bind(working).bind(long).bind(bps)
            .execute(&mut *c).await?;
        if moved.rows_affected() == 0 {
            let target = band(c, symbol, working, long, bps, event.price).await?;
            sqlx::query("UPDATE trailing_terms SET band=? WHERE band=?")
                .bind(target)
                .bind(id)
                .execute(&mut *c)
                .await?;
        }
    }
    for ((long, bps), plans) in activations {
        let target = band(c, symbol, working, long, bps, event.price).await?;
        sqlx::query(
            "UPDATE trailing_terms SET band=?,activated_price=?,activated_ms=?,activated_seq=?
            WHERE plan_seq IN (SELECT value FROM json_each(?)) AND active=1 AND band IS NULL",
        )
        .bind(target)
        .bind(event.price)
        .bind(event.at)
        .bind(event.seq)
        .bind(json!(plans).to_string())
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

pub fn describe(row: &SqliteRow) -> Value {
    json!({"callbackRate":fmt(row.get::<i64,_>("bps")*ONE_BASIS_POINT),
        "activationPrice":row.get::<Option<i64>,_>("activation").map(fmt),
        "referencePrice":fmt(row.get("reference_price")),"referenceMs":row.get::<i64,_>("reference_ms"),
        "referenceSeq":row.get::<Option<i64>,_>("reference_seq").map(|n|n.to_string()),
        "activatedPrice":row.get::<Option<i64>,_>("activated_price").map(fmt),"activatedMs":row.get::<Option<i64>,_>("activated_ms"),
        "activatedSeq":row.get::<Option<i64>,_>("activated_seq").map(|n|n.to_string()),
        "extreme":row.get::<Option<i64>,_>("trail_extreme").map(fmt),"stopPrice":row.get::<Option<i64>,_>("trail_stop").map(fmt)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn threshold_uses_exact_tick_comparisons_without_multiplication_overflow() {
        for price in [1, 99, 10_003, 9_994_567_889, MAX_FIXED] {
            for bps in [10, 11, 99, 100, 731, 2000] {
                let high = i128::from(price) * i128::from(10_000 + bps);
                let low = i128::from(price) * i128::from(10_000 - bps);
                let buy = i128::from(stop_price(price, false, bps));
                let sell = i128::from(stop_price(price, true, bps));
                assert!(buy * 10_000 >= high && (buy - 1) * 10_000 < high);
                assert!(sell * 10_000 <= low && (sell + 1) * 10_000 > low);
            }
        }
    }
}
