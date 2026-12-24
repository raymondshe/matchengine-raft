use crate::{auth, core::*, position_risk::Terms, trade, trailing_stops};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};

pub mod coverage;
pub mod entry;
pub mod ladder;
pub mod spread;
pub(crate) mod targets;
const TICK: i64 = 1_000_000;
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let (present, strategies, policies): (bool, bool, bool) = sqlx::query_as(
        "SELECT
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='exit_plans'),
        EXISTS(SELECT 1 FROM pragma_table_info('exit_plans') WHERE name='strategy'),
        EXISTS(SELECT 1 FROM pragma_table_info('exit_plans') WHERE name='high_tif')",
    )
    .fetch_one(&mut *c)
    .await?;
    if present && !strategies {
        coverage::before_legacy_rebuild(c).await?;
        // Preserve the public table name in foreign keys on fee, ADL and authorization
        // records. The startup transaction rechecks every retained reference at commit.
        sqlx::raw_sql("DROP TRIGGER IF EXISTS position_exit_closed; DROP TRIGGER IF EXISTS position_exit_restricted;
            PRAGMA defer_foreign_keys=ON;
            CREATE TEMP TABLE exit_plans_legacy AS SELECT * FROM exit_plans;
            DROP TABLE exit_plans;").execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../position_exit_table.sql"))
        .execute(&mut *c)
        .await?;
    // No account revisions are emitted when preserving historical plans above.
    let has_pricing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('exit_plans') WHERE name='high_match')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !has_pricing {
        for prefix in ["high", "low"] {
            let sql=format!("ALTER TABLE exit_plans ADD COLUMN {prefix}_match TEXT CHECK({prefix}_match IS NULL OR
                ({prefix}_trigger IS NOT NULL AND {prefix}_limit IS NULL AND {prefix}_match IN ('OPPONENT','OPPONENT_5','OPPONENT_10','OPPONENT_20','QUEUE','QUEUE_5','QUEUE_10','QUEUE_20')))");
            sqlx::query(&sql).execute(&mut *c).await?;
        }
    }
    if present && !strategies {
        let tifs = if policies {
            "high_tif,low_tif"
        } else {
            "'GTC','GTC'"
        };
        let has_stp:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('exit_plans_legacy') WHERE name='stp_mode')").fetch_one(&mut *c).await?;
        let stp = if has_stp { "stp_mode" } else { "NULL" };
        let has_match:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('exit_plans_legacy') WHERE name='high_match')").fetch_one(&mut *c).await?;
        let pricing = if has_match {
            "high_match,low_match"
        } else {
            "NULL,NULL"
        };
        let copy=format!("INSERT INTO exit_plans(seq,id,uid,contract_id,symbol,working,is_long,quantity,high_trigger,low_trigger,high_limit,low_limit,high_tif,low_tif,state,leg,observed_price,observed_ms,observed_seq,order_id,reason,created_ms,updated_ms,stp_mode,high_match,low_match)
            SELECT seq,id,uid,contract_id,symbol,working,is_long,quantity,high_trigger,low_trigger,high_limit,low_limit,{tifs},state,leg,observed_price,observed_ms,observed_seq,order_id,reason,created_ms,updated_ms,{stp},{pricing} FROM exit_plans_legacy");
        sqlx::query(&copy).execute(&mut *c).await?;
        sqlx::query("DROP TABLE exit_plans_legacy")
            .execute(&mut *c)
            .await?;
    }
    ladder::install(c).await?;
    sqlx::raw_sql(include_str!("../position_exits.sql"))
        .execute(&mut *c)
        .await?;
    sqlx::raw_sql(include_str!("../trailing_stops.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Clone, Copy)]
pub struct PriceEvent {
    pub price: i64,
    pub at: i64,
    pub seq: Option<i64>,
}
pub async fn last_trade(c: &mut SqliteConnection, symbol: &str) -> Result<Option<(i64, i64, i64)>> {
    Ok(sqlx::query_as("SELECT price,created*1000+COALESCE(subsecond_ms,0),seq FROM fills WHERE venue='perp' AND symbol=? ORDER BY seq DESC LIMIT 1")
      .bind(symbol).fetch_optional(c).await?)
}

#[derive(Clone, Copy)]
struct Leg {
    trigger: i64,
    limit: Option<i64>,
    pricing: Option<trade::price_match::Mode>,
    tif: &'static str,
}
fn leg(v: &Value) -> Result<Option<Leg>> {
    if v.is_null() {
        return Ok(None);
    }
    let trigger = number(v, "trigger")?;
    ensure(trigger % TICK == 0, "触发价最小变动为 0.01 USDT")?;
    let kind = choice(v, "execution", &["market", "limit"])?;
    let pricing = trade::price_match::Mode::read(v, "perp", kind)?;
    let limit = match kind {
        "limit" if pricing.is_some() => None,
        "limit" => {
            let price = number(v, "price")?;
            ensure(price % TICK == 0, "委托价最小变动为 0.01 USDT")?;
            Some(price)
        }
        _ => {
            ensure(
                v["price"].is_null(),
                "保护市价单由触发时的标记价确定保护范围",
            )?;
            None
        }
    };
    let tif = match (kind == "limit", v.get("timeInForce")) {
        (false, None) | (true, None) => "GTC",
        (true, Some(t)) if t == "GTC" => "GTC",
        (true, Some(t)) if t == "IOC" => "IOC",
        (true, Some(t)) if t == "FOK" => "FOK",
        _ => return Err(bad("条件限价方式须为 GTC、IOC 或 FOK，保护市价无需选择")),
    };
    Ok(Some(Leg {
        trigger,
        limit,
        pricing,
        tif,
    }))
}
pub async fn place(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
) -> Result<Value> {
    u.active()?;
    ensure(
        (v["strategy"] == "targetFixed") == v.get("triggerEstimates").is_some(),
        "请重新试算止盈止损触发价",
    )?;
    if v["strategy"] == "ladder" {
        return ladder::place(c, u, v).await;
    }
    ensure(
        v.get("levels").is_none() && v.get("tier").is_none() && v.get("ladder").is_none(),
        "请使用分档设置",
    )?;
    if v["strategy"] == "targetFixed" {
        let estimates = trade::calculator::triggers::confirm(a, c, u, h, v).await?;
        let mut terms = v.clone();
        terms["strategy"] = json!(if v["priceProtect"] == true {
            "protectedFixed"
        } else {
            "fixed"
        });
        let mut result = place_one(c, u, &terms, None).await?;
        targets::seal(a, c, &mut result, estimates).await?;
        return Ok(result);
    }
    place_one(c, u, v, None).await
}
async fn place_one(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    group: Option<(&str, i64)>,
) -> Result<Value> {
    let (batch, tier) = group.map_or((None, 0), |(key, i)| (Some(key), i));
    let symbol = base(v)?;
    let cid = text(v, "contract", 64)?;
    let follow = coverage::requested(v)?;
    let lot=sqlx::query("SELECT * FROM contracts WHERE id=? AND symbol=? AND state='open' AND (buyer=? OR seller=?)")
        .bind(cid).bind(symbol).bind(&u.id).bind(&u.id).fetch_one(&mut *c).await?;
    let long = lot.get::<&str, _>("buyer") == u.id;
    let quantity = if choice(v, "sizeMode", &["all", "fixed"])? == "fixed" {
        let q = number(v, "quantity")?;
        ensure(
            q % 10_000 == 0 && q <= lot.get::<i64, _>("quantity"),
            "条件数量须满足 0.0001 步长并在当前仓位内",
        )?;
        Some(q)
    } else {
        ensure(v["quantity"].is_null(), "全部可平模式无需填写固定数量")?;
        None
    };
    let (take, stop) = (leg(&v["takeProfit"])?, leg(&v["stopLoss"])?);
    let strategy = match v.get("strategy") {
        Some(_) => choice(v, "strategy", &["fixed", "trailing", "protectedFixed"])?,
        None => "fixed",
    };
    let protection = spread::requested(c, symbol, v).await?;
    // Older executors reject this explicit strategy when they cannot enforce both prices.
    ensure(
        (strategy == "protectedFixed") == protection.is_some(),
        "请使用支持价差保护的固定止盈止损设置",
    )?;
    let strategy = if protection.is_some() {
        "fixed"
    } else {
        strategy
    };
    let (high, low) = if long { (take, stop) } else { (stop, take) };
    let (mark, mark_ms) = trade::fresh_stored_mark(c, symbol).await?;
    ensure(!Terms::read(&lot).triggered(mark), "仓位已触及维持保证金线")?;
    let working = choice(v, "workingType", &["mark", "contract"])?;
    let reference = if working == "mark" {
        PriceEvent {
            price: mark,
            at: mark_ms,
            seq: None,
        }
    } else {
        let (price, at, seq) = last_trade(c, symbol)
            .await?
            .ok_or_else(|| bad("暂无本站合约成交价"))?;
        PriceEvent {
            price,
            at,
            seq: Some(seq),
        }
    };
    let trail = if strategy == "trailing" {
        ensure(take.is_none() && stop.is_none(), "跟踪止损须单独设置")?;
        Some(trailing_stops::Terms::read(v, long, reference.price)?)
    } else {
        ensure(
            v.get("callbackRate").is_none() && v.get("activationPrice").is_none(),
            "请使用跟踪止损委托设置回调条件",
        )?;
        ensure(take.is_some() || stop.is_some(), "请设置止盈或止损")?;
        None
    };
    ensure(
        high.is_none_or(|l| l.trigger > reference.price)
            && low.is_none_or(|l| l.trigger < reference.price),
        "触发方向与所选行情当前价格不符，请重新核对",
    )?;
    let latest: Option<(String, String)> = if tier > 0 {
        None
    } else {
        sqlx::query_as(
        "SELECT id,state FROM exit_plans WHERE contract_id=? AND uid=? AND strategy=? AND tier=0 ORDER BY seq DESC LIMIT 1",
    )
    .bind(cid)
    .bind(&u.id)
    .bind(strategy)
    .fetch_optional(&mut *c)
    .await?
    };
    let expected = if v["replace"].is_null() {
        None
    } else {
        Some(text(v, "replace", 64)?)
    };
    let last_seen = match v.get("expectedLatest") {
        None => expected,
        Some(Value::Null) => None,
        Some(_) => Some(text(v, "expectedLatest", 64)?),
    };
    let active = latest
        .as_ref()
        .filter(|(_, state)| state == "armed")
        .map(|(id, _)| id.as_str());
    ensure(
        active == expected && latest.as_ref().map(|(id, _)| id.as_str()) == last_seen,
        "当前条件已变化，请刷新后重新确认",
    )?;
    let t = now_ms();
    if let Some(previous) = active {
        spread::confirm_edit(c, previous, v).await?;
        coverage::check_edit(c, previous, v).await?;
        sqlx::query("UPDATE exit_plans SET state='replaced',updated_ms=? WHERE id=?")
            .bind(t)
            .bind(previous)
            .execute(&mut *c)
            .await?;
    }
    let id = if let Some((key, 1)) = group {
        key.to_owned()
    } else {
        id()
    };
    let fees = trade::commissions::quoted(c, "perp", symbol, v).await?;
    let record=sqlx::query("INSERT INTO exit_plans(id,uid,contract_id,symbol,working,is_long,quantity,high_trigger,low_trigger,high_limit,low_limit,high_tif,low_tif,state,created_ms,updated_ms,strategy,stp_mode,high_match,low_match,ladder,tier)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'armed',?,?,?,?,?,?,?,?)")
        .bind(&id).bind(&u.id).bind(cid).bind(symbol).bind(working).bind(long).bind(quantity)
        .bind(high.map(|l|l.trigger)).bind(low.map(|l|l.trigger)).bind(high.and_then(|l|l.limit)).bind(low.and_then(|l|l.limit))
        .bind(high.map_or("GTC", |l|l.tif)).bind(low.map_or("GTC", |l|l.tif)).bind(t).bind(t).bind(strategy).bind(trade::prevention::Mode::read("perp",v)?.name())
        .bind(high.and_then(|l|l.pricing).map(|m|m.name())).bind(low.and_then(|l|l.pricing).map(|m|m.name())).bind(batch).bind(tier).execute(&mut *c).await?;
    trade::commissions::Binding::Exit(&id).save(c, fees).await?;
    if let Some(terms) = trail {
        terms
            .enroll(c, record.last_insert_rowid(), reference, t)
            .await?;
    }
    let mut ack = json!({"id":id,"owner":u.id,"contract":cid,"strategy":strategy,"state":"armed"});
    if let Some(rule) = protection {
        spread::enroll(c, &id, Some(record.last_insert_rowid()), None, rule).await?;
        ack["exitProtection"] = spread::rule_json(rule);
    }
    if follow {
        ack["coverageTerms"] = json!(
            coverage::enroll(c, &id, quantity.unwrap_or_else(|| lot.get("quantity")), t).await?
        );
        ack["followPosition"] = json!(true);
    }
    Ok(ack)
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let id = text(v, "id", 64)?;
    if let Some(scope) = v.get("scope") {
        if scope == "ladder" {
            return ladder::cancel(c, &u.id, id).await;
        }
        if scope == "family" {
            return coverage::cancel(c, &u.id, id).await;
        }
        ensure(scope == "lot", "撤销范围无效")?;
    }
    let result=sqlx::query("UPDATE exit_plans SET state='cancelled',updated_ms=?,reason='用户撤销' WHERE id=? AND uid=? AND state='armed'")
        .bind(now_ms()).bind(id).bind(&u.id).execute(c).await?;
    ensure(result.rows_affected() == 1, "条件已结束或不存在")?;
    Ok(json!({"id":id,"owner":u.id,"state":"cancelled"}))
}

pub(super) fn protected_market_price(mark: i64, sell: bool) -> Result<i64> {
    let band = mark / 10;
    let price = if sell {
        (mark - band + TICK - 1) / TICK * TICK
    } else {
        (mark + band).min(MAX_FIXED) / TICK * TICK
    };
    ensure(
        price > 0 && price <= MAX_FIXED && (price - mark).abs() <= band,
        "保护范围内无有效报价档位",
    )?;
    Ok(price)
}
async fn child_order(
    c: &mut SqliteConnection,
    p: &SqliteRow,
    limit: Option<i64>,
    tif: &str,
    pricing: Option<&str>,
) -> Result<(Value, Vec<PriceEvent>)> {
    let uid = p.get::<&str, _>("uid");
    let cid = p.get::<&str, _>("contract_id");
    let symbol = p.get::<&str, _>("symbol");
    let long = p.get::<bool, _>("is_long");
    let user = sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
        .bind(uid)
        .fetch_one(&mut *c)
        .await?;
    let u = auth::user_from_row(&user);
    u.active()?;
    let size:i64=sqlx::query_scalar("SELECT quantity FROM contracts WHERE id=? AND state='open' AND symbol=? AND ((? AND buyer=?) OR (NOT ? AND seller=?))")
        .bind(cid).bind(symbol).bind(long).bind(uid).bind(long).bind(uid).fetch_one(&mut *c).await?;
    let available = trade::closeable(c, cid, uid, size).await?;
    let q = p
        .get::<Option<i64>, _>("remaining_cap")
        .or_else(|| p.get("quantity"))
        .unwrap_or(size)
        .min(available);
    ensure(q > 0, "触发时可平数量为零")?;
    let is_limit = limit.is_some() || pricing.is_some();
    let mut order = json!({"venue":"perp","symbol":symbol,"contract":cid,"intent":"close","side":if long{"sell"}else{"buy"},
        "quantity":fmt(q),"type":if is_limit{"limit"}else{"market"}});
    if let Some(mode) = pricing {
        order["priceMatch"] = json!(mode);
    } else {
        let price = match limit {
            Some(p) => p,
            None => protected_market_price(trade::fresh_stored_mark(c, symbol).await?.0, long)?,
        };
        order["price"] = json!(fmt(price));
    }
    if is_limit {
        order["timeInForce"] = json!(tif);
    }
    let placement = if let Some(mode) = p.get::<Option<&str>, _>("stp_mode") {
        order["selfTradePreventionMode"] = json!(mode);
        trade::Placement::New
    } else {
        trade::Placement::ExternalOnly
    };
    let fees = trade::commissions::Binding::Exit(p.get("id"))
        .read(c)
        .await?;
    trade::match_with_fees(c, &u, &order, placement, Some(fees)).await
}
pub async fn process_prices(
    c: &mut SqliteConnection,
    symbol: &str,
    events: impl IntoIterator<Item = PriceEvent>,
) -> Result<bool> {
    let (changed, remaining) = after_trades(c, symbol, events, trade::clearing::WORK).await?;
    if remaining == 0 {
        crate::perp_conditions::schedule_remainder(c, symbol).await?;
    }
    Ok(changed)
}

/// Close-side actions keep their existing priority. Share one opening budget across all
/// prints, including any prints generated by the conditional children themselves.
pub(crate) async fn after_trades(
    c: &mut SqliteConnection,
    symbol: &str,
    events: impl IntoIterator<Item = PriceEvent>,
    mut budget: usize,
) -> Result<(bool, usize)> {
    let mut queue: std::collections::VecDeque<_> = events.into_iter().collect();
    let mut changed = false;
    while let Some(event) = queue.pop_front() {
        let (closes, visited) = reductions(c, symbol, event, -1, true).await?;
        changed |= visited > 0 || !closes.is_empty();
        queue.extend(closes);
        if budget > 0 {
            let (opens, n) = crate::perp_conditions::at_price(c, symbol, event, budget).await?;
            budget -= n;
            changed |= n > 0;
            queue.extend(opens);
        }
    }
    Ok((changed, budget))
}
pub(crate) async fn process_price_slice(
    c: &mut SqliteConnection,
    symbol: &str,
    event: PriceEvent,
    limit: i64,
    first: bool,
) -> Result<(Vec<PriceEvent>, usize)> {
    let (mut prints, visited) = reductions(c, symbol, event, limit, first).await?;
    let (opens, n) = crate::perp_conditions::at_price(
        c,
        symbol,
        event,
        (limit - visited as i64).max(0) as usize,
    )
    .await?;
    prints.extend(opens);
    Ok((prints, visited + n))
}
async fn reductions(
    c: &mut SqliteConnection,
    symbol: &str,
    event: PriceEvent,
    limit: i64,
    first: bool,
) -> Result<(Vec<PriceEvent>, usize)> {
    // Only crossed prices are visited. FIFO resolves contention between conditions on a single sample.
    let source = if event.seq.is_some() {
        "contract"
    } else {
        "mark"
    };
    if first {
        trailing_stops::advance(c, symbol, source, &event).await?;
    }
    let spread_event = spread::event_id(c, symbol, event).await?;
    if event.seq.is_none() {
        entry::observe(c, symbol, source, event, None, limit, spread_event).await?;
    }
    let (mut executions, mut visited) = entry::drain(c, symbol, limit).await?;
    loop {
        let remaining = if limit < 0 {
            -1
        } else {
            limit - visited as i64
        };
        let (prints, n) = process_due(c, symbol, source, &event, remaining, spread_event).await?;
        visited += n;
        let again = !prints.is_empty() && (limit < 0 || visited < limit as usize);
        executions.extend(prints);
        if !again {
            return Ok((executions, visited));
        }
    }
}
async fn process_due(
    c: &mut SqliteConnection,
    symbol: &str,
    source: &str,
    event: &PriceEvent,
    limit: i64,
    spread_event: Option<i64>,
) -> Result<(Vec<PriceEvent>, usize)> {
    let price = event.price;
    type DueExit = (i64, Option<i64>, Option<i64>, Option<i64>);
    let due: Vec<DueExit> = sqlx::query_as("SELECT seq,px,at_ms,observed_seq FROM (
      SELECT p.seq,NULL px,NULL at_ms,NULL observed_seq FROM exit_plans p WHERE state='armed' AND symbol=?1 AND working=?2 AND high_trigger<=?3 AND NOT EXISTS(SELECT 1 FROM exit_spread_terms t WHERE t.plan=p.seq)
      UNION ALL SELECT p.seq,NULL,NULL,NULL FROM exit_plans p WHERE state='armed' AND symbol=?1 AND working=?2 AND low_trigger>=?3 AND NOT EXISTS(SELECT 1 FROM exit_spread_terms t WHERE t.plan=p.seq)
      UNION ALL SELECT p.seq,m.price,m.at_ms,m.observed_seq FROM exit_spread_matches m JOIN exit_plans p ON p.id=m.terms WHERE m.sample=?5 AND p.state='armed'
      UNION ALL SELECT t.plan_seq,NULL,NULL,NULL FROM trailing_bands b CROSS JOIN trailing_terms t ON t.band=b.id
        WHERE b.symbol=?1 AND b.working=?2 AND b.is_long=1 AND b.stop>=?3
      UNION ALL SELECT t.plan_seq,NULL,NULL,NULL FROM trailing_bands b CROSS JOIN trailing_terms t ON t.band=b.id
        WHERE b.symbol=?1 AND b.working=?2 AND b.is_long=0 AND b.stop<=?3) ORDER BY seq LIMIT ?4")
        .bind(symbol)
        .bind(source)
        .bind(price)
        .bind(limit)
        .bind(spread_event)
        .fetch_all(&mut *c)
        .await?;
    let visited = due.len();
    let mut executions = Vec::new();
    for (seq, px, at, observed_seq) in due {
        let event = match (px, at) {
            (Some(price), Some(at)) => PriceEvent {
                price,
                at,
                seq: observed_seq,
            },
            _ => *event,
        };
        let price = event.price;
        let Some(p) = sqlx::query("SELECT p.*,g.granted-g.delegated remaining_cap FROM exit_plans p LEFT JOIN exit_coverage g ON g.plan=p.id WHERE p.seq=? AND p.state='armed'")
            .bind(seq)
            .fetch_optional(&mut *c)
            .await?
        else {
            continue;
        };
        let high = p
            .get::<Option<i64>, _>("high_trigger")
            .is_some_and(|t| price >= t);
        let name = if p.get::<&str, _>("strategy") == "trailing" {
            "trailingStop"
        } else if high == p.get::<bool, _>("is_long") {
            "takeProfit"
        } else {
            "stopLoss"
        };
        let limit = p.get::<Option<i64>, _>(if high { "high_limit" } else { "low_limit" });
        // Claim both legs before matching. A resulting full close may retire the counterparty's plan.
        sqlx::query("UPDATE exit_plans SET state='triggered',leg=?,observed_price=?,observed_ms=?,observed_seq=?,updated_ms=? WHERE seq=?")
            .bind(name).bind(price).bind(event.at).bind(event.seq).bind(now_ms()).bind(seq).execute(&mut *c).await?;
        let mut child = c.begin().await?;
        let tif = p.get::<&str, _>(if high { "high_tif" } else { "low_tif" });
        let pricing = p.get::<Option<&str>, _>(if high { "high_match" } else { "low_match" });
        match child_order(&mut child, &p, limit, tif, pricing).await {
            Ok((order, prints)) => {
                let oid = order["id"].as_str().ok_or_else(|| bad("子委托编号缺失"))?;
                sqlx::query("UPDATE exit_plans SET order_id=? WHERE seq=?")
                    .bind(oid)
                    .bind(seq)
                    .execute(&mut *child)
                    .await?;
                child.commit().await?;
                executions.extend(prints);
            }
            Err(e) if e.0.is_client_error() || e.0 == StatusCode::SERVICE_UNAVAILABLE => {
                // A market order with no liquidity can already have inserted an order and ledger entries.
                // Roll them back together, then retain its reason against the exact observed sample.
                child.rollback().await?;
                sqlx::query("UPDATE exit_plans SET state='expired',reason=? WHERE seq=?")
                    .bind(e.1)
                    .bind(seq)
                    .execute(&mut *c)
                    .await?;
            }
            Err(e) => {
                child.rollback().await?;
                return Err(e);
            }
        }
    }
    Ok((executions, visited))
}

const READ:&str="SELECT p.*,
    (SELECT json_extract(a.result,'$.triggerEstimates') FROM commands a
      WHERE a.uid=p.uid AND json_extract(a.result,'$.id')=p.id AND json_type(a.result,'$.triggerEstimates')='object') trigger_estimates,
    sp.bps spread_bps,sp.revision spread_revision,g.root coverage_root,g.parent coverage_parent,g.granted coverage_granted,g.delegated coverage_delegated,g.origin_size coverage_size,g.moved coverage_moved,g.inherited_extreme,o.state AS order_state,o.kind AS order_kind,o.time_in_force AS order_tif,o.price AS order_price,o.quantity AS order_size,o.stp_prevented AS order_prevented,o.remaining AS order_remaining,
    t.bps,t.activation,t.reference_price,t.reference_ms,t.reference_seq,t.activated_price,t.activated_ms,t.activated_seq,
    COALESCE(b.extreme,t.final_extreme) AS trail_extreme,COALESCE(b.stop,t.final_stop) AS trail_stop,
    f.price AS last_price,m.snapshot AS child_pricing FROM exit_plans p LEFT JOIN exit_spread_terms sp ON sp.plan=p.seq LEFT JOIN exit_coverage g ON g.plan=p.id LEFT JOIN trailing_terms t ON t.plan_seq=p.seq LEFT JOIN trailing_bands b ON b.id=t.band
    LEFT JOIN orders o ON o.id=p.order_id AND o.uid=p.uid
    LEFT JOIN order_price_matches m ON m.order_id=o.id AND m.revision=0
    LEFT JOIN fills f ON f.seq=CASE o.side
      WHEN 'buy' THEN (SELECT seq FROM fills WHERE buy=o.id ORDER BY seq DESC LIMIT 1)
      WHEN 'sell' THEN (SELECT seq FROM fills WHERE sell=o.id ORDER BY seq DESC LIMIT 1) END";
async fn describe(c: &mut SqliteConnection, p: &SqliteRow) -> Result<Value> {
    let long = p.get::<bool, _>("is_long");
    let describe_leg = |trigger_column, limit_column, tif_column, match_column| {
        p.get::<Option<i64>, _>(trigger_column).map(|trigger| {
            let limit = p.get::<Option<i64>, _>(limit_column);
            let mode=p.get::<Option<&str>,_>(match_column);
            let is_limit=limit.is_some() || mode.is_some();
            let mut terms=json!({
                "trigger": fmt(trigger),
                "execution": if is_limit { "limit" } else { "market" },
                "price": limit.map(fmt), "timeInForce": if is_limit {p.get::<&str,_>(tif_column)} else {"IOC"}
            });
            if let Some(m)=mode { terms["priceMatch"]=json!(m); }
            terms
        })
    };
    let high = describe_leg("high_trigger", "high_limit", "high_tif", "high_match");
    let low = describe_leg("low_trigger", "low_limit", "low_tif", "low_match");
    let (tp, sl) = if long { (high, low) } else { (low, high) };
    let child = if let Some(id) = p.get::<Option<&str>, _>("order_id") {
        let size: i64 = p.get("order_size");
        let left: i64 = p.get("order_remaining");
        let mut child = json!({
            "id": id, "state": p.get::<&str,_>("order_state"), "type": p.get::<&str,_>("order_kind"),
            "price": fmt(p.get("order_price")), "lastFillPrice": p.get::<Option<i64>,_>("last_price").map(fmt),
            "timeInForce": p.get::<&str,_>("order_tif"), "quantity": fmt(size), "filled": fmt(size-left-p.get::<i64,_>("order_prevented")),"preventedQuantity":fmt(p.get("order_prevented")), "remaining": fmt(left)
        });
        if let Some(raw) = p.get::<Option<&str>, _>("child_pricing") {
            child["initialPricing"] = trade::price_match::read_snapshot(raw)?;
        }
        Some(child)
    } else {
        None
    };
    let mut report = json!({
        "id": p.get::<&str,_>("id"), "contract": p.get::<&str,_>("contract_id"), "symbol": p.get::<&str,_>("symbol"),
        "ladder":p.get::<Option<&str>,_>("ladder"),"tier":p.get::<i64,_>("tier"),
        "exitProtection":spread::report(c,p.get("id"),p.get("spread_bps"),p.get("spread_revision")).await?,
        "owner":p.get::<&str,_>("uid"),"coverage":coverage::describe(p),"selfTradePreventionMode":p.get::<Option<&str>,_>("stp_mode"),"strategy":p.get::<&str,_>("strategy"),
        "trailing":(p.get::<&str,_>("strategy")=="trailing").then(||trailing_stops::describe(p)),
        "side": if long {"long"} else {"short"}, "quantity": p.get::<Option<i64>,_>("quantity").map(fmt),
        "takeProfit": tp, "stopLoss": sl, "workingType": p.get::<&str,_>("working"),
        "state": p.get::<&str,_>("state"), "leg": p.get::<Option<&str>,_>("leg"), "reason": p.get::<&str,_>("reason"),
        "observedPrice": p.get::<Option<i64>,_>("observed_price").map(fmt), "observedMs": p.get::<Option<i64>,_>("observed_ms"),
        "observedSeq": p.get::<Option<i64>,_>("observed_seq").map(|n|n.to_string()),
        "createdMs": p.get::<i64,_>("created_ms"), "updatedMs": p.get::<i64,_>("updated_ms"), "order": child
    });
    if let Some(raw) = p.get::<Option<&str>, _>("trigger_estimates") {
        report["triggerEstimates"] =
            serde_json::from_str(raw).map_err(|_| bad("条件试算回执异常"))?;
    }
    Ok(report)
}

pub async fn latest(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    contract: &str,
    strategy: &str,
) -> Result<Value> {
    let sql = format!(
        "{READ} WHERE p.uid=? AND p.contract_id=? AND p.symbol=? AND p.strategy=? AND p.tier=0 ORDER BY p.seq DESC LIMIT 1"
    );
    let row = sqlx::query(&sql)
        .bind(uid)
        .bind(contract)
        .bind(symbol)
        .bind(strategy)
        .fetch_optional(&mut *c)
        .await?;
    match row {
        Some(row) => describe(c, &row).await,
        None => Ok(Value::Null),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    id: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
    strategy: Option<String>,
    scope: Option<String>,
    family: Option<String>,
    ladder: Option<String>,
}
fn platform_scope(u: &User, scope: Option<&str>) -> Result<bool> {
    match scope {
        None | Some("mine") => Ok(false),
        Some("platform") => {
            u.admin()?;
            Ok(true)
        }
        _ => Err(bad("条件记录查询范围无效")),
    }
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = platform_scope(&u, q.scope.as_deref())?;
    let strategy = q.strategy.as_deref().unwrap_or("fixed");
    ensure(
        matches!(strategy, "fixed" | "trailing" | "all"),
        "条件委托策略无效",
    )?;
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "每页 1 至 100 笔")?;
    if let Some(id) = &q.id {
        ensure(
            !id.is_empty() && id.len() <= 64 && q.before.is_none(),
            "条件单查询编号无效",
        )?;
    }
    if let Some(root) = &q.family {
        ensure(uuid::Uuid::parse_str(root).is_ok(), "换手保护授权编号无效")?;
        let owns:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM exit_coverage g JOIN exit_plans p ON p.id=g.plan WHERE g.plan=? AND g.root=g.plan AND (p.uid=? OR ?))")
            .bind(root).bind(&u.id).bind(platform).fetch_one(&mut *tx).await?;
        ensure(owns, "没有可查看的换手保护授权")?;
    }
    if let Some(key) = &q.ladder {
        ensure(
            q.family.is_none() && uuid::Uuid::parse_str(key).is_ok(),
            "分档编号无效",
        )?;
        if let Some(cursor) = &q.before {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM exit_plans WHERE id=? AND ladder=? AND (uid=? OR ?))",
            )
            .bind(cursor)
            .bind(key)
            .bind(&u.id)
            .bind(platform)
            .fetch_one(&mut *tx)
            .await?;
            ensure(valid, "分档分页位置无效")?;
        }
    }
    let before = if let Some(id) = q.before {
        ensure(!id.is_empty() && id.len() <= 64, "条件单分页位置无效")?;
        sqlx::query_scalar(
            "SELECT CASE WHEN ? IS NULL THEN p.seq ELSE g.seq END FROM exit_plans p LEFT JOIN exit_coverage g ON g.plan=p.id WHERE p.id=? AND (? OR p.uid=?) AND (?='all' OR p.strategy=?) AND (? IS NULL OR g.root=?)",
        )
        .bind(&q.family).bind(id)
        .bind(platform)
        .bind(&u.id)
        .bind(strategy)
        .bind(strategy).bind(&q.family).bind(&q.family)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| bad("条件单分页位置无效"))?
    } else {
        i64::MAX
    };
    let mut sql = sqlx::QueryBuilder::new(READ);
    let seq = if q.family.is_some() { "g.seq" } else { "p.seq" };
    sql.push(" WHERE ").push(seq).push("<").push_bind(before);
    if let Some(id) = &q.id {
        sql.push(" AND p.id=").push_bind(id);
    }
    if let Some(root) = &q.family {
        sql.push(" AND g.root=").push_bind(root);
    }
    if let Some(key) = &q.ladder {
        sql.push(" AND p.ladder=").push_bind(key);
    }
    if !platform {
        sql.push(" AND p.uid=").push_bind(&u.id);
    }
    if strategy != "all" {
        sql.push(" AND p.strategy=").push_bind(strategy);
    }
    let rows = sql
        .push(" ORDER BY ")
        .push(seq)
        .push(" DESC LIMIT ")
        .push_bind((limit + 1) as i64)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<&str, _>("id"));
    let mut items = Vec::with_capacity(rows.len().min(limit));
    for row in rows.iter().take(limit) {
        items.push(describe(&mut tx, row).await?);
    }
    tx.commit().await?;
    Ok(Json(
        json!({"scope":if platform{"platform"}else{"mine"},"owner":u.id,"family":q.family,"ladder":q.ladder,"items":items,"next":next}),
    ))
}

pub async fn lookup(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    ensure(
        matches!(
            text(&v, "kind", 40)?,
            "position_exit" | "cancel_position_exit"
        ),
        "仅支持平仓条件回报",
    )?;
    let nonce = crate::api::command_nonce(&h)?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let item =
        crate::api::committed(&mut tx, &u.id, nonce, &digest(v.to_string().as_bytes())).await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":item})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillQuery {
    plan: String,
    before: Option<i64>,
    limit: Option<usize>,
    scope: Option<String>,
}
pub async fn fills(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<FillQuery>,
) -> Result<Json<Value>> {
    ensure(!q.plan.is_empty() && q.plan.len() <= 64, "条件单编号无效")?;
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "每页 1 至 100 笔")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = platform_scope(&u, q.scope.as_deref())?;
    let (oid,side,owner,filled):(String,String,String,i64)=sqlx::query_as("SELECT o.id,o.side,p.uid,o.quantity-o.remaining-o.stp_prevented FROM exit_plans p JOIN orders o ON o.id=p.order_id AND o.uid=p.uid WHERE p.id=? AND (? OR p.uid=?)")
        .bind(&q.plan).bind(platform).bind(&u.id).fetch_one(&mut *tx).await?;
    let (items, next) =
        crate::order_fills::page(&mut tx, &oid, &side, 0, i64::MAX, q.before, limit).await?;
    let settlement = crate::perp_close::summary(&mut tx, Some(&app), &oid, filled).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"plan":q.plan,"owner":owner,"order":oid,"items":items,"next":next,"closeSettlement":settlement}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_protection_rounds_inward_and_stays_in_the_supported_price_range() {
        for (mark, sell, buy) in [
            (19_123_456, 18_000_000, 21_000_000),
            (1_111_111, TICK, TICK),
            (MAX_FIXED, MAX_FIXED - MAX_FIXED / 10, MAX_FIXED),
        ] {
            assert_eq!(protected_market_price(mark, true).unwrap(), sell);
            assert_eq!(protected_market_price(mark, false).unwrap(), buy);
        }
        assert!(protected_market_price(1, true).is_err());
        assert!(protected_market_price(1, false).is_err());
    }
}
