use crate::{
    auth,
    core::*,
    perp_funding::{self as funding, INTERVAL, STEP},
};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    Connection, Row, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteRow},
};
use std::path::Path;
use tokio::sync::Semaphore;

static AUDIT: Semaphore = Semaphore::const_new(1);
#[derive(Default)]
struct Differences {
    count: u64,
    first: Vec<Value>,
}
impl Differences {
    fn add(&mut self, issue: &str, reference: &str) {
        self.count += 1;
        if self.first.len() < 25 {
            self.first.push(json!({"issue":issue,"ref":reference}));
        }
    }
}
// Mirrors the partial journal index, including fee-labelled rows with a damaged reference.
const FEE_ROWS: &str =
    "(substr(m.ref,1,3)='PF-' OR m.reason IN ('永续资金费支出','永续资金费收入'))";
async fn check(c: &mut SqliteConnection, s: &SqliteRow) -> Result<Value> {
    let period: i64 = s.get("seq");
    let key = period.to_string();
    let symbol: &str = s.get("symbol");
    let end: i64 = s.get("ends_ms");
    let through: i64 = s.get("through_ms");
    let state: &str = s.get("state");
    let mut errors = Differences::default();
    let mut count = 0_i64;
    let mut weighted = 0_i128;
    let mut weights = 0_i128;
    let mut last = 0_i64;
    {
        let mut samples = sqlx::query(
            "SELECT o.*,CASE WHEN m.price=q.mark_price THEN q.index_price WHEN m.observed_ms<=l.legacy_ms AND q.symbol IS NULL THEN m.price END source_price FROM perp_funding_observations o
            LEFT JOIN mark_samples m ON m.symbol=o.symbol AND m.observed_ms=o.marked_ms
            LEFT JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms
            LEFT JOIN reference_cutovers l ON l.symbol=o.symbol
            WHERE o.symbol=? AND o.slot_ms>=? AND o.slot_ms<? ORDER BY o.slot_ms",
        )
        .bind(symbol)
        .bind(end - INTERVAL)
        .bind(through)
        .fetch(&mut *c);
        while let Some(r) = samples.try_next().await? {
            count += 1;
            last = r.get("slot_ms");
            let index: i64 = r.get("index_price");
            let bid: i64 = r.get("bid");
            let ask: i64 = r.get("ask");
            let actual: i64 = r.get("observed_ms");
            let marked: i64 = r.get("marked_ms");
            let valid = (1..=MAX_FIXED).contains(&index)
                && (index - index / 10..=index + index / 10).contains(&bid)
                && (bid..=index + index / 10).contains(&ask)
                && r.get::<Option<i64>, _>("source_price") == Some(index)
                && last % STEP == 0
                && (0..STEP).contains(&(actual - last))
                && (0..=90_000).contains(&(actual - marked));
            if !valid {
                errors.add("盘口采样与标记来源不符", &last.to_string());
                continue;
            }
            let premium = mul((bid - index).max(0) - (index - ask).max(0), SCALE, index)?;
            if premium != r.get::<i64, _>("premium") {
                errors.add("采样溢价不符", &last.to_string());
            }
            let weight = i128::from((last - (end - INTERVAL)) / STEP + 1);
            weights += weight;
            weighted += weight * i128::from(premium);
        }
    }
    let average = weighted
        .checked_div(weights)
        .and_then(|p| i64::try_from(p).ok());
    // Older records retain their exact selected quote. A sample delivered later must
    // never retroactively turn a completed or skipped period into a discrepancy.
    let watermark = s
        .get::<Option<i64>, _>("mark_watermark")
        .or(s.get::<Option<i64>, _>("marked_ms"))
        .unwrap_or(0);
    let quote = crate::trade::references::settlement_mark(c, symbol, end, watermark).await?;
    let expected_state = if state == "offline" {
        "offline"
    } else if count < funding::REQUIRED || average.is_none() {
        "coverage"
    } else if last < end - 90_000 {
        "closing_depth"
    } else if quote.is_none() {
        "mark"
    } else {
        "settled"
    };
    let applied = average
        .filter(|_| expected_state == "settled")
        .map(funding::rate);
    if state != expected_state
        || count != s.get::<i64, _>("samples")
        || average != s.get::<Option<i64>, _>("premium")
        || applied != s.get::<Option<i64>, _>("rate")
        || (state == "offline" && count != 0)
        || (state != "offline"
            && (through != end
                || quote.map(|q| q.0) != s.get::<Option<i64>, _>("mark")
                || quote.map(|q| q.1) != s.get::<Option<i64>, _>("marked_ms")))
    {
        errors.add("周期覆盖、结算标记价或最终费率不符", &key);
    }
    let mut receipts = 0_i64;
    let mut movements = 0_i64;
    let mut collected = 0_i128;
    let mut shortfall = 0_i128;
    let sql=format!("SELECT p.*,c.buyer,c.seller,COUNT(m.seq) legs,
        SUM(CASE WHEN m.uid=p.payer AND m.wallet='futures' AND m.asset='USDT' AND m.reason='永续资金费支出'
          AND m.free_delta=-p.from_free AND m.held_delta=-p.from_margin THEN 1 ELSE 0 END) debits,
        SUM(CASE WHEN m.uid=p.payee AND m.wallet='futures' AND m.asset='USDT' AND m.reason='永续资金费收入'
          AND m.free_delta=p.from_free+p.from_margin AND m.held_delta=0 THEN 1 ELSE 0 END) credits,
        SUM(CASE WHEN m.seq IS NOT NULL AND (m.free_after<0 OR m.held_after<0 OR m.free_after-m.free_delta<>COALESCE(prior.free_after,0)
            OR m.held_after-m.held_delta<>COALESCE(prior.held_after,0)
            OR (NOT EXISTS(SELECT 1 FROM movements n WHERE n.uid=m.uid AND n.wallet='futures' AND n.asset='USDT' AND n.seq>m.seq)
                AND NOT EXISTS(SELECT 1 FROM wallets w WHERE w.uid=m.uid AND w.wallet='futures' AND w.asset='USDT' AND w.free=m.free_after AND w.held=m.held_after)))
            THEN 1 ELSE 0 END) bad_balance
        FROM perp_funding_payments p JOIN contracts c ON c.id=p.contract
        LEFT JOIN movements m ON m.ref=p.ref AND {FEE_ROWS}
        LEFT JOIN movements prior ON prior.seq=(SELECT prev.seq FROM movements prev
          WHERE prev.uid=m.uid AND prev.wallet='futures' AND prev.asset='USDT' AND prev.seq<m.seq ORDER BY prev.seq DESC LIMIT 1)
        WHERE p.period=? GROUP BY p.seq ORDER BY p.seq");
    {
        let mut rows = sqlx::query(&sql).bind(period).fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            receipts += 1;
            let reference: &str = r.get("ref");
            let expected: i64 = r.get("expected");
            let paid = r.get::<i64, _>("from_free") + r.get::<i64, _>("from_margin");
            let legs = r.get::<i64, _>("legs");
            let expected_legs = i64::from(paid > 0);
            if legs != 2 * expected_legs
                || r.get::<i64, _>("debits") != expected_legs
                || r.get::<i64, _>("credits") != expected_legs
            {
                errors.add("收支流水金额或双方账户不符", reference);
            }
            if r.get::<i64, _>("bad_balance") > 0 {
                errors.add("流水前后余额不连续", reference);
            }
            let correct = match (applied, quote) {
                (Some(rate), Some((price, _))) => {
                    let (payer, payee) = if rate >= 0 {
                        ("buyer", "seller")
                    } else {
                        ("seller", "buyer")
                    };
                    funding::fee(r.get("quantity"), price, rate)? == expected
                        && r.get::<&str, _>("payer") == r.get::<&str, _>(payer)
                        && r.get::<&str, _>("payee") == r.get::<&str, _>(payee)
                }
                _ => false,
            };
            if !correct || reference != format!("PF-{period}-{}", r.get::<&str, _>("contract")) {
                errors.add("账单方向、流水号或应付金额不符", reference);
            }
            movements += legs;
            collected += i128::from(paid);
            shortfall += i128::from(expected - paid);
        }
    }
    let sql = format!(
        "SELECT DISTINCT m.ref FROM movements m WHERE {FEE_ROWS} AND m.ref>=? AND m.ref<?
        AND NOT EXISTS(SELECT 1 FROM perp_funding_payments p WHERE p.period=? AND p.ref=m.ref)"
    );
    {
        let mut orphans = sqlx::query(&sql)
            .bind(format!("PF-{period}-"))
            .bind(format!("PF-{period}."))
            .bind(period)
            .fetch(&mut *c);
        while let Some(r) = orphans.try_next().await? {
            errors.add("存在无对应账单的资金费流水", r.get("ref"));
        }
    }
    if receipts != s.get::<i64, _>("contracts")
        || fmt_wide(collected) != s.get::<&str, _>("paid")
        || fmt_wide(shortfall) != s.get::<&str, _>("shortfall")
    {
        errors.add("周期收付合计与逐笔账单不符", &key);
    }
    Ok(
        json!({"period":key,"symbol":symbol,"endsMs":end,"samples":count,"receipts":receipts,"movements":movements,
        "paid":fmt_wide(collected),"shortfall":fmt_wide(shortfall),"mismatches":errors.count,"issues":errors.first}),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditQuery {
    period: i64,
}
pub async fn report(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    ensure(q.period > 0, "资金费周期编号无效")?;
    let _permit = AUDIT
        .try_acquire()
        .map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS, "资金费对账正在执行".into()))?;
    let s = sqlx::query("SELECT * FROM perp_funding_periods WHERE seq=?")
        .bind(q.period)
        .fetch_one(&mut *c)
        .await?;
    Ok(Json(check(&mut c, &s).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='reference_cutovers')",
    )
    .fetch_one(&mut c)
    .await?
    {
        sqlx::raw_sql("CREATE TEMP VIEW perp_reference_quotes AS SELECT symbol,observed_ms,price mark_price,price index_price FROM mark_samples WHERE 0;
          CREATE TEMP VIEW reference_cutovers AS SELECT 'BTC' symbol,9223372036854775807 legacy_ms,9223372036854775807 switched_ms
          UNION ALL SELECT 'ETH',9223372036854775807,9223372036854775807 UNION ALL SELECT 'BNB',9223372036854775807,9223372036854775807
          UNION ALL SELECT 'SOL',9223372036854775807,9223372036854775807;").execute(&mut c).await?;
    }
    let mut tx = c.begin().await?;
    let rows = sqlx::query("SELECT * FROM perp_funding_periods ORDER BY seq")
        .fetch_all(&mut *tx)
        .await?;
    let reference_errors = crate::trade::sandbox_perp::audit(&mut tx).await?
        + crate::trade::dual::audit(&mut tx).await?;
    let mut mismatches = reference_errors;
    for r in &rows {
        let report = check(&mut tx, r).await?;
        mismatches += report["mismatches"].as_u64().unwrap_or_default();
        println!("{}", report);
    }
    let sql = format!(
        "SELECT COUNT(*) FROM movements m WHERE {FEE_ROWS} AND NOT EXISTS(SELECT 1 FROM perp_funding_payments p WHERE p.ref=m.ref)"
    );
    let orphan: i64 = sqlx::query_scalar(&sql).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    println!(
        "{}",
        json!({"type":"summary","periods":rows.len(),"mismatches":mismatches,"unmatchedMovements":orphan,"referenceDifferences":reference_errors})
    );
    ensure(mismatches == 0 && orphan == 0, "永续资金费对账存在差异")
}
