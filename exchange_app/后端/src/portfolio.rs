//! Customer equity and the business records behind each held balance.
//! All quantities and quotes for a response are read from one SQLite snapshot.
use crate::{auth, core::*, margin, position_pages, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeMap;
pub mod basis;
pub mod days;
pub mod exposure;
mod holds;
pub use holds::{card, ledger, record_query, reserves};

type Reply = Result<Json<Value>>;
async fn authorized(
    c: &mut SqliteConnection,
    a: &App,
    h: &HeaderMap,
    scope: Option<&str>,
    target: Option<&str>,
) -> Result<(String, String, &'static str)> {
    let user = auth::user(c, h).await?;
    let admin = match scope.unwrap_or("mine") {
        "mine" if user.role == "customer" && target.is_none() => false,
        "platform" => {
            user.admin()?;
            true
        }
        _ => return Err(denied("只能查询本人资产")),
    };
    auth::rate(a, format!("portfolio:{}", user.id), 180)?;
    let owner = if admin {
        let uid = target
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .ok_or_else(|| bad("请指定顾客 UID"))?;
        ensure(
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND role='customer')",
            )
            .bind(uid)
            .fetch_one(c)
            .await?,
            "没有对应的顾客账户",
        )?;
        uid.to_owned()
    } else {
        user.id.clone()
    };
    Ok((user.id, owner, if admin { "platform" } else { "mine" }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    scope: Option<String>,
    uid: Option<String>,
    details: Option<bool>,
}
#[derive(Default)]
struct Pocket {
    free: i64,
    held: i64,
    principal: i64,
    interest: i64,
    explained: i64,
    locks: i64,
}
type Balances = BTreeMap<(String, String), Pocket>;

#[derive(Clone, Copy)]
struct Quote {
    price: i64,
    at: i64,
}
impl Quote {
    fn read(data: Option<(i64, i64)>) -> Option<Self> {
        data.filter(|(p, _)| *p > 0)
            .map(|(price, at)| Self { price, at })
    }
    fn usable(self, now: i64) -> bool {
        (0..=90_000).contains(&now.saturating_sub(self.at))
    }
}
fn value(n: i128, p: Option<i64>) -> Option<i128> {
    if n == 0 {
        return Some(0);
    }
    // Keep entire atomic balances even if the sum exceeds i64::MAX.
    p.map(|price| n * i128::from(price) / i128::from(SCALE))
}
fn add(sum: &mut Option<i128>, term: Option<i128>) {
    *sum = sum.zip(term).and_then(|(x, y)| x.checked_add(y))
}
pub async fn overview(State(a): State<App>, h: HeaderMap, Query(q): Query<Overview>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let (actor, owner, scope) =
        authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    let details = q.details.unwrap_or(true);
    let at = now_ms();
    let mut pockets = Balances::new();
    for r in sqlx::query("SELECT wallet,asset,free,held FROM wallets WHERE uid=? AND (free<>0 OR held<>0) ORDER BY wallet,asset")
        .bind(&owner).fetch_all(&mut *c).await?{
        pockets.insert((r.get("wallet"),r.get("asset")),Pocket{free:r.get("free"),held:r.get("held"),..Pocket::default()});
    }
    for (wallet, asset, principal, interest) in
        margin::portfolio_debts(&mut c, &owner, at / 1000).await?
    {
        let pocket = pockets.entry((wallet, asset)).or_default();
        pocket.principal = principal;
        pocket.interest = interest;
    }
    let through: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=?")
        .bind(&owner)
        .fetch_one(&mut *c)
        .await?;
    if details {
        holds::summaries(&mut c, &owner, &mut pockets).await?;
    }
    let mut spot = BTreeMap::new();
    let mut perp = BTreeMap::new();
    for symbol in BASES {
        spot.insert(
            symbol,
            Quote::read(trade::references::spot(&mut c, symbol).await?),
        );
        perp.insert(
            symbol,
            Quote::read(trade::stored_mark(&mut c, symbol).await?),
        );
    }
    let mut pnl = BTreeMap::<String, (i64, i128)>::new();
    {
        let mut lots=sqlx::query("SELECT buyer,symbol,quantity,entry,long_margin,short_margin FROM contracts WHERE state='open' AND buyer=?1
            UNION ALL SELECT buyer,symbol,quantity,entry,long_margin,short_margin FROM contracts WHERE state='open' AND seller=?1 AND buyer<>?1")
            .bind(&owner).fetch(&mut *c);
        while let Some(r) = lots.try_next().await? {
            let sym = r.get::<&str, _>("symbol");
            let row = pnl.entry(sym.to_owned()).or_default();
            row.0 += 1;
            if let Some(Some(m)) = perp.get(sym) {
                row.1 += i128::from(position_pages::owned_pnl(&r, &owner, m.price));
            }
        }
    }
    c.commit().await?;
    let checked = now_ms();
    let mut quotes = Vec::new();
    let mut valid_until = None::<i64>;
    let mut price = |symbol: &str, venue: &str, raw: Option<Quote>| {
        let fresh = raw.is_some_and(|p| p.usable(checked));
        quotes.push(json!({"symbol":symbol,"venue":venue,"price":raw.map(|q|fmt(q.price)),"observedMs":raw.map(|q|q.at),"fresh":fresh}));
        if let Some(m) = raw.filter(|_| fresh) {
            valid_until = Some(
                valid_until
                    .unwrap_or(i64::MAX)
                    .min(m.at.saturating_add(90_000)),
            );
            Some(m.price)
        } else {
            None
        }
    };
    let mut positions = Vec::new();
    let mut unrealized = Some(0i128);
    for (sym, (n, profit)) in &pnl {
        let mark = price(sym, "perp", perp.get(sym.as_str()).copied().flatten());
        let result = mark.map(|_| *profit);
        add(&mut unrealized, result);
        positions.push(json!({"symbol":sym,"open":n,"unrealized":result.map(fmt_wide)}));
    }
    if !pnl.is_empty() {
        pockets
            .entry(("futures".into(), "USDT".into()))
            .or_default();
    }
    let mut rates = BTreeMap::new();
    let mut items = Vec::new();
    let (mut total, mut debt, mut ok) = (Some(0i128), Some(0i128), true);
    for ((wallet, asset), b) in pockets {
        let internal = asset == "XLAN";
        let rate = if internal {
            None
        } else if asset == "USDT" {
            Some(SCALE)
        } else {
            *rates.entry(asset.clone()).or_insert_with(|| {
                price(&asset, "spot", spot.get(asset.as_str()).copied().flatten())
            })
        };
        let gross = value(i128::from(b.free) + i128::from(b.held), rate);
        let owed = value(i128::from(b.principal) + i128::from(b.interest), rate);
        let profit = if wallet == "futures" && asset == "USDT" {
            unrealized
        } else {
            Some(0)
        };
        let net = gross.zip(owed).zip(profit).map(|((x, y), p)| x - y + p);
        if !internal {
            add(&mut total, gross);
            add(&mut debt, owed);
        }
        if details && b.held != b.explained {
            ok = false;
        }
        items.push(json!({"wallet":wallet,"asset":asset,"free":fmt(b.free),"held":fmt(b.held),"principal":fmt(b.principal),
            "interest":fmt(b.interest),"unrealized":profit.map(fmt_wide),"gross":gross.map(fmt_wide),"debt":owed.map(fmt_wide),
            "net":net.map(fmt_wide),"excluded":internal,"explained":details.then(||fmt(b.explained)),"locks":details.then_some(b.locks)}));
    }
    let net = total.zip(debt).zip(unrealized).map(|((x, d), p)| x - d + p);
    Ok(Json(
        json!({"actor":actor,"owner":owner,"scope":scope,"details":details,"items":items,"positions":positions,"quotes":quotes,
        "through":through.to_string(),"asOfMs":at,"serverMs":checked,"validUntilMs":valid_until,"reconciled":details.then_some(ok),
        "total":{"gross":total.map(fmt_wide),"debt":debt.map(fmt_wide),"unrealized":unrealized.map(fmt_wide),"net":net.map(fmt_wide)}}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_debt_and_unpriced_assets() {
        assert_eq!(value(0, None), Some(0));
        assert_eq!(value(10, None), None);
        let mut n = Some(900i128);
        add(&mut n, None);
        add(&mut n, Some(1));
        assert_eq!(n, None);
        let balance = i128::from(i64::MAX) * 2;
        assert_eq!(value(balance, Some(SCALE)), Some(balance));
        assert_eq!(value(3, Some(50000001)), Some(1));
    }
    #[test]
    fn rejects_expired_and_future_prices() {
        let q = Quote {
            price: SCALE,
            at: 12345,
        };
        assert!(!q.usable(12344));
        assert!(q.usable(12345));
        assert!(q.usable(102345));
        assert!(!q.usable(102346));
    }
}
