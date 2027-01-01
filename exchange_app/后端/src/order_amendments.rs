use crate::{auth, core::*, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const AMENDMENT: &str = "SELECT a.*,d.good_till_ms,p.snapshot AS pricing,g.snapshot AS spot_peg FROM order_amendments a LEFT JOIN order_deadlines d ON d.order_id=a.original LEFT JOIN order_price_matches p ON p.order_id=a.result_order AND p.revision=a.seq LEFT JOIN spot_peg_orders g ON g.amendment=a.seq AND g.order_id=a.result_order";

fn detail(row: &SqliteRow) -> Result<Value> {
    let previous_total: i64 = row.get("old_total");
    let previous_left: i64 = row.get("old_left");
    let prevented_before: i64 = row.get("stp_before");
    let before = previous_total - previous_left - prevented_before;
    let requested: i64 = row.get("requested_left");
    let method: &str = row.get("method");
    let mut item = json!({
        "revision":row.get::<i64,_>("seq").to_string(), "createdMs":row.get::<i64,_>("created_ms"),
        "originalId":row.get::<&str,_>("original"), "id":row.get::<&str,_>("result_order"),
        "venue":row.get::<&str,_>("venue"), "wallet":row.get::<&str,_>("wallet"),
        "symbol":row.get::<&str,_>("symbol"), "side":row.get::<&str,_>("side"), "intent":row.get::<&str,_>("intent"),
        "method":method, "oldPrice":fmt(row.get("old_price")), "price":fmt(row.get("new_price")),
        "oldTotal":fmt(previous_total), "oldRemaining":fmt(previous_left), "filledBefore":fmt(before),"preventedBefore":fmt(prevented_before),"preventedQuantity":fmt(row.get("stp_during")),
        "requestedRemaining":fmt(requested), "quantity":fmt(if method=="replace"{requested}else{before+prevented_before+requested}),
        "filled":fmt(row.get("filled_now")), "remaining":fmt(row.get("left_after")), "state":row.get::<&str,_>("state_after"),
        "reserveBefore":fmt(row.get("reserve_before")), "reserveAfter":fmt(row.get("reserve_after"))
    });
    if row.get::<Option<i64>, _>("through_fill_seq").is_some() {
        item["fillDetails"] = Value::Bool(true);
    }
    if row.get::<&str, _>("time_in_force") == "POST_ONLY" {
        item["timeInForce"] = json!("POST_ONLY");
    }
    if let Some(end) = row.get::<Option<i64>, _>("good_till_ms") {
        item["timeInForce"] = json!("GTD");
        item["goodTillDate"] = json!(end);
    }
    if let Some(pricing) = row.get::<Option<&str>, _>("pricing") {
        item["pricing"] = trade::price_match::read_snapshot(pricing)?;
    }
    if let Some(raw) = row.get::<Option<&str>, _>("spot_peg") {
        item["spotPeg"] = trade::price_match::read_snapshot(raw)?;
    }
    Ok(item)
}

async fn latest_fill(c: &mut SqliteConnection) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM fills")
        .fetch_one(c)
        .await?)
}

pub enum Target {
    Independent,
    WaitingList,
}

pub async fn amend(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    target: Target,
) -> Result<(Value, Option<i64>, Option<String>)> {
    u.active()?;
    let id = text(v, "id", 64)?;
    let old = sqlx::query(
        "SELECT * FROM deadline_orders WHERE id=? AND uid=? AND state='open' AND kind='limit'",
    )
    .bind(id)
    .bind(&u.id)
    .fetch_optional(&mut *c)
    .await?
    .ok_or_else(|| bad("该限价委托已结束或不存在"))?;
    ensure(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM disconnect_orders m JOIN disconnect_guards g ON g.id=m.guard WHERE m.order_id=? AND g.state='armed')").bind(id).fetch_one(&mut *c).await?,"请先关闭这笔委托的断线保护再改单")?;
    let wallet: &str = old.get("wallet");
    let venue: &str = old.get("venue");
    ensure(
        !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM scaled_legs WHERE child=?)")
            .bind(id)
            .fetch_one(&mut *c)
            .await?,
        "分批委托的档位不能改单，可撤销单档或整批余单",
    )?;
    if venue == "spot" && matches!(target, Target::Independent) {
        ensure(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM spot_grid_legs WHERE child=?)",
            )
            .bind(id)
            .fetch_one(&mut *c)
            .await?,
            "网格委托不能直接改单，可撤销该格或停止整个网格",
        )?;
        crate::spot_conditions::ensure_independent(c, id).await?;
    }
    let symbol: &str = old.get("symbol");
    let side: &str = old.get("side");
    let intent: &str = old.get("intent");
    ensure(
        old.get::<i64, _>("iceberg_qty") == 0,
        "冰山委托请先撤单，再按新价格或展示量下单",
    )?;
    let policy: &str = old.get("time_in_force");
    let deadline = old.get::<Option<i64>, _>("good_till_ms");
    ensure(
        v.get("goodTillDate")
            .is_none_or(|t| deadline.is_some() && t.as_i64() == deadline),
        "改单沿用原到期时间，请撤单后重新设置",
    )?;
    if let Some(end) = deadline {
        ensure(end > now_ms(), "原 GTD 委托已经到期")?;
    }
    ensure(
        text(v, "wallet", 32)? == wallet && text(v, "venue", 8)? == venue && base(v)? == symbol,
        "委托与当前市场不一致",
    )?;
    let old_price: i64 = old.get("price");
    let old_left: i64 = old.get("remaining");
    let old_total: i64 = old.get("quantity");
    let reserve: i64 = old.get("reserve");
    let expected = &v["expected"];
    ensure(
        text(expected, "revision", 20)? == old.get::<i64, _>("amend_seq").to_string()
            && number(expected, "price")? == old_price
            && number(expected, "remaining")? == old_left
            && number(expected, "quantity")? == old_total,
        "委托已成交或已修改，请读取最新委托后重新核对",
    )?;
    let peg = trade::spot_peg::resolve(
        c,
        v,
        venue,
        "limit",
        policy,
        symbol,
        side,
        Some((id, old_price)),
    )
    .await?;
    let (price, pricing) = match &peg {
        Some(q) => (q.price, None),
        None => trade::price_match::resolve(c, v, venue, "limit", symbol, side).await?,
    };
    let left = number(v, "remaining")?;
    trade::order_steps(venue, symbol, price, left)?;
    if let Some(q) = &peg {
        let mark = if wallet.starts_with("margin:") {
            Some(trade::references::fresh_spot(c, symbol).await?.0)
        } else {
            None
        };
        q.validate_price(symbol, left, mark)?;
    }
    ensure(
        price != old_price || left != old_left || pricing.is_some() || peg.is_some(),
        "价格和剩余数量没有变化",
    )?;
    let method = if venue == "perp" {
        ensure(
            old.get::<i64, _>("amend_count") < 9999,
            "此合约委托已达到修改上限",
        )?;
        "requeue"
    } else if peg.is_none() && price == old_price && left < old_left {
        "keep"
    } else {
        "replace"
    };
    if matches!(target, Target::WaitingList) {
        ensure(
            venue == "spot" && method == "keep",
            "组合主单仅支持原价保留顺位减量",
        )?;
    }
    let cap = crate::margin_orders::borrow_cap(v, old.get("margin_effect"))?;
    ensure(
        cap.is_none() || method == "replace",
        "仅撤旧换新可产生新借款",
    )?;
    let log = sqlx::query(
        "INSERT INTO order_amendments(uid,original,venue,symbol,wallet,side,intent,method,created_ms,
          old_price,new_price,old_total,old_left,requested_left,reserve_before,time_in_force)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&u.id).bind(id).bind(venue).bind(symbol).bind(wallet).bind(side).bind(intent)
    .bind(method).bind(now_ms()).bind(old_price).bind(price).bind(old_total).bind(old_left)
    .bind(left).bind(reserve).bind(policy).execute(&mut *c).await?.last_insert_rowid();
    // Only fills posted by this command belong in its receipt. A perpetual order can
    // keep the same ID through many amendments, with independent fills between them.
    let after_fill = if method == "keep" {
        None
    } else {
        Some(latest_fill(c).await?)
    };
    let mut release_move = None;
    let mut repayment = None;
    let result_id = if method == "keep" {
        let total = old_total - old_left + left;
        ensure(
            notional(total, price)? >= 5 * SCALE,
            "最小委托金额为 5 USDT",
        )?;
        let required = if side == "buy" {
            notional(left, price)?
        } else {
            left
        };
        let release = reserve - required;
        ensure(release >= 0, "原委托冻结金额异常")?;
        let asset = if side == "buy" { "USDT" } else { symbol };
        release_move = change_recorded(
            c,
            &u.id,
            wallet,
            asset,
            (release, -release),
            id,
            "改单退回多余冻结",
        )
        .await?;
        let borrowed = old.get::<i64, _>("borrow_reserve");
        let keep = borrowed.min(required);
        repayment = crate::margin_orders::release(
            c,
            &u.id,
            old.get("symbol"),
            asset,
            id,
            borrowed - keep,
            "amend",
            old.get("repay_on_cancel"),
        )
        .await?;
        sqlx::query("UPDATE orders SET quantity=?,remaining=?,reserve=?,borrow_reserve=?,amend_seq=?,amend_count=amend_count+1 WHERE id=?")
            .bind(total).bind(left).bind(required).bind(keep).bind(log).bind(id).execute(&mut *c).await?;
        id.to_owned()
    } else {
        let mut order = json!({"venue":venue,"symbol":symbol,"side":side,"type":"limit","price":fmt(price),"quantity":fmt(left),
            "wallet":if wallet.starts_with("margin:"){"margin"}else{wallet},"leverage":old.get::<i64,_>("lev"),"intent":intent,"contract":old.get::<&str,_>("contract_id")});
        if let Some(version) = v.get("feeRevision") {
            order["feeRevision"] = version.clone();
        }
        if let Some(original) = old.get::<Option<&str>, _>("stp_mode") {
            order["selfTradePreventionMode"] = json!(original);
        }
        if let Some(max) = cap {
            order["maxBorrow"] = json!(fmt(max));
        }
        if wallet.starts_with("margin:") {
            let effect = old.get::<&str, _>("margin_effect");
            order["sideEffectType"] = json!(effect);
            if crate::margin_orders::borrowing(effect) {
                order["autoRepayAtCancel"] = json!(old.get::<bool, _>("repay_on_cancel"));
            }
        }
        if policy == "POST_ONLY" {
            if venue == "perp" {
                order["timeInForce"] = json!("GTX");
            } else {
                order["type"] = json!("limit_maker");
            }
        }
        if let Some(end) = deadline {
            order["timeInForce"] = json!("GTD");
            order["goodTillDate"] = json!(end);
        }
        let prior = trade::Requeue {
            id,
            filled_before: old_total - old_left - old.get::<i64, _>("stp_prevented"),
            prevented_before: old.get("stp_prevented"),
            reserve,
            revision: log,
        };
        let placement = if method == "replace" {
            trade::cancel(c, &u.id, id).await?;
            match deadline {
                Some(deadline) => trade::Placement::SpotReplacement { deadline },
                None => trade::Placement::New,
            }
        } else {
            trade::Placement::Requeue(&prior)
        };
        let result = trade::submit(app, c, u, &order, placement).await?;
        let target = result["id"]
            .as_str()
            .ok_or_else(|| bad("改单结果缺少委托编号"))?;
        if method == "replace" {
            sqlx::query("UPDATE orders SET amend_seq=? WHERE id IN (?,?)")
                .bind(log)
                .bind(id)
                .bind(target)
                .execute(&mut *c)
                .await?;
        }
        target.to_owned()
    };
    let (after, held, state, prevented_after): (i64, i64, String, i64) =
        sqlx::query_as("SELECT remaining,reserve,state,stp_prevented FROM orders WHERE id=?")
            .bind(&result_id)
            .fetch_one(&mut *c)
            .await?;
    let prevented_before: i64 = old.get("stp_prevented");
    let during = prevented_after
        - if method == "replace" {
            0
        } else {
            prevented_before
        };
    let filled_now = left - after - during;
    if let Some(q) = peg {
        q.save(c, &result_id, Some(log)).await?;
    }
    if let Some(quote) = pricing {
        quote.save(c, &result_id, log).await?;
    }
    let through_fill = if filled_now > 0 {
        Some(latest_fill(c).await?)
    } else {
        None
    };
    sqlx::query(
        "UPDATE order_amendments SET result_order=?, filled_now=?, left_after=?, reserve_after=?,
        state_after=?, after_fill_seq=?, through_fill_seq=?,stp_before=?,stp_during=? WHERE seq=?",
    )
    .bind(result_id)
    .bind(filled_now)
    .bind(after)
    .bind(held)
    .bind(state)
    .bind(after_fill)
    .bind(through_fill)
    .bind(prevented_before)
    .bind(during)
    .bind(log)
    .execute(&mut *c)
    .await?;
    let receipt = detail(
        &sqlx::query(&format!("{AMENDMENT} WHERE a.seq=?"))
            .bind(log)
            .fetch_one(c)
            .await?,
    )?;
    Ok((receipt, release_move, repayment))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillQuery {
    revision: i64,
    before: Option<i64>,
    limit: Option<usize>,
}

pub async fn fills(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<FillQuery>,
) -> Result<Json<Value>> {
    ensure(q.revision > 0, "改单编号无效")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let row = sqlx::query(
        "SELECT result_order,side,after_fill_seq,through_fill_seq FROM order_amendments
         WHERE seq=? AND uid=? AND through_fill_seq IS NOT NULL",
    )
    .bind(q.revision)
    .bind(&u.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| bad("没有可查询的本次成交"))?;
    let order: &str = row.get("result_order");
    let (items, next) = crate::order_fills::page(
        &mut tx,
        order,
        row.get("side"),
        row.get("after_fill_seq"),
        row.get("through_fill_seq"),
        q.before,
        q.limit.unwrap_or(20),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"revision":q.revision.to_string(),"order":order,"items":items,"next":next}),
    ))
}

// A lost command response can be reconciled on a reader without submitting another order.
// The authenticated owner, nonce and original payload must match the committed command.
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        matches!(text(&v, "kind", 40)?, "amend_order" | "spot_peg_amend"),
        "此处只查询改单回报",
    )?;
    let original = text(&v, "id", 64)?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let item =
        crate::api::committed(&mut tx, &u.id, nonce, &digest(v.to_string().as_bytes())).await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"order":original,"item":item})))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct History {
    before: Option<i64>,
    limit: Option<i64>,
    order: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut c = app.db.acquire().await?;
    let u = auth::user(&mut c, &h).await?;
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=100).contains(&limit) && before > 0,
        "改单记录分页参数无效",
    )?;
    let mut rows = if let Some(id) = &q.order {
        ensure(!id.is_empty() && id.len() <= 64, "委托编号无效")?;
        sqlx::query(&format!("{AMENDMENT} WHERE a.uid=? AND a.original=? AND a.seq<?
            UNION ALL {AMENDMENT} WHERE a.uid=? AND a.result_order=? AND a.original<>? AND a.seq<? ORDER BY seq DESC LIMIT ?"))
            .bind(&u.id).bind(id).bind(before).bind(&u.id).bind(id).bind(id).bind(before).bind(limit+1).fetch_all(&mut *c).await?
    } else {
        sqlx::query(&format!(
            "{AMENDMENT} WHERE a.uid=? AND a.seq<? ORDER BY a.seq DESC LIMIT ?"
        ))
        .bind(&u.id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(&mut *c)
        .await?
    };
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = if more {
        rows.last().map(|r| r.get::<i64, _>("seq").to_string())
    } else {
        None
    };
    let items = rows.iter().map(detail).collect::<Result<Vec<_>>>()?;
    Ok(Json(
        json!({"owner":u.id,"order":q.order,"items":items,"next":next}),
    ))
}
