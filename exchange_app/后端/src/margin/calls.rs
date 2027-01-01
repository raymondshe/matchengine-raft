use super::levels::{CALL, LIQUIDATION};
use super::*;

pub mod audit;
mod inbox;
pub use inbox::{history, mark_read, support_card, unread};

const HOUR: i64 = 3_600_000;
pub(super) fn settings_json(
    revision: i64,
    threshold: i64,
    hours: i64,
    changed: Option<i64>,
) -> Value {
    json!({"revision":revision.to_string(),"thresholdPercent":threshold,"repeatHours":hours,
        "minPercent":111,"maxPercent":200,"changedMs":changed,"nextChangeMs":changed.map(|at|at.saturating_add(HOUR))})
}
pub async fn configure(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(
        v.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind" | "symbol" | "expectedRevision" | "thresholdPercent" | "repeatHours"
                )
            })
        }),
        "预警设置包含未知字段",
    )?;
    let market = Market::get(base(v)?)?;
    let threshold = v["thresholdPercent"]
        .as_i64()
        .filter(|n| (111..=200).contains(n))
        .ok_or_else(|| bad("预警比例须为 1.11 至 2.00，最多两位小数"))?;
    let hours = v["repeatHours"]
        .as_i64()
        .filter(|n| matches!(n, 1 | 4 | 12 | 24))
        .ok_or_else(|| bad("请选择 1、4、12 或 24 小时"))?;
    let last:Option<(i64,i64,i64,i64)>=sqlx::query_as("SELECT revision,threshold,hours,changed_ms FROM margin_call_rules WHERE uid=? AND symbol=? ORDER BY revision DESC LIMIT 1")
        .bind(&u.id).bind(market.symbol).fetch_optional(&mut *c).await?;
    let (rev, old_threshold, old_hours, changed) = last.unwrap_or((0, CALL, 24, 0));
    if v["expectedRevision"] != rev.to_string().as_str() {
        return Err(Error(
            StatusCode::CONFLICT,
            "预警设置已更新，请重新核对".into(),
        ));
    }
    ensure(
        threshold != old_threshold || hours != old_hours,
        "请选择需要变更的预警条件",
    )?;
    let now = now_ms();
    if rev > 0 && now < changed.saturating_add(HOUR) {
        return Err(Error(StatusCode::CONFLICT, "距上次修改未满 1 小时".into()));
    }
    let next = rev
        .checked_add(1)
        .ok_or_else(|| bad("预警设置版本超出范围"))?;
    sqlx::query("INSERT INTO margin_call_rules(uid,symbol,revision,threshold,hours,changed_ms,after_notice,nonce)
       VALUES(?1,?2,?3,?4,?5,?6,(SELECT COALESCE(MAX(seq),0) FROM margin_call_notices WHERE uid=?1 AND symbol=?2),?7)")
       .bind(&u.id).bind(market.symbol).bind(next).bind(threshold).bind(hours).bind(now).bind(nonce).execute(c).await?;
    Ok(
        json!({"owner":u.id,"symbol":market.symbol,"callSettings":settings_json(next,threshold,hours,Some(now))}),
    )
}
fn severity(p: &Portfolio, mark: i64, threshold: i64) -> Option<&'static str> {
    if p.at_or_below(mark, LIQUIDATION) {
        Some("liquidation")
    } else if p.at_or_below(mark, threshold) {
        Some("call")
    } else {
        None
    }
}
fn should_notify(kind: &str, previous: Option<&str>, last: i64, hours: i64, at: i64) -> bool {
    previous.is_none()
        || (kind == "liquidation" && previous == Some("call"))
        || at.saturating_sub(last) >= hours * HOUR
}
pub(super) fn work_due(p: &Portfolio, mark: i64, r: &SqliteRow, at: i64) -> bool {
    let threshold = r.get::<Option<i64>, _>("call_threshold").unwrap_or(CALL);
    match severity(p, mark, threshold) {
        None => r.get::<Option<i64>, _>("call_cycle").is_some(),
        Some(kind) => should_notify(
            kind,
            r.get("last_kind"),
            r.get::<Option<i64>, _>("last_call_ms").unwrap_or(0),
            r.get::<Option<i64>, _>("call_hours").unwrap_or(24),
            at,
        ),
    }
}
async fn close(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    reason: &str,
    at: i64,
) -> Result<()> {
    sqlx::query("UPDATE margin_call_cycles SET closed_ms=MAX(opened_ms,?),outcome=? WHERE uid=? AND symbol=? AND closed_ms IS NULL")
        .bind(at).bind(reason).bind(uid).bind(market.symbol).execute(c).await?;
    Ok(())
}
pub(super) async fn close_repaid(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
) -> Result<()> {
    sqlx::query("UPDATE margin_call_cycles SET closed_ms=MAX(opened_ms,?3),outcome='repaid' WHERE uid=?1 AND symbol=?2 AND closed_ms IS NULL
      AND NOT EXISTS (SELECT 1 FROM loans WHERE uid=?1 AND symbol=?2 AND (principal>0 OR interest>0))").bind(uid).bind(market.symbol).bind(now_ms()).execute(c).await?;
    Ok(())
}
pub async fn after_settlement(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
) -> Result<()> {
    let threshold:Option<i64>=sqlx::query_scalar("SELECT COALESCE((SELECT threshold FROM margin_call_rules WHERE uid=?1 AND symbol=?2 ORDER BY revision DESC LIMIT 1),122)
       FROM margin_call_cycles WHERE uid=?1 AND symbol=?2 AND closed_ms IS NULL").bind(uid).bind(market.symbol).fetch_optional(&mut *c).await?;
    if let Some(limit) = threshold
        && !Portfolio::read(c, uid, market)
            .await?
            .at_or_below(mark, limit)
    {
        close(c, uid, market, "recovered", now_ms()).await?;
    }
    Ok(())
}
// Capture the portfolio before this observation can trigger an automatic transfer or liquidation.
pub async fn observe(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
    observed: i64,
) -> Result<bool> {
    observe_at(c, uid, market, mark, observed, now_ms()).await
}
async fn observe_at(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
    observed: i64,
    at: i64,
) -> Result<bool> {
    if !(0..=90_000).contains(&at.saturating_sub(observed)) {
        return Ok(false);
    }
    let rule:Option<(i64,i64,i64)>=sqlx::query_as("SELECT seq,threshold,hours FROM margin_call_rules WHERE uid=? AND symbol=? ORDER BY revision DESC LIMIT 1")
        .bind(uid).bind(market.symbol).fetch_optional(&mut *c).await?;
    let threshold = rule.map_or(CALL, |v| v.1);
    let hours = rule.map_or(24, |v| v.2);
    let evaluated = at / 1000;
    let p = Portfolio::read_at(c, uid, market, evaluated).await?;
    let cycle: Option<i64> = sqlx::query_scalar(
        "SELECT seq FROM margin_call_cycles WHERE uid=? AND symbol=? AND closed_ms IS NULL",
    )
    .bind(uid)
    .bind(market.symbol)
    .fetch_optional(&mut *c)
    .await?;
    let Some(kind) = severity(&p, mark, threshold) else {
        if cycle.is_some() {
            close(c, uid, market, "recovered", at).await?;
        }
        return Ok(false);
    };
    let cycle = match cycle {
        Some(n) => n,
        None => sqlx::query("INSERT INTO margin_call_cycles(uid,symbol,opened_ms) VALUES(?,?,?)")
            .bind(uid)
            .bind(market.symbol)
            .bind(at)
            .execute(&mut *c)
            .await?
            .last_insert_rowid(),
    };
    let previous:Option<(i64,String,i64)>=sqlx::query_as("SELECT seq,event,created_ms FROM margin_call_notices WHERE cycle=? ORDER BY seq DESC LIMIT 1")
        .bind(cycle).fetch_optional(&mut *c).await?;
    if !should_notify(
        kind,
        previous.as_ref().map(|e| e.1.as_str()),
        previous.as_ref().map_or(0, |e| e.2),
        hours,
        at,
    ) {
        return Ok(true);
    }
    let [q, b] = &p.coins;
    let event=sqlx::query("INSERT INTO margin_call_notices(id,uid,symbol,cycle,rule,previous,event,threshold,hours,mark,observed_ms,created_ms,
      journal_before,quote_free,quote_held,base_free,base_held,quote_owed,base_owed)
      VALUES(?,?,?,?,?,?,?,?,?,?,?,?,(SELECT COALESCE(MAX(seq),0) FROM movements),?,?,?,?,?,?)")
      .bind(id()).bind(uid).bind(market.symbol).bind(cycle).bind(rule.map(|v|v.0)).bind(previous.map(|v|v.0)).bind(kind).bind(threshold).bind(hours)
      .bind(mark).bind(observed).bind(at).bind(q.free).bind(q.held).bind(b.free).bind(b.held).bind(q.loan.owed()).bind(b.loan.owed()).execute(&mut *c).await?.last_insert_rowid();
    record_debts(c, DebtEvidence::MarginCall, uid, market, event, evaluated).await?;
    sqlx::query("INSERT INTO margin_call_delivery(seq,ready_ms) VALUES(?,?)")
        .bind(event)
        .bind(at)
        .execute(c)
        .await?;
    Ok(true)
}
fn portfolio(r: &SqliteRow) -> Portfolio {
    let holding = |free, held, owed| Holding {
        free,
        held,
        loan: Loan {
            principal: owed,
            ..Default::default()
        },
    };
    Portfolio {
        coins: [
            holding(
                r.get("quote_free"),
                r.get("quote_held"),
                r.get("quote_owed"),
            ),
            holding(r.get("base_free"), r.get("base_held"), r.get("base_owed")),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn every_notice_interval_obeys_its_exact_deadline_and_escalation() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE users(id TEXT PRIMARY KEY); CREATE TABLE orders(id TEXT PRIMARY KEY);
           CREATE TABLE commands(uid TEXT,nonce TEXT,result TEXT,PRIMARY KEY(uid,nonce));
           CREATE TABLE wallets(uid TEXT,wallet TEXT,asset TEXT,free INTEGER,held INTEGER,PRIMARY KEY(uid,wallet,asset));
           CREATE TABLE movements(seq INTEGER PRIMARY KEY);").execute(&mut db).await.unwrap();
        sqlx::raw_sql(include_str!("../../margin_loans.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../margin_calls.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        let market = Market::get("ETH").unwrap();
        let t = 1_750_000_000_000_i64;
        for hours in [1, 4, 12, 24] {
            let uid = hours.to_string();
            sqlx::query("INSERT INTO users VALUES(?)")
                .bind(&uid)
                .execute(&mut db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO commands VALUES(?,'config','{}')")
                .bind(&uid)
                .execute(&mut db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO margin_call_rules(uid,symbol,revision,threshold,hours,changed_ms,after_notice,nonce) VALUES(?,'ETH',1,125,?,?,0,'config')")
                .bind(&uid).bind(hours).bind(t-100).execute(&mut db).await.unwrap();
            sqlx::query("INSERT INTO wallets VALUES(?,'margin:ETH','ETH',?,0)")
                .bind(&uid)
                .bind(SCALE)
                .execute(&mut db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO loans VALUES(?,'ETH','USDT',?,0,?,0)")
                .bind(&uid)
                .bind(1000 * SCALE)
                .bind(t / 1000)
                .execute(&mut db)
                .await
                .unwrap();
            let deadline = t + hours * HOUR;
            for (at, price, count) in [
                (t, 1200, 1),
                (deadline - 1, 1200, 1),
                (deadline, 1200, 2),
                (deadline + 1, 1050, 3),
                (deadline + 2, 1050, 3),
                (deadline + 3, 1800, 3),
                (deadline + 4, 1200, 4),
            ] {
                observe_at(&mut db, &uid, market, price * SCALE, at, at)
                    .await
                    .unwrap();
                let actual: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM margin_call_notices WHERE uid=?")
                        .bind(&uid)
                        .fetch_one(&mut db)
                        .await
                        .unwrap();
                assert_eq!(actual, count, "{hours}h at {at}, {price}");
            }
            let cycles: i64 =
                sqlx::query_scalar("SELECT count(*) FROM margin_call_cycles WHERE uid=?")
                    .bind(&uid)
                    .fetch_one(&mut db)
                    .await
                    .unwrap();
            assert_eq!(cycles, 2);
        }
    }
}
