use crate::{
    auth,
    core::*,
    perp_insurance::COVER_IN,
    trade::commissions::{DEBIT, bnb::PAYMENT},
};
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};
use futures_util::TryStreamExt;
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    scope: Option<String>,
    uid: Option<String>,
    asset: Option<String>,
    zone: Option<String>,
    start: Option<String>,
    end: Option<String>,
    period: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entries {
    scope: Option<String>,
    uid: Option<String>,
    asset: String,
    zone: String,
    day: String,
    snapshot: String,
    before: Option<i64>,
    limit: Option<usize>,
    category: Option<String>,
}
struct Account {
    owner: String,
    asset: String,
    zone: String,
    offset: i64,
}
impl Account {
    async fn for_reader(
        c: &mut SqliteConnection,
        u: &User,
        scope: Option<&str>,
        uid: Option<String>,
        asset: String,
        zone: String,
    ) -> Result<Self> {
        let owner = match (scope.unwrap_or("mine"), uid) {
            ("mine", None) if u.role == "customer" => u.id.clone(),
            ("platform", Some(id)) => {
                u.admin()?;
                ensure(
                    !id.is_empty()
                        && id.len() <= 96
                        && sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND role='customer')",
                        )
                        .bind(&id)
                        .fetch_one(&mut *c)
                        .await?,
                    "请填写有效的顾客 UID",
                )?;
                id
            }
            _ => return Err(denied("仅顾客本人和指定顾客的管理员可查合约盈亏")),
        };
        ensure(
            matches!(asset.as_str(), "USDT" | "BNB"),
            "合约账本仅支持 USDT 和 BNB",
        )?;
        let offset = match zone.as_str() {
            "UTC" => 0,
            "UTC+8" => 28800,
            _ => return Err(bad("选择 UTC 或北京时间")),
        };
        Ok(Self {
            owner,
            asset,
            zone,
            offset,
        })
    }
    fn scope(&self, u: &User, day: NaiveDate, last: i64) -> String {
        format!(
            "futures-pnl-v1\0{}\0{}\0{}\0{}\0{}\0{day}\0{last}",
            u.id, u.role, self.owner, self.asset, self.zone
        )
    }
    fn pin(&self, key: &hmac::Key, u: &User, day: NaiveDate, last: i64) -> Option<String> {
        (last > 0).then(|| {
            format!(
                "{last}.{}",
                hex::encode(hmac::sign(key, self.scope(u, day, last).as_bytes()).as_ref())
            )
        })
    }
    fn parse(&self, key: &hmac::Key, u: &User, day: NaiveDate, s: &str) -> Result<i64> {
        let invalid = || bad("明细与当前账期不符，请刷新盈亏日历");
        if s.len() > 86 {
            return Err(invalid());
        }
        let (v, tag) = s.split_once('.').ok_or_else(invalid)?;
        let last = v.parse::<i64>().map_err(|_| invalid())?;
        if last <= 0 || last.to_string() != v {
            return Err(invalid());
        }
        hmac::verify(
            key,
            self.scope(u, day, last).as_bytes(),
            &hex::decode(tag).map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        Ok(last)
    }
}
pub(crate) fn date(v: &str) -> Result<NaiveDate> {
    let day =
        NaiveDate::parse_from_str(v, "%Y-%m-%d").map_err(|_| bad("日期格式应为 YYYY-MM-DD"))?;
    ensure(day.year() >= 1970 && day.to_string() == v, "日期无效")?;
    Ok(day)
}
pub(crate) fn day_start(d: NaiveDate, offset: i64) -> i64 {
    d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() - offset
}
pub(crate) fn window(
    today: NaiveDate,
    period: Option<&str>,
    start: Option<&str>,
    end: Option<&str>,
) -> Result<(NaiveDate, NaiveDate)> {
    let (first, last) = match (period, start, end) {
        (None, Some(a), Some(b)) => (date(a)?, date(b)?),
        (Some("month") | None, None, None) => (today.with_day(1).unwrap(), today),
        (Some(span @ ("7d" | "30d" | "90d")), None, None) => (
            today
                - Days::new(match span {
                    "7d" => 6,
                    "30d" => 29,
                    _ => 89,
                }),
            today,
        ),
        _ => return Err(bad("请选择本月、近 7/30/90 天或完整的起止日期")),
    };
    ensure(
        last <= today && first <= last && (last - first).num_days() < 92,
        "仅可查询截至今天且不超过 92 天的账期",
    )?;
    Ok((first, last))
}
const PNL: &str = "逐仓合约盈亏结算";
const ROUND_ERR: &str = "合约流水与账户余额不一致，已暂停展示该账期盈亏，请联系客服核对";
fn check(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error(StatusCode::CONFLICT, ROUND_ERR.into()))
    }
}
#[derive(Clone, Copy, Default, PartialEq)]
struct Cash {
    free: i128,
    held: i128,
}
impl Cash {
    fn read(r: &SqliteRow) -> Self {
        Self {
            free: i128::from(r.get::<i64, _>("free_after")),
            held: i128::from(r.get::<i64, _>("held_after")),
        }
    }
    fn total(self) -> i128 {
        self.free + self.held
    }
    fn add(self, d: Self) -> Self {
        Self {
            free: self.free + d.free,
            held: self.held + d.held,
        }
    }
    fn valid(self) -> bool {
        self.free >= 0 && self.held >= 0
    }
}
fn delta(r: &SqliteRow) -> Cash {
    Cash {
        free: r.get::<i64, _>("free_delta").into(),
        held: r.get::<i64, _>("held_delta").into(),
    }
}
// Costs are recorded only in the wallet and currency actually charged. A release or
// a new reservation changes free and held in opposite directions without changing equity.
fn classify(asset: &str, reason: &str, d: Cash) -> Result<&'static str> {
    let n = d.total();
    match (asset, reason) {
        ("USDT", "资金费补足划入") if n > 0 && d.held == 0 => Ok("transfer"),
        (_, "账户划入") if n > 0 && d.held == 0 => Ok("transfer"),
        (_, "账户划出") if n < 0 && d.held == 0 => Ok("transfer"),
        ("USDT", PNL) if d.free == 0 && n != 0 => Ok("settlement"),
        ("USDT", "永续资金费收入") if n > 0 && d.held == 0 => Ok("funding"),
        ("USDT", "永续资金费支出") if n < 0 && d.free <= 0 && d.held <= 0 => Ok("funding"),
        ("USDT", COVER_IN) if n > 0 && d.held == 0 => Ok("insurance"),
        ("USDT", DEBIT) | ("BNB", PAYMENT) if n < 0 && d.held == 0 => Ok("commission"),
        ("USDT", _)
            if n == 0
                && d.free != 0
                && !matches!(
                    reason,
                    PNL | DEBIT
                        | COVER_IN
                        | "账户划入"
                        | "资金费补足划入"
                        | "账户划出"
                        | "永续资金费收入"
                        | "永续资金费支出"
                        | PAYMENT
                ) =>
        {
            Ok("margin")
        }
        _ => Err(Error(
            StatusCode::CONFLICT,
            "合约流水中有无法核对的收支，已暂停展示，请联系客服".into(),
        )),
    }
}

#[derive(Default)]
struct Totals {
    deposits: i128,
    withdrawals: i128,
    settled: i128,
    fee: i128,
    received: i128,
    paid: i128,
    insurance: i128,
    released: i128,
    reserved: i128,
    count: u64,
    transfers: u64,
    locks: u64,
    last: i64,
}
impl Totals {
    fn post(&mut self, seq: i64, category: &str, d: Cash) {
        let n = d.total();
        self.last = seq;
        match category {
            "margin" => {
                self.reserved += d.held.max(0);
                self.released += (-d.held).max(0);
                self.locks += 1;
                return;
            }
            "transfer" => {
                self.deposits += n.max(0);
                self.withdrawals += (-n).max(0);
                self.transfers += 1;
                return;
            }
            "settlement" => self.settled += n,
            "funding" => {
                self.received += n.max(0);
                self.paid += (-n).max(0);
            }
            "insurance" => self.insurance += n,
            "commission" => self.fee -= n,
            _ => unreachable!(),
        }
        self.count += 1;
    }
    fn income(&self) -> i128 {
        self.settled + self.received - self.paid + self.insurance - self.fee
    }
    fn view(&self, open: Cash, close: Cash) -> Result<Value> {
        let net = self.deposits - self.withdrawals;
        let income = self.income();
        check(close.total() - open.total() - net == income)?;
        let basis = open.total() + self.deposits;
        // All amounts use integer 10^-8 units. Return is a percentage truncated to 8 decimals.
        let rate = if basis > 0 {
            Some(fmt_wide(
                income
                    .checked_mul(100 * i128::from(SCALE))
                    .ok_or_else(|| bad("收益率超出范围"))?
                    / basis,
            ))
        } else {
            None
        };
        Ok(json!({
            "opening":fmt_wide(open.total()),"closing":fmt_wide(close.total()),"free":fmt_wide(close.free),"held":fmt_wide(close.held),
            "inflow":fmt_wide(self.deposits),"outflow":fmt_wide(self.withdrawals),"netTransfer":fmt_wide(net),
            "settled":fmt_wide(self.settled),"fundingIn":fmt_wide(self.received),"fundingOut":fmt_wide(self.paid),
            "commission":fmt_wide(self.fee),"insurance":fmt_wide(self.insurance),
            "reserved":fmt_wide(self.reserved),"released":fmt_wide(self.released),
            "incomeCount":self.count,"transferCount":self.transfers,"marginCount":self.locks,
            "pnl":fmt_wide(income),"returnPct":rate
        }))
    }
}
pub async fn report(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<Report>, QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = params.map_err(|_| bad("合约盈亏查询参数无效"))?;
    let a = Account::for_reader(
        &mut tx,
        &u,
        q.scope.as_deref(),
        q.uid,
        q.asset.unwrap_or_else(|| "USDT".into()),
        q.zone.unwrap_or_else(|| "UTC+8".into()),
    )
    .await?;
    let at = now();
    let today = DateTime::<Utc>::from_timestamp(at + a.offset, 0)
        .ok_or_else(|| bad("服务器时间异常"))?
        .date_naive();
    let (start, end) = window(
        today,
        q.period.as_deref(),
        q.start.as_deref(),
        q.end.as_deref(),
    )?;
    let left = day_start(start, a.offset);
    let right = day_start(end, a.offset) + 86400;
    let prior=sqlx::query("SELECT seq,free_after,held_after FROM movements WHERE uid=?1 AND asset=?2 AND wallet='futures' AND created<?3 ORDER BY created DESC,seq DESC LIMIT 1")
        .bind(&a.owner).bind(&a.asset).bind(left).fetch_optional(&mut *tx).await?;
    let mut last = prior.as_ref().map_or(0, |r| r.get("seq"));
    let opening = prior.as_ref().map(Cash::read).unwrap_or_default();
    check(opening.valid())?;
    let mut current = opening;
    let mut total = Totals::default();
    let mut dates = Vec::new();
    let (mut positive, mut negative, mut active) = (0, 0, 0);
    {
        // Stream the journal once, including reservations. Rows on either side are
        // independent witnesses to both the available and held balance boundaries.
        let mut rows=sqlx::query("SELECT seq,created,reason,free_delta,held_delta,free_after,held_after FROM movements WHERE uid=?1 AND asset=?2 AND wallet='futures' AND created>=?3 AND created<?4 ORDER BY created,seq")
            .bind(&a.owner).bind(&a.asset).bind(left).bind(right).fetch(&mut *tx);
        let mut next = rows.try_next().await?;
        for off in 0..=(end - start).num_days() {
            let day = start + Days::new(off as u64);
            let mut totals = Totals::default();
            let beginning = current;
            while let Some(r) = &next {
                if r.get::<i64, _>("created") >= left + (off + 1) * 86400 {
                    break;
                }
                let d = delta(r);
                let seq = r.get("seq");
                let updated = Cash::read(r);
                check(seq > last && updated.valid() && current.add(d) == updated)?;
                last = seq;
                let kind = classify(&a.asset, r.get("reason"), d)?;
                totals.post(seq, kind, d);
                total.post(seq, kind, d);
                current = updated;
                next = rows.try_next().await?;
            }
            positive += i64::from(totals.income() > 0);
            negative += i64::from(totals.income() < 0);
            active += i64::from(totals.count > 0);
            let mut summary = totals.view(beginning, current)?;
            summary["day"] = json!(day.to_string());
            summary["cumulative"] = json!(fmt_wide(total.income()));
            summary["snapshot"] = json!(a.pin(&app.market_cursor_key, &u, day, totals.last));
            dates.push(summary);
        }
        check(next.is_none())?;
    }
    let next=sqlx::query("SELECT seq,free_delta,held_delta,free_after,held_after FROM movements WHERE uid=?1 AND asset=?2 AND wallet='futures' AND created>=?3 ORDER BY created,seq LIMIT 1")
        .bind(&a.owner).bind(&a.asset).bind(right).fetch_optional(&mut *tx).await?;
    if let Some(r) = next {
        check(
            end < today
                && r.get::<i64, _>("seq") > last
                && current.add(delta(&r)) == Cash::read(&r),
        )?;
    } else {
        let (free, held) = balance(&mut tx, &a.owner, "futures", &a.asset).await?;
        check(current.free == i128::from(free) && current.held == i128::from(held))?;
    }
    let summary = total.view(opening, current)?;
    tx.commit().await?;
    // A long report must not outlive a session change.
    let mut c = app.db.acquire().await?;
    let reader = auth::user(&mut c, &h).await?;
    if u.id != reader.id || u.role != reader.role {
        return Err(denied("账户已切换，请重新查询"));
    }
    if u.role == "admin" {
        reader.admin()?;
    }
    Ok(Json(
        json!({"owner":a.owner,"asset":a.asset,"zone":a.zone,"at":at,"today":today.to_string(),
        "start":start.to_string(),"end":end.to_string(),"days":dates,"totals":summary,
        "profitDays":positive,"lossDays":negative,"flatDays":(end-start).num_days()+1-positive-negative,"activeDays":active}),
    ))
}

pub async fn entries(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<Entries>, QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = params.map_err(|_| bad("合约收支明细参数无效"))?;
    let a = Account::for_reader(&mut tx, &u, q.scope.as_deref(), q.uid, q.asset, q.zone).await?;
    let day = date(&q.day)?;
    let high = a.parse(&app.market_cursor_key, &u, day, &q.snapshot)?;
    let start = day_start(day, a.offset);
    let size = q.limit.unwrap_or(20);
    let cap = q.before.map_or(high, |v| v.saturating_sub(1));
    ensure(
        (1..=50).contains(&size) && cap >= 0 && q.before.is_none_or(|n| n > 0 && n <= high),
        "分页范围无效",
    )?;
    let category = q.category.as_deref().unwrap_or("cash");
    // All SQL fragments are constants. seq is unique even when an entire fill
    // and both fee movements share a posting timestamp.
    let filter = match category {
        "all" => "1",
        "cash" => "free_delta<>-held_delta",
        "income" => {
            "free_delta<>-held_delta AND reason NOT IN ('账户划出','账户划入','资金费补足划入')"
        }
        "commission" => "reason IN ('成交手续费','BNB抵扣成交手续费')",
        "transfer" => "reason IN ('账户划出','账户划入','资金费补足划入')",
        "settlement" => "reason='逐仓合约盈亏结算'",
        "funding" => "reason IN ('永续资金费收入','永续资金费支出')",
        "insurance" => "reason='强平保险基金到账'",
        "margin" => "free_delta=-held_delta",
        _ => return Err(bad("没有该类合约收支")),
    };
    let query=format!("WITH p AS MATERIALIZED (
         SELECT * FROM movements WHERE uid=?1 AND wallet='futures' AND asset=?2 AND seq<=?3
          AND created>=?4 AND created<?5 AND {filter} ORDER BY seq DESC LIMIT ?6)
         SELECT p.*,COALESCE(o.symbol,s.symbol,l.symbol,k.symbol) market,
                COALESCE(o.id,s.order_id) own_order,l.contract liquidation
         FROM p
         LEFT JOIN trade_fill_fees f ON f.journal=CASE WHEN p.asset='BNB' THEN substr(p.ref,1,length(p.ref)-4) ELSE p.ref END AND f.venue='perp'
         LEFT JOIN orders o ON o.id=f.order_id AND o.uid=p.uid
         LEFT JOIN perp_close_receipts s ON s.pnl_move=p.seq AND s.uid=p.uid
         LEFT JOIN perp_liquidations l ON l.journal=p.ref AND (l.buyer=p.uid OR l.seller=p.uid)
         LEFT JOIN perp_funding_payments t ON t.ref=p.ref AND (t.payer=p.uid OR t.payee=p.uid)
         LEFT JOIN contracts k ON k.id=t.contract
         ORDER BY p.seq DESC");
    let rows = sqlx::query(&query)
        .bind(&a.owner)
        .bind(&a.asset)
        .bind(cap)
        .bind(start)
        .bind(start + 86400)
        .bind((size + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
    let mut items = Vec::new();
    for r in rows.iter().take(size) {
        let d = delta(r);
        let kind = classify(&a.asset, r.get("reason"), d)?;
        let after = Cash::read(r);
        items.push(json!({"seq":r.get::<i64,_>("seq").to_string(),"ref":r.get::<&str,_>("ref"),"created":r.get::<i64,_>("created"),
            "reason":r.get::<&str,_>("reason"),"category":kind,"amount":fmt_wide(d.total()),
            "freeDelta":fmt_wide(d.free),"heldDelta":fmt_wide(d.held),"free":fmt_wide(after.free),"held":fmt_wide(after.held),
            "symbol":r.get::<Option<&str>,_>("market"),"order":r.get::<Option<&str>,_>("own_order"),"liquidation":r.get::<Option<&str>,_>("liquidation")}));
    }
    let next = (rows.len() > size).then(|| rows[size - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"owner":a.owner,"asset":a.asset,"day":q.day,"zone":a.zone,"category":category,"snapshot":q.snapshot,"items":items,"next":next}),
    ))
}

// Share a single cash event. No balance history, counterparty or order of another
// customer is ever placed on the helpdesk card.
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let Ok(seq) = id.parse::<i64>() else {
        return Ok(None);
    };
    if seq <= 0 || seq.to_string() != id {
        return Ok(None);
    }
    let Some(r)=sqlx::query("SELECT asset,ref,reason,created,free_delta,held_delta FROM movements WHERE seq=? AND uid=? AND wallet='futures' AND asset IN ('USDT','BNB')").bind(seq).bind(owner).fetch_optional(c).await? else{return Ok(None)};
    let d = delta(&r);
    let asset: &str = r.get("asset");
    let kind = classify(asset, r.get("reason"), d)?;
    if matches!(kind, "margin" | "transfer") {
        return Ok(None);
    }
    Ok(Some(
        json!({"asset":asset,"wallet":"futures","amount":fmt_wide(d.total()),"state":if d.total()>0{"income"}else{"expense"},
        "created":r.get::<i64,_>("created"),"reason":r.get::<&str,_>("reason"),"category":kind,"ref":r.get::<&str,_>("ref")}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inclusive_range_and_two_midnights() {
        let today = date("2024-03-01").unwrap();
        let (start, end) = window(today, Some("7d"), None, None).unwrap();
        assert_eq!(start.to_string(), "2024-02-24");
        assert_eq!(day_start(end, 0) - day_start(end, 28800), 28800);
        assert!(window(today, None, Some("2023-11-30"), Some("2024-03-01")).is_err());
        assert!(window(today, None, Some("2023-12-01"), Some("2024-03-01")).is_ok());
        assert!(date("2023-02-29").is_err());
    }
    #[test]
    fn turnover_beyond_sqlite_sum_and_negative_fraction() {
        let big = i128::from(i64::MAX);
        let mut totals = Totals::default();
        for seq in [1, 3] {
            totals.post(seq, "transfer", Cash { free: big, held: 0 });
            totals.post(
                seq + 1,
                "transfer",
                Cash {
                    free: -big,
                    held: 0,
                },
            );
        }
        let row = totals.view(Cash::default(), Cash::default()).unwrap();
        assert_eq!(row["inflow"], "184467440737.09551614");
        assert_eq!(row["returnPct"], "0");
        let mut totals = Totals::default();
        totals.post(1, "funding", Cash { free: -1, held: -1 });
        let row = totals
            .view(Cash { free: 1, held: 2 }, Cash { free: 0, held: 1 })
            .unwrap();
        assert_eq!(row["returnPct"], "-66.66666666");
        assert_eq!(row["pnl"], "-0.00000002");
    }
    #[test]
    fn unknown_income_is_never_recognized() {
        let gain = Cash { free: 1, held: 0 };
        assert!(classify("USDT", "未知", gain).is_err());
        assert!(classify("USDT", DEBIT, gain).is_err());
        assert!(classify("BNB", COVER_IN, gain).is_err());
        assert_eq!(
            classify("USDT", "预留", Cash { free: -4, held: 4 }).unwrap(),
            "margin"
        );
    }
}
