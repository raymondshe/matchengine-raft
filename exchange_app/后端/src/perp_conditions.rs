use crate::{
    auth,
    core::*,
    order_policy::Policy,
    position_exits::{self, PriceEvent},
    trade,
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection};
pub mod reports;

pub const ACCOUNT_LIMIT: i64 = 200;

const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('perp_conditional_orders','perp_condition_events','perp_trigger_rules')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.conditional')='object' OR json_type(result,'$.triggerRule')='object') OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='perp_conditional_account')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if tables != 3 {
        ensure(
            tables == 0
                && !sqlx::query_scalar::<_, bool>(EVIDENCE)
                    .fetch_one(&mut *c)
                    .await?,
            "合约条件开仓资料不完整，请核对备份",
        )?;
    }
    sqlx::raw_sql(include_str!("../perp_conditions.sql"))
        .execute(&mut *c)
        .await?;
    sqlx::query("INSERT INTO perp_conditional_dispatch(symbol,received_ms,turn_ms)
        SELECT p.symbol,MIN(p.updated_ms),? FROM perp_conditional_orders p WHERE p.state='queued' AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=p.symbol AND r.stage!='done')
        GROUP BY p.symbol ON CONFLICT(symbol) DO NOTHING").bind(now_ms()).execute(c).await?;
    Ok(())
}
pub async fn rule(c: &mut SqliteConnection, symbol: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT seq,bps FROM perp_trigger_rules WHERE symbol=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(symbol)
    .fetch_optional(c)
    .await?
    .unwrap_or((0, 500)))
}
pub async fn update_rule(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.admin()?;
    let symbol = base(v)?;
    let bps = v["bps"]
        .as_i64()
        .filter(|n| (1..=10000).contains(n))
        .ok_or_else(|| bad("价差保护须为 1 至 10000 个基点"))?;
    let (old, prior) = rule(c, symbol).await?;
    ensure(
        v["expected"].as_str() == Some(old.to_string().as_str()) && bps != prior,
        "保护阈值或版本已变化，请重新核对",
    )?;
    let seq = sqlx::query(
        "INSERT INTO perp_trigger_rules(symbol,bps,actor,previous,at_ms) VALUES(?,?,?,?,?)",
    )
    .bind(symbol)
    .bind(bps)
    .bind(&u.id)
    .bind((old != 0).then_some(old))
    .bind(now_ms())
    .execute(&mut *c)
    .await?
    .last_insert_rowid();
    audit(
        c,
        &u.id,
        "perp_trigger_rule",
        symbol,
        &format!("{prior} → {bps} bps"),
    )
    .await?;
    Ok(json!({"triggerRule":{"symbol":symbol,"revision":seq.to_string(),"bps":bps}}))
}
pub async fn place(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.active()?;
    crate::cooling::allow(c, &u.id, "futures").await?;
    let allowed = [
        "kind",
        "venue",
        "intent",
        "wallet",
        "symbol",
        "side",
        "workingType",
        "direction",
        "triggerPrice",
        "type",
        "price",
        "priceMatch",
        "quantity",
        "leverage",
        "timeInForce",
        "goodTillDate",
        "selfTradePreventionMode",
        "priceProtect",
        "ruleRevision",
        "feeRevision",
    ];
    ensure(
        v.as_object()
            .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
            && v["venue"] == "perp"
            && (v.get("intent").is_none() || v["intent"] == "open")
            && (v.get("wallet").is_none() || v["wallet"] == "futures"),
        "请选择合约条件开仓参数",
    )?;
    let symbol = base(v)?;
    let side = choice(v, "side", &["buy", "sell"])?;
    let working = choice(v, "workingType", &["mark", "contract"])?;
    let above = choice(v, "direction", &["above", "below"])? == "above";
    let trigger = number(v, "triggerPrice")?;
    let qty = number(v, "quantity")?;
    trade::order_steps("perp", symbol, trigger, qty)?;
    let kind = choice(v, "type", &["limit", "market"])?;
    Policy::read("perp", kind, v)?;
    let deadline = trade::deadlines::term(v, false, now_ms())?;
    let tif = v["timeInForce"]
        .as_str()
        .unwrap_or(if kind == "limit" { "GTC" } else { "IOC" });
    let pricing = trade::price_match::Mode::read(v, "perp", kind)?;
    let limit = if kind == "limit" && pricing.is_none() {
        let price = number(v, "price")?;
        trade::order_steps("perp", symbol, price, qty)?;
        Some(price)
    } else {
        ensure(v.get("price").is_none(), "保护市价和盘口取价无需输入委托价")?;
        None
    };
    ensure(
        notional(qty, limit.unwrap_or(trigger))? >= 5 * SCALE,
        "最小委托金额为 5 USDT",
    )?;
    let leverage = v["leverage"]
        .as_i64()
        .filter(|x| [1, 2, 3, 5, 10].contains(x))
        .ok_or_else(|| bad("请选择合约逐仓杠杆"))?;
    let stp = trade::prevention::Mode::read("perp", v)?;
    let protected = match v.get("priceProtect") {
        None => false,
        Some(x) => x.as_bool().ok_or_else(|| bad("价格保护开关无效"))?,
    };
    let (revision, bps) = rule(c, symbol).await?;
    if protected {
        ensure(
            v["ruleRevision"].as_str() == Some(revision.to_string().as_str()),
            "价差保护阈值已更新，请重新确认",
        )?;
    } else {
        ensure(v.get("ruleRevision").is_none(), "未启用价差保护")?;
    }
    let fees = trade::commissions::quoted(c, "perp", symbol, v).await?;
    let (px, at, seq) = if working == "mark" {
        let (p, t) = trade::fresh_stored_mark(c, symbol).await?;
        (p, t, None)
    } else {
        let (p, t, n) = position_exits::last_trade(c, symbol)
            .await?
            .ok_or_else(|| bad("暂无本站合约成交价"))?;
        (p, t, Some(n))
    };
    ensure(
        if above { trigger > px } else { trigger < px },
        "条件会立即触发，请重新核对方向和触发价",
    )?;
    let outstanding: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM perp_conditional_orders WHERE uid=? AND state IN ('armed','queued')",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(
        outstanding < ACCOUNT_LIMIT,
        "每个账户最多可同时等待 200 笔合约条件开仓",
    )?;
    let id = id();
    let created = now_ms();
    sqlx::query("INSERT INTO perp_conditional_orders(id,uid,symbol,side,working,above,trigger_price,reference,reference_ms,reference_seq,quantity,leverage,execution,limit_price,price_match,tif,deadline,stp,fee_revision,protect_bps,rule_revision,created_ms,updated_ms)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(&u.id).bind(symbol).bind(side).bind(working).bind(above).bind(trigger).bind(px).bind(at).bind(seq).bind(qty).bind(leverage).bind(kind).bind(limit)
        .bind(pricing.map(|p|p.name())).bind(tif).bind(deadline).bind(stp.name()).bind(fees.revision).bind(protected.then_some(bps))
        .bind((protected&&revision>0).then_some(revision)).bind(created).bind(created).execute(&mut *c).await?;
    Ok(json!({"id":id,"conditional":reports::detail(c,&id).await?}))
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let id = text(v, "id", 64)?;
    let n=sqlx::query("UPDATE perp_conditional_orders SET state='cancelled',reason='用户撤销条件开仓',updated_ms=? WHERE id=? AND uid=? AND state='armed'")
        .bind(now_ms()).bind(id).bind(&u.id).execute(c).await?.rows_affected();
    ensure(n == 1, "没有可撤回的待触发开仓条件")?;
    Ok(json!({"ok":true,"id":id,"owner":u.id}))
}

// A cap on the divergence is expressed against the latest contract price. Compare integer atoms.
pub(crate) fn required_bps(mark: i64, last: i64) -> i64 {
    ((i128::from((mark - last).abs()) * 10000 + i128::from(last) - 1) / i128::from(last)).min(10001)
        as i64
}
const DUE:&str="SELECT seq FROM perp_conditional_orders WHERE state='armed' AND symbol=?1 AND working='mark' AND above=1 AND trigger_price<=?2 AND (deadline IS NULL OR deadline>?5) AND ((?4='mark' AND protect_bps IS NULL) OR protect_bps>=?6)
 UNION ALL SELECT seq FROM perp_conditional_orders WHERE state='armed' AND symbol=?1 AND working='mark' AND above=0 AND trigger_price>=?2 AND (deadline IS NULL OR deadline>?5) AND ((?4='mark' AND protect_bps IS NULL) OR protect_bps>=?6)
 UNION ALL SELECT seq FROM perp_conditional_orders WHERE state='armed' AND symbol=?1 AND working='contract' AND above=1 AND trigger_price<=?3 AND (deadline IS NULL OR deadline>?5) AND ((?4='contract' AND protect_bps IS NULL) OR protect_bps>=?6)
 UNION ALL SELECT seq FROM perp_conditional_orders WHERE state='armed' AND symbol=?1 AND working='contract' AND above=0 AND trigger_price>=?3 AND (deadline IS NULL OR deadline>?5) AND ((?4='contract' AND protect_bps IS NULL) OR protect_bps>=?6)";

pub async fn observe(c: &mut SqliteConnection, symbol: &str, event: PriceEvent) -> Result<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM perp_conditional_orders WHERE symbol=? AND state='armed')",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?;
    if !active {
        return Ok(());
    }
    let (source, mark, last) = match event.seq {
        Some(seq) => (
            "contract",
            trade::stored_mark(c, symbol)
                .await?
                .filter(|(_, t)| trade::fresh_mark(*t)),
            Some((event.price, event.at, seq)),
        ),
        None => (
            "mark",
            Some((event.price, event.at)),
            position_exits::last_trade(c, symbol).await?,
        ),
    };
    let gap = mark.zip(last).map(|((m, _), (l, _, _))| required_bps(m, l));
    let bind = |q| {
        sqlx::query(q)
            .bind(symbol)
            .bind(mark.map(|m| m.0))
            .bind(last.map(|t| t.0))
            .bind(source)
            .bind(event.at)
            .bind(gap)
    };
    // No observation row is allocated on ordinary ticks. Capture each actual price pair before later fills change it.
    let sql = format!("SELECT EXISTS({DUE}) yes");
    if !bind(&sql).fetch_one(&mut *c).await?.get::<bool, _>("yes") {
        return Ok(());
    }
    let seq=sqlx::query("INSERT INTO perp_condition_events(symbol,source,mark_price,mark_ms,trade_price,trade_ms,fill_seq) VALUES(?,?,?,?,?,?,?)")
        .bind(symbol).bind(source).bind(mark.map(|m|m.0)).bind(mark.map(|m|m.1)).bind(last.map(|t|t.0)).bind(last.map(|t|t.1)).bind(last.map(|t|t.2)).execute(&mut *c).await?.last_insert_rowid();
    let update = format!(
        "UPDATE perp_conditional_orders SET state='queued',event=?7,updated_ms=?8 WHERE seq IN ({DUE})"
    );
    bind(&update).bind(seq).bind(now_ms()).execute(c).await?;
    Ok(())
}

/// Process only the qualifying event currently being replayed. One taker can produce
/// multiple prices before the outer matching operation starts its condition pass.
pub async fn at_price(
    c: &mut SqliteConnection,
    symbol: &str,
    price: PriceEvent,
    limit: usize,
) -> Result<(Vec<PriceEvent>, usize)> {
    if limit == 0 {
        return Ok((Vec::new(), 0));
    }
    let sample = match price.seq {
        Some(fill) => {
            sqlx::query_scalar(
                "SELECT seq FROM perp_condition_events WHERE fill_seq=? AND source='contract'",
            )
            .bind(fill)
            .fetch_optional(&mut *c)
            .await?
        }
        None => sqlx::query_scalar(
            "SELECT seq FROM perp_condition_events WHERE symbol=? AND mark_ms=? AND source='mark'",
        )
        .bind(symbol)
        .bind(price.at)
        .fetch_optional(&mut *c)
        .await?,
    };
    drain_event(c, symbol, sample, limit).await
}

async fn drain_event(
    c: &mut SqliteConnection,
    symbol: &str,
    sample: Option<i64>,
    limit: usize,
) -> Result<(Vec<PriceEvent>, usize)> {
    let mut prints = Vec::new();
    let mut count = 0;
    let Some(event) = sample else {
        return Ok((prints, count));
    };
    while count < limit {
        let Some(row)=sqlx::query("SELECT p.*,e.mark_price AS sample_mark FROM perp_conditional_orders p JOIN perp_condition_events e ON e.seq=p.event WHERE p.symbol=? AND p.event=? AND p.state='queued' ORDER BY p.seq LIMIT 1")
            .bind(symbol).bind(event).fetch_optional(&mut *c).await? else {break};
        let seq: i64 = row.get("seq");
        let mut child = c.begin().await?;
        match execute(&mut child, &row).await {
            Ok((id, events)) => {
                sqlx::query("UPDATE perp_conditional_orders SET state='triggered',child=?,updated_ms=? WHERE seq=? AND state='queued'").bind(id).bind(now_ms()).bind(seq).execute(&mut *child).await?;
                child.commit().await?;
                prints.extend(events);
            }
            Err(e) if e.0.is_client_error() || e.0 == StatusCode::SERVICE_UNAVAILABLE => {
                child.rollback().await?;
                let at = now_ms();
                let state = if row
                    .get::<Option<i64>, _>("deadline")
                    .is_some_and(|end| end <= at)
                {
                    "expired"
                } else {
                    "rejected"
                };
                sqlx::query(
                    "UPDATE perp_conditional_orders SET state=?,reason=?,updated_ms=? WHERE seq=?",
                )
                .bind(state)
                .bind(e.1)
                .bind(at)
                .bind(seq)
                .execute(&mut *c)
                .await?;
            }
            Err(e) => {
                child.rollback().await?;
                return Err(e);
            }
        }
        count += 1;
    }
    Ok((prints, count))
}

async fn execute(
    c: &mut SqliteConnection,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<(String, Vec<PriceEvent>)> {
    let uid: &str = row.get("uid");
    let symbol: &str = row.get("symbol");
    let side: &str = row.get("side");
    let kind: &str = row.get("execution");
    let deadline: Option<i64> = row.get("deadline");
    ensure(deadline.is_none_or(|end| end > now_ms()), "条件委托已到期")?;
    let u = auth::user_from_row(
        &sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
            .bind(uid)
            .fetch_one(&mut *c)
            .await?,
    );
    u.active()?;
    let mut v = json!({"venue":"perp","intent":"open","symbol":symbol,"type":kind,"side":side,"quantity":fmt(row.get("quantity")),"leverage":row.get::<i64,_>("leverage"),"selfTradePreventionMode":row.get::<&str,_>("stp")});
    if kind == "market" {
        let mark = row
            .get::<Option<i64>, _>("sample_mark")
            .ok_or_else(|| unavailable("缺少触发时的标记价"))?;
        v["price"] = json!(fmt(position_exits::protected_market_price(
            mark,
            side == "sell"
        )?));
    } else {
        if let Some(mode) = row.get::<Option<&str>, _>("price_match") {
            v["priceMatch"] = json!(mode)
        } else {
            v["price"] = json!(fmt(row.get("limit_price")))
        }
        v["timeInForce"] = json!(row.get::<&str, _>("tif"));
        if let Some(end) = deadline {
            v["goodTillDate"] = json!(end);
        }
    }
    let fees = trade::commissions::revision(c, symbol, row.get("fee_revision")).await?;
    let (out, prints) =
        trade::match_with_fees(c, &u, &v, trade::Placement::ConditionalOpen, Some(fees)).await?;
    Ok((text(&out, "id", 64)?.to_owned(), prints))
}

pub async fn expire(c: &mut SqliteConnection, owner: Option<&str>, at: i64) -> Result<usize> {
    let n=sqlx::query("UPDATE perp_conditional_orders SET state='expired',updated_ms=?1,reason='条件委托已到期' WHERE seq IN
        (SELECT seq FROM perp_conditional_orders WHERE state IN ('armed','queued') AND deadline IS NOT NULL AND deadline<=?1 AND (?2 IS NULL OR uid=?2) ORDER BY deadline,seq LIMIT 64)")
        .bind(at).bind(owner).execute(c).await?.rows_affected();
    Ok(n as usize)
}

pub async fn schedule_remainder(c: &mut SqliteConnection, symbol: &str) -> Result<()> {
    sqlx::query("INSERT INTO perp_conditional_dispatch(symbol,received_ms,turn_ms) SELECT ?1,?2,?2 WHERE EXISTS(SELECT 1 FROM perp_conditional_orders WHERE symbol=?1 AND state='queued') ON CONFLICT(symbol) DO NOTHING")
        .bind(symbol).bind(now_ms()).execute(c).await?;
    Ok(())
}

pub async fn dispatch(c: &mut SqliteConnection, symbol: &str) -> Result<bool> {
    let work = trade::clearing::WORK;
    let sample=sqlx::query_scalar("SELECT event FROM perp_conditional_orders WHERE symbol=? AND state='queued' ORDER BY event,seq LIMIT 1").bind(symbol).fetch_optional(&mut *c).await?;
    let (prints, _) = drain_event(c, symbol, sample, work).await?;
    let filled = !prints.is_empty();
    position_exits::after_trades(c, symbol, prints, 0).await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM perp_conditional_orders WHERE symbol=? AND state='queued')",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?;
    if pending {
        sqlx::query("UPDATE perp_conditional_dispatch SET turn_ms=? WHERE symbol=?")
            .bind(now_ms())
            .bind(symbol)
            .execute(c)
            .await?;
    } else {
        sqlx::query("DELETE FROM perp_conditional_dispatch WHERE symbol=?")
            .bind(symbol)
            .execute(c)
            .await?;
    }
    Ok(filled)
}
