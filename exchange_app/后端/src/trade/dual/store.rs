use super::*;
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
const SCHEMA: &str = include_str!("../../../dual_reference.sql");
const BOUND:&str="SELECT COUNT(*) FROM sqlite_schema WHERE name IN('dual_policy','dual_quotes','dual_lock_policy',
'dual_keep_policy','dual_bind_once','dual_lock_quote','dual_keep_quote','dual_chronology','dual_require','dual_lock_mark','dual_keep_mark')";
const CHECKS: &[(&str, &str)] = &[
    (
        "quotes",
        "SELECT EXISTS(SELECT 1 FROM perp_reference_quotes)",
    ),
    ("contracts", "SELECT EXISTS(SELECT 1 FROM contracts)"),
    (
        "orders",
        "SELECT EXISTS(SELECT 1 FROM orders WHERE venue='perp')",
    ),
    (
        "conditional",
        "SELECT EXISTS(SELECT 1 FROM perp_conditional_orders)",
    ),
    (
        "queued",
        "SELECT EXISTS(SELECT 1 FROM perp_risk_waiting_marks)",
    ),
    (
        "clearing",
        "SELECT EXISTS(SELECT 1 FROM perp_risk_runs WHERE stage<>'done')",
    ),
    (
        "alerts",
        "SELECT EXISTS(SELECT 1 FROM price_alerts WHERE source IN ('venue-mark','venue-index') AND state='active')",
    ),
    (
        "fundingObservations",
        "SELECT EXISTS(SELECT 1 FROM perp_funding_observations)",
    ),
    (
        "fundingSettlements",
        "SELECT EXISTS(SELECT 1 FROM perp_funding_periods WHERE state='settled')",
    ),
    (
        "fundingCover",
        "SELECT EXISTS(SELECT 1 FROM funding_covers)",
    ),
    (
        "twap",
        "SELECT EXISTS(SELECT 1 FROM twap_plans WHERE wallet='futures')",
    ),
    (
        "scaled",
        "SELECT EXISTS(SELECT 1 FROM scaled_orders WHERE wallet='futures')",
    ),
    (
        "bitget",
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sandbox_bitget_quotes')",
    ),
    (
        "unpairedMarks",
        "SELECT EXISTS(SELECT 1 FROM mark_samples m LEFT JOIN reference_cutovers c USING(symbol) WHERE m.observed_ms>COALESCE(c.legacy_ms,0))",
    ),
];
pub(super) async fn blockers(c: &mut SqliteConnection) -> Result<Vec<&'static str>> {
    let mut reasons = vec![];
    for &(reason, query) in CHECKS {
        if sqlx::query_scalar::<_, bool>(query)
            .fetch_one(&mut *c)
            .await?
        {
            reasons.push(reason);
        }
    }
    Ok(reasons)
}

pub(super) async fn bound(c: &mut SqliteConnection) -> Result<Option<i64>> {
    let n: i64 = sqlx::query_scalar(BOUND).fetch_one(&mut *c).await?;
    // The archive guards also identify post-upgrade receipt-bearing policies.
    // An incomplete schema cannot masquerade as an older installation.
    let guards:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN (
      'reference_activation_mark_insert','reference_activation_mark_update','reference_activation_mark_delete',
      'reference_activation_cutover_insert','reference_activation_cutover_update','reference_activation_cutover_delete')")
      .fetch_one(&mut *c).await?;
    let evidence: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('dual_policy') WHERE name='activation')",
    )
    .fetch_one(&mut *c)
    .await?;
    ensure(
        (guards == 0 && !evidence) || (guards == 6 && evidence && n == 11),
        "首次绑定凭证或历史标记价保护规则不完整",
    )?;
    if n == 0 {
        return Ok(None);
    }
    ensure(n == 11, "双源行情表或保护规则缺失")?;
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *c)
        .await?;
    let mode = crate::ledger::environment_name(marker)?;
    let at: Option<i64> = sqlx::query_scalar(
        "SELECT bound_ms FROM dual_policy WHERE id=1 AND source=? AND environment=?
        AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sandbox_bitget_quotes')",
    )
    .bind(SOURCE)
    .bind(mode)
    .fetch_optional(c)
    .await?;
    ensure(at.is_some(), "双源行情环境或来源不一致")?;
    Ok(at)
}
pub(super) async fn empty(c: &mut SqliteConnection) -> Result<()> {
    ensure(
        blockers(c).await?.is_empty(),
        "已有合约记录、其他来源或风险任务，不能切换为双源计价",
    )
}
pub(super) async fn install(
    c: &mut SqliteConnection,
    mode: &str,
    quotes: &[feed::Checked<Quote>; 4],
    legacy: &Value,
) -> Result<()> {
    empty(c).await?;
    sqlx::raw_sql(SCHEMA).execute(&mut *c).await?;
    // V1 installations without evidence keep their original schema and time.
    // A versioned receipt is mandatory for every new installation.
    sqlx::query(
        "ALTER TABLE dual_policy ADD COLUMN activation TEXT NOT NULL CHECK(json_valid(activation))",
    )
    .execute(&mut *c)
    .await?;
    sqlx::raw_sql(include_str!("../../../reference_activation.sql"))
        .execute(&mut *c)
        .await?;
    let at = now_ms();
    let receipt = review::create(c, mode, at, quotes, legacy).await?;
    sqlx::query(
        "INSERT INTO dual_policy(id,source,environment,bound_ms,activation) VALUES(1,?,?,?,?)",
    )
    .bind(SOURCE)
    .bind(mode)
    .bind(at)
    .bind(receipt.to_string())
    .execute(&mut *c)
    .await?;
    bound(c).await?;
    Ok(())
}

pub(in crate::trade) async fn record(
    c: &mut SqliteConnection,
    symbol: &str,
    q: &Quote,
) -> Result<Option<&'static str>> {
    if let Some(prev) =
        sqlx::query("SELECT * FROM dual_quotes WHERE symbol=? ORDER BY observed_ms DESC LIMIT 1")
            .bind(symbol)
            .fetch_optional(&mut *c)
            .await?
    {
        let a = &q.bitget;
        let b = &q.mexc;
        let x: i64 = prev.get("bg_ms");
        let y: i64 = prev.get("mx_ms");
        let changed = |k: &str, v: &str| prev.get::<&str, _>(k) != v;
        if (x == a.at && (changed("bg_mark", &a.mark) || changed("bg_index", &a.index)))
            || (y == b.at && (changed("mx_mark", &b.mark) || changed("mx_index", &b.index)))
        {
            return Ok(Some("conflict"));
        }
        if x > a.at || y > b.at {
            return Ok(Some("out_of_order"));
        }
        if x == a.at || y == b.at {
            return Ok(Some("unchanged"));
        }
    }
    sqlx::query("INSERT INTO dual_quotes(symbol,observed_ms,received_ms,bg_ms,bg_mark,bg_index,mx_ms,mx_mark,mx_index,mark_atoms,index_atoms)
           VALUES(?,?,?,?,?,?,?,?,?,?,?)").bind(symbol).bind(q.at()).bind(q.received)
           .bind(q.bitget.at).bind(&q.bitget.mark).bind(&q.bitget.index)
           .bind(q.mexc.at).bind(&q.mexc.mark).bind(&q.mexc.index)
           .bind(q.mark).bind(q.index).execute(c).await?;
    Ok(None)
}

const SELECT:&str="SELECT d.*,q.mark_price,q.index_price,q.received_ms ledger_ms,m.price applied,
 w.price queued FROM dual_quotes d LEFT JOIN perp_reference_quotes q USING(symbol,observed_ms)
 LEFT JOIN mark_samples m USING(symbol,observed_ms) LEFT JOIN perp_risk_waiting_marks w USING(symbol,observed_ms)";
fn verify(r: &SqliteRow, bound: i64) -> Option<Quote> {
    let input = |t: &str, m: &str, i: &str| Input {
        at: r.get(t),
        mark: r.get(m),
        index: r.get(i),
    };
    let q = Quote::new(
        input("bg_ms", "bg_mark", "bg_index"),
        input("mx_ms", "mx_mark", "mx_index"),
        r.get("received_ms"),
    )
    .ok()?;
    let same = |k: &str, n: i64| r.get::<Option<i64>, _>(k) == Some(n);
    (q.received >= bound
        && same("observed_ms", q.at())
        && same("ledger_ms", q.received)
        && same("mark_price", q.mark)
        && same("index_price", q.index)
        && same("mark_atoms", q.mark)
        && same("index_atoms", q.index)
        && (same("applied", q.mark) || same("queued", q.mark)))
    .then_some(q)
}
// On restart verify both the newest accepted price and every unprocessed
// observation before any risk worker runs. Full historical replay is in audit-funding.
pub(super) async fn check_heads(c: &mut SqliteConnection, bound: i64) -> Result<()> {
    use futures_util::TryStreamExt;
    let sql = format!("{SELECT} WHERE d.symbol=? AND d.observed_ms>=? ORDER BY d.observed_ms");
    for symbol in BASES {
        let (head, latest, legacy): (i64, i64, i64) = sqlx::query_as(
            "SELECT COALESCE((SELECT max(observed_ms) FROM mark_samples WHERE symbol=?1),0),
            COALESCE((SELECT max(observed_ms) FROM perp_reference_quotes WHERE symbol=?1),0),
            (SELECT legacy_ms FROM reference_cutovers WHERE symbol=?1)",
        )
        .bind(symbol)
        .fetch_one(&mut *c)
        .await?;
        let mut rows = sqlx::query(&sql).bind(symbol).bind(head).fetch(&mut *c);
        let mut prev = None;
        let mut saw_head = head <= legacy;
        while let Some(r) = rows.try_next().await? {
            let q = verify(&r, bound).ok_or_else(|| bad("双源行情最新凭证不符，请先核对账本"))?;
            saw_head |= q.at() == head;
            if let Some((x, y, _)) = prev {
                ensure(q.bitget.at > x && q.mexc.at > y, "双源行情时间顺序不符")?;
            }
            prev = Some((q.bitget.at, q.mexc.at, q.at()));
        }
        ensure(
            saw_head && prev.map_or(0, |(_, _, t)| t) == latest,
            "缺少最近的双源行情凭证",
        )?;
    }
    Ok(())
}
pub async fn audit(c: &mut SqliteConnection) -> Result<u64> {
    use futures_util::TryStreamExt;
    let Some(bound) = bound(c).await? else {
        return Ok(0);
    };
    review::validate(c, bound, true).await?;
    let mut errors=sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM perp_reference_quotes q LEFT JOIN dual_quotes d USING(symbol,observed_ms) WHERE d.symbol IS NULL").fetch_one(&mut *c).await? as u64;
    let sql = format!("{SELECT} ORDER BY d.symbol,d.observed_ms");
    let mut rows = sqlx::query(&sql).fetch(c);
    let mut last = (String::new(), 0, 0);
    while let Some(r) = rows.try_next().await? {
        let s: String = r.get("symbol");
        let a = r.get::<i64, _>("bg_ms");
        let b = r.get::<i64, _>("mx_ms");
        if (last.0 == s && (a <= last.1 || b <= last.2)) || verify(&r, bound).is_none() {
            errors += 1
        }
        last = (s, a, b);
    }
    Ok(errors)
}
pub(super) async fn page(
    c: &mut SqliteConnection,
    symbol: &str,
    before: Option<i64>,
    at: Option<i64>,
    size: i64,
) -> Result<(i64, Vec<Value>, Option<i64>)> {
    let bound = bound(c)
        .await?
        .ok_or_else(|| bad("当前账本未绑定双源行情"))?;
    let mut sql = format!("{SELECT} WHERE d.symbol=? AND d.observed_ms<? AND m.price IS NOT NULL");
    if at.is_some() {
        sql.push_str(" AND d.observed_ms=?")
    }
    sql.push_str(" ORDER BY d.observed_ms DESC LIMIT ?");
    let mut query = sqlx::query(&sql)
        .bind(symbol)
        .bind(before.unwrap_or(i64::MAX));
    if let Some(t) = at {
        query = query.bind(t)
    }
    let rows = query.bind(size + 1).fetch_all(c).await?;
    let mut data = Vec::new();
    for r in rows.iter().take(size as usize) {
        let q = verify(r, bound).ok_or_else(|| bad("双源报价与入账凭证不一致"))?;
        data.push(q.view(symbol));
    }
    let next = if rows.len() > size as usize {
        data.last().and_then(|v| v["atMs"].as_i64())
    } else {
        None
    };
    Ok((bound, data, next))
}
