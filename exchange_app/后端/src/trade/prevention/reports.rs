use super::*;
use crate::auth;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{
    Connection,
    sqlite::{SqliteConnectOptions, SqliteRow},
};

const FACTS:&str="SELECT e.*,t.side taker_side,m.side maker_side,t.wallet taker_wallet,m.wallet maker_wallet,
 t.uid t_uid,m.uid m_uid,t.venue t_venue,m.venue m_venue,t.symbol t_symbol,m.symbol m_symbol,
 tl.amount taker_paid,ml.amount maker_paid,tl.uid t_loan_owner,ml.uid m_loan_owner,
 tl.order_id t_loan_order,ml.order_id m_loan_order,tl.source t_loan_source,ml.source m_loan_source,
 tl.asset t_loan_asset,ml.asset m_loan_asset,tl.action t_loan_action,ml.action m_loan_action
 FROM page e JOIN orders t ON t.id=e.taker JOIN orders m ON m.id=e.maker
 LEFT JOIN margin_loan_events tl ON tl.reference=e.taker_loan LEFT JOIN margin_loan_events ml ON ml.reference=e.maker_loan";

fn asset<'a>(venue: &str, side: &str, symbol: &'a str) -> &'a str {
    if venue == "perp" || side == "buy" {
        "USDT"
    } else {
        symbol
    }
}
fn leg(r: &SqliteRow, maker: bool) -> Value {
    let (id, side, wallet, before, removed, released, paid, loan) = if maker {
        (
            "maker",
            "maker_side",
            "maker_wallet",
            "maker_left",
            "maker_removed",
            "maker_released",
            "maker_paid",
            "maker_loan",
        )
    } else {
        (
            "taker",
            "taker_side",
            "taker_wallet",
            "taker_left",
            "taker_removed",
            "taker_released",
            "taker_paid",
            "taker_loan",
        )
    };
    let qty: i64 = r.get(before);
    let cut: i64 = r.get(removed);
    json!({"id":r.get::<&str,_>(id),"side":r.get::<&str,_>(side),"wallet":r.get::<&str,_>(wallet),"asset":asset(r.get("venue"),r.get(side),r.get("symbol")),
      "before":fmt(qty),"prevented":fmt(cut),"after":fmt(qty-cut),"released":fmt(r.get(released)),"repaid":fmt(r.get::<Option<i64>,_>(paid).unwrap_or(0)),"loanReceipt":r.get::<Option<&str>,_>(loan)})
}
fn event(r: &SqliteRow) -> Value {
    let mut item = json!({"id":r.get::<&str,_>("id"),"seq":r.get::<i64,_>("seq").to_string(),"owner":r.get::<&str,_>("uid"),"venue":r.get::<&str,_>("venue"),
      "symbol":r.get::<&str,_>("symbol"),"mode":r.get::<&str,_>("mode"),"price":fmt(r.get("price")),"takerLimit":fmt(r.get("taker_limit")),
      "overlap":fmt(r.get::<i64,_>("maker_left").min(r.get("taker_left"))),"createdMs":r.get::<i64,_>("created_ms"),"taker":leg(r,false),"maker":leg(r,true),
      "oco":r.get::<Option<&str>,_>("oco").map(|id|json!({"id":id,"released":fmt(r.get("oco_released"))}))});
    if let Ok(Some(paid)) = r.try_get::<Option<i64>, _>("oco_paid") {
        item["oco"]["repaid"] = json!(fmt(paid));
        item["oco"]["loanReceipt"] = json!(r.get::<Option<&str>, _>("oco_loan"));
    }
    item
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    id: Option<String>,
    order: Option<String>,
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
const OCO_REPAYMENTS: &str = "SELECT p.*,a.repaid oco_paid,a.repayment oco_loan FROM selected p LEFT JOIN spot_margin_adjustments a ON a.reference=p.id AND a.kind='stp'";
pub async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &headers).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    match scope {
        "mine" => {}
        "platform" => u.admin()?,
        _ => return Err(bad("保护记录范围无效")),
    }
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=100).contains(&limit) && before > 0,
        "保护记录分页参数无效",
    )?;
    if let Some(id) = &q.id {
        ensure(
            id.len() <= 64 && !id.is_empty() && q.order.is_none() && q.before.is_none(),
            "保护回执定位参数无效",
        )?;
        let lookup = format!(
            "WITH selected AS (SELECT * FROM prevented_matches WHERE id=? AND (uid=? OR ?)), page AS ({OCO_REPAYMENTS}) {FACTS}"
        );
        let row = sqlx::query(&lookup)
            .bind(id)
            .bind(&u.id)
            .bind(scope == "platform")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查看的保护回执".into()))?;
        return Ok(Json(
            json!({"owner":u.id,"scope":scope,"order":null,"items":[event(&row)],"next":null}),
        ));
    }
    let mut condition = String::from("1=1");
    if scope == "mine" {
        condition.push_str(" AND uid=?1");
    }
    if let Some(oid) = &q.order {
        ensure(!oid.is_empty() && oid.len() <= 64, "委托编号无效")?;
        let allowed: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM orders WHERE id=? AND (uid=? OR ?))")
                .bind(oid)
                .bind(&u.id)
                .bind(scope == "platform")
                .fetch_one(&mut *tx)
                .await?;
        if !allowed {
            return Err(Error(StatusCode::NOT_FOUND, "没有可查看的委托".into()));
        }
        condition.push_str(" AND (taker=?2 OR maker=?2)");
    }
    let order = q.order.as_deref().unwrap_or("");
    if q.before.is_some() {
        let sql =
            format!("SELECT EXISTS(SELECT 1 FROM prevented_matches WHERE {condition} AND seq=?3)");
        let valid: bool = sqlx::query_scalar(&sql)
            .bind(&u.id)
            .bind(order)
            .bind(before)
            .fetch_one(&mut *tx)
            .await?;
        ensure(valid, "分页位置不属于此保护记录列表")?;
    }
    // Both role indexes have the event sequence suffix. Limiting each branch
    // avoids sorting all of an active trader's lifetime events to read one page.
    let page = if q.order.is_some() {
        "SELECT * FROM (SELECT * FROM prevented_matches WHERE taker=?2 AND seq<?3 ORDER BY seq DESC LIMIT ?4) UNION ALL
         SELECT * FROM (SELECT * FROM prevented_matches WHERE maker=?2 AND seq<?3 ORDER BY seq DESC LIMIT ?4) ORDER BY seq DESC LIMIT ?4".to_owned()
    } else {
        format!(
            "SELECT * FROM prevented_matches WHERE {condition} AND seq<?3 ORDER BY seq DESC LIMIT ?4"
        )
    };
    let sql = format!(
        "WITH selected AS MATERIALIZED ({page}), page AS ({OCO_REPAYMENTS}) {FACTS} ORDER BY e.seq DESC"
    );
    let rows = sqlx::query(&sql)
        .bind(&u.id)
        .bind(order)
        .bind(before)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
    if scope == "mine" {
        ensure(
            rows.iter().all(|r| r.get::<&str, _>("uid") == u.id),
            "回执所有者与当前账户不符",
        )?;
    }
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows.iter().take(limit).map(event).collect();
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"order":q.order,"items":items,"next":next}),
    ))
}

const JOURNAL: &str = "SELECT uid,wallet,asset,reason,free_delta,held_delta FROM movements WHERE ref=? AND reason IN ('自成交保护退回新单冻结','自成交保护退回挂单冻结','自成交保护退回条件冻结')";
async fn check_event(c: &mut SqliteConnection, r: &SqliteRow) -> Result<i64> {
    let owner = r.get::<&str, _>("uid");
    let venue = r.get::<&str, _>("venue");
    let symbol = r.get::<&str, _>("symbol");
    let price: i64 = r.get("price");
    let limit: i64 = r.get("taker_limit");
    let mut issues = i64::from(
        r.get::<&str, _>("t_uid") != owner
            || r.get::<&str, _>("m_uid") != owner
            || r.get::<&str, _>("t_venue") != venue
            || r.get::<&str, _>("m_venue") != venue
            || r.get::<&str, _>("t_symbol") != symbol
            || r.get::<&str, _>("m_symbol") != symbol
            || r.get::<&str, _>("taker_side") == r.get::<&str, _>("maker_side")
            || if r.get::<&str, _>("taker_side") == "buy" {
                price > limit
            } else {
                price < limit
            },
    );
    let quoted = if r.get::<&str,_>("mode")=="DECREMENT" && r.get::<&str,_>("taker_side")=="buy" &&
          sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='spot_quote_orders')").fetch_one(&mut *c).await? {
        sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM spot_quote_orders WHERE order_id=?)").bind(r.get::<&str,_>("taker")).fetch_one(&mut *c).await?
    }else{false};
    for (held, removed, before, released) in [
        (
            "taker_held",
            "taker_removed",
            "taker_left",
            "taker_released",
        ),
        (
            "maker_held",
            "maker_removed",
            "maker_left",
            "maker_released",
        ),
    ] {
        let expected =
            if quoted && held == "taker_held" && r.get::<i64, _>(removed) < r.get::<i64, _>(before)
            {
                (i128::from(r.get::<i64, _>(removed)) * i128::from(price) / i128::from(SCALE))
                    .min(i128::from(r.get::<i64, _>(held))) as i64
            } else {
                mul(r.get(held), r.get(removed), r.get(before))?
            };
        issues += i64::from(expected != r.get::<i64, _>(released));
    }
    let journal = sqlx::query(JOURNAL)
        .bind(r.get::<&str, _>("id"))
        .fetch_all(&mut *c)
        .await?;
    for (reason, wallet, side, held) in [
        (TAKER_REFUND, "taker_wallet", "taker_side", "taker_released"),
        (MAKER_REFUND, "maker_wallet", "maker_side", "maker_released"),
        (OCO_REFUND, "maker_wallet", "maker_side", "oco_released"),
    ] {
        let qty: i64 = r.get(held);
        let coin = asset(venue, r.get(side), symbol);
        let mut count = 0;
        for m in journal
            .iter()
            .filter(|m| m.get::<&str, _>("reason") == reason)
        {
            count += 1;
            issues += i64::from(
                m.get::<&str, _>("uid") != owner
                    || m.get::<&str, _>("wallet") != r.get::<&str, _>(wallet)
                    || m.get::<&str, _>("asset") != coin
                    || m.get::<i64, _>("free_delta") != qty
                    || m.get::<i64, _>("held_delta") != -qty,
            );
        }
        issues += i64::from(count != i64::from(qty > 0));
    }
    for (paid, reference, order, side, released, who, linked, source, coin, action) in [
        (
            "taker_paid",
            "taker_loan",
            "taker",
            "taker_side",
            "taker_released",
            "t_loan_owner",
            "t_loan_order",
            "t_loan_source",
            "t_loan_asset",
            "t_loan_action",
        ),
        (
            "maker_paid",
            "maker_loan",
            "maker",
            "maker_side",
            "maker_released",
            "m_loan_owner",
            "m_loan_order",
            "m_loan_source",
            "m_loan_asset",
            "m_loan_action",
        ),
    ] {
        let repayment = r.get::<Option<i64>, _>(paid);
        issues += i64::from(r.get::<Option<&str>, _>(reference).is_some() != repayment.is_some());
        if let Some(n) = repayment {
            issues += i64::from(
                n <= 0
                    || n > r.get::<i64, _>(released)
                    || r.get::<Option<&str>, _>(who) != Some(owner)
                    || r.get::<Option<&str>, _>(linked) != Some(r.get(order))
                    || r.get::<Option<&str>, _>(source) != Some("expiry")
                    || r.get::<Option<&str>, _>(coin) != Some(asset(venue, r.get(side), symbol))
                    || r.get::<Option<&str>, _>(action) != Some("repay"),
            );
        }
    }
    if let Some(plan) = r.get::<Option<&str>, _>("oco") {
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM spot_plans WHERE id=? AND uid=? AND maker_id=?)",
        )
        .bind(plan)
        .bind(owner)
        .bind(r.get::<&str, _>("maker"))
        .fetch_one(&mut *c)
        .await?;
        issues += i64::from(!matches);
    }
    Ok(issues)
}
async fn order_difference(c: &mut SqliteConnection, id: &str) -> Result<i64> {
    let mismatch:bool=sqlx::query_scalar("SELECT stp_prevented<>(SELECT COALESCE(SUM(taker_removed),0) FROM prevented_matches WHERE taker=o.id)+(SELECT COALESCE(SUM(maker_removed),0) FROM prevented_matches WHERE maker=o.id)
      OR quantity-remaining-stp_prevented<>CASE side WHEN 'buy' THEN (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=o.id) ELSE (SELECT COALESCE(SUM(quantity),0) FROM fills WHERE sell=o.id) END FROM orders o WHERE id=?")
        .bind(id).fetch_one(c).await?;
    Ok(i64::from(mismatch))
}
pub async fn audit(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let sql = format!("WITH page AS (SELECT * FROM prevented_matches WHERE id=?) {FACTS}");
    let r = sqlx::query(&sql)
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "防护记录不存在".into()))?;
    let ledger = check_event(&mut tx, &r).await?;
    let orders = order_difference(&mut tx, r.get("taker")).await?
        + order_difference(&mut tx, r.get("maker")).await?;
    Ok(Json(
        json!({"id":id,"ledger":ledger,"orders":orders,"mismatches":ledger+orders}),
    ))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut tx = c.begin().await?;
    let mut after = 0;
    let mut ledger = 0;
    let mut count = 0;
    let query = format!(
        "WITH page AS (SELECT * FROM prevented_matches WHERE seq>? ORDER BY seq LIMIT 128) {FACTS} ORDER BY e.seq"
    );
    loop {
        let rows = sqlx::query(&query).bind(after).fetch_all(&mut *tx).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            after = row.get("seq");
            ledger += check_event(&mut tx, &row).await?;
            count += 1;
        }
    }
    let expected: i64 = sqlx::query_scalar("SELECT count(*) FROM prevented_matches")
        .fetch_one(&mut *tx)
        .await?;
    ledger += expected - count;
    // Each participating order is reconciled once, even when it prevented many matches.
    let orders:i64=sqlx::query_scalar("WITH affected(id) AS (SELECT taker FROM prevented_matches UNION SELECT maker FROM prevented_matches UNION SELECT id FROM orders WHERE stp_prevented>0)
        SELECT count(*) FROM affected a JOIN orders o ON o.id=a.id WHERE stp_prevented<>(SELECT COALESCE(sum(taker_removed),0) FROM prevented_matches WHERE taker=o.id)+(SELECT COALESCE(sum(maker_removed),0) FROM prevented_matches WHERE maker=o.id)
        OR quantity-remaining-stp_prevented<>CASE side WHEN 'buy' THEN (SELECT COALESCE(sum(quantity),0) FROM fills WHERE buy=o.id) ELSE (SELECT COALESCE(sum(quantity),0) FROM fills WHERE sell=o.id) END").fetch_one(&mut *tx).await?;
    let self_fills:i64=sqlx::query_scalar("SELECT count(*) FROM fills f JOIN orders b ON b.id=f.buy JOIN orders s ON s.id=f.sell WHERE b.uid=s.uid").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    println!(
        "{}",
        json!({"events":count,"ledger":ledger,"orders":orders,"selfFills":self_fills,"mismatches":ledger+orders+self_fills})
    );
    ensure(ledger + orders + self_fills == 0, "自成交保护账本存在差异")
}
