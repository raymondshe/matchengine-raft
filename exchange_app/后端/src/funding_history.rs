use crate::{auth, core::*, perp_funding as funding};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, sqlite::SqliteRow};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Market {
    symbol: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketPage {
    symbol: String,
    before: Option<i64>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Samples {
    symbol: String,
    end: i64,
    before: Option<i64>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivatePage {
    scope: Option<String>,
    symbol: Option<String>,
    contract: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
fn market(s: &str) -> Result<()> {
    ensure(BASES.contains(&s), "该交易对尚未开放永续合约")
}
fn page(before: Option<i64>, limit: Option<usize>) -> Result<(i64, usize)> {
    let before = before.unwrap_or(i64::MAX);
    let limit = limit.unwrap_or(20);
    ensure(
        before > 0 && (1..=100).contains(&limit),
        "资金费记录分页无效",
    )?;
    Ok((before, limit))
}
fn next(rows: &[SqliteRow], limit: usize, key: &str) -> Option<String> {
    (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>(key).to_string())
}
fn percent(rate: i64) -> String {
    fmt(rate * 100)
}
pub async fn quote(State(a): State<App>, Query(q): Query<Market>) -> Result<Json<Value>> {
    market(&q.symbol)?;
    let r = sqlx::query("SELECT * FROM perp_funding_windows WHERE symbol=?")
        .bind(&q.symbol)
        .fetch_one(&a.db)
        .await?;
    let at = now_ms();
    let end = r.get::<i64, _>("ends_ms");
    let slot = r.get::<i64, _>("last_slot");
    let quality = if end <= at {
        "settling"
    } else if slot > 0 && !(0..=15_000).contains(&(at - slot)) {
        "stale"
    } else {
        r.get("quality")
    };
    let premium = funding::average(&r);
    let estimate = premium.filter(|_| quality == "sampled").map(funding::rate);
    let price = |k| r.get::<Option<i64>, _>(k).map(fmt);
    Ok(Json(
        json!({"symbol":q.symbol,"serverMs":at,"endsMs":end,"intervalMs":funding::INTERVAL,
        "sampleMs":funding::STEP,"quality":quality,"slotMs":(slot>0).then_some(slot),"lastValidMs":r.get::<i64,_>("last_good"),
        "samples":r.get::<i64,_>("samples"),"required":funding::REQUIRED,"slots":funding::SLOTS,"impact":fmt(funding::IMPACT),
        "interestPercent":percent(funding::INTEREST),"capPercent":percent(funding::CAP),"premiumPercent":premium.map(percent),
        "ratePercent":estimate.map(percent),"index":price("index_price"),"bid":price("bid"),"ask":price("ask")}),
    ))
}
pub async fn periods(State(a): State<App>, Query(q): Query<MarketPage>) -> Result<Json<Value>> {
    market(&q.symbol)?;
    let (before, limit) = page(q.before, q.limit)?;
    let rows = sqlx::query(
        "SELECT * FROM perp_funding_periods WHERE symbol=? AND seq<? ORDER BY seq DESC LIMIT ?",
    )
    .bind(&q.symbol)
    .bind(before)
    .bind((limit + 1) as i64)
    .fetch_all(&a.db)
    .await?;
    let items:Vec<_>=rows.iter().take(limit).map(|r|json!({"seq":r.get::<i64,_>("seq").to_string(),
        "symbol":q.symbol,"endsMs":r.get::<i64,_>("ends_ms"),"throughMs":r.get::<i64,_>("through_ms"),"state":r.get::<&str,_>("state"),
        "samples":r.get::<i64,_>("samples"),"ratePercent":r.get::<Option<i64>,_>("rate").map(percent),
        "premiumPercent":r.get::<Option<i64>,_>("premium").map(percent),"mark":r.get::<Option<i64>,_>("mark").map(fmt),
        "markedMs":r.get::<Option<i64>,_>("marked_ms"),"contracts":r.get::<i64,_>("contracts"),
        "paid":r.get::<&str,_>("paid"),"shortfall":r.get::<&str,_>("shortfall")})).collect();
    Ok(Json(
        json!({"symbol":q.symbol,"items":items,"next":next(&rows,limit,"seq")}),
    ))
}
pub async fn observations(State(a): State<App>, Query(q): Query<Samples>) -> Result<Json<Value>> {
    market(&q.symbol)?;
    let (before, limit) = page(q.before, q.limit)?;
    ensure(
        q.end >= funding::INTERVAL
            && q.end <= now_ms() + funding::INTERVAL
            && q.end % funding::INTERVAL == 0,
        "资金费观察周期无效",
    )?;
    let rows=sqlx::query("SELECT * FROM perp_funding_observations WHERE symbol=? AND slot_ms>=? AND slot_ms<? ORDER BY slot_ms DESC LIMIT ?")
        .bind(&q.symbol).bind(q.end-funding::INTERVAL).bind(q.end.min(before)).bind((limit+1) as i64).fetch_all(&a.db).await?;
    let items: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|r| {
            json!({"slotMs":r.get::<i64,_>("slot_ms"),"atMs":r.get::<i64,_>("observed_ms"),
        "markedMs":r.get::<i64,_>("marked_ms"),"index":fmt(r.get("index_price")),
        "bid":fmt(r.get("bid")),"ask":fmt(r.get("ask")),"premiumPercent":percent(r.get("premium"))})
        })
        .collect();
    Ok(Json(
        json!({"symbol":q.symbol,"endsMs":q.end,"items":items,"next":next(&rows,limit,"slot_ms")}),
    ))
}
pub async fn payments(
    State(a): State<App>,
    headers: HeaderMap,
    Query(q): Query<PrivatePage>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let user = auth::user(&mut c, &headers).await?;
    let all = match q.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            user.admin()?;
            true
        }
        _ => return Err(bad("资金费账单范围无效")),
    };
    if let Some(symbol) = &q.symbol {
        market(symbol)?
    }
    if let Some(id) = &q.contract {
        ensure(!id.is_empty() && id.len() <= 64, "仓位编号无效")?
    }
    let (before, limit) = page(q.before, q.limit)?;
    let filter = "p.seq<?2 AND (?3 IS NULL OR p.contract=?3) AND (?4 IS NULL OR p.period IN (SELECT seq FROM perp_funding_periods WHERE symbol=?4))";
    let select = if all {
        format!("SELECT p.seq FROM perp_funding_payments p WHERE {filter}")
    } else {
        format!(
            "SELECT p.seq FROM perp_funding_payments p WHERE p.payer=?1 AND {filter}
            UNION ALL SELECT p.seq FROM perp_funding_payments p WHERE p.payee=?1 AND {filter}"
        )
    };
    let sql=format!("WITH selected AS ({select} ORDER BY seq DESC LIMIT ?5)
        SELECT p.*,s.symbol,s.ends_ms,s.rate,s.mark FROM selected x CROSS JOIN perp_funding_payments p ON p.seq=x.seq
        JOIN perp_funding_periods s ON s.seq=p.period ORDER BY p.seq DESC");
    let rows = sqlx::query(&sql)
        .bind(&user.id)
        .bind(before)
        .bind(&q.contract)
        .bind(&q.symbol)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *c)
        .await?;
    let items:Vec<_>=rows.iter().take(limit).map(|r|{
        let payer=r.get::<&str,_>("payer");let outgoing=payer==user.id;
        let free=r.get::<i64,_>("from_free");let margin=r.get::<i64,_>("from_margin");let paid=free+margin;
        let rate=r.get::<i64,_>("rate");let expected=r.get::<i64,_>("expected");
        let mut item=json!({"seq":r.get::<i64,_>("seq").to_string(),"period":r.get::<i64,_>("period").to_string(),"ref":r.get::<&str,_>("ref"),
            "symbol":r.get::<&str,_>("symbol"),"contract":r.get::<&str,_>("contract"),"endsMs":r.get::<i64,_>("ends_ms"),
            "quantity":fmt(r.get("quantity")),"ratePercent":percent(rate),"mark":fmt(r.get("mark")),
            "expected":fmt(expected),"paid":fmt(paid),"shortfall":fmt(expected-paid)});
        if outgoing || all {item["fromFree"]=json!(fmt(free));item["fromMargin"]=json!(fmt(margin));}
        if all {
            item["payer"]=json!(payer);item["payee"]=json!(r.get::<&str,_>("payee"));
        } else {
            item["direction"]=json!(if rate==0 {"flat"} else if outgoing {"pay"} else {"receive"});
            item["side"]=json!(if outgoing==(rate>=0) {"long"} else {"short"});
            item["income"]=json!(fmt(if outgoing {-paid} else {paid}));
        }
        item
    }).collect();
    Ok(Json(
        json!({"owner":user.id,"scope":if all {"platform"} else {"mine"},"items":items,"next":next(&rows,limit,"seq")}),
    ))
}
