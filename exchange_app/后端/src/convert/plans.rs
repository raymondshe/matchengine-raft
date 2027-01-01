use super::*;
use chrono::{DateTime, Datelike, Months, Utc};
use std::time::Duration;

const DAY: i64 = 86_400_000;
const NEXT_CHECK: i64 = 3_000;
pub(super) fn occurrence(anchor: i64, cadence: &str, cycle: i64) -> Result<i64> {
    let invalid = || bad("定期兑换日期超出范围");
    ensure(cycle >= 0, "计划期数无效")?;
    match cadence {
        "day" | "week" => cycle
            .checked_mul(if cadence == "day" { DAY } else { 7 * DAY })
            .and_then(|v| anchor.checked_add(v))
            .ok_or_else(invalid),
        "month" => DateTime::<Utc>::from_timestamp_millis(anchor)
            .and_then(|t| t.checked_add_months(Months::new(cycle.try_into().ok()?)))
            .map(|t| t.timestamp_millis())
            .ok_or_else(invalid),
        _ => Err(bad("定期兑换周期无效")),
    }
}
// Derive every occurrence from the original UTC instant. February can shorten a
// month without permanently moving a plan started on the 31st to the 28th.
pub(super) fn latest_cycle(anchor: i64, cadence: &str, at: i64) -> Result<i64> {
    let diff = at.saturating_sub(anchor).max(0);
    if cadence == "day" || cadence == "week" {
        return Ok(diff / (if cadence == "day" { DAY } else { 7 * DAY }));
    }
    let month = |t| {
        DateTime::<Utc>::from_timestamp_millis(t)
            .map(|d| i64::from(d.year()) * 12 + i64::from(d.month0()))
            .ok_or_else(|| bad("定期兑换日期无效"))
    };
    let n = (month(at)? - month(anchor)?).max(0);
    Ok(if occurrence(anchor, cadence, n)? > at {
        (n - 1).max(0)
    } else {
        n
    })
}
async fn event(
    c: &mut SqliteConnection,
    plan: &str,
    action: &str,
    reason: &str,
    at: i64,
    slot: i64,
    missed: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO convert_events(owner,plan,action,reason,at_ms,slot_ms,missed) SELECT owner,id,?,?,?,?,? FROM convert_plans WHERE id=?")
        .bind(action).bind(reason).bind(at).bind(slot).bind(missed).bind(plan).execute(c).await?;
    Ok(())
}
async fn get(c: &mut SqliteConnection, owner: &str, pid: &str) -> Result<SqliteRow> {
    sqlx::query("SELECT * FROM convert_plans WHERE owner=? AND id=?")
        .bind(owner)
        .bind(pid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "闪兑计划不存在".into()))
}
async fn stop(c: &mut SqliteConnection, r: &SqliteRow, end: &str, at: i64) -> Result<()> {
    let plan = r.get::<&str, _>("id");
    if r.get::<&str, _>("mode") == "limit" {
        let qty = r.get::<i64, _>("quantity");
        change(
            c,
            r.get("owner"),
            r.get("pay_wallet"),
            r.get("source"),
            (qty, -qty),
            plan,
            "闪兑限价退回",
        )
        .await?;
    }
    sqlx::query("UPDATE convert_plans SET state=?,reason='',revision=revision+1 WHERE id=?")
        .bind(end)
        .bind(plan)
        .execute(&mut *c)
        .await?;
    event(c, plan, end, "", at, 0, 0).await
}
pub async fn restrict(c: &mut SqliteConnection, owner: &str) -> Result<()> {
    let rows =
        sqlx::query("SELECT * FROM convert_plans WHERE owner=? AND state IN('active','paused')")
            .bind(owner)
            .fetch_all(&mut *c)
            .await?;
    for r in rows {
        stop(c, &r, "restricted", now_ms()).await?
    }
    Ok(())
}
pub async fn create(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    customer(u)?;
    let pair: Pair =
        serde_json::from_value(v["pair"].clone()).map_err(|_| bad("闪兑币种或账户无效"))?;
    pair.validate()?;
    pair.available(c).await?;
    let mode = choice(v, "mode", &["limit", "recurring"])?;
    let quantity = number(v, "quantity")?;
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM convert_plans WHERE owner=? AND state IN('active','paused')",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(n < ACTIVE_CAP, "每个账户最多保留 32 个活动或暂停的兑换计划")?;
    let at = now_ms();
    let pid = id();
    let (minimum, cadence, expiry, cycle, due) = if mode == "limit" {
        ensure(
            v.get("cadence").is_none() && v.get("first").is_none(),
            "限价兑换无需定期周期",
        )?;
        let days = v["days"]
            .as_i64()
            .filter(|d| [1, 3, 7, 30].contains(d))
            .ok_or_else(|| bad("有效期可选 1、3、7 或 30 天"))?;
        let minimum = number(v, "minimum")?;
        change(
            c,
            &u.id,
            &pair.pay_wallet,
            &pair.from,
            (-quantity, quantity),
            &pid,
            "闪兑限价冻结",
        )
        .await?;
        (minimum, "", at + days * DAY, 0, at + days * DAY)
    } else {
        ensure(
            v.get("minimum").is_none() && v.get("days").is_none(),
            "定期兑换无需限价和到期日",
        )?;
        let cadence = choice(v, "cadence", &["day", "week", "month"])?;
        let first = match v.get("first").and_then(Value::as_str) {
            Some("now") => 0,
            Some("next") => 1,
            None if v.get("first").is_none() => 1,
            _ => return Err(bad("首期安排无效")),
        };
        (0, cadence, 0, first, occurrence(at, cadence, first)?)
    };
    sqlx::query("INSERT INTO convert_plans(id,owner,mode,source,target,pay_wallet,receive_wallet,quantity,minimum,cadence,created_ms,expires_ms,first_cycle,cycle,due_ms,wake_ms,state) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'active')")
        .bind(&pid).bind(&u.id).bind(mode).bind(&pair.from).bind(&pair.to).bind(&pair.pay_wallet).bind(&pair.receive_wallet)
        .bind(quantity).bind(minimum).bind(cadence).bind(at).bind(expiry).bind(cycle).bind(cycle).bind(due).bind(if mode=="limit"{at}else{due}).execute(&mut *c).await?;
    event(c, &pid, "created", "", at, 0, 0).await?;
    if mode == "limit" || cycle == 0 {
        let r = get(c, &u.id, &pid).await?;
        process(c, &r, now_ms()).await?
    }
    Ok(history::plan(&get(c, &u.id, &pid).await?))
}
pub async fn manage(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let pid = text(v, "plan", 64)?;
    let r = get(c, &u.id, pid).await?;
    let expected = text(v, "revision", 20)?;
    ensure(
        expected == r.get::<i64, _>("revision").to_string(),
        "计划已有变化，请重新核对",
    )?;
    let at = now_ms();
    let state = r.get::<&str, _>("state");
    match v["kind"].as_str() {
        Some("convert_cancel") => {
            ensure(matches!(state, "active" | "paused"), "该兑换计划已结束")?;
            let expired =
                r.get::<&str, _>("mode") == "limit" && r.get::<i64, _>("expires_ms") <= at;
            stop(c, &r, if expired { "expired" } else { "cancelled" }, at).await?
        }
        Some("convert_resume") => {
            customer(u)?;
            ensure(
                state == "paused" && r.get::<&str, _>("mode") == "recurring",
                "只有暂停的定期兑换可恢复",
            )?;
            Pair::row(&r).available(c).await?;
            let anchor = r.get("created_ms");
            let cadence = r.get("cadence");
            let cycle = (latest_cycle(anchor, cadence, at)? + 1).max(r.get("cycle"));
            let due = occurrence(anchor, cadence, cycle)?;
            sqlx::query("UPDATE convert_plans SET state='active',reason='',cycle=?,due_ms=?,wake_ms=?,revision=revision+1 WHERE id=?").bind(cycle).bind(due).bind(due).bind(pid).execute(&mut *c).await?;
            event(c, pid, "resumed", "", at, due, 0).await?;
        }
        _ => return Err(bad("未知的闪兑计划操作")),
    }
    Ok(history::plan(&get(c, &u.id, pid).await?))
}
enum Decision {
    Fill(Price, i64, String),
    Wait(&'static str),
}
async fn decision(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    pair: &Pair,
    at: i64,
) -> Result<Decision> {
    if let Err(e) = pair.available(c).await {
        return if e.0 == StatusCode::SERVICE_UNAVAILABLE {
            Ok(Decision::Wait("asset_hold"))
        } else {
            Err(e)
        };
    }
    let price = match Price::read(c, pair, at).await {
        Ok(p) => p,
        Err(e) if e.0 == StatusCode::SERVICE_UNAVAILABLE => {
            return Ok(Decision::Wait("stale_price"));
        }
        Err(e) => return Err(e),
    };
    let qty = r.get("quantity");
    let receive = match price.amounts(qty, "from") {
        Ok((_, q)) => q,
        Err(_) => return Ok(Decision::Wait("precision")),
    };
    if receive < r.get::<i64, _>("minimum") {
        return Ok(Decision::Wait("limit_price"));
    }
    let (free, _) = balance(c, r.get("owner"), &pair.pay_wallet, &pair.from).await?;
    if r.get::<&str, _>("mode") == "recurring" && free < qty {
        return Ok(Decision::Wait("balance"));
    }
    if balance(c, r.get("owner"), &pair.receive_wallet, &pair.to)
        .await?
        .0
        > i64::MAX - receive
    {
        return Ok(Decision::Wait("balance_limit"));
    }
    let Some(m) = dealer(c, pair, qty, receive).await? else {
        return Ok(Decision::Wait("inventory"));
    };
    Ok(Decision::Fill(price, receive, m))
}
async fn process(c: &mut SqliteConnection, r: &SqliteRow, at: i64) -> Result<()> {
    let pid = r.get::<&str, _>("id");
    let owner = r.get::<&str, _>("owner");
    let mode = r.get::<&str, _>("mode");
    let active: bool = sqlx::query_scalar(
        "SELECT frozen=0 AND banned=0 AND role='customer' FROM users WHERE id=?",
    )
    .bind(owner)
    .fetch_one(&mut *c)
    .await?;
    if !active {
        return stop(c, r, "restricted", at).await;
    }
    let limit = mode == "limit";
    let expiry = r.get::<i64, _>("expires_ms");
    if limit && at >= expiry {
        return stop(c, r, "expired", at).await;
    }
    let anchor = r.get("created_ms");
    let cadence = r.get("cadence");
    let current = r.get::<i64, _>("cycle");
    let (cycle, slot, missed, next) = if limit {
        (0, anchor, 0, 0)
    } else {
        let n = latest_cycle(anchor, cadence, at)?;
        if n < current {
            return Ok(());
        }
        (
            n,
            occurrence(anchor, cadence, n)?,
            n - current,
            occurrence(anchor, cadence, n + 1)?,
        )
    };
    let pair = Pair::row(r);
    let reason = match decision(c, r, &pair, at).await? {
        Decision::Fill(price, receive, maker) => {
            let q = r.get("quantity");
            let terms = Terms {
                id: String::new(),
                pair,
                unit: "from".into(),
                requested: q,
                pay: q,
                receive,
                price,
                issued: at,
                expires: 0,
            };
            book(
                c,
                Source {
                    owner,
                    mode,
                    plan: Some(pid),
                    slot,
                    missed,
                },
                &terms,
                &maker,
                at,
            )
            .await?;
            if limit {
                sqlx::query("UPDATE convert_plans SET state='filled',reason='',revision=revision+1 WHERE id=?").bind(pid).execute(c).await?;
                return Ok(());
            }
            ""
        }
        Decision::Wait(reason) => {
            if limit {
                sqlx::query("UPDATE convert_plans SET wake_ms=?,reason=? WHERE id=?")
                    .bind(expiry.min(at + NEXT_CHECK))
                    .bind(reason)
                    .bind(pid)
                    .execute(c)
                    .await?;
                return Ok(());
            }
            event(
                c,
                pid,
                if reason == "balance" {
                    "paused"
                } else {
                    "skipped"
                },
                reason,
                at,
                slot,
                missed,
            )
            .await?;
            reason
        }
    };
    sqlx::query("UPDATE convert_plans SET state=?,cycle=?,due_ms=?,wake_ms=?,reason=?,revision=revision+1 WHERE id=?")
        .bind(if reason=="balance"{"paused"}else{"active"}).bind(cycle+1).bind(next).bind(next).bind(reason).bind(pid).execute(c).await?;
    Ok(())
}
async fn tick(a: &App) -> Result<usize> {
    let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM convert_plans WHERE state='active' AND wake_ms<=? ORDER BY wake_ms,seq LIMIT 32").bind(now_ms()).fetch_all(&a.db).await?;
    for pid in &ids {
        let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
        let row =
            sqlx::query("SELECT * FROM convert_plans WHERE id=? AND state='active' AND wake_ms<=?")
                .bind(pid)
                .bind(now_ms())
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(r) = row
            && let Err(e) = process(&mut tx, &r, now_ms()).await
        {
            tx.rollback().await?;
            // Back off this plan after a failed transaction so it cannot monopolize the due queue.
            sqlx::query(
                "UPDATE convert_plans SET wake_ms=? WHERE id=? AND state='active' AND wake_ms<=?",
            )
            .bind(now_ms() + NEXT_CHECK)
            .bind(pid)
            .bind(now_ms())
            .execute(&a.writer)
            .await?;
            eprintln!("convert scheduler: {}", e.1);
            continue;
        }
        tx.commit().await?;
    }
    Ok(ids.len())
}
pub async fn worker(a: App) {
    loop {
        let count = tick(&a).await.unwrap_or_else(|e| {
            eprintln!("convert worker: {}", e.1);
            0
        });
        tokio::time::sleep(Duration::from_millis(if count == 32 { 150 } else { 800 })).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn month_end_and_missed_cycles_use_original_utc_anchor() {
        let ts = |v: &str| DateTime::parse_from_rfc3339(v).unwrap().timestamp_millis();
        let jan = ts("2024-01-31T22:15:00Z");
        let feb = ts("2024-02-29T22:15:00Z");
        let march = ts("2024-03-31T22:15:00Z");
        assert_eq!(occurrence(jan, "month", 1).unwrap(), feb);
        assert_eq!(occurrence(jan, "month", 2).unwrap(), march);
        assert_eq!(latest_cycle(jan, "month", march - 1).unwrap(), 1);
        assert_eq!(latest_cycle(jan, "month", march).unwrap(), 2);
        assert_eq!(latest_cycle(jan, "week", jan + 29 * DAY).unwrap(), 4);
    }
}
