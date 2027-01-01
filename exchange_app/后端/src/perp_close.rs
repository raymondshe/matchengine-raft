// A receipt uses the exact settled slice and movements returned by the matching
// transaction. Partial closes can create a new settled row sharing its parent's entry.
use crate::{auth, core::*, trade::Order};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod audit;
mod review;
pub use audit::{audit, cli};

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let installed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('perp_close_epoch','perp_close_receipts')").fetch_one(&mut *c).await?;
    ensure(installed == 0 || installed == 2, "平仓凭证结构不完整")?;
    sqlx::raw_sql(include_str!("../perp_close_receipts.sql"))
        .execute(&mut *c)
        .await?;
    if installed == 0 {
        sqlx::query("INSERT INTO perp_close_epoch SELECT 1,COALESCE(MAX(seq),0) FROM fills")
            .execute(&mut *c)
            .await?;
    } else {
        let valid: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_close_epoch WHERE singleton=1)")
                .fetch_one(c)
                .await?;
        ensure(valid, "缺少平仓凭证历史边界")?;
    }
    Ok(())
}

pub struct Posting {
    settled: String,
    pnl: Option<i64>,
    returned: Option<i64>,
}
impl Posting {
    pub fn new(settled: String, pnl: Option<i64>, returned: Option<i64>) -> Self {
        Self {
            settled,
            pnl,
            returned,
        }
    }
    pub async fn record(
        self,
        c: &mut SqliteConnection,
        fill: i64,
        order: &Order,
        journal: &str,
    ) -> Result<()> {
        let n=sqlx::query("INSERT INTO perp_close_receipts(fill_seq,order_id,uid,symbol,origin,settled,journal,pnl_move,return_move)
            SELECT ?,id,uid,symbol,contract_id,?,?,?,? FROM orders WHERE id=? AND venue='perp' AND intent='close'")
            .bind(fill).bind(self.settled).bind(journal).bind(self.pnl).bind(self.returned).bind(&order.id).execute(c).await?;
        ensure(n.rows_affected() == 1, "平仓成交缺少对应只减仓委托")
    }
}

const READ:&str="SELECT r.*,o.side,k.entry,k.exit price,k.quantity,k.state settlement_state,
    CASE o.side WHEN 'sell' THEN k.long_margin ELSE k.short_margin END margin,
    CASE o.side WHEN 'sell' THEN k.pnl ELSE -k.pnl END realized,
    f.created*1000+COALESCE(f.subsecond_ms,0) at_ms,f.taker_side,
    COALESCE(x.paid,0) fee,COALESCE(x.waived,0) waived,
    CASE WHEN b.state='applied' THEN b.bnb ELSE 0 END bnb_fee,b.bnb_rate,
    CASE WHEN (o.side='sell' AND k.exit>k.entry) OR (o.side='buy' AND k.exit<k.entry) THEN COALESCE(l.paid,0) ELSE 0 END insurance
    FROM perp_close_receipts r JOIN contracts k ON k.id=r.settled JOIN orders o ON o.id=r.order_id JOIN fills f ON f.seq=r.fill_seq
    LEFT JOIN trade_fill_fees x ON x.fill_seq=r.fill_seq AND x.order_id=r.order_id LEFT JOIN bnb_fee_fills b ON b.fill_seq=r.fill_seq AND b.order_id=r.order_id LEFT JOIN perp_liquidations l ON l.contract=r.settled";

#[derive(Default, Clone, Copy)]
pub struct Totals {
    through: i64,
    count: i64,
    observed: i64,
    quantity: i64,
    weighted: i128,
    margin: i128,
    pnl: i128,
    fee: i128,
    bnb_fee: i128,
    bnb_value: i128,
    waived: i128,
    insurance: i128,
}
impl Totals {
    fn add(&mut self, r: &SqliteRow) -> Result<()> {
        let size: i64 = r.get("quantity");
        self.quantity = self
            .quantity
            .checked_add(size)
            .ok_or_else(|| bad("平仓成交数量超出范围"))?;
        self.weighted += i128::from(size) * i128::from(r.get::<i64, _>("price"));
        self.through = r.get("fill_seq");
        self.count += 1;
        self.margin += i128::from(r.get::<i64, _>("margin"));
        self.pnl += i128::from(r.get::<i64, _>("realized"));
        let bnb = i128::from(r.get::<i64, _>("bnb_fee"));
        self.bnb_fee += bnb;
        if bnb > 0 {
            // Each deduction uses its own historical BNB/USDT reference.
            let rate = r
                .get::<Option<i64>, _>("bnb_rate")
                .filter(|n| *n > 0)
                .ok_or_else(|| bad("缺少成交时的 BNB 抵扣价格"))?;
            self.bnb_value += (bnb * i128::from(rate) + i128::from(SCALE / 2)) / i128::from(SCALE);
        }
        self.fee += i128::from(r.get::<i64, _>("fee"));
        self.waived += i128::from(r.get::<i64, _>("waived"));
        self.insurance += i128::from(r.get::<i64, _>("insurance"));
        Ok(())
    }
    fn report(self) -> Value {
        let size = i128::from(self.quantity);
        let mut result = json!({"count":self.count.to_string(),"lastFill":(self.count>0).then(||self.through.to_string()),"quantity":fmt(self.quantity),"unlinked":fmt(self.observed-self.quantity),
            "complete":self.quantity==self.observed,"averagePrice":(size>0).then(||fmt_wide((self.weighted+size/2)/size)),
            "margin":fmt_wide(self.margin),"realizedPnl":fmt_wide(self.pnl),"fee":fmt_wide(self.fee),"waived":fmt_wide(self.waived),
            "insurance":fmt_wide(self.insurance),"walletChange":fmt_wide(self.margin+self.pnl+self.insurance-self.fee),"asset":"USDT"});
        if self.bnb_fee > 0 {
            result["bnbFee"] = json!(fmt_wide(self.bnb_fee));
        }
        result
    }
}
async fn historical_quantity(c: &mut SqliteConnection, order: &str) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(SUM(quantity),0) FROM (
        SELECT quantity FROM fills WHERE buy=?1 AND seq<=(SELECT after_fill FROM perp_close_epoch WHERE singleton=1)
        UNION ALL SELECT quantity FROM fills WHERE sell=?1 AND seq<=(SELECT after_fill FROM perp_close_epoch WHERE singleton=1))")
        .bind(order).fetch_one(c).await?)
}
async fn rollup(
    c: &mut SqliteConnection,
    order: &str,
    filled: i64,
    mut totals: Totals,
) -> Result<Totals> {
    if totals.observed > filled {
        totals = Totals::default()
    }
    if totals.observed == filled {
        return Ok(totals);
    }
    let sql = format!("{READ} WHERE r.order_id=? AND r.fill_seq>? ORDER BY r.fill_seq");
    let mut rows = sqlx::query(&sql)
        .bind(order)
        .bind(totals.through)
        .fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        totals.add(&r)?
    }
    drop(rows);
    let missing = filled - totals.quantity;
    ensure(
        missing == 0 || (missing > 0 && historical_quantity(c, order).await? == missing),
        "平仓凭证与本单成交量不一致",
    )?;
    totals.observed = filled;
    Ok(totals)
}
pub async fn summary(
    c: &mut SqliteConnection,
    app: Option<&App>,
    order: &str,
    filled: i64,
) -> Result<Value> {
    let saved = if let Some(app) = app {
        app.close_totals.get(order).await.unwrap_or_default()
    } else {
        Totals::default()
    };
    let result = rollup(c, order, filled, saved).await?;
    if let Some(app) = app
        && filled > saved.observed
    {
        app.close_totals.insert(order.to_owned(), result).await
    }
    let mut report = result.report();
    review::attach(c, order, result, &mut report).await?;
    Ok(report)
}
// A support snapshot may precede later fills on the same standing order.
pub async fn snapshot_matches(
    c: &mut SqliteConnection,
    order: &str,
    initial: &Value,
) -> Result<bool> {
    let saved = &initial["closeSettlement"];
    let through = match &saved["lastFill"] {
        Value::Null => 0,
        Value::String(v) => match v.parse::<i64>() {
            Ok(n) if n > 0 => n,
            _ => return Ok(false),
        },
        _ => return Ok(false),
    };
    let historical = historical_quantity(c, order).await?;
    let sql = format!("{READ} WHERE r.order_id=? AND r.fill_seq<=? ORDER BY r.fill_seq");
    let mut rows = sqlx::query(&sql).bind(order).bind(through).fetch(&mut *c);
    let mut total = Totals::default();
    while let Some(r) = rows.try_next().await? {
        total.add(&r)?;
    }
    drop(rows);
    total.observed = historical
        .checked_add(total.quantity)
        .ok_or_else(|| bad("历史平仓量异常"))?;
    let mut report = total.report();
    // Earlier signed support snapshots predate this optional breakdown.
    if saved.get("exitReview").is_some() {
        review::attach(c, order, total, &mut report).await?;
    }
    Ok(total.through == through && initial["filled"] == fmt(total.observed) && report == *saved)
}
fn describe(r: &SqliteRow) -> Value {
    let pnl: i64 = r.get("realized");
    let margin: i64 = r.get("margin");
    let fee: i64 = r.get("fee");
    let insurance: i64 = r.get("insurance");
    let mut result = json!({"seq":r.get::<i64,_>("seq").to_string(),"fill":r.get::<i64,_>("fill_seq").to_string(),"order":r.get::<&str,_>("order_id"),
        "symbol":r.get::<&str,_>("symbol"),"side":if r.get::<&str,_>("side")=="sell"{"long"}else{"short"},
        "contract":r.get::<&str,_>("origin"),"settledContract":r.get::<&str,_>("settled"),"state":r.get::<&str,_>("settlement_state"),
        "entry":fmt(r.get("entry")),"price":fmt(r.get("price")),"quantity":fmt(r.get("quantity")),"atMs":r.get::<i64,_>("at_ms"),
        "role":if r.get::<Option<&str>,_>("taker_side")==Some(r.get("side")){"taker"}else{"maker"},
        "margin":fmt(margin),"realizedPnl":fmt(pnl),"fee":fmt(fee),"waived":fmt(r.get("waived")),"insurance":fmt(insurance),
        "walletChange":fmt_wide(i128::from(margin)+i128::from(pnl)+i128::from(insurance)-i128::from(fee)),
        "pnlMovement":r.get::<Option<i64>,_>("pnl_move").map(|n|n.to_string()),"returnMovement":r.get::<Option<i64>,_>("return_move").map(|n|n.to_string())});
    let bnb: i64 = r.get("bnb_fee");
    if bnb > 0 {
        result["bnbFee"] = json!(fmt(bnb));
    }
    result
}
pub async fn enrich(c: &mut SqliteConnection, order: &str, items: &mut [Value]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let seq = |v: &Value| {
        v["seq"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| bad("成交编号无效"))
    };
    let sql = format!(
        "{READ} WHERE r.order_id=? AND r.fill_seq BETWEEN ? AND ? ORDER BY r.fill_seq DESC"
    );
    let mut results = sqlx::query(&sql)
        .bind(order)
        .bind(seq(items.last().unwrap())?)
        .bind(seq(&items[0])?)
        .fetch(&mut *c);
    let mut next = results.try_next().await?;
    let mut newest_missing = 0;
    for item in items {
        if next
            .as_ref()
            .is_some_and(|row| Some(row.get::<i64, _>("fill_seq")) == seq(item).ok())
        {
            item["settlement"] = describe(next.as_ref().unwrap());
            next = results.try_next().await?;
        } else {
            newest_missing = newest_missing.max(seq(item)?);
        }
    }
    drop(results);
    if newest_missing > 0 {
        let cutoff: i64 =
            sqlx::query_scalar("SELECT after_fill FROM perp_close_epoch WHERE singleton=1")
                .fetch_one(c)
                .await?;
        ensure(newest_missing <= cutoff, "本次平仓成交缺少结算凭证")?;
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    scope: Option<String>,
    symbol: Option<String>,
    order: Option<String>,
    contract: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let staff = match q.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            u.admin()?;
            true
        }
        _ => return Err(bad("平仓凭证范围无效")),
    };
    let limit = q.limit.unwrap_or(25);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|n| n > 0),
        "平仓明细分页无效",
    )?;
    ensure(
        q.symbol
            .as_ref()
            .is_none_or(|s| BASES.contains(&s.as_str()))
            && !(q.order.is_some() && q.contract.is_some()),
        "平仓明细筛选条件无效",
    )?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(READ);
    sql.push(" WHERE r.seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    if !staff {
        sql.push(" AND r.uid=").push_bind(&u.id);
    }
    if let Some(s) = &q.symbol {
        sql.push(" AND r.symbol=").push_bind(s);
    }
    if let Some(id) = &q.order {
        ensure(uuid::Uuid::parse_str(id).is_ok(), "委托编号无效")?;
        sql.push(" AND r.order_id=").push_bind(id);
    }
    if let Some(id) = &q.contract {
        ensure(uuid::Uuid::parse_str(id).is_ok(), "仓位编号无效")?;
        sql.push(" AND (r.origin=")
            .push_bind(id)
            .push(" OR r.settled=")
            .push_bind(id)
            .push(")");
    }
    sql.push(" ORDER BY r.seq DESC LIMIT ")
        .push_bind((limit + 1) as i64);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|r| {
            let mut item = describe(r);
            if staff {
                item["owner"] = json!(r.get::<&str, _>("uid"));
            }
            item
        })
        .collect();
    Ok(Json(
        json!({"owner":u.id,"scope":if staff{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}
