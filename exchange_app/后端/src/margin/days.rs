//! Daily interest is a read-only reconstruction. It neither writes accruals nor
//! rounds every day independently. Each clock is captured by the loan transaction.
use super::*;
use crate::auth;
use axum::extract::rejection::QueryRejection;
use chrono::{DateTime, Days, NaiveDate, Utc};
use futures_util::TryStreamExt;
use ring::hmac;
use tokio::sync::Semaphore;

const INVALID: &str = "逐仓计息时点与本息余额不符，请核对原始流水";
const REFRESH: &str = "借还记录或查询条件已变化，请刷新日账单";
const DAY: i64 = 86400;
const PAGE: usize = 20;
static SLOTS: Semaphore = Semaphore::const_new(3);
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    symbol: String,
    asset: String,
    scope: Option<String>,
    uid: Option<String>,
    zone: Option<String>,
    end: Option<String>,
    days: Option<u64>,
    focus: Option<String>,
    snapshot: Option<String>,
    after: Option<i64>,
}
fn clock(r: &SqliteRow) -> Loan {
    Loan {
        principal: r.get("principal_after"),
        interest: r.get("interest_after"),
        updated: r.get("effective"),
        carry: r.get("carry"),
    }
}
fn valid_balance(l: &Loan) -> bool {
    l.interest >= 0
        && l.principal >= 0
        && l.principal.checked_add(l.interest).is_some()
        && (0..YEAR as i64).contains(&l.carry)
        && (l.owed() != 0 || l.carry == 0)
}
fn same(a: &Loan, b: &Loan) -> bool {
    a.principal == b.principal
        && a.interest == b.interest
        && a.updated == b.updated
        && a.carry == b.carry
}

#[derive(Default)]
struct Change {
    earned: i64,
    paid: i64,
    borrowed: i64,
    repaid: i64,
}
fn event(prev: &Loan, r: &SqliteRow) -> Result<(Loan, Change)> {
    let next = clock(r);
    let kind = r.get::<&str, _>("action");
    let part = r.get::<i64, _>("principal_part");
    let paid = r.get::<i64, _>("interest_part");
    ensure(
        next.updated >= prev.updated
            && next.updated > 0
            && valid_balance(&next)
            && matches!(kind, "borrow" | "repay")
            && part >= 0
            && paid >= 0
            && part.checked_add(paid) == Some(r.get("amount"))
            && (part > 0 || paid > 0),
        INVALID,
    )?;
    let accrued = prev.clone().accrue(next.updated)?;
    let mut change = Change {
        earned: accrued.interest - prev.interest,
        ..Default::default()
    };
    if kind == "borrow" {
        change.borrowed = part;
        ensure(
            paid == 0 && accrued.principal.checked_add(part) == Some(next.principal),
            INVALID,
        )?;
    } else {
        change.repaid = part;
        change.paid = paid;
        ensure(
            accrued.principal - part == next.principal
                && paid == r.get::<i64, _>("amount").min(accrued.interest),
            INVALID,
        )?;
    }
    ensure(
        accrued.interest - paid == next.interest
            && next.carry == if next.owed() == 0 { 0 } else { accrued.carry },
        INVALID,
    )?;
    Ok((next, change))
}

// Full offline and administrator reconciliation also runs during recovery.
// A pre-upgrade ledger has neither table and remains independently auditable.
pub(super) async fn inspect(c: &mut SqliteConnection) -> Result<(i64, bool)> {
    let presence:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('margin_clock_origin','margin_interest_clocks','margin_clock_capture','margin_clock_keep','margin_clock_retain','margin_clock_origin_keep','margin_clock_origin_retain')").fetch_one(&mut *c).await?;
    if presence != 7 {
        return Ok((0, presence == 0));
    }
    let Some(high) = sqlx::query_scalar::<_, i64>(
        "SELECT through_event FROM margin_clock_origin WHERE singleton=1",
    )
    .fetch_optional(&mut *c)
    .await?
    else {
        return Ok((0, false));
    };
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM margin_interest_clocks")
        .fetch_one(&mut *c)
        .await?;
    let missing:bool=sqlx::query_scalar("SELECT
   EXISTS(SELECT 1 FROM margin_loan_events e LEFT JOIN margin_interest_clocks t ON e.seq=t.event
    WHERE (e.seq>?1 AND (t.event IS NULL OR t.anchor<>0))
     OR (e.seq<=?1 AND NOT EXISTS(SELECT 1 FROM margin_loan_events n WHERE n.uid=e.uid AND n.symbol=e.symbol AND n.asset=e.asset AND n.seq>0 AND n.seq>e.seq AND n.seq<=?1) AND (t.event IS NULL OR t.anchor<>1)))
   OR EXISTS(SELECT 1 FROM margin_interest_clocks t LEFT JOIN margin_loan_events e ON t.event=e.seq
    WHERE t.uid IS NOT e.uid OR t.asset IS NOT e.asset OR t.symbol IS NOT e.symbol OR t.anchor<>(t.event<=?1))
   OR EXISTS(SELECT 1 FROM loans l JOIN margin_interest_clocks k ON k.event=(SELECT seq FROM margin_loan_events WHERE uid=l.uid AND symbol=l.symbol AND asset=l.asset AND seq>0 ORDER BY seq DESC LIMIT 1)
     WHERE k.effective<>l.updated OR k.carry<>l.carry)
   OR ?1>0 AND NOT EXISTS(SELECT 1 FROM margin_loan_events WHERE seq=?1)").bind(high).fetch_one(&mut *c).await?;
    if missing {
        return Ok((n, false));
    }
    let mut rows=sqlx::query("SELECT e.*,k.effective,k.carry,k.anchor FROM margin_interest_clocks k JOIN margin_loan_events e ON e.seq=k.event ORDER BY k.uid,k.symbol,k.asset,k.event").fetch(c);
    let mut key = None;
    let mut prev = Loan::default();
    while let Some(r) = rows.try_next().await? {
        let group = (
            r.get::<String, _>("uid"),
            r.get::<String, _>("symbol"),
            r.get::<String, _>("asset"),
        );
        let first = key.as_ref() != Some(&group);
        if first {
            key = Some(group);
            prev = Loan::default();
        }
        if r.get::<bool, _>("anchor") {
            prev = clock(&r);
            if !first || !valid_balance(&prev) {
                return Ok((n, false));
            }
        } else if let Ok((next, _)) = event(&prev, &r) {
            prev = next
        } else {
            return Ok((n, false));
        }
    }
    Ok((n, true))
}

#[derive(Default)]
struct Totals {
    borrowed: i128,
    repaid: i128,
    booked: i128,
    paid: i128,
    accrual: i128,
    seconds: i64,
    count: i64,
}
impl Totals {
    fn json(&self) -> Value {
        json!({"borrowed":fmt_wide(self.borrowed),"repaid":fmt_wide(self.repaid),"booked":fmt_wide(self.booked),
         "paid":fmt_wide(self.paid),"accrued":fmt_wide(self.accrual),"seconds":self.seconds,"count":self.count})
    }
    fn record(&mut self, other: &Self) {
        self.borrowed += other.borrowed;
        self.repaid += other.repaid;
        self.booked += other.booked;
        self.paid += other.paid;
        self.accrual += other.accrual;
        self.seconds += other.seconds;
        self.count += other.count;
    }
}
fn balance(loan: &Loan, pending: i64) -> Value {
    json!({"principal":fmt(loan.principal),"due":fmt(loan.interest),"pending":fmt(pending),"carry":loan.carry})
}
struct Daily {
    start: i64,
    open: Value,
    raw: Loan,
    live: Loan,
    totals: Totals,
}
impl Daily {
    fn new(raw: &Loan, start: i64) -> Result<Self> {
        ensure(raw.updated <= start && valid_balance(raw), INVALID)?;
        let live = raw.clone().accrue(start)?;
        Ok(Self {
            start,
            open: balance(&live, live.interest - raw.interest),
            raw: raw.clone(),
            live,
            totals: Totals::default(),
        })
    }
    fn advance(&mut self, at: i64) -> Result<i64> {
        ensure(at >= self.live.updated, INVALID)?;
        if self.live.principal > 0 {
            self.totals.seconds += at - self.live.updated
        }
        let advanced = self.live.clone().accrue(at)?;
        let accrued = advanced.interest - self.live.interest;
        self.totals.accrual += i128::from(accrued);
        self.live = advanced;
        Ok(accrued)
    }
    fn post(&mut self, r: &SqliteRow, detail: bool) -> Result<Option<Value>> {
        let (next, d) = event(&self.raw, r)?;
        let start = self.live.updated;
        let carry = self.live.carry;
        let interest = self.advance(next.updated)?;
        self.totals.count += 1;
        self.totals.booked += i128::from(d.earned);
        self.totals.paid += i128::from(d.paid);
        self.totals.borrowed += i128::from(d.borrowed);
        self.totals.repaid += i128::from(d.repaid);
        let item=detail.then(||json!({"id":r.get::<&str,_>("reference"),"seq":r.get::<i64,_>("seq").to_string(),
      "action":r.get::<&str,_>("action"),"source":r.get::<&str,_>("source"),
      "created":r.get::<i64,_>("created"),"from":start,"at":next.updated,"principal":fmt(self.live.principal),
      "carryIn":carry,"accrued":fmt(interest),"booked":fmt(d.earned),"paid":fmt(d.paid),
      "change":fmt(d.borrowed-d.repaid),"balance":balance(&next,0)}));
        self.live = next.clone();
        self.raw = next;
        Ok(item)
    }
    fn finish(&mut self, date: &str, until: i64, detail: bool) -> Result<Value> {
        let from = self.live.updated;
        let carry = self.live.carry;
        let interest = self.advance(until)?;
        let mut j = self.totals.json();
        j["from"] = json!(self.start);
        j["until"] = json!(until);
        j["date"] = json!(date);
        j["open"] = self.open.clone();
        j["close"] = balance(&self.live, self.live.interest - self.raw.interest);
        if detail {
            j["tail"] = json!({"from":from,"carryIn":carry,"accrued":fmt(interest)})
        }
        Ok(j)
    }
}
const FIELDS: &str = "SELECT e.*,k.effective,k.carry,k.anchor FROM margin_interest_clocks k JOIN margin_loan_events e ON e.seq=k.event AND e.uid=k.uid AND e.asset=k.asset AND e.symbol=k.symbol WHERE k.uid=? AND k.symbol=? AND k.asset=?";
fn parse(s: &str) -> Result<NaiveDate> {
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| bad("请选择有效的日期"))?;
    ensure(s.len() == 10 && d.to_string() == s, "请选择有效的日期")?;
    Ok(d)
}
fn midnight(date: NaiveDate, shift: i64) -> i64 {
    date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() - shift
}

pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    query: std::result::Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = query.map_err(|_| bad("逐仓利息日账单参数无效"))?;
    auth::rate(&a, format!("daily-interest:{}", u.id), 90)?;
    let owner = match (q.scope.as_deref().unwrap_or("mine"), q.uid.as_deref()) {
        ("mine", None) if u.role == "customer" => u.id.as_str(),
        ("platform", Some(id)) => {
            u.admin()?;
            ensure(
                !id.is_empty()
                    && id.len() <= 64
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND role='customer')",
                    )
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?,
                "请核对顾客编号",
            )?;
            id
        }
        _ => return Err(denied("仅本人或指定顾客的管理员可查询利息日账单")),
    };
    ensure(
        Market::get(&q.symbol)?.coins().contains(&q.asset.as_str()),
        "请选择本逐仓的借款币种",
    )?;
    let zone = q.zone.as_deref().unwrap_or("Beijing");
    let shift = match zone {
        "Beijing" => 28800,
        "UTC" => 0,
        _ => return Err(bad("请选择北京时间或 UTC")),
    };
    let days = q.days.unwrap_or(30);
    ensure((1..=90).contains(&days), "每次可查看 1 至 90 天")?;
    let _guard = SLOTS
        .try_acquire()
        .map_err(|_| unavailable("逐仓利息账单繁忙，请稍后刷新"))?;
    let now = now();
    let (head,stamp):(i64,i64)=sqlx::query_as("SELECT coalesce(max(seq),0),coalesce((SELECT updated FROM loans WHERE uid=?1 AND symbol=?2 AND asset=?3),0) FROM margin_loan_events WHERE uid=?1 AND symbol=?2 AND asset=?3 AND seq>0").bind(owner).bind(&q.symbol).bind(&q.asset).fetch_one(&mut *tx).await?;
    let detail = q.focus.is_some();
    ensure(
        detail == q.snapshot.is_some() && q.after.is_none_or(|v| v > 0 && detail),
        REFRESH,
    )?;
    let (as_of, mac) = if let Some(token) = q.snapshot.as_deref() {
        let (t, tag) = token.split_once('.').ok_or_else(|| bad(REFRESH))?;
        ensure(tag.len() == 64, REFRESH)?;
        let t = t
            .parse::<i64>()
            .ok()
            .filter(|s| *s > 0 && *s <= now && *s >= now - 1800)
            .ok_or_else(|| bad(REFRESH))?;
        (t, Some(tag))
    } else {
        (now, None)
    };
    let today = DateTime::<Utc>::from_timestamp(as_of + shift, 0)
        .ok_or_else(|| bad("系统日期错误"))?
        .date_naive();
    let end = q.end.as_deref().map(parse).transpose()?.unwrap_or(today);
    let begin = end
        .checked_sub_days(Days::new(days - 1))
        .ok_or_else(|| bad("账期超出范围"))?;
    ensure(
        end <= today && end.to_string().as_str() >= "2009-01-03",
        "请选择有效的账期截止日",
    )?;
    let focus = q.focus.as_deref().map(parse).transpose()?;
    ensure(focus.is_none_or(|d| d >= begin && d <= end), REFRESH)?;
    let scope = json!({"owner":owner,"symbol":q.symbol,"asset":q.asset,"zone":zone,"start":begin.to_string(),"end":end.to_string(),"days":days,"asOf":as_of});
    let proof = serde_json::to_vec(&(
        "margin-day/1",
        a.environment(),
        auth::secret(&h)?,
        &u.id,
        &scope,
        head,
        stamp,
    ))
    .map_err(|_| bad(REFRESH))?;
    if let Some(tag) = mac {
        ensure(
            hmac::verify(
                &a.market_cursor_key,
                &proof,
                &hex::decode(tag).unwrap_or_default(),
            )
            .is_ok(),
            REFRESH,
        )?
    }
    let token = format!(
        "{as_of}.{}",
        hex::encode(hmac::sign(&a.market_cursor_key, &proof).as_ref())
    );
    let period_start = focus.unwrap_or(begin);
    let period_end = focus.unwrap_or(end);
    let lower = midnight(period_start, shift);
    let upper = midnight(period_end, shift) + DAY;
    macro_rules! read {
        ($sql:expr) => {
            sqlx::query($sql).bind(owner).bind(&q.symbol).bind(&q.asset)
        };
    }
    let origin: i64 =
        sqlx::query_scalar("SELECT through_event FROM margin_clock_origin WHERE singleton=1")
            .fetch_one(&mut *tx)
            .await?;
    let old:i64=sqlx::query_scalar("SELECT coalesce(max(seq),0) FROM margin_loan_events WHERE uid=? AND symbol=? AND asset=? AND seq>0 AND seq<=?").bind(owner).bind(&q.symbol).bind(&q.asset).bind(origin).fetch_one(&mut *tx).await?;
    let anchor = read!(&format!("{FIELDS} AND k.anchor=1"))
        .fetch_optional(&mut *tx)
        .await?;
    ensure(
        anchor.as_ref().map_or(0, |r| r.get::<i64, _>("seq")) == old,
        INVALID,
    )?;
    let since = anchor.as_ref().map(|r| r.get::<i64, _>("effective"));
    let last = read!(&format!("{FIELDS} AND k.event=?"))
        .bind(head)
        .fetch_optional(&mut *tx)
        .await?;
    let raw = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT principal,interest,carry FROM loans WHERE uid=? AND symbol=? AND asset=?",
    )
    .bind(owner)
    .bind(&q.symbol)
    .bind(&q.asset)
    .fetch_optional(&mut *tx)
    .await?;
    if head > 0 {
        let latest = clock(last.as_ref().ok_or_else(|| bad(INVALID))?);
        let (principal, interest, carry) = raw.ok_or_else(|| bad(INVALID))?;
        let current = Loan {
            principal,
            interest,
            updated: stamp,
            carry,
        };
        ensure(
            valid_balance(&latest) && stamp <= as_of && same(&latest, &current),
            INVALID,
        )?;
    } else {
        ensure(raw.unwrap_or_default() == (0, 0, 0), INVALID)?
    }
    let prior = read!(&format!(
        "{FIELDS} AND k.effective<? ORDER BY k.effective DESC,k.event DESC LIMIT 1"
    ))
    .bind(lower)
    .fetch_optional(&mut *tx)
    .await?;
    let prior = prior.as_ref().or(anchor.as_ref());
    let mut previous = prior.map(clock).unwrap_or_default();
    let start_seq = prior.map_or(0, |r| r.get::<i64, _>("seq"));
    let mut seq = start_seq;
    let sql = format!(
        "{FIELDS} AND k.effective>=? AND k.effective<? AND k.anchor=0 ORDER BY k.effective,k.event"
    );
    let mut stream = read!(&sql).bind(lower).bind(upper).fetch(&mut *tx);
    let mut row = stream.try_next().await?;
    let mut totals = Totals::default();
    let mut records = Vec::new();
    let mut items = Vec::new();
    let mut passed = q.after.is_none();
    let mut more = false;
    let mut date = period_start;
    loop {
        let start = midnight(date, shift);
        let until = (start + DAY).min(as_of);
        if since.is_none_or(|t| t < start + DAY) {
            let mut day = Daily::new(&previous, since.unwrap_or(start).max(start))?;
            while let Some(r) = row.as_ref() {
                if r.get::<i64, _>("effective") >= start + DAY {
                    break;
                }
                let id = r.get::<i64, _>("seq");
                ensure(id > seq, INVALID)?;
                seq = id;
                let take = detail && passed;
                if let Some(line) = day.post(r, take && items.len() < PAGE)? {
                    items.push(line)
                } else if take {
                    more = true
                }
                if q.after == Some(id) {
                    passed = true
                }
                row = stream.try_next().await?;
            }
            records.push(day.finish(&date.to_string(), until, detail)?);
            totals.record(&day.totals);
            previous = day.raw;
        }
        if date == period_end {
            break;
        }
        date = date.succ_opt().ok_or_else(|| bad("账期超出范围"))?;
    }
    ensure(
        row.is_none() && (period_end != today || seq == head),
        INVALID,
    )?;
    ensure(
        passed && (q.after.is_none() || !items.is_empty()) && (!detail || records.len() == 1),
        REFRESH,
    )?;
    drop(stream);
    // A missing intermediate clock must not disappear silently even when
    // two loans cancel out to the exact same principal and interest.
    let expected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM margin_loan_events
        WHERE uid=? AND symbol=? AND asset=? AND seq>0 AND seq>? AND seq<=?",
    )
    .bind(owner)
    .bind(&q.symbol)
    .bind(&q.asset)
    .bind(start_seq)
    .bind(seq)
    .fetch_one(&mut *tx)
    .await?;
    ensure(expected == totals.count, INVALID)?;
    tx.commit().await?;
    let next = if more {
        Some(items[PAGE - 1]["seq"].clone())
    } else {
        None
    };
    records.reverse();
    Ok(Json(
        json!({"scope":scope,"since":since,"snapshot":token,"annualPercent":APR_PERCENT,"totals":totals.json(),
   "rows":records,"focus":q.focus,"after":q.after.map(|x|x.to_string()),"items":items,"next":next}),
    ))
}
