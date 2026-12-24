use crate::{core::*, perp_funding, position_risk, trade};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};
use std::collections::HashMap;

// Collect both legs of each payment in order. Including the actual opening balance as
// the first integer term makes SQLite's SUM reject intermediate balance overflow.
async fn post_wallets(c: &mut SqliteConnection, period: i64) -> Result<()> {
    let previous: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM movements")
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("WITH deltas(uid,payment,leg,ref,df,dh) AS MATERIALIZED (
        SELECT payer,seq,0,ref,-from_free,-from_margin FROM perp_funding_payments
        WHERE period=?1 AND (from_free>0 OR from_margin>0)
        UNION ALL
        SELECT payee,seq,1,ref,from_free+from_margin,0 FROM perp_funding_payments
        WHERE period=?1 AND (from_free>0 OR from_margin>0)),
      stream(uid,payment,leg,ref,df,dh) AS (
        SELECT owners.uid,0,-1,'',COALESCE(w.free,0),COALESCE(w.held,0)
        FROM (SELECT DISTINCT uid FROM deltas) owners LEFT JOIN wallets w
          ON w.uid=owners.uid AND w.wallet='futures' AND w.asset='USDT'
        UNION ALL SELECT * FROM deltas),
      running AS (SELECT *,SUM(df) OVER posted f,SUM(dh) OVER posted h FROM stream
        WINDOW posted AS (PARTITION BY uid ORDER BY payment,leg ROWS UNBOUNDED PRECEDING))
      INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
      SELECT ref,uid,'futures','USDT',df,dh,f,h,CASE leg WHEN 0 THEN '永续资金费支出' ELSE '永续资金费收入' END,?2
      FROM running WHERE leg>=0 ORDER BY payment,leg").bind(period).bind(now()).execute(&mut *c).await?;
    // The single writer has appended only this clearing's movements since previous.
    // The checked wallet table enforces nonnegative integer closing balances.
    sqlx::query("WITH last AS (SELECT MAX(seq) seq FROM movements WHERE seq>? GROUP BY uid)
        INSERT INTO wallets(uid,wallet,asset,free,held)
        SELECT m.uid,m.wallet,m.asset,m.free_after,m.held_after FROM last JOIN movements m ON m.seq=last.seq WHERE 1
        ON CONFLICT(uid,wallet,asset) DO UPDATE SET free=excluded.free,held=excluded.held")
        .bind(previous).execute(c).await?;
    Ok(())
}
pub async fn post(
    c: &mut SqliteConnection,
    period: i64,
    symbol: &str,
    ends: i64,
    mark: i64,
    observed: i64,
    rate: i64,
) -> Result<()> {
    let (payer, payee, collateral) = if rate >= 0 {
        ("buyer", "seller", "long_margin")
    } else {
        ("seller", "buyer", "short_margin")
    };
    let sql=format!("SELECT c.rowid rid,c.id,c.quantity,c.{payer} payer,c.{payee} payee,c.{collateral} collateral,COALESCE(w.free,0) available
        FROM contracts c LEFT JOIN wallets w ON w.uid=c.{payer} AND w.wallet='futures' AND w.asset='USDT'
        WHERE c.state='open' AND c.symbol=? AND c.rowid>? AND c.created<? ORDER BY c.rowid LIMIT 100");
    let mut available = HashMap::<String, i64>::new();
    let mut cursor = 0_i64;
    let mut contracts = 0_i64;
    let mut total = 0_i128;
    let mut shortfall = 0_i128;
    let mut reduced = false;
    loop {
        let lots = sqlx::query(&sql)
            .bind(symbol)
            .bind(cursor)
            .bind(ends / 1000)
            .fetch_all(&mut *c)
            .await?;
        if lots.is_empty() {
            break;
        }
        let mut records = Vec::with_capacity(lots.len());
        for lot in &lots {
            let id: &str = lot.get("id");
            let payer: &str = lot.get("payer");
            let quantity = lot.get("quantity");
            let expected = perp_funding::fee(quantity, mark, rate)?;
            // Only use the payers' free USDT as of the start of this clearing.
            let remaining = available
                .entry(payer.to_owned())
                .or_insert_with(|| lot.get("available"));
            let free = expected.min(*remaining);
            *remaining -= free;
            let margin = (expected - free).min(lot.get("collateral"));
            reduced |= margin > 0;
            let paid = free + margin;
            total += i128::from(paid);
            shortfall += i128::from(expected - paid);
            records.push((
                id,
                payer,
                lot.get::<&str, _>("payee"),
                quantity,
                expected,
                free,
                margin,
                format!("PF-{period}-{id}"),
            ));
            cursor = lot.get("rid");
        }
        contracts += records.len() as i64;
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT INTO perp_funding_payments(period,contract,payer,payee,quantity,expected,from_free,from_margin,ref) ",
        );
        insert.push_values(
            &records,
            |mut row, (lot, payer, payee, quantity, expected, free, margin, reference)| {
                row.push_bind(period)
                    .push_bind(*lot)
                    .push_bind(*payer)
                    .push_bind(*payee)
                    .push_bind(*quantity)
                    .push_bind(*expected)
                    .push_bind(*free)
                    .push_bind(*margin)
                    .push_bind(reference);
            },
        );
        insert.build().execute(&mut *c).await?;
    }
    if reduced {
        // Preserve the original capital floor for lots opened before leverage tracking.
        sqlx::query("INSERT OR IGNORE INTO position_margin_terms(contract_id,long_floor,short_floor)
            SELECT c.id,c.long_margin,c.short_margin FROM perp_funding_payments p JOIN contracts c ON c.id=p.contract
            WHERE p.period=? AND p.from_margin>0").bind(period).execute(&mut *c).await?;
        let update = format!(
            "UPDATE contracts AS c SET {collateral}=c.{collateral}-p.from_margin
            FROM perp_funding_payments p WHERE p.period=? AND p.from_margin>0 AND c.id=p.contract"
        );
        sqlx::query(&update).bind(period).execute(&mut *c).await?;
    }
    if total > 0 {
        post_wallets(c, period).await?;
    }
    sqlx::query("UPDATE perp_funding_periods SET contracts=?,paid=?,shortfall=? WHERE seq=?")
        .bind(contracts)
        .bind(fmt_wide(total))
        .bind(fmt_wide(shortfall))
        .bind(period)
        .execute(&mut *c)
        .await?;
    if reduced {
        position_risk::index_pending(c, None).await?;
        let current = trade::fresh_mark(observed)
            && trade::stored_mark(c, symbol).await? == Some((mark, observed));
        let prints =
            trade::settle_at_mark(c, symbol, mark, observed, (!current).then_some(period)).await?;
        if !prints.is_empty() {
            crate::position_exits::process_prices(c, symbol, prints).await?;
        }
    }
    Ok(())
}
