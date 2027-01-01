use crate::{auth, core::*, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, sqlite::SqliteRow};

const MAINTENANCE_DIVISOR: i128 = 200;

#[derive(Clone, Copy)]
pub struct Terms {
    pub(super) quantity: i64,
    pub(super) entry: i64,
    pub(super) long_margin: i64,
    pub(super) short_margin: i64,
}
pub(super) struct Valuation {
    pnl: i128,
    pub(super) maintenance: i128,
    pub(super) long_equity: i128,
    pub(super) short_equity: i128,
}
impl Terms {
    pub(crate) fn close_amounts(self, quantity: i64, price: i64) -> Result<(i64, i64, i64)> {
        let size: i64 = self.quantity;
        ensure(quantity > 0 && quantity <= size, "仓位数量已变化")?;
        let long = mul(self.long_margin, quantity, size)?;
        let short = mul(self.short_margin, quantity, size)?;
        let pnl = trade::collateralized_pnl(quantity, price - self.entry, long, short);
        Ok((long, short, pnl))
    }
    pub fn read(row: &SqliteRow) -> Self {
        Self {
            quantity: row.get("quantity"),
            entry: row.get("entry"),
            long_margin: row.get("long_margin"),
            short_margin: row.get("short_margin"),
        }
    }
    pub(super) fn at(self, mark: i64) -> Valuation {
        self.value_at(mark, MAINTENANCE_DIVISOR)
    }
    fn value_at(self, mark: i64, divisor: i128) -> Valuation {
        let pnl = trade::pnl_atoms(self.quantity, mark - self.entry);
        let maintenance =
            i128::from(self.quantity) * i128::from(mark) / i128::from(SCALE) / divisor;
        Valuation {
            pnl,
            maintenance,
            long_equity: i128::from(self.long_margin) + pnl,
            short_equity: i128::from(self.short_margin) - pnl,
        }
    }
    pub fn triggered(self, mark: i64) -> bool {
        let value = self.at(mark);
        value.long_equity <= value.maintenance || value.short_equity <= value.maintenance
    }
    pub(super) fn bounds(self) -> (Option<i64>, Option<i64>) {
        self.bounds_at(MAINTENANCE_DIVISOR)
    }
    pub(super) fn warning_bounds(self) -> (Option<i64>, Option<i64>) {
        self.bounds_at(100)
    }
    fn bounds_at(self, divisor: i128) -> (Option<i64>, Option<i64>) {
        // Nonpositive legacy sizes must still reach the existing risk check.
        if self.quantity <= 0 {
            return (Some(MAX_FIXED), Some(1));
        }
        let q = i128::from(self.quantity);
        let scale = i128::from(SCALE);
        let mut upper = MAX_FIXED;
        let lower_trigger = loop {
            let value = self.value_at(upper, divisor);
            if value.long_equity <= value.maintenance {
                break Some(upper);
            }
            // For every price <= upper, maintenance is <= the current maintenance. Invert
            // trunc(q*(price-entry)/scale) <= (maintenance-margin) to skip only safe prices.
            // Long equity minus maintenance can dip by one atom exactly on a maintenance step.
            let allowance = value.maintenance - i128::from(self.long_margin);
            let adjustment = if allowance >= 0 { scale - 1 } else { 0 };
            let max_numerator = q * i128::from(self.entry) + allowance * scale + adjustment;
            if max_numerator < q {
                break None;
            }
            upper = (max_numerator / q) as i64;
        };
        // Short equity decreases and maintenance increases with price, including rounding.
        let maximum = self.value_at(MAX_FIXED, divisor);
        let upper_trigger = if maximum.short_equity > maximum.maintenance {
            None
        } else {
            let (mut lo, mut hi) = (1, MAX_FIXED);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let value = self.value_at(mid, divisor);
                if value.short_equity <= value.maintenance {
                    hi = mid
                } else {
                    lo = mid + 1
                }
            }
            Some(lo)
        };
        (lower_trigger, upper_trigger)
    }
}

pub async fn index_pending(
    c: &mut SqliteConnection,
    observed: Option<(&str, i64)>,
) -> Result<bool> {
    let mut due = false;
    loop {
        let rows=sqlx::query("SELECT c.* FROM position_risk_bounds b CROSS JOIN contracts c ON c.id=b.id WHERE b.ready=0 LIMIT 256")
            .fetch_all(&mut *c).await?;
        if rows.is_empty() {
            return Ok(due);
        }
        let mut update = QueryBuilder::<Sqlite>::new("WITH bounds(id,lo,hi) AS (");
        update.push_values(&rows, |mut values, row| {
            let terms = Terms::read(row);
            let (long, short) = terms.bounds();
            if let Some((symbol, price)) = observed
                && symbol == row.get::<&str, _>("symbol")
            {
                due |= terms.triggered(price);
            }
            values
                .push_bind(row.get::<&str, _>("id"))
                .push_bind(long)
                .push_bind(short);
        });
        update.push(") UPDATE position_risk_bounds AS b SET long_price=bounds.lo,short_price=bounds.hi,ready=1 FROM bounds WHERE b.id=bounds.id");
        update.build().execute(&mut *c).await?;
    }
}

pub async fn candidates(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
) -> Result<Vec<SqliteRow>> {
    Ok(sqlx::query(
        "SELECT c.* FROM (
       SELECT id FROM position_risk_bounds WHERE ready=1 AND symbol=? AND long_price>=?
       UNION SELECT id FROM position_risk_bounds WHERE ready=1 AND symbol=? AND short_price<=?
       ) hits CROSS JOIN contracts c ON c.id=hits.id WHERE c.state='open' ORDER BY c.rowid",
    )
    .bind(symbol)
    .bind(mark)
    .bind(symbol)
    .bind(mark)
    .fetch_all(c)
    .await?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RiskQuery {
    symbol: String,
    before: Option<String>,
    selected: Option<String>,
    known: Option<String>,
    limit: Option<usize>,
}

const LOT_FIELDS:&str="c.*,b.ready,b.long_price,b.short_price,
 (SELECT COALESCE(SUM(o.remaining),0) FROM deadline_orders o WHERE o.contract_id=c.id AND o.uid=? AND o.state='open' AND o.intent='close' AND (o.good_till_ms IS NULL OR o.good_till_ms>?)) pending";
fn describe(row: &SqliteRow, uid: &str, mark: Option<i64>) -> Value {
    let terms = Terms::read(row);
    let long = row.get::<&str, _>("buyer") == uid;
    let (low, high) = if row.get::<Option<i64>, _>("ready") == Some(1) {
        (row.get("long_price"), row.get("short_price"))
    } else {
        terms.bounds()
    };
    let (own, paired) = if long { (low, high) } else { (high, low) };
    let pending = row.get::<i64, _>("pending");
    let margin = if long {
        terms.long_margin
    } else {
        terms.short_margin
    };
    let valuation=mark.map(|m|{
        let v=terms.at(m);
        let (equity,other)=if long{(v.long_equity,v.short_equity)}else{(v.short_equity,v.long_equity)};
        let settled=trade::settlement_pnl(v.pnl,terms.long_margin,terms.short_margin);
        json!({"pnl":fmt(if long{settled}else{-settled}),"riskEquity":fmt_wide(equity),
          "maintenance":fmt_wide(v.maintenance),"ownTriggered":equity<=v.maintenance,"pairedTriggered":other<=v.maintenance})
    });
    json!({"id":row.get::<&str,_>("id"),"side":if long{"long"}else{"short"},"entry":fmt(terms.entry),"quantity":fmt(terms.quantity),
           "margin":fmt(margin),"pendingClose":fmt(pending),"closeable":fmt((terms.quantity-pending).max(0)),
           "ownTrigger":own.map(fmt),"pairedTrigger":paired.map(fmt),"valuation":valuation,"created":row.get::<i64,_>("created")})
}

pub async fn snapshot(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<RiskQuery>,
) -> Result<Json<Value>> {
    let mut r = app.db.begin().await?;
    let user = auth::user(&mut r, &headers).await?;
    let base = crate::candles::local_base("venue-perp", &q.symbol)?;
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "持仓列表每页 1 至 100 笔")?;
    for id in [q.before.as_deref(), q.selected.as_deref()]
        .into_iter()
        .flatten()
    {
        ensure(!id.is_empty() && id.len() <= 64, "仓位编号无效")?;
    }
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision FROM account_chart_versions WHERE uid=? AND wallet='futures' AND symbol=?",
    )
    .bind(&user.id)
    .bind(base)
    .fetch_optional(&mut *r)
    .await?
    .unwrap_or(0);
    let quote = trade::stored_mark(&mut r, base).await?;
    let last_trade = crate::position_exits::last_trade(&mut r, base).await?;
    let fresh = quote.is_some_and(|(_, t)| trade::fresh_mark(t));
    let mark = quote.filter(|_| fresh).map(|(p, _)| p);
    let fees = trade::commissions::current(&mut r, "perp", base).await?;
    let at = now_ms();
    let next_deadline:Option<i64>=sqlx::query_scalar("SELECT MIN(d.good_till_ms) FROM order_deadlines d WHERE d.owner=? AND d.active=1 AND d.good_till_ms>? AND EXISTS(SELECT 1 FROM orders o WHERE o.id=d.order_id AND o.symbol=? AND o.intent='close' AND o.state='open')").bind(&user.id).bind(at).bind(base).fetch_one(&mut *r).await?;
    let protection = crate::perp_conditions::rule(&mut r, base).await?;
    let guard = json!([
        "position-risk-v8",
        protection,
        next_deadline,
        fees.revision,
        user.id,
        base,
        q.before,
        q.selected,
        limit,
        rev,
        quote,
        last_trade,
        fresh,
        user.frozen
    ])
    .to_string();
    let tag = hex::encode(hmac::sign(&app.market_cursor_key, guard.as_bytes()).as_ref());
    let mut body = json!({"symbol":q.symbol,"exitPriceProtection":crate::position_exits::spread::rule_json(protection),"exitCoverage":true,"feeSchedule":fees.json(),"serverTime":now_ms(),"revision":rev.to_string(),"tag":tag,"frozen":user.frozen,
        "mark":quote.map(|(p,t)|json!({"price":fmt(p),"atMs":t,"fresh":fresh})),
        "lastTrade":last_trade.map(|(p,t,s)|json!({"price":fmt(p),"atMs":t,"seq":s.to_string()}))});
    if q.known.as_ref() == Some(&tag) {
        body["unchanged"] = json!(true);
        r.commit().await?;
        return Ok(Json(body));
    }
    let uid = user.id.as_str();
    let before = if let Some(id) = q.before.as_deref() {
        sqlx::query_scalar(
            "SELECT rowid FROM contracts WHERE id=? AND symbol=? AND (buyer=? OR seller=?)",
        )
        .bind(id)
        .bind(base)
        .bind(uid)
        .bind(uid)
        .fetch_optional(&mut *r)
        .await?
        .ok_or_else(|| bad("持仓分页位置无效"))?
    } else {
        i64::MAX
    };
    let sql=format!("WITH owned AS (
          SELECT rowid rid FROM contracts WHERE state='open' AND buyer=? AND symbol=? AND rowid<?
          UNION ALL SELECT rowid rid FROM contracts WHERE state='open' AND seller=? AND symbol=? AND rowid<?
          ORDER BY rid DESC LIMIT ?)
        SELECT {LOT_FIELDS} FROM owned JOIN contracts c ON c.rowid=owned.rid
        LEFT JOIN position_risk_bounds b ON b.id=c.id ORDER BY owned.rid DESC");
    let rows = sqlx::query(&sql)
        .bind(uid)
        .bind(base)
        .bind(before)
        .bind(uid)
        .bind(base)
        .bind(before)
        .bind((limit + 1) as i64)
        .bind(uid)
        .bind(at)
        .fetch_all(&mut *r)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM contracts WHERE state='open' AND buyer=? AND symbol=?)
       +(SELECT count(*) FROM contracts WHERE state='open' AND seller=? AND symbol=?)",
    )
    .bind(uid)
    .bind(base)
    .bind(uid)
    .bind(base)
    .fetch_one(&mut *r)
    .await?;
    let page: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|row| describe(row, uid, mark))
        .collect();
    let selected = if let Some(id) = q.selected.as_deref() {
        if let Some(current) = page.iter().find(|row| row["id"] == id) {
            Some(current.clone())
        } else {
            let sql = format!(
                "SELECT {LOT_FIELDS} FROM contracts c LEFT JOIN position_risk_bounds b ON b.id=c.id
              WHERE c.id=? AND c.state='open' AND c.symbol=? AND (c.buyer=? OR c.seller=?)"
            );
            sqlx::query(&sql)
                .bind(uid)
                .bind(at)
                .bind(id)
                .bind(base)
                .bind(uid)
                .bind(uid)
                .fetch_optional(&mut *r)
                .await?
                .as_ref()
                .map(|row| describe(row, uid, mark))
        }
    } else {
        page.first().cloned()
    };
    let selected_id = q
        .selected
        .as_deref()
        .or_else(|| selected.as_ref()?.get("id")?.as_str());
    body["exitContract"] = json!(selected_id);
    for (key, strategy) in [("exitPlan", "fixed"), ("trailingPlan", "trailing")] {
        body[key] = match selected_id {
            Some(id) => crate::position_exits::latest(&mut r, uid, base, id, strategy).await?,
            None => Value::Null,
        };
    }
    if let Some(lot) = &selected {
        body["exitLadder"] = crate::position_exits::ladder::snapshot(
            &mut r,
            uid,
            lot["id"].as_str().unwrap_or_default(),
            &lot["quantity"],
            &lot["closeable"],
        )
        .await?;
    }
    body["selected"] = json!(selected);
    body["count"] = json!(count);
    body["next"] = if rows.len() > limit {
        page[limit - 1]["id"].clone()
    } else {
        Value::Null
    };
    body["positions"] = json!(page);
    r.commit().await?;
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_representable_bounds_preserve_the_maintenance_rounding_step() {
        let t = Terms {
            quantity: SCALE / 100,
            entry: 39800,
            long_margin: 199,
            short_margin: 200,
        };
        assert_eq!(t.bounds().0, Some(20000));
        assert!(t.at(20000).long_equity <= t.at(20000).maintenance);
        assert!(t.at(19999).long_equity > t.at(19999).maintenance);
        assert!(t.at(19900).long_equity <= t.at(19900).maintenance);
    }
    #[test]
    fn bounds_match_a_price_by_price_search_for_both_legs() {
        for quantity in [
            SCALE / 8,
            SCALE / 3,
            SCALE - 1,
            SCALE,
            SCALE + 1,
            2 * SCALE,
            200 * SCALE + 1,
        ] {
            for entry in [3, 19, 200, 599, 1537] {
                for margin in [0, 1, 7, 17, 43, 203] {
                    let t = Terms {
                        quantity,
                        entry,
                        long_margin: margin,
                        short_margin: margin,
                    };
                    let mut lower = None;
                    let mut upper = None;
                    for m in 1..=5000 {
                        let pnl = i128::from(quantity) * i128::from(m - entry) / i128::from(SCALE);
                        let maintenance =
                            i128::from(quantity) * i128::from(m) / (i128::from(SCALE) * 200);
                        if i128::from(margin) + pnl <= maintenance {
                            lower = Some(m)
                        }
                        if upper.is_none() && i128::from(margin) - pnl <= maintenance {
                            upper = Some(m)
                        }
                    }
                    assert_eq!(t.bounds(), (lower, upper));
                }
            }
        }
        let t = Terms {
            quantity: 1,
            entry: MAX_FIXED,
            long_margin: 1000000000,
            short_margin: i64::MAX,
        };
        assert_eq!(t.bounds(), (None, None));
    }
}
