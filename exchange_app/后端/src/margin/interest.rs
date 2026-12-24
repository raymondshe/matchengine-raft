//! Interest is posted on each loan event. The previous balance must come from
//! the same loan even across page boundaries. A migration is an opening balance,
//! never an interest charge or a payment. Reading a statement does not post it.
use super::*;
use crate::auth;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    symbol: String,
    asset: String,
    scope: Option<String>,
    uid: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    reference: Option<String>,
}

const ROWS: &str = "SELECT e.*,p.interest_after AS prior,p.principal_after AS capital,
    l.batch, (SELECT m.seq FROM movements m WHERE m.ref=e.reference AND m.uid=e.uid
        AND m.wallet='margin:'||e.symbol AND m.asset=e.asset AND m.reason IN('逐仓借款','逐仓还款')
        AND m.held_delta=0 AND m.free_delta=CASE e.action WHEN 'borrow' THEN e.amount ELSE -e.amount END
        LIMIT 1) movement
    FROM margin_loan_events e
    LEFT JOIN margin_loan_events p ON p.seq=(SELECT seq FROM margin_loan_events
        WHERE uid=e.uid AND symbol=e.symbol AND asset=e.asset AND seq>0 AND seq<e.seq ORDER BY seq DESC LIMIT 1)
    LEFT JOIN margin_repay_lines l ON l.repayment=e.reference WHERE e.uid=? AND e.seq>0";

fn line(r: &SqliteRow) -> Result<Value> {
    let action = r.get::<&str, _>("action");
    let previous = r.get::<Option<i64>, _>("prior");
    let before = previous.unwrap_or(0);
    let after: i64 = r.get("interest_after");
    let part: i64 = r.get("interest_part");
    let principal: i64 = r.get("principal_part");
    let capital: i64 = r.get("principal_after");
    let prev_cap = r.get::<Option<i64>, _>("capital").unwrap_or(0);
    let opening = if action == "opening" { part } else { 0 };
    let paid = if action == "repay" { part } else { 0 };
    let movement: Option<i64> = r.get("movement");
    let change = if action == "repay" {
        -i128::from(principal)
    } else {
        i128::from(principal)
    };
    let new = i128::from(after) + i128::from(paid) - i128::from(before) - i128::from(opening);
    ensure(
        [before, after, part, principal, capital, prev_cap]
            .iter()
            .all(|v| *v >= 0)
            && new >= 0
            && change + i128::from(prev_cap) == i128::from(capital)
            && part.checked_add(principal) == Some(r.get("amount"))
            && match action {
                "opening" => previous.is_none() && after == part && movement.is_none(),
                "borrow" => part == 0 && (previous.is_some() || after == 0) && movement.is_some(),
                "repay" => {
                    previous.is_some() && (principal == 0 || after == 0) && movement.is_some()
                }
                _ => false,
            },
        "借贷利息与流水不符，请联系平台",
    )?;
    Ok(json!({
        "id":r.get::<&str,_>("reference"),"seq":r.get::<i64,_>("seq").to_string(),
        "symbol":r.get::<&str,_>("symbol"),"asset":r.get::<&str,_>("asset"),
        "created":r.get::<i64,_>("created"),"state":action,"source":r.get::<&str,_>("source"),
        "amount":fmt(r.get("amount")),"principalPart":fmt(principal),"principalAfter":fmt(capital),
        "before":fmt(before),"opening":fmt(opening),"accrued":fmt_wide(new),
        "paid":fmt(paid),"after":fmt(after),
        "movement":movement.map(|x|x.to_string()),"batch":r.get::<Option<&str>,_>("batch"),
        "order":r.get::<Option<&str>,_>("order_id")
    }))
}

async fn totals(c: &mut SqliteConnection, owner: &str, q: &Page, at: i64) -> Result<Value> {
    // Sum whole and fractional units separately. A lifetime of repayments can
    // exceed the maximum balance of a single wallet. Never aggregate as REAL.
    let (count,head,opening,whole,atoms):(i64,i64,i64,i64,i64)=sqlx::query_as(
    "SELECT count(*),coalesce(max(seq),0),coalesce(sum(CASE action WHEN 'opening' THEN interest_part END),0),
    coalesce(sum(CASE action WHEN 'repay' THEN interest_part/100000000 END),0),
    coalesce(sum(CASE action WHEN 'repay' THEN interest_part%100000000 END),0)
    FROM margin_loan_events WHERE uid=? AND symbol=? AND asset=? AND seq>0")
    .bind(owner).bind(&q.symbol).bind(&q.asset).fetch_one(&mut *c).await?;
    let paid = i128::from(whole) * i128::from(SCALE) + i128::from(atoms);
    let row = sqlx::query(
        "SELECT l.*,e.principal_after,e.interest_after FROM loans l LEFT JOIN margin_loan_events e
    ON e.seq=? AND l.uid=e.uid AND e.symbol=l.symbol AND e.asset=l.asset
    WHERE l.uid=? AND l.symbol=? AND l.asset=?",
    )
    .bind(head)
    .bind(owner)
    .bind(&q.symbol)
    .bind(&q.asset)
    .fetch_optional(&mut *c)
    .await?;
    let raw = if let Some(r) = row {
        let loan = Loan {
            principal: r.get("principal"),
            interest: r.get("interest"),
            updated: r.get("updated"),
            carry: r.get("carry"),
        };
        ensure(
            loan.principal == r.get::<Option<i64>, _>("principal_after").unwrap_or(0)
                && loan.interest == r.get::<Option<i64>, _>("interest_after").unwrap_or(0)
                && (0..YEAR as i64).contains(&loan.carry)
                && loan.updated <= at
                && (head == 0 || loan.updated > 0),
            "借贷余额与账单不符，请联系平台",
        )?;
        loan
    } else {
        ensure(count == 0, "缺少借贷余额")?;
        Loan::default()
    };
    let booked = paid + i128::from(raw.interest) - i128::from(opening);
    ensure(booked >= 0 && paid >= 0, "逐仓利息合计异常")?;
    let live = raw.clone().accrue(at)?;
    let pending = live.interest - raw.interest;
    let next_day =
        (i128::from(live.principal) * APR_PERCENT * 86400 + i128::from(live.carry)) / YEAR;
    Ok(
        json!({"count":count,"asOf":at,"updated":(head!=0).then_some(raw.updated),
        "annualPercent":APR_PERCENT,"principal":fmt(live.principal),"opening":fmt(opening),
        "paid":fmt_wide(paid),"booked":fmt_wide(booked),"pending":fmt(pending),
        "accrued":fmt_wide(booked+i128::from(pending)),"due":fmt(live.interest),"next24h":fmt_wide(next_day)}),
    )
}

pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let owner = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(
                u.role == "customer" && q.uid.is_none(),
                "只能查询本人的逐仓利息",
            )?;
            u.id.as_str()
        }
        "platform" => {
            u.admin()?;
            let key = q.uid.as_deref().unwrap_or("");
            ensure(
                !key.is_empty()
                    && key.len() <= 64
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE role='customer' AND id=?)",
                    )
                    .bind(key)
                    .fetch_one(&mut *tx)
                    .await?,
                "请核对顾客编号",
            )?;
            key
        }
        _ => return Err(bad("账单查询范围无效")),
    };
    auth::rate(&app, format!("interest-history:{}", u.id), 80)?;
    let limit = q.limit.unwrap_or(20);
    ensure(
        Market::get(&q.symbol)?.coins().contains(&q.asset.as_str()),
        "请选择本逐仓的借款币种",
    )?;
    ensure(
        (1..=50).contains(&limit)
            && q.before.is_none_or(|x| x > 0)
            && q.reference
                .as_ref()
                .is_none_or(|k| !k.is_empty() && k.len() <= 64 && q.before.is_none()),
        "账单筛选条件无效",
    )?;
    if let Some(cursor) = q.before {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE seq=? AND uid=? AND symbol=? AND asset=?)")
            .bind(cursor).bind(owner).bind(&q.symbol).bind(&q.asset).fetch_one(&mut *tx).await?;
        ensure(valid, "翻页位置不属于本币种")?;
    }
    let summary = totals(&mut tx, owner, &q, now()).await?;
    let sql = format!(
        "{ROWS} AND e.symbol=? AND e.asset=? AND e.seq<? {} ORDER BY e.seq DESC LIMIT ?",
        if q.reference.is_some() {
            "AND e.reference=?"
        } else {
            ""
        }
    );
    let mut stmt = sqlx::query(&sql)
        .bind(owner)
        .bind(&q.symbol)
        .bind(&q.asset)
        .bind(q.before.unwrap_or(i64::MAX));
    if let Some(key) = &q.reference {
        stmt = stmt.bind(key)
    }
    let rows = stmt.bind(limit as i64 + 1).fetch_all(&mut *tx).await?;
    let items = rows
        .iter()
        .take(limit)
        .map(line)
        .collect::<Result<Vec<_>>>()?;
    let next = (rows.len() > limit).then(|| items[limit - 1]["seq"].clone());
    Ok(Json(
        json!({"owner":owner,"symbol":q.symbol,"asset":q.asset,"summary":summary,
        "items":items,"next":next}),
    ))
}

pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    key: &str,
) -> Result<Option<Value>> {
    let r = sqlx::query(&format!("{ROWS} AND e.reference=?"))
        .bind(owner)
        .bind(key)
        .fetch_optional(c)
        .await?;
    // No live balances, cumulative history or other accounts in a support ticket.
    r.as_ref().map(line).transpose()
}
