use super::*;
use crate::perp_conditions;
pub const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('exit_spread_terms','exit_spread_levels','exit_spread_samples','exit_spread_intake')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.exitProtection')='object' OR json_type(result,'$.entryExit.exitProtection')='object') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.exitLevels[0].exitProtection')='object') OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='exit_spread_claim')";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if tables != 4 {
        let evidence: bool = sqlx::query_scalar(EVIDENCE).fetch_one(&mut *c).await?;
        ensure(
            !evidence && tables == 0,
            "合约价差保护资料不完整，请核对备份",
        )?;
    }
    sqlx::raw_sql(include_str!("../../exit_price_protection.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub async fn requested(
    c: &mut SqliteConnection,
    symbol: &str,
    terms: &Value,
) -> Result<Option<(i64, i64)>> {
    let enabled = terms
        .get("priceProtect")
        .map(|v| v.as_bool().ok_or_else(|| bad("请选择是否使用价差保护")))
        .transpose()?
        .unwrap_or(false);
    if !enabled {
        ensure(
            terms.get("ruleRevision").is_none(),
            "未开启价差保护，请核对规则",
        )?;
        return Ok(None);
    }
    let rule = perp_conditions::rule(c, symbol).await?;
    ensure(
        terms["ruleRevision"].as_str() == Some(rule.0.to_string().as_str()),
        "价差保护规则已更新，请重新确认",
    )?;
    Ok(Some(rule))
}
pub fn rule_json((revision, bps): (i64, i64)) -> Value {
    json!({"revision":revision.to_string(),"bps":bps})
}
pub async fn enroll(
    c: &mut SqliteConnection,
    id: &str,
    plan: Option<i64>,
    entry: Option<i64>,
    (revision, bps): (i64, i64),
) -> Result<()> {
    sqlx::query("INSERT INTO exit_spread_terms(id,plan,entry,revision,bps) VALUES(?,?,?,?,?)")
        .bind(id)
        .bind(plan)
        .bind(entry)
        .bind((revision > 0).then_some(revision))
        .bind(bps)
        .execute(c)
        .await?;
    Ok(())
}
pub async fn confirm_edit(c: &mut SqliteConnection, old: &str, v: &Value) -> Result<()> {
    let rev: Option<i64> =
        sqlx::query_scalar("SELECT COALESCE(revision,0) FROM exit_spread_terms WHERE id=?")
            .bind(old)
            .fetch_optional(&mut *c)
            .await?;
    if let Some(rev) = rev {
        ensure(
            v["previousProtectionRevision"].as_str() == Some(rev.to_string().as_str()),
            "请重新核对此仓位原有的价差保护",
        )?;
        sqlx::query("UPDATE exit_spread_terms SET edit_confirmed=1 WHERE id=?")
            .bind(old)
            .execute(c)
            .await?;
    } else {
        ensure(
            v.get("previousProtectionRevision").is_none(),
            "原保护委托已变化",
        )?;
    }
    Ok(())
}

// Separate indexes keep a persistent wide spread from scanning previously held legs on every tick.
static CROSSED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut ranges = Vec::new();
    for (source, price) in [("mark", "?2"), ("contract", "?3")] {
        for (above, comparison) in [(1, "<="), (0, ">=")] {
            for condition in ["held IS NULL", "held IS NOT NULL AND bps>=?4"] {
                ranges.push(format!("SELECT seq FROM exit_spread_levels WHERE active=1 AND symbol=?1 AND working='{source}' AND above={above} AND target{comparison}{price} AND {condition}"));
            }
        }
    }
    ranges.join(" UNION ALL ")
});
pub async fn permit(
    c: &mut SqliteConnection,
    symbol: &str,
    source: &str,
    marker: &str,
    price: i64,
) -> Result<bool> {
    let n=sqlx::query("INSERT INTO exit_spread_intake(slot,symbol,source,marker,price) SELECT 1,?1,?2,?3,?4 WHERE EXISTS(SELECT 1 FROM exit_spread_markets WHERE symbol=?1)")
        .bind(symbol).bind(source).bind(marker).bind(price).execute(c).await?.rows_affected();
    Ok(n > 0)
}
pub async fn permit_slice(c: &mut SqliteConnection, run: i64) -> Result<()> {
    sqlx::query("INSERT INTO exit_spread_intake(slot,symbol,source,marker,price) SELECT 1,r.symbol,'clearing',CAST(r.seq AS TEXT),r.mark FROM perp_risk_runs r WHERE r.seq=? AND EXISTS(SELECT 1 FROM exit_spread_levels l WHERE l.symbol=r.symbol)").bind(run).execute(c).await?;
    Ok(())
}

/// Observe at intake, while both prices are exactly the ones known to the matching engine.
/// Store one price pair across accounts, only for a first hold or a qualifying trigger.
pub async fn observe(c: &mut SqliteConnection, symbol: &str, event: PriceEvent) -> Result<()> {
    let watches: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM exit_spread_levels WHERE active=1 AND symbol=?)",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?;
    if !watches {
        return Ok(());
    }
    let (source, mark, last) = match event.seq {
        Some(seq) => (
            "contract",
            trade::stored_mark(c, symbol)
                .await?
                .filter(|(_, at)| trade::fresh_mark(*at)),
            Some((event.price, event.at, seq)),
        ),
        None => (
            "mark",
            Some((event.price, event.at)),
            last_trade(c, symbol).await?,
        ),
    };
    let (Some((mark, mark_ms)), Some((last, trade_ms, fill))) = (mark, last) else {
        return Ok(());
    };
    let needed = perp_conditions::required_bps(mark, last);
    let exists = format!("SELECT EXISTS({})", CROSSED.as_str());
    let crossed: bool = sqlx::query_scalar(&exists)
        .bind(symbol)
        .bind(mark)
        .bind(last)
        .bind(needed)
        .fetch_one(&mut *c)
        .await?;
    if !crossed {
        return Ok(());
    }
    let sample=sqlx::query("INSERT INTO exit_spread_samples(symbol,source,mark_price,mark_ms,trade_price,trade_ms,fill_seq) VALUES(?,?,?,?,?,?,?)")
        .bind(symbol).bind(source).bind(mark).bind(mark_ms).bind(last).bind(trade_ms).bind(fill).execute(&mut *c).await?.last_insert_rowid();
    let update = format!(
        "UPDATE exit_spread_levels SET held=CASE WHEN bps<?4 THEN ?5 ELSE held END, matched=CASE WHEN bps>=?4 THEN ?5 END WHERE seq IN ({})",
        CROSSED.as_str()
    );
    sqlx::query(&update)
        .bind(symbol)
        .bind(mark)
        .bind(last)
        .bind(needed)
        .bind(sample)
        .execute(c)
        .await?;
    Ok(())
}

pub async fn event_id(
    c: &mut SqliteConnection,
    symbol: &str,
    e: PriceEvent,
) -> Result<Option<i64>> {
    Ok(if let Some(seq) = e.seq {
        sqlx::query_scalar(
            "SELECT seq FROM exit_spread_samples WHERE source='contract' AND fill_seq=?",
        )
        .bind(seq)
        .fetch_optional(c)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT seq FROM exit_spread_samples WHERE source='mark' AND symbol=? AND mark_ms=?",
        )
        .bind(symbol)
        .bind(e.at)
        .fetch_optional(c)
        .await?
    })
}

pub async fn report(
    c: &mut SqliteConnection,
    id: &str,
    bps: Option<i64>,
    revision: Option<i64>,
) -> Result<Value> {
    let Some(bps) = bps else {
        return Ok(Value::Null);
    };
    let rows=sqlx::query("SELECT l.leg,l.matched=s.seq qualified,s.* FROM exit_spread_levels l JOIN exit_spread_samples s ON s.seq IN(l.held,l.matched) WHERE l.terms=? ORDER BY s.seq,l.leg")
        .bind(id).fetch_all(c).await?;
    let samples:Vec<_>=rows.into_iter().map(|r|json!({"leg":r.get::<&str,_>("leg"),"qualified":r.get::<Option<bool>,_>("qualified").unwrap_or(false),
        "source":r.get::<&str,_>("source"),"markPrice":fmt(r.get("mark_price")),"markMs":r.get::<i64,_>("mark_ms"),
        "tradePrice":fmt(r.get("trade_price")),"tradeMs":r.get::<i64,_>("trade_ms"),"fillSeq":r.get::<i64,_>("fill_seq").to_string()})).collect();
    Ok(json!({"revision":revision.unwrap_or(0).to_string(),"bps":bps,"samples":samples}))
}

pub async fn audit(c: &mut SqliteConnection) -> Result<i64> {
    let tables: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if tables != 4 {
        let evidence: bool = sqlx::query_scalar(EVIDENCE).fetch_one(c).await?;
        return Ok(i64::from(tables != 0 || evidence));
    }
    Ok(sqlx::query_scalar(include_str!("spread_checks.sql"))
        .fetch_one(c)
        .await?)
}
