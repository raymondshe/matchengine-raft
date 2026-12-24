// Explicit, isolated USDT perpetual data for the simulation ledger only.
use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::{Row, SqliteConnection};

pub(super) const ORIGIN: &str = "https://api.bitget.com";
pub(super) const PATH: &str = "/api/v2/mix/market/tickers?productType=USDT-FUTURES";
pub const SOURCE: &str = "bitget-usdt-futures";

async fn selected(c: &mut SqliteConnection) -> Result<bool> {
    let n:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('sandbox_bitget_quotes','sandbox_require_bitget','sandbox_lock_bitget','sandbox_keep_bitget')").fetch_one(c).await?;
    ensure(n == 0 || n == 4, "隔离合约行情记录或保护规则不完整")?;
    Ok(n == 4)
}

pub async fn configure(app: &App) -> Result<bool> {
    let setting = std::env::var("EXCHANGE_SANDBOX_PERP_PROVIDER").unwrap_or_default();
    ensure(
        setting.is_empty() || (app.sandbox && matches!(setting.as_str(), "bitget" | "default")),
        "独立合约行情只允许在 C2C 隔离账本启用",
    )?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let exists = selected(&mut tx).await?;
    ensure(
        !exists || (app.sandbox && setting != "default"),
        "此隔离库已使用独立合约行情，不能混用其他来源",
    )?;
    if !exists && setting == "bitget" {
        ensure(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dual_policy')",
            )
            .fetch_one(&mut *tx)
            .await?,
            "已绑定双源行情，不能混用其他来源",
        )?;
        let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_reference_quotes) OR EXISTS(SELECT 1 FROM contracts)
           OR EXISTS(SELECT 1 FROM orders WHERE venue='perp') OR EXISTS(SELECT 1 FROM perp_conditional_orders)
           OR EXISTS(SELECT 1 FROM perp_risk_waiting_marks) OR EXISTS(SELECT 1 FROM perp_risk_runs WHERE stage<>'done')
           OR EXISTS(SELECT 1 FROM price_alerts WHERE source='venue-mark' AND state='active')").fetch_one(&mut *tx).await?;
        ensure(
            !used,
            "已有合约记录或风险任务，不能切换标记价来源。请使用新的隔离库",
        )?;
        sqlx::raw_sql(include_str!("../../sandbox_perp.sql"))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(exists || setting == "bitget")
}

// The upstream index may carry more than eight fractional digits.
// Keep the exact source strings. Apply nearest-atom rounding once, without f64.
pub(super) fn atoms(text: &str) -> Option<i64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if text.len() > 64
        || whole.is_empty()
        || text.ends_with('.')
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|v| v.is_ascii_digit())
    {
        return None;
    }
    if frac.len() <= 8 {
        return fixed(text).ok();
    }
    let units = decimal_atoms(&format!("{whole}.{}", &frac[..8])).ok()?;
    let n = units.checked_add(i64::from(frac.as_bytes()[8] >= b'5'))?;
    (1..=MAX_FIXED).contains(&n).then_some(n)
}

pub(super) fn batch(bytes: &[u8]) -> Option<Vec<Value>> {
    let mut msg: Value = serde_json::from_slice(bytes).ok()?;
    if msg["code"].as_str() != Some("00000") {
        return None;
    }
    let rows = msg.get_mut("data")?.as_array_mut()?;
    (rows.len() <= 8192).then(|| std::mem::take(rows))
}

pub(super) fn observation(row: &Value) -> Option<(i64, i64, i64)> {
    if !row["deliveryTime"].is_null() || !matches!(row["deliveryStatus"].as_str(), None | Some(""))
    {
        return None;
    }
    let stamp = row["ts"].as_str()?;
    if stamp.len() != 13 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((
        stamp.parse().ok()?,
        atoms(row["markPrice"].as_str()?)?,
        atoms(row["indexPrice"].as_str()?)?,
    ))
}

// A source clock can be a fraction of a second ahead of the sandbox.
// Wait once per batch before entering any ledger transaction, then use the
// actual local time. Never clamp the source timestamp or extend freshness.
pub(super) const CLOCK_WAIT_MS: i64 = 500;
fn wait_ms(rows: &[Value], arrived: i64) -> i64 {
    rows.iter()
        .filter(|r| {
            r["symbol"]
                .as_str()
                .and_then(|s| s.strip_suffix("USDT"))
                .is_some_and(|s| BASES.contains(&s))
        })
        .filter_map(observation)
        .map(|(at, _, _)| at.saturating_sub(arrived))
        .filter(|n| (1..=CLOCK_WAIT_MS).contains(n))
        .max()
        .unwrap_or_default()
}
pub(super) async fn admission_time(rows: &[Value], arrived: i64) -> i64 {
    let wait = wait_ms(rows, arrived);
    if wait == 0 {
        return arrived;
    }
    tokio::time::sleep(std::time::Duration::from_millis(wait as u64)).await;
    now_ms()
}

pub(super) async fn record(
    c: &mut SqliteConnection,
    symbol: &str,
    at: i64,
    received: i64,
    raw: &Value,
    price: i64,
    index: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO sandbox_bitget_quotes(symbol,observed_ms,received_ms,mark_text,index_text,mark_atoms,index_atoms) VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(symbol,observed_ms) DO NOTHING")
        .bind(symbol).bind(at).bind(received).bind(raw["markPrice"].as_str()).bind(raw["indexPrice"].as_str())
        .bind(price).bind(index).execute(c).await?;
    Ok(())
}

pub(crate) async fn audit(c: &mut SqliteConnection) -> Result<u64> {
    if !selected(c).await? {
        return Ok(0);
    }
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *c)
        .await?;
    ensure(
        crate::ledger::environment_name(marker)? == "c2c-sandbox",
        "独立合约行情出现在非隔离账本",
    )?;
    let mut errors:u64=sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM sandbox_bitget_quotes b
       WHERE NOT EXISTS(SELECT 1 FROM perp_reference_quotes r WHERE r.symbol=b.symbol AND r.observed_ms=b.observed_ms)").fetch_one(&mut *c).await? as u64;
    let mut rows = sqlx::query(
        "SELECT q.*,b.mark_text,b.index_text,b.received_ms saved,b.mark_atoms,b.index_atoms
        FROM perp_reference_quotes q LEFT JOIN sandbox_bitget_quotes b USING(symbol,observed_ms)",
    )
    .fetch(c);
    while let Some(row) = rows.try_next().await? {
        let read = |key| row.get::<Option<&str>, _>(key).and_then(atoms);
        let mark = row.get::<i64, _>("mark_price");
        let index = row.get::<i64, _>("index_price");
        let received = row.get::<i64, _>("received_ms");
        if read("mark_text") != Some(mark)
            || read("index_text") != Some(index)
            || row.get::<Option<i64>, _>("saved") != Some(received)
            || row.get::<Option<i64>, _>("mark_atoms") != Some(mark)
            || row.get::<Option<i64>, _>("index_atoms") != Some(index)
            || !(0..=90_000).contains(&received.saturating_sub(row.get("observed_ms")))
        {
            errors += 1
        }
    }
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_valid_pairs_with_bounded_skew_delay_a_batch() {
        let at = 1797097415698i64;
        let sample = |symbol: &str, ms: i64| json!({"symbol":symbol,"markPrice":"2","indexPrice":"1.98","ts":(at+ms).to_string()});
        let mut invalid = sample("SOLUSDT", 399);
        invalid["indexPrice"] = Value::Null;
        let ignored = [
            invalid,
            sample("LTCUSDT", 500),
            sample("ETHUSDT", 501),
            sample("BTCUSDT", -90_001),
        ];
        assert_eq!(wait_ms(&ignored, at), 0);
        assert_eq!(
            wait_ms(
                &[
                    sample("BTCUSDT", 28),
                    sample("SOLUSDT", 92),
                    sample("ETHUSDT", 75)
                ],
                at
            ),
            92
        );
        assert_eq!(wait_ms(&[sample("BNBUSDT", 500)], at), 500);
    }
    #[tokio::test]
    async fn market_time_catches_up_without_issuing_a_future_quote() {
        let arrived = now_ms();
        let q = json!({"symbol":"ETHUSDT","ts":(arrived+20).to_string(),"markPrice":"100","indexPrice":"99"});
        let accepted = admission_time(std::slice::from_ref(&q), arrived).await;
        assert!(accepted >= arrived + 20 && accepted <= now_ms());
        assert_eq!(observation(&q).unwrap().0, arrived + 20);
    }
    #[test]
    fn only_complete_perpetual_rows_survive() {
        let row = json!({"symbol":"ETHUSDT","markPrice":"3405.01","indexPrice":"3405.1234567850123456","ts":"1797097415698","deliveryStatus":""});
        assert_eq!(
            observation(&row),
            Some((1797097415698, 340501000000, 340512345679))
        );
        for (key, value) in [
            ("ts", json!(1797097415698_i64)),
            ("indexPrice", json!(null)),
            ("markPrice", json!(1.2)),
            ("deliveryTime", json!("1")),
            ("deliveryStatus", json!("delivery_normal")),
        ] {
            let mut invalid = row.clone();
            invalid[key] = value;
            assert!(observation(&invalid).is_none());
        }
        assert!(batch(br#"{"code":"40001","data":[]}"#).is_none());
        assert!(batch(br#"{"code":"00000","data":{}}"#).is_none());
    }
    #[test]
    fn precision_and_range() {
        for bad in [
            "0",
            "",
            "-0.1",
            "1e3",
            "12.3.4",
            ".1",
            "9.",
            "1.23456789x",
            "1.234567890串",
            "1000000001",
        ] {
            assert_eq!(atoms(bad), None);
        }
        assert_eq!(atoms("0.0000000049"), None);
        assert_eq!(atoms("0.000000005"), Some(1));
        assert_eq!(atoms("0.999999999999999999"), Some(SCALE));
    }
}
