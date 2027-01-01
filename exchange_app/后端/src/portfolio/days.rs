//! Daily quantities in one asset. An internal transfer has two movements,
//! both visible in the journal but cancelling each other in the whole account.
use super::*;
use crate::futures_pnl::{date, day_start, window};
use chrono::{DateTime, Days, NaiveDate, Utc};
use ring::hmac;

const DAY: i64 = 86_400;
const GAP: &str = "流水与账户余额不一致，请联系平台核对";
const STALE: &str = "明细与所选余额日期不符，请刷新走势";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    scope: Option<String>,
    uid: Option<String>,
    asset: String,
    wallet: Option<String>,
    zone: String,
    start: Option<String>,
    end: Option<String>,
    period: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detail {
    scope: Option<String>,
    uid: Option<String>,
    asset: String,
    wallet: Option<String>,
    zone: String,
    day: String,
    snapshot: String,
    before: Option<i64>,
    limit: Option<i64>,
}

struct Selection<'a> {
    actor: String,
    owner: String,
    scope: &'static str,
    asset: &'a str,
    pocket: Option<&'a str>,
    zone: &'a str,
    offset: i64,
}
impl<'a> Selection<'a> {
    fn new(
        who: (String, String, &'static str),
        asset: &'a str,
        pocket: Option<&'a str>,
        zone: &'a str,
    ) -> Result<Self> {
        let (actor, owner, scope) = who;
        let offset = match zone {
            "UTC+8" => 28800,
            "UTC" => 0,
            _ => return Err(bad("请选择北京或 UTC 时间")),
        };
        ensure(
            matches!(asset, "USDT" | "XLAN") || BASES.contains(&asset),
            "请选择账户币种",
        )?;
        if let Some(w) = pocket {
            ensure(
                wallet(w) || matches!(w, "merchant_bond" | "earn" | "withdrawal"),
                "请选择账户",
            )?;
        }
        Ok(Self {
            actor,
            owner,
            scope,
            asset,
            pocket,
            zone,
            offset,
        })
    }
    fn info(&self) -> Value {
        json!({"owner":self.owner,"actor":self.actor,"scope":self.scope,"asset":self.asset,"wallet":self.pocket,"zone":self.zone})
    }
    fn binding(&self, day: NaiveDate, last: i64) -> String {
        json!([
            "wallet-balance-v1",
            self.actor,
            self.owner,
            self.scope,
            self.asset,
            self.pocket,
            self.zone,
            day.to_string(),
            last
        ])
        .to_string()
    }
    fn pin(&self, key: &hmac::Key, day: NaiveDate, last: i64) -> Option<String> {
        (last > 0).then(|| {
            format!(
                "{last}.{}",
                hex::encode(hmac::sign(key, self.binding(day, last).as_bytes()).as_ref())
            )
        })
    }
    fn verify(&self, key: &hmac::Key, day: NaiveDate, pin: &str) -> Result<i64> {
        let invalid = || bad(STALE);
        ensure(pin.len() <= 84, STALE)?;
        let (n, tag) = pin.split_once('.').ok_or_else(invalid)?;
        let last = n.parse::<i64>().map_err(|_| invalid())?;
        ensure(last > 0 && n == last.to_string() && tag.len() == 64, STALE)?;
        hmac::verify(
            key,
            self.binding(day, last).as_bytes(),
            &hex::decode(tag).map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        Ok(last)
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Amount {
    free: i128,
    held: i128,
}
impl Amount {
    fn new(free: i64, held: i64) -> Self {
        Self {
            free: free.into(),
            held: held.into(),
        }
    }
    fn add(&mut self, other: Self) {
        self.free += other.free;
        self.held += other.held;
    }
    fn total(self) -> i128 {
        self.free + self.held
    }
    fn numbers(self) -> Value {
        json!({"free":fmt_wide(self.free),"held":fmt_wide(self.held),"total":fmt_wide(self.total())})
    }
}
#[derive(Clone, Copy, Default)]
struct Daily {
    change: Amount,
    count: i64,
    last: i64,
}

// Split the aggregate into whole units and remainders before SUM. Large
// deposits and withdrawals may cancel only after passing i64::MAX in atoms.
const CHANGES:&str = "WITH dates AS (
 SELECT (created-?4)/86400 AS stamp, COUNT(*) AS n,MIN(seq) AS first, MAX(seq) AS last,
    SUM(free_delta/100000000) AS f, SUM(free_delta%100000000) AS fa,
    SUM(held_delta/100000000) AS h, SUM(held_delta%100000000) AS ha
 FROM movements WHERE uid=?1 AND asset=?2 AND wallet=?3 AND created>=?4 AND created<?5
 GROUP BY stamp
) SELECT d.*,m.free_after,m.held_after FROM dates d JOIN movements m ON m.seq=d.last ORDER BY stamp";

async fn accumulate(
    c: &mut SqliteConnection,
    s: &Selection<'_>,
    since: i64,
    until: i64,
    current: bool,
    items: &mut [Daily],
) -> Result<(Amount, Vec<String>)> {
    let accounts = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT wallet,free,held FROM wallets WHERE uid=? AND asset=? ORDER BY wallet",
    )
    .bind(&s.owner)
    .bind(s.asset)
    .fetch_all(&mut *c)
    .await?;
    let mut opening = Amount::default();
    let mut wallets = Vec::new();
    for (wallet, free, held) in accounts {
        wallets.push(wallet.clone());
        if s.pocket.is_some_and(|w| w != wallet) {
            continue;
        }
        let (mut previous,f,h)=sqlx::query_as::<_,(i64,i64,i64)>(
            "SELECT seq,free_after,held_after FROM movements
             WHERE uid=? AND asset=? AND wallet=? AND created<? ORDER BY created DESC,seq DESC LIMIT 1")
            .bind(&s.owner).bind(s.asset).bind(&wallet).bind(since)
            .fetch_optional(&mut *c).await?.unwrap_or_default();
        ensure(f >= 0 && h >= 0, GAP)?;
        let mut balance = Amount::new(f, h);
        opening.add(balance);
        let rows = sqlx::query(CHANGES)
            .bind(&s.owner)
            .bind(s.asset)
            .bind(&wallet)
            .bind(since)
            .bind(until)
            .fetch_all(&mut *c)
            .await?;
        for r in rows {
            let amount = |units: &str, atoms: &str| {
                i128::from(r.get::<i64, _>(units)) * i128::from(SCALE)
                    + i128::from(r.get::<i64, _>(atoms))
            };
            let delta = Amount {
                free: amount("f", "fa"),
                held: amount("h", "ha"),
            };
            balance.add(delta);
            ensure(
                previous < r.get("first")
                    && balance.free >= 0
                    && balance.held >= 0
                    && balance == Amount::new(r.get("free_after"), r.get("held_after")),
                GAP,
            )?;
            previous = r.get("last");
            let x = items
                .get_mut(r.get::<i64, _>("stamp") as usize)
                .ok_or_else(|| bad(GAP))?;
            x.count += r.get::<i64, _>("n");
            x.change.add(delta);
            x.last = x.last.max(previous);
        }
        if current {
            ensure(balance == Amount::new(free, held), GAP)?;
        }
    }
    Ok((opening, wallets))
}
pub async fn series(State(a): State<App>, h: HeaderMap, Query(q): Query<Range>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let who = authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    let s = Selection::new(who, &q.asset, q.wallet.as_deref(), &q.zone)?;
    let at = now();
    let today = DateTime::<Utc>::from_timestamp(at + s.offset, 0)
        .ok_or_else(|| bad("日期无效"))?
        .date_naive();
    let (start, end) = window(
        today,
        q.period.as_deref(),
        q.start.as_deref(),
        q.end.as_deref(),
    )?;
    let mut changes = vec![Daily::default(); (end - start).num_days() as usize + 1];
    let (opening, wallets) = accumulate(
        &mut c,
        &s,
        day_start(start, s.offset),
        day_start(end, s.offset) + DAY,
        end == today,
        &mut changes,
    )
    .await?;
    c.commit().await?;
    let mut balance = opening;
    let mut items = Vec::with_capacity(changes.len());
    for (i, d) in changes.iter().enumerate() {
        let day = start + Days::new(i as u64);
        balance.add(d.change);
        items.push(json!({"day":day.to_string(),"balance":balance.numbers(),"delta":d.change.numbers(),"count":d.count,
            "snapshot":s.pin(&a.market_cursor_key,day,d.last)}));
    }
    let mut result = s.info();
    result["items"] = Value::Array(items);
    result["wallets"] = json!(wallets);
    result["start"] = json!(start.to_string());
    result["end"] = json!(end.to_string());
    result["today"] = json!(today.to_string());
    result["asOf"] = json!(at);
    result["opening"] = opening.numbers();
    Ok(Json(result))
}

pub async fn entries(State(a): State<App>, h: HeaderMap, Query(q): Query<Detail>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let who = authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    let s = Selection::new(who, &q.asset, q.wallet.as_deref(), &q.zone)?;
    let day = date(&q.day)?;
    let start = day_start(day, s.offset);
    let last = s.verify(&a.market_cursor_key, day, &q.snapshot)?;
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=80).contains(&limit) && q.before.is_none_or(|n| n > 0 && n <= last),
        "请核对流水翻页位置",
    )?;
    let top = q.before.map_or(last, |x| x - 1);
    // Restrict the journal by day first. A historical date with few movements
    // must not have to walk the user's entire recent trading history.
    let (index, filter) = if s.pocket.is_some() {
        ("wallet_balance_dates", "AND wallet=?7")
    } else {
        ("statement_movement_dates", "")
    };
    let sql = format!(
        "SELECT seq,ref,created,wallet,asset,reason,free_delta,held_delta,free_after,held_after
        FROM movements INDEXED BY {index} WHERE uid=?1 AND asset=?2 AND created>=?3 AND created<?4
        AND seq<=?5 {filter} ORDER BY seq DESC LIMIT ?6"
    );
    let mut query = sqlx::query(&sql)
        .bind(&s.owner)
        .bind(s.asset)
        .bind(start)
        .bind(start + DAY)
        .bind(top)
        .bind(limit + 1);
    if let Some(wallet) = s.pocket {
        query = query.bind(wallet);
    }
    let mut rows = query.fetch_all(&mut *c).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let items = rows
        .into_iter()
        .map(|r| {
            let seq = r.get::<i64, _>("seq");
            let mut item = row(r);
            item["seq"] = json!(seq.to_string());
            item
        })
        .collect::<Vec<_>>();
    let next = if more {
        items.last().map(|x| x["seq"].clone())
    } else {
        None
    };
    let mut result = s.info();
    result["snapshot"] = json!(q.snapshot);
    result["day"] = json!(q.day);
    result["items"] = Value::Array(items);
    result["next"] = json!(next);
    Ok(Json(result))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_wallet_totals_are_wide_and_exact() {
        let mut sum = Amount::new(i64::MAX, 1);
        sum.add(Amount::new(1, i64::MAX));
        assert_eq!(sum.numbers()["total"], "184467440737.09551616");
        sum.add(Amount::new(-1, 1));
        assert_eq!(sum.numbers()["total"], "184467440737.09551616");
    }
    #[test]
    fn day_binding_includes_actor_scope_currency_wallet_and_zone() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"test");
        let day = date("2024-02-29").unwrap();
        let mut s =
            Selection::new(("a".into(), "b".into(), "platform"), "USDT", None, "UTC+8").unwrap();
        let pin = s.pin(&key, day, 13).unwrap();
        assert!(s.pin(&key, day, 0).is_none());
        assert_eq!(s.verify(&key, day, &pin).unwrap(), 13);
        assert!(s.verify(&key, day + Days::new(1), &pin).is_err());
        s.pocket = Some("funding");
        assert!(s.verify(&key, day, &pin).is_err());
        s.pocket = None;
        s.zone = "UTC";
        assert!(s.verify(&key, day, &pin).is_err());
        s.zone = "UTC+8";
        s.actor = "b".into();
        assert!(s.verify(&key, day, &pin).is_err());
    }
}
