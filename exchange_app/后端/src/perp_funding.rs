use crate::{core::*, trade};
use futures_util::TryStreamExt;
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;

pub const INTERVAL: i64 = 8 * 60 * 60 * 1000;
pub const STEP: i64 = 5_000;
pub const SLOTS: i64 = INTERVAL / STEP;
pub const REQUIRED: i64 = SLOTS * 9 / 10;
pub const IMPACT: i64 = 2_000 * SCALE;
pub const INTEREST: i64 = 10_000; // +0.01% per eight hours
const DAMPER: i64 = 50_000;
pub const CAP: i64 = 750_000; // +/-0.75% per eight hours
const FRESH: i64 = 90_000;

fn next_end(at: i64) -> i64 {
    (at.div_euclid(INTERVAL) + 1) * INTERVAL
}
pub fn rate(premium: i64) -> i64 {
    (premium + (INTEREST - premium).clamp(-DAMPER, DAMPER)).clamp(-CAP, CAP)
}
pub fn average(r: &SqliteRow) -> Option<i64> {
    r.get::<i64, _>("weighted").checked_div(r.get("weights"))
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql(include_str!("../perp_funding.sql"))
        .execute(&mut *c)
        .await?;
    let has_watermark: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('perp_funding_periods') WHERE name='mark_watermark')")
        .fetch_one(&mut *c).await?;
    if !has_watermark {
        sqlx::query("ALTER TABLE perp_funding_periods ADD COLUMN mark_watermark INTEGER")
            .execute(&mut *c)
            .await?;
    }
    crate::funding_cover::install(c).await?;
    let ends = next_end(now_ms());
    for symbol in BASES {
        sqlx::query("INSERT OR IGNORE INTO perp_funding_windows(symbol,ends_ms) VALUES(?,?)")
            .bind(symbol)
            .bind(ends)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}

// Price and quantity use 1e-8 atoms. The marginal level can be taken fractionally:
// keep its quantity as a rational number until the final division to avoid bias.
#[derive(Default)]
struct Sweep {
    base: i128,
    spent: i128,
}
impl Sweep {
    fn level(&mut self, price: i64, units: i64, atoms: i64) -> Option<i64> {
        let size = i128::from(units) * i128::from(SCALE) + i128::from(atoms);
        let target = i128::from(IMPACT) * i128::from(SCALE);
        let left = target - self.spent;
        let price = i128::from(price);
        if size >= (left + price - 1) / price {
            Some((target * price / (self.base * price + left)) as i64)
        } else {
            self.base += size;
            self.spent += size * price;
            None
        }
    }
}
async fn impact(
    c: &mut SqliteConnection,
    symbol: &str,
    side: &str,
    index: i64,
) -> Result<Option<(i64, i64)>> {
    let order = if side == "buy" { "DESC" } else { "ASC" };
    let sql = format!(
        "SELECT price,units,atoms FROM depth_levels WHERE venue='perp' AND symbol=? AND side=?
        AND price BETWEEN ? AND ? ORDER BY price {order}"
    );
    let mut levels = sqlx::query(&sql)
        .bind(symbol)
        .bind(side)
        .bind(index - index / 10)
        .bind(index + index / 10)
        .fetch(c);
    let mut sweep = Sweep::default();
    let mut best = None;
    while let Some(r) = levels.try_next().await? {
        let p = r.get("price");
        let top = *best.get_or_insert(p);
        if let Some(result) = sweep.level(p, r.get("units"), r.get("atoms")) {
            return Ok(Some((top, result)));
        }
    }
    Ok(None)
}
struct Observation {
    quality: &'static str,
    index: Option<i64>,
    marked_ms: Option<i64>,
    bid: Option<i64>,
    ask: Option<i64>,
    premium: Option<i64>,
}
async fn observe(c: &mut SqliteConnection, symbol: &str, at: i64) -> Result<Observation> {
    let mut result = Observation {
        quality: "mark",
        index: None,
        marked_ms: None,
        bid: None,
        ask: None,
        premium: None,
    };
    let Some((_, t, index)) = trade::references::perp(c, symbol).await? else {
        return Ok(result);
    };
    if !(0..=FRESH).contains(&(at - t)) {
        return Ok(result);
    }
    result.index = Some(index);
    result.marked_ms = Some(t);
    let bid = impact(c, symbol, "buy", index).await?;
    let ask = impact(c, symbol, "sell", index).await?;
    result.bid = bid.map(|x| x.1);
    result.ask = ask.map(|x| x.1);
    result.quality = "depth";
    if let (Some((best_bid, b)), Some((best_ask, a))) = (bid, ask) {
        if best_bid >= best_ask {
            result.quality = "crossed";
        } else {
            result.premium = Some(mul((b - index).max(0) - (index - a).max(0), SCALE, index)?);
            result.quality = "sampled";
        }
    }
    Ok(result)
}
async fn sample(c: &mut SqliteConnection, at: i64) -> Result<()> {
    let slot = at.div_euclid(STEP) * STEP;
    let rows = sqlx::query(
        "SELECT symbol,ends_ms FROM perp_funding_windows w WHERE last_slot<? AND ends_ms>? AND NOT EXISTS(SELECT 1 FROM perp_admission_markets b WHERE b.symbol=w.symbol)",
    )
    .bind(slot)
    .bind(at)
    .fetch_all(&mut *c)
    .await?;
    for r in rows {
        let symbol = r.get("symbol");
        let weight = (slot - (r.get::<i64, _>("ends_ms") - INTERVAL)).div_euclid(STEP) + 1;
        if !(1..=SLOTS).contains(&weight) {
            continue;
        }
        let o = observe(c, symbol, at).await?;
        if let Some(p) = o.premium {
            sqlx::query("INSERT INTO perp_funding_observations(symbol,slot_ms,index_price,bid,ask,premium,observed_ms,marked_ms) VALUES(?,?,?,?,?,?,?,?)")
                .bind(symbol).bind(slot).bind(o.index).bind(o.bid).bind(o.ask).bind(p).bind(at).bind(o.marked_ms).execute(&mut *c).await?;
            sqlx::query("UPDATE perp_funding_windows SET last_good=?,samples=samples+1,weights=weights+?,weighted=weighted+? WHERE symbol=?")
                .bind(slot).bind(weight).bind(p*weight).bind(symbol).execute(&mut *c).await?;
        }
        sqlx::query("UPDATE perp_funding_windows SET last_slot=?,quality=?,index_price=?,bid=?,ask=? WHERE symbol=?")
            .bind(slot).bind(o.quality).bind(o.index).bind(o.bid).bind(o.ask).bind(symbol).execute(&mut *c).await?;
    }
    Ok(())
}

pub(super) fn fee(quantity: i64, mark: i64, rate: i64) -> Result<i64> {
    let nominal = i128::from(quantity) * i128::from(mark) / i128::from(SCALE);
    i64::try_from(nominal * i128::from(rate.abs()) / i128::from(SCALE))
        .map_err(|_| bad("资金费超出账本精度范围"))
}
async fn close_window(c: &mut SqliteConnection, r: &SqliteRow, at: i64) -> Result<()> {
    let symbol: &str = r.get("symbol");
    let ends: i64 = r.get("ends_ms");
    let samples: i64 = r.get("samples");
    let premium = average(r);
    // The source can deliver a newer observation timestamped just before the cutoff
    // after we have already settled. Pin what this writer could actually see.
    let watermark: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(observed_ms),0) FROM mark_samples WHERE symbol=?")
            .bind(symbol)
            .fetch_one(&mut *c)
            .await?;
    let quote = trade::references::settlement_mark(c, symbol, ends, watermark).await?;
    let state = if samples < REQUIRED || premium.is_none() {
        "coverage"
    } else if r.get::<i64, _>("last_good") < ends - FRESH {
        "closing_depth"
    } else if quote.is_none() {
        "mark"
    } else {
        "settled"
    };
    let applied = premium.filter(|_| state == "settled").map(rate);
    let period=sqlx::query("INSERT INTO perp_funding_periods(symbol,ends_ms,through_ms,state,samples,premium,rate,mark,marked_ms,mark_watermark) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(symbol).bind(ends).bind(ends).bind(state).bind(samples).bind(premium).bind(applied)
        .bind(quote.map(|q|q.0)).bind(quote.map(|q|q.1)).bind(watermark).execute(&mut *c).await?.last_insert_rowid();
    crate::funding_cover::settle(c, period, symbol, ends, at, applied.zip(quote.map(|q| q.0)))
        .await?;
    if let (Some(rate), Some((mark, observed))) = (applied, quote) {
        crate::funding_settlement::post(c, period, symbol, ends, mark, observed, rate).await?;
    }
    let next = next_end(at);
    if next > ends + INTERVAL {
        sqlx::query("INSERT INTO perp_funding_periods(symbol,ends_ms,through_ms,state,samples) VALUES(?,?,?,'offline',0)")
            .bind(symbol).bind(ends+INTERVAL).bind(next-INTERVAL).execute(&mut *c).await?;
    }
    sqlx::query(
        "UPDATE perp_funding_windows SET ends_ms=?,last_slot=0,last_good=0,samples=0,weights=0,
        weighted=0,quality='waiting',index_price=NULL,bid=NULL,ask=NULL WHERE symbol=?",
    )
    .bind(next)
    .bind(symbol)
    .execute(c)
    .await?;
    Ok(())
}
pub async fn advance(c: &mut SqliteConnection, at: i64) -> Result<()> {
    let due =
        sqlx::query("SELECT * FROM perp_funding_windows WHERE ends_ms<=? ORDER BY ends_ms,symbol")
            .bind(at)
            .fetch_all(&mut *c)
            .await?;
    if !due.is_empty() && trade::clearing::funding_barrier(c, at).await?.is_some() {
        return Ok(());
    }
    for row in &due {
        close_window(c, row, at).await?;
    }
    Ok(())
}
pub async fn worker(app: App) {
    loop {
        let tick: Result<()> = async {
            let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
            let at = now_ms();
            advance(&mut tx, at).await?;
            sample(&mut tx, at).await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        if let Err(e) = tick {
            eprintln!("perpetual funding: {}", e.1);
        }
        let remaining = STEP - now_ms().rem_euclid(STEP);
        tokio::time::sleep(Duration::from_millis(remaining as u64)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn impact_uses_fractional_last_level_and_handles_oversized_depth() {
        let mut sweep = Sweep::default();
        assert_eq!(sweep.level(2020 * SCALE, 0, 40_000_000), None);
        let target = i128::from(IMPACT) * i128::from(SCALE);
        let last = i128::from(2010 * SCALE);
        let used = 40_000_000_i128 * i128::from(2020 * SCALE);
        assert_eq!(
            sweep.level(2010 * SCALE, 0, 80_000_000),
            Some((target * last / (40_000_000 * last + target - used)) as i64)
        );
        assert_eq!(
            Sweep::default().level(MAX_FIXED, i64::MAX, SCALE - 1),
            Some(MAX_FIXED)
        );
        assert_eq!(
            Sweep::default().level(2_000 * SCALE, 1, 0),
            Some(2_000 * SCALE)
        );
    }
    #[test]
    fn fee_damper_caps_rounding_and_utc_grid() {
        for (p, r) in [
            (-1_000_000, -CAP),
            (-60_000, -10_000),
            (-50_000, 0),
            (-40_000, INTEREST),
            (0, INTEREST),
            (60_000, INTEREST),
            (70_000, 20_000),
            (1_000_000, CAP),
        ] {
            assert_eq!(rate(p), r);
        }
        assert_eq!(fee(2_000_000, 60_000 * SCALE, -10_000).unwrap(), 12_000_000);
        assert_eq!(fee(10_000, 1_000_000, 1).unwrap(), 0);
        assert_eq!(next_end(3 * INTERVAL - 1), 3 * INTERVAL);
        assert_eq!(next_end(3 * INTERVAL), 4 * INTERVAL);
    }
    #[tokio::test]
    async fn complete_utc_window_from_live_sampler_to_both_journal_entries() {
        use sqlx::Connection;
        let mut c = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&mut c)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../depth.sql"))
            .execute(&mut c)
            .await
            .unwrap();
        for schema in [
            include_str!("../candle_schema.sql"),
            include_str!("../account_candles.sql"),
            include_str!("../position_risk.sql"),
            include_str!("../perp_insurance.sql"),
            include_str!("../perp_risk_clearing.sql"),
            include_str!("../market_references.sql"),
            include_str!("../perp_conditions.sql"),
            include_str!("../position_exit_table.sql"),
            include_str!("../perp_adl.sql"),
            include_str!("../trade_commissions.sql"),
        ] {
            sqlx::raw_sql(schema).execute(&mut c).await.unwrap();
        }
        install(&mut c).await.unwrap();
        let end = INTERVAL * 4;
        // Replay a complete window after the source switch with different mark,
        // index, and spot prices. Only the index belongs in each premium sample.
        sqlx::query("UPDATE reference_cutovers SET switched_ms=0")
            .execute(&mut c)
            .await
            .unwrap();
        sqlx::query("INSERT INTO spot_reference_samples VALUES('ETH',1,150000000000)")
            .execute(&mut c)
            .await
            .unwrap();
        sqlx::raw_sql("DELETE FROM perp_funding_windows WHERE symbol<>'ETH';
            INSERT INTO users(id,login,nick,hash,created) VALUES('L','L','L','fixture',1),('S','S','S','fixture',1);
            INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created)
            VALUES('lot','ETH','L','S',50000000,200000000000,10000000000,10000000000,'open',1);
            INSERT INTO depth_levels VALUES('perp','ETH','buy',199500000000,2,0),('perp','ETH','sell',199600000000,2,0);")
            .execute(&mut c).await.unwrap();
        for owner in ["L", "S"] {
            change(
                &mut c,
                owner,
                "futures",
                "USDT",
                (100 * SCALE, 100 * SCALE),
                "opening",
                "opening",
            )
            .await
            .unwrap();
        }
        sqlx::query("UPDATE perp_funding_windows SET ends_ms=?")
            .bind(end)
            .execute(&mut c)
            .await
            .unwrap();
        let mut weighted = 0_i64;
        let mut weights = 0_i64;
        for n in 0..SLOTS {
            let at = end - INTERVAL + n * STEP + 7;
            if n % 12 == 0 {
                sqlx::query("INSERT INTO perp_reference_quotes VALUES('ETH',?1,?2,?3,?1)")
                    .bind(at - 1)
                    .bind(2100 * SCALE)
                    .bind(2000 * SCALE)
                    .execute(&mut c)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO mark_samples VALUES('ETH',?,?)")
                    .bind(at - 1)
                    .bind(2100 * SCALE)
                    .execute(&mut c)
                    .await
                    .unwrap();
            }
            if n == SLOTS / 2 {
                sqlx::raw_sql("UPDATE depth_levels SET price=CASE side WHEN 'buy' THEN 200400000000 ELSE 200500000000 END")
                    .execute(&mut c).await.unwrap();
            }
            sample(&mut c, at).await.unwrap();
            if n % 120 == 0 {
                sample(&mut c, at + 1).await.unwrap();
            }
            weighted += (n + 1) * if n < SLOTS / 2 { -200_000 } else { 200_000 };
            weights += n + 1;
        }
        advance(&mut c, end - 1).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM perp_funding_payments")
                .fetch_one(&mut c)
                .await
                .unwrap(),
            0
        );
        let mut tx = c.begin().await.unwrap();
        advance(&mut tx, end).await.unwrap();
        tx.commit().await.unwrap();
        advance(&mut c, end + STEP).await.unwrap();
        let (samples, premium, charged, mark, paid): (i64, i64, i64, i64, String) =
            sqlx::query_as("SELECT samples,premium,rate,mark,paid FROM perp_funding_periods")
                .fetch_one(&mut c)
                .await
                .unwrap();
        assert_eq!(samples, 5760);
        assert_eq!(premium, weighted / weights);
        assert_eq!(charged, premium - 50_000);
        assert_eq!(mark, 2100 * SCALE);
        let expected_fee = charged * 1050;
        assert_eq!(paid, fmt(expected_fee));
        assert_eq!(
            balance(&mut c, "L", "futures", "USDT").await.unwrap(),
            (100 * SCALE - expected_fee, 100 * SCALE)
        );
        assert_eq!(
            balance(&mut c, "S", "futures", "USDT").await.unwrap(),
            (100 * SCALE + expected_fee, 100 * SCALE)
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM perp_funding_observations")
                .fetch_one(&mut c)
                .await
                .unwrap(),
            5760
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM movements WHERE ref LIKE 'PF-%'")
                .fetch_one(&mut c)
                .await
                .unwrap(),
            2
        );
    }
}
