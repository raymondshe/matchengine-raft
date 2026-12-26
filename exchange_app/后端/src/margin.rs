use crate::{core::*, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod calls;
pub mod days;
pub mod exit;
pub mod interest;
mod levels;
pub mod limits;
pub mod topup;
pub mod transfers;
pub mod wallet_repay;
const APR_PERCENT: i128 = 6;

const YEAR: i128 = 365 * 86400 * 100;
#[derive(Clone, Copy)]
pub struct Market {
    pub symbol: &'static str,
    pub wallet: &'static str,
}
pub const MARKETS: [Market; 4] = [
    Market {
        symbol: "ETH",
        wallet: "margin:ETH",
    },
    Market {
        symbol: "BTC",
        wallet: "margin:BTC",
    },
    Market {
        symbol: "BNB",
        wallet: "margin:BNB",
    },
    Market {
        symbol: "SOL",
        wallet: "margin:SOL",
    },
];
impl Market {
    pub fn get(symbol: &str) -> Result<Self> {
        MARKETS
            .iter()
            .copied()
            .find(|m| m.symbol == symbol)
            .ok_or_else(|| bad("不支持的逐仓交易对"))
    }
    pub fn wallet(wallet: &str) -> Option<Self> {
        MARKETS.iter().copied().find(|m| m.wallet == wallet)
    }
    pub fn spot_wallet(symbol: &str, requested: &str) -> Result<&'static str> {
        if requested == "spot" {
            return Ok("spot");
        }
        let market = Self::get(symbol)?;
        ensure(
            requested == "margin" || requested == market.wallet,
            "交易账户与逐仓交易对不符",
        )?;
        Ok(market.wallet)
    }
    pub fn coins(self) -> [&'static str; 2] {
        ["USDT", self.symbol]
    }
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('loans')")
        .fetch_all(&mut *c)
        .await?;
    let legacy = !columns.is_empty() && !columns.iter().any(|v| v == "asset");
    if legacy {
        // Keep references in existing receipt views attached to the final table names
        // while rebuilding the original quote-only schema in this migration transaction.
        sqlx::raw_sql(
            "CREATE TEMP TABLE margin_legacy_loans AS
            SELECT uid,symbol,principal,interest,updated,carry FROM loans;
            DROP TABLE loans;",
        )
        .execute(&mut *c)
        .await?;
    }
    let previous = !legacy
        && sqlx::query_scalar::<_, String>(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name='loans'",
        )
        .fetch_optional(&mut *c)
        .await?
        .is_some_and(|sql| sql.contains("asset IN ('ETH','USDT')"));
    if previous {
        sqlx::raw_sql("CREATE TEMP TABLE margin_previous_balances AS SELECT uid,symbol,asset,principal,interest,updated,carry FROM loans;
            DROP TABLE loans;").execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../margin_calls.sql"))
        .execute(&mut *c)
        .await?;
    sqlx::raw_sql(include_str!("../margin_topups.sql"))
        .execute(&mut *c)
        .await?;
    sqlx::raw_sql(include_str!("../margin_loans.sql"))
        .execute(&mut *c)
        .await?;
    if previous {
        sqlx::raw_sql(
            "INSERT INTO loans(uid,symbol,asset,principal,interest,updated,carry)
            SELECT uid,symbol,asset,principal,interest,updated,carry FROM margin_previous_balances;
            DROP TABLE margin_previous_balances;",
        )
        .execute(&mut *c)
        .await?;
    }
    if legacy {
        sqlx::raw_sql("INSERT INTO loans(uid,symbol,asset,principal,interest,updated,carry)
                       SELECT uid,symbol,'USDT',principal,interest,updated,carry FROM margin_legacy_loans;
                       INSERT INTO margin_loan_events(reference,uid,symbol,asset,action,source,amount,principal_part,interest_part,principal_after,interest_after,open_principal,created)
                       SELECT lower(hex(randomblob(16))),uid,symbol,'USDT','opening','migration',principal+interest,principal,interest,principal,interest,principal,updated
                       FROM margin_legacy_loans WHERE principal>0 OR interest>0;
                       DROP TABLE margin_legacy_loans;").execute(&mut *c).await?;
    }
    let cols: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('orders')")
        .fetch_all(&mut *c)
        .await?;
    for (name, spec) in [
        ("margin_effect", "TEXT NOT NULL DEFAULT 'NO_SIDE_EFFECT'"),
        ("repay_on_cancel", "INTEGER NOT NULL DEFAULT 1"),
        (
            "borrow_reserve",
            "INTEGER NOT NULL DEFAULT 0 CHECK(borrow_reserve>=0 AND borrow_reserve<=reserve)",
        ),
    ] {
        if !cols.iter().any(|v| v == name) {
            sqlx::query(&format!("ALTER TABLE orders ADD COLUMN {name} {spec}"))
                .execute(&mut *c)
                .await?;
        }
    }
    sqlx::raw_sql(include_str!("../margin_interest_days.sql"))
        .execute(&mut *c)
        .await?;
    limits::install(c).await
}

#[derive(Default, Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Loan {
    principal: i64,
    interest: i64,
    updated: i64,
    carry: i64,
}
impl Loan {
    fn accrue(mut self, at: i64) -> Result<Self> {
        let elapsed = at.saturating_sub(self.updated).max(0);
        let n = (i128::from(self.principal) * APR_PERCENT)
            .checked_mul(i128::from(elapsed))
            .and_then(|interest| interest.checked_add(i128::from(self.carry)))
            .ok_or_else(|| bad("利息超过范围"))?;
        self.interest =
            i64::try_from(i128::from(self.interest) + n / YEAR).map_err(|_| bad("利息超过范围"))?;
        self.principal
            .checked_add(self.interest)
            .ok_or_else(|| bad("负债超过范围"))?;
        self.carry = (n % YEAR) as i64;
        self.updated = self.updated.max(at);
        Ok(self)
    }
    fn owed(&self) -> i64 {
        self.principal + self.interest
    }
    async fn read(c: &mut SqliteConnection, uid: &str, market: Market, coin: &str) -> Result<Self> {
        Self::read_at(c, uid, market, coin, now()).await
    }
    async fn read_at(
        c: &mut SqliteConnection,
        uid: &str,
        market: Market,
        coin: &str,
        at: i64,
    ) -> Result<Self> {
        let row: Option<(i64,i64,i64,i64)> = sqlx::query_as("SELECT principal,interest,updated,carry FROM loans WHERE uid=? AND symbol=? AND asset=?")
            .bind(uid).bind(market.symbol).bind(coin).fetch_optional(c).await?;
        let (principal, interest, updated, carry) = row.unwrap_or_default();
        Self {
            principal,
            interest,
            updated,
            carry,
        }
        .accrue(at)
    }
    async fn save(
        &self,
        c: &mut SqliteConnection,
        uid: &str,
        market: Market,
        coin: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO loans(uid,symbol,asset,principal,interest,updated,carry) VALUES(?,?,?,?,?,?,?) ON CONFLICT(uid,symbol,asset) DO UPDATE SET principal=excluded.principal,interest=excluded.interest,updated=excluded.updated,carry=excluded.carry")
            .bind(uid).bind(market.symbol).bind(coin).bind(self.principal).bind(self.interest).bind(self.updated)
            .bind(if self.owed()==0 {0} else {self.carry}).execute(c).await?;
        Ok(())
    }
}
/// Value the same outstanding loans as the trading and repayment screens,
/// with one accrual timestamp for all pairs and no mutation on reads.
pub(crate) async fn portfolio_debts(
    c: &mut SqliteConnection,
    uid: &str,
    at: i64,
) -> Result<Vec<(String, String, i64, i64)>> {
    let rows = sqlx::query("SELECT symbol,asset,principal,interest,updated,carry FROM loans WHERE uid=? AND (principal>0 OR interest>0)")
        .bind(uid).fetch_all(c).await?;
    let mut debts = Vec::with_capacity(rows.len());
    for r in rows {
        let market = Market::get(r.get("symbol"))?;
        let asset = r.get::<String, _>("asset");
        ensure(market.coins().contains(&asset.as_str()), "逐仓负债币种无效")?;
        let loan = Loan {
            principal: r.get("principal"),
            interest: r.get("interest"),
            updated: r.get("updated"),
            carry: r.get("carry"),
        }
        .accrue(at)?;
        debts.push((
            market.wallet.to_owned(),
            asset,
            loan.principal,
            loan.interest,
        ));
    }
    Ok(debts)
}
struct Holding {
    free: i64,
    held: i64,
    loan: Loan,
}
pub struct Portfolio {
    coins: [Holding; 2],
}
// Both online checks and the paged reader for liquidation use the same account snapshot.
const HOLDINGS: &str = "a.uid,w.free,w.held,l.principal,l.interest,l.updated,l.carry,b.free,b.held,e.principal,e.interest,e.updated,e.carry";
const JOINS: &str = " a LEFT JOIN wallets w ON w.uid=a.uid AND w.wallet=a.wallet AND w.asset='USDT'
     LEFT JOIN loans l ON l.uid=a.uid AND l.symbol=a.symbol AND l.asset='USDT'
     LEFT JOIN wallets b ON b.uid=a.uid AND b.wallet=a.wallet AND b.asset=a.symbol
     LEFT JOIN loans e ON e.uid=a.uid AND e.symbol=a.symbol AND e.asset=a.symbol";
impl Portfolio {
    fn from_row(r: &SqliteRow, at: i64) -> Result<Self> {
        let holding = |offset| -> Result<Holding> {
            let n = |i: usize| r.get::<Option<i64>, _>(offset + i).unwrap_or(0);
            Ok(Holding {
                free: n(0),
                held: n(1),
                loan: Loan {
                    principal: n(2),
                    interest: n(3),
                    updated: n(4),
                    carry: n(5),
                }
                .accrue(at)?,
            })
        };
        Ok(Self {
            coins: [holding(1usize)?, holding(7usize)?],
        })
    }
    async fn read(c: &mut SqliteConnection, uid: &str, market: Market) -> Result<Self> {
        Self::read_at(c, uid, market, now()).await
    }
    async fn read_at(c: &mut SqliteConnection, uid: &str, market: Market, at: i64) -> Result<Self> {
        let r = sqlx::query(&format!(
            "SELECT {HOLDINGS} FROM (SELECT ? AS uid,? AS symbol,? AS wallet){JOINS}"
        ))
        .bind(uid)
        .bind(market.symbol)
        .bind(market.wallet)
        .fetch_one(c)
        .await?;
        Self::from_row(&r, at)
    }
    fn values(&self, mark: i64) -> (i128, i128) {
        let [q, b] = &self.coins;
        let total = |h: &Holding| i128::from(h.free) + i128::from(h.held);
        (
            total(q) * i128::from(SCALE) + total(b) * i128::from(mark),
            i128::from(q.loan.owed()) * i128::from(SCALE)
                + i128::from(b.loan.owed()) * i128::from(mark),
        )
    }
    fn within(&self, mark: i64, pct: i64) -> bool {
        let (assets, debt) = self.values(mark);
        let pct = i128::from(pct);
        let whole = (debt / 100) * pct;
        let fraction = (debt % 100) * pct;
        debt == 0
            || if pct == 110 {
                assets > whole + fraction / 100
            } else {
                assets >= whole + (fraction + 99) / 100
            }
    }
}
enum DebtEvidence {
    TopUp,
    MarginCall,
    Limit,
}
async fn record_debts(
    c: &mut SqliteConnection,
    source: DebtEvidence,
    uid: &str,
    market: Market,
    event: i64,
    evaluated: i64,
) -> Result<()> {
    let table = match source {
        DebtEvidence::Limit => "margin_limit_debts",
        DebtEvidence::TopUp => "margin_topup_debt_checks",
        DebtEvidence::MarginCall => "margin_call_debt_checks",
    };
    sqlx::query(&format!("INSERT INTO {table}(event,asset,through_event,loan_event,evaluated,updated,principal,interest,carry)
       SELECT ?1,coin,high,(SELECT max(e.seq) FROM margin_loan_events e WHERE e.uid=?3 AND e.symbol=?4 AND e.asset=coin AND e.seq>0 AND e.seq<=high),
          ?2,COALESCE(l.updated,0),COALESCE(l.principal,0),COALESCE(l.interest,0),COALESCE(l.carry,0)
       FROM (SELECT 'USDT' coin UNION ALL SELECT ?4) coins CROSS JOIN (SELECT COALESCE(MAX(seq),0) high FROM margin_loan_events)
       LEFT JOIN loans l ON l.uid=?3 AND l.symbol=?4 AND l.asset=coin")).bind(event).bind(evaluated).bind(uid).bind(market.symbol).execute(c).await?;
    Ok(())
}
pub async fn owed(c: &mut SqliteConnection, uid: &str, market: Market, coin: &str) -> Result<i64> {
    Ok(Loan::read(c, uid, market, coin).await?.owed())
}
pub async fn at_risk(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
) -> Result<bool> {
    Ok(!Portfolio::read(c, uid, market).await?.within(mark, 110))
}
pub async fn healthy(
    c: &mut SqliteConnection,
    uid: &str,
    s: &str,
    mark: i64,
    pct: i64,
) -> Result<()> {
    let market = Market::get(s)?;
    ensure(
        Portfolio::read(c, uid, market).await?.within(mark, pct),
        "保证金不足或账户进入清算状态",
    )
}
pub async fn accounts(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    accounts_for(c, uid, &MARKETS.map(|m| m.symbol)).await
}
async fn accounts_for(c: &mut SqliteConnection, uid: &str, symbols: &[&str]) -> Result<Value> {
    let cooling = crate::cooling::paused(c, uid, "margin").await?;
    let sql=format!("SELECT {HOLDINGS},a.symbol,m.price,m.observed_ms,settings.revision call_revision,settings.threshold call_threshold,settings.hours call_hours,settings.changed_ms call_changed,qpool.free AS quote_pool,bpool.free AS base_pool,pol.enabled AS topup_enabled,pol.revision AS topup_revision,lim.factor limit_factor,lim.revision limit_revision
        FROM (SELECT ?1 AS uid,j.value AS symbol,'margin:'||j.value AS wallet FROM json_each(?2) j){JOINS}
        LEFT JOIN margin_limits lim ON lim.seq=(SELECT s.seq FROM margin_limits s WHERE s.uid=a.uid AND s.symbol=a.symbol ORDER BY s.revision DESC LIMIT 1)
        LEFT JOIN margin_call_rules settings ON settings.seq=(SELECT s.seq FROM margin_call_rules s WHERE s.uid=a.uid AND s.symbol=a.symbol ORDER BY s.revision DESC LIMIT 1)
        LEFT JOIN margin_topup_policies pol ON pol.seq=(SELECT t.seq FROM margin_topup_policies t WHERE t.uid=a.uid AND t.symbol=a.symbol ORDER BY t.revision DESC LIMIT 1)
        LEFT JOIN spot_reference_samples m ON m.symbol=a.symbol AND m.observed_ms=(SELECT MAX(s.observed_ms) FROM spot_reference_samples s WHERE s.symbol=a.symbol)
        LEFT JOIN wallets qpool ON qpool.uid=?3 AND qpool.wallet='lending' AND qpool.asset='USDT'
        LEFT JOIN wallets bpool ON bpool.uid=?3 AND bpool.wallet='lending' AND bpool.asset=a.symbol");
    let rows = sqlx::query(&sql)
        .bind(uid)
        .bind(json!(symbols).to_string())
        .bind(POOL)
        .fetch_all(c)
        .await?;
    let at = now();
    let mut result = serde_json::Map::new();
    for r in rows {
        let market = Market::get(r.get("symbol"))?;
        let p = Portfolio::from_row(&r, at)?;
        let mark = r.get::<Option<i64>, _>("price").unwrap_or(0);
        let observed = r.get::<Option<i64>, _>("observed_ms").unwrap_or(0);
        let pools = [
            r.get::<Option<i64>, _>("quote_pool").unwrap_or(0),
            r.get::<Option<i64>, _>("base_pool").unwrap_or(0),
        ];
        let mut snapshot = account(&p, market, mark, observed, pools);
        let limit = limits::snapshot(&r, &p, mark, snapshot["fresh"] == true, pools, cooling);
        let index = (r.get::<Option<i64>, _>("limit_factor").unwrap_or(6) - 2) as usize;
        for (coin, key) in market.coins().into_iter().zip(["quote", "base"]) {
            snapshot["assets"][coin]["maxBorrow"] = limit["options"][index][key].clone();
        }
        snapshot["leverageLimit"] = limit;
        let threshold = r
            .get::<Option<i64>, _>("call_threshold")
            .unwrap_or(levels::CALL);
        snapshot["callSettings"] = calls::settings_json(
            r.get::<Option<i64>, _>("call_revision").unwrap_or(0),
            threshold,
            r.get::<Option<i64>, _>("call_hours").unwrap_or(24),
            r.get("call_changed"),
        );
        snapshot["noticeBoundary"] = p.boundary(threshold);
        snapshot["autoTopUp"] = topup::policy_json(
            r.get::<Option<i64>, _>("topup_revision").unwrap_or(0),
            r.get::<Option<bool>, _>("topup_enabled").unwrap_or(false),
        );
        result.insert(market.symbol.into(), snapshot);
    }
    Ok(Value::Object(result))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskQuery {
    symbol: String,
}
pub async fn risk(
    State(app): State<App>,
    h: HeaderMap,
    Query(query): Query<RiskQuery>,
) -> Result<Json<Value>> {
    let mut tx = app.trade_reads.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let market = Market::get(&query.symbol)?;
    let mut accounts = accounts_for(&mut tx, &u.id, &[market.symbol]).await?;
    let account = accounts[market.symbol].take();
    Ok(Json(
        json!({"owner":u.id,"symbol":market.symbol,"account":account}),
    ))
}
fn account(p: &Portfolio, market: Market, mark: i64, at: i64, pools: [i64; 2]) -> Value {
    let fresh = mark > 0 && trade::fresh_mark(at);
    let (assets, debt) = p.values(mark);
    let has_debt = p.coins.iter().any(|v| v.loan.owed() > 0);
    let mut coins = serde_json::Map::new();
    for (i, coin) in market.coins().iter().enumerate() {
        let h = &p.coins[i];
        let pool = pools[i];
        coins.insert(
            (*coin).into(),
            json!({"free":fmt(h.free),"held":fmt(h.held),"principal":fmt(h.loan.principal),
            "interest":fmt(h.loan.interest),"owed":fmt(h.loan.owed()),"pool":fmt(pool),
            "maxRepay":fmt(h.free.min(h.loan.owed()))}),
        );
    }
    let value = |n: i128| (mark > 0).then(|| fmt_wide(n / i128::from(SCALE)));
    json!({"symbol":market.symbol,"wallet":market.wallet,"assets":coins,"markPrice":(mark>0).then(||fmt(mark)),"markTime":at,"fresh":fresh,
        "value":value(assets),"debtValue":value(debt),"equity":value(assets-debt),
        "ratio":if mark>0 {levels::ratio(assets,debt)}else{None},"risk":p.levels(mark,fresh),
        "status":if !has_debt{"clear"}else if !fresh{"stale"}else if !p.within(mark,110){"liquidating"}else if !p.within(mark,150){"warning"}else{"healthy"}})
}

pub(crate) async fn order_funds(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    mark: i64,
) -> Result<(i64, i64)> {
    let portfolio = Portfolio::read(c, uid, market).await?;
    let (assets, debt) = portfolio.values(mark);
    let quote = coin == "USDT";
    let holding = &portfolio.coins[if quote { 0 } else { 1 }];
    if crate::cooling::paused(c, uid, "margin").await? {
        return Ok((holding.free, 0));
    }
    let pool = balance(c, POOL, "lending", coin).await?.0;
    Ok((
        holding.free,
        limits::capacity(
            assets,
            debt,
            if quote { SCALE } else { mark },
            holding,
            pool,
            limits::factor(c, uid, market).await?,
        ),
    ))
}
pub async fn candidates(
    c: &mut SqliteConnection,
    market: Market,
    after: &str,
    mark: i64,
) -> Result<(Vec<String>, Option<String>)> {
    let source = "(SELECT DISTINCT uid,?1 AS symbol,?2 AS wallet FROM loans WHERE symbol=?1 AND (principal>0 OR interest>0) AND uid>?3 ORDER BY uid LIMIT 256)";
    let rows = sqlx::query(&format!(
        "SELECT {HOLDINGS},CASE WHEN u.frozen=0 AND u.banned=0 THEN pol.enabled END AS auto_topup,previous.shortfall_open,settings.threshold call_threshold,settings.hours call_hours,cycle.seq AS call_cycle,
        notice.event last_kind,notice.created_ms last_call_ms,
        CASE WHEN previous.shortfall_open=1 THEN (SELECT free FROM wallets WHERE uid=a.uid AND wallet='spot' AND asset='USDT') END AS spot_quote,
        CASE WHEN previous.shortfall_open=1 THEN (SELECT free FROM wallets WHERE uid=a.uid AND wallet='spot' AND asset=a.symbol) END AS spot_base
        FROM {source}{JOINS} JOIN users u ON u.id=a.uid
        LEFT JOIN margin_call_rules settings ON settings.seq=(SELECT s.seq FROM margin_call_rules s WHERE s.uid=a.uid AND s.symbol=a.symbol ORDER BY s.revision DESC LIMIT 1)
        LEFT JOIN margin_topup_policies pol ON pol.seq=(SELECT t.seq FROM margin_topup_policies t WHERE t.uid=a.uid AND t.symbol=a.symbol ORDER BY t.revision DESC LIMIT 1)
        LEFT JOIN margin_call_cycles cycle ON cycle.uid=a.uid AND cycle.symbol=a.symbol AND cycle.closed_ms IS NULL
        LEFT JOIN margin_call_notices notice ON notice.seq=(SELECT n.seq FROM margin_call_notices n WHERE n.cycle=cycle.seq ORDER BY n.seq DESC LIMIT 1)
        LEFT JOIN margin_topups previous ON previous.seq=(SELECT t.seq FROM margin_topups t WHERE t.policy=pol.seq ORDER BY t.seq DESC LIMIT 1)
        ORDER BY a.uid"
    ))
    .bind(market.symbol)
    .bind(market.wallet)
    .bind(after)
    .fetch_all(c)
    .await?;
    let next = (rows.len() == 256).then(|| rows.last().unwrap().get::<String, _>(0));
    let mut risk = Vec::new();
    let at = now();
    for row in &rows {
        let p = Portfolio::from_row(row, at)?;
        let waiting = row
            .get::<Option<bool>, _>("shortfall_open")
            .unwrap_or(false);
        let at_call = p.at_or_below(mark, levels::CALL);
        let recheck = if at_call {
            !waiting
                || topup::can_fund(
                    &p,
                    mark,
                    [
                        row.get::<Option<i64>, _>("spot_quote").unwrap_or(0),
                        row.get::<Option<i64>, _>("spot_base").unwrap_or(0),
                    ],
                )
        } else {
            waiting
        };
        if calls::work_due(&p, mark, row, now_ms())
            || !p.within(mark, levels::LIQUIDATION)
            || (row.get::<Option<bool>, _>("auto_topup") == Some(true) && recheck)
        {
            risk.push(row.get(0));
        }
    }
    Ok((risk, next))
}
#[derive(Clone, Copy)]
pub struct Cause<'a> {
    pub source: &'a str,
    pub order: Option<&'a str>,
}
impl Cause<'_> {
    const MANUAL: Self = Self {
        source: "manual",
        order: None,
    };
}
async fn log(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    action: &str,
    cause: Cause<'_>,
    reference: &str,
    principal: i64,
    interest: i64,
    loan: &Loan,
) -> Result<i64> {
    let event=sqlx::query("INSERT INTO margin_loan_events(reference,uid,symbol,asset,action,source,order_id,amount,principal_part,interest_part,principal_after,interest_after,open_principal,created) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(reference).bind(uid).bind(market.symbol).bind(coin).bind(action).bind(cause.source).bind(cause.order)
        .bind(principal+interest).bind(principal).bind(interest).bind(loan.principal).bind(loan.interest)
        .bind(if action=="borrow"{principal}else{0}).bind(if cause.source=="wallet_repay"{loan.updated}else{now()}).execute(c).await?;
    Ok(event.last_insert_rowid())
}
pub async fn borrow(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    q: i64,
    mark: i64,
    cause: Cause<'_>,
) -> Result<String> {
    crate::cooling::allow(c, uid, "margin").await?;
    ensure(market.coins().contains(&coin), "借款币种与逐仓交易对不符")?;
    crate::native_deposits::asset_available(c, market.symbol).await?;
    ensure(q > 0 && q <= MAX_FIXED, "单笔借款超出范围")?;
    let at = now_ms();
    let mut loan = Loan::read_at(c, uid, market, coin, at / 1000).await?;
    loan.owed()
        .checked_add(q)
        .ok_or_else(|| bad("负债超过范围"))?;
    loan.principal += q;
    let r = id();
    change(c, POOL, "lending", coin, (-q, 0), &r, "借贷池借出").await?;
    limits::authorize(c, uid, market, coin, q, &r, Some(mark), at).await?;
    change(c, uid, market.wallet, coin, (q, 0), &r, "逐仓借款").await?;
    loan.save(c, uid, market, coin).await?;
    healthy(c, uid, market.symbol, mark, 150).await?;
    log(c, uid, market, coin, "borrow", cause, &r, q, 0, &loan).await?;
    Ok(r)
}
// Manual and execution repayments consume oldest principal first. A reserve release can only
// retire principal still outstanding from that particular order, even after later reborrowing.
pub async fn repay(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    limit: i64,
    cause: Cause<'_>,
    only_order: bool,
) -> Result<(i64, Option<String>)> {
    if limit <= 0 {
        return Ok((0, None));
    }
    let lot = if only_order {
        let linked:Option<(i64,i64)>=sqlx::query_as("SELECT seq,open_principal FROM margin_loan_events WHERE order_id=?1 AND uid=?2 AND asset=?3 AND symbol=?4 AND open_principal>0
            UNION ALL SELECT e.seq,e.open_principal FROM spot_margin_legs g JOIN spot_margin_plans p ON p.plan=g.plan JOIN margin_loan_events e ON e.reference=p.loan
            WHERE g.order_id=?1 AND e.uid=?2 AND e.asset=?3 AND e.symbol=?4 AND e.open_principal>0 LIMIT 1")
            .bind(cause.order).bind(uid).bind(coin).bind(market.symbol).fetch_optional(&mut *c).await?;
        let Some(lot) = linked else {
            return Ok((0, None));
        };
        Some(lot)
    } else {
        None
    };
    pay(c, uid, market, coin, limit, cause, lot).await
}
pub async fn repay_condition(
    c: &mut SqliteConnection,
    uid: &str,
    coin: &str,
    limit: i64,
    cause: Cause<'_>,
    plan: &str,
) -> Result<(i64, Option<String>)> {
    if limit <= 0 {
        return Ok((0, None));
    }
    let lot:Option<(i64,i64,String)>=sqlx::query_as("SELECT e.seq,e.open_principal,e.symbol FROM spot_margin_plans p JOIN margin_loan_events e ON e.reference=p.loan WHERE p.plan=? AND e.uid=? AND e.asset=? AND e.open_principal>0")
        .bind(plan).bind(uid).bind(coin).fetch_optional(&mut *c).await?;
    let Some((seq, open, symbol)) = lot else {
        return Ok((0, None));
    };
    let market = Market::get(&symbol)?;
    let lot = (seq, open);
    let standalone = cause.order.is_none();
    let result = pay(c, uid, market, coin, limit, cause, Some(lot)).await?;
    if standalone && let Some(receipt) = result.1.as_ref() {
        sqlx::query("INSERT INTO spot_margin_events(event,plan) SELECT seq,? FROM margin_loan_events WHERE reference=?").bind(plan).bind(receipt).execute(c).await?;
    }
    Ok(result)
}
async fn pay(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    limit: i64,
    cause: Cause<'_>,
    lot: Option<(i64, i64)>,
) -> Result<(i64, Option<String>)> {
    let loan = Loan::read(c, uid, market, coin).await?;
    apply_payment(c, uid, market, coin, limit, cause, lot, loan).await
}
// Batch repayments accrue every selected loan at the same instant, inside the writer transaction.
async fn apply_payment(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    coin: &str,
    limit: i64,
    cause: Cause<'_>,
    lot: Option<(i64, i64)>,
    mut loan: Loan,
) -> Result<(i64, Option<String>)> {
    let amount = limit.min(lot.map_or(loan.owed(), |(_, principal)| principal + loan.interest));
    if amount == 0 {
        return Ok((0, None));
    }
    let fee = amount.min(loan.interest);
    let principal = amount - fee;
    let r = id();
    change(c, uid, market.wallet, coin, (-amount, 0), &r, "逐仓还款").await?;
    change(c, POOL, "lending", coin, (amount, 0), &r, "收回本息").await?;
    loan.principal -= principal;
    loan.interest -= fee;
    loan.save(c, uid, market, coin).await?;
    if loan.owed() == 0 {
        calls::close_repaid(c, uid, market).await?;
        sqlx::query("UPDATE margin_topups SET shortfall_open=0 WHERE uid=?1 AND symbol=?2 AND shortfall_open=1
          AND NOT EXISTS(SELECT 1 FROM loans WHERE uid=?1 AND symbol=?2 AND (principal>0 OR interest>0))").bind(uid).bind(market.symbol).execute(&mut *c).await?;
    }
    let event = log(
        c, uid, market, coin, "repay", cause, &r, principal, fee, &loan,
    )
    .await?;
    let mut left = principal;
    while left > 0 {
        let (seq, open): (i64, i64) = if let Some(scoped) = lot {
            scoped
        } else {
            sqlx::query_as("SELECT seq,open_principal FROM margin_loan_events WHERE uid=? AND symbol=? AND asset=? AND open_principal>0 ORDER BY seq LIMIT 1")
                .bind(uid).bind(market.symbol).bind(coin).fetch_one(&mut *c).await?
        };
        let paid = left.min(open);
        sqlx::query("UPDATE margin_loan_events SET open_principal=open_principal-? WHERE seq=?")
            .bind(paid)
            .bind(seq)
            .execute(&mut *c)
            .await?;
        sqlx::query("INSERT INTO spot_margin_allocations(plan,event,principal)
            SELECT g.plan,?,? FROM margin_loan_events origin JOIN spot_margin_plans g ON g.loan=origin.reference WHERE origin.seq=?")
            .bind(event).bind(paid).bind(seq).execute(&mut *c).await?;
        left -= paid;
    }
    Ok((amount, Some(r)))
}
pub async fn command(
    _: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    k: &str,
) -> Result<Value> {
    u.active()?;
    let coin = if v.get("asset").is_some() {
        asset(v)?
    } else {
        "USDT"
    };
    if k == "fund_pool" {
        u.admin()?;
        crate::native_deposits::asset_available(c, coin).await?;
        let q = number(v, "quantity")?;
        let r = id();
        change(c, &u.id, "funding", coin, (-q, 0), &r, "平台向借贷池注资").await?;
        change(c, POOL, "lending", coin, (q, 0), &r, "借贷池注资").await?;
        audit(c, &u.id, k, POOL, &format!("{} {coin}", fmt(q))).await?;
        return Ok(json!({"id":r,"asset":coin,"amount":fmt(q)}));
    }
    let market = Market::get(base(v)?)?;
    ensure(market.coins().contains(&coin), "借还资产须属于本逐仓交易对")?;
    let all = match v.get("repayAll") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| bad("全额还款选项无效"))?,
    };
    if k == "repay" {
        let q = if all {
            ensure(v.get("quantity").is_none(), "全额还款无需填写数量")?;
            i64::MAX
        } else {
            number(v, "quantity")?
        };
        let (amount, r) = repay(c, &u.id, market, coin, q, Cause::MANUAL, false).await?;
        ensure(amount > 0, "没有可偿还的借款")?;
        return Ok(
            json!({"id":r,"symbol":market.symbol,"wallet":market.wallet,"asset":coin,"amount":fmt(amount)}),
        );
    }
    ensure(!all, "借款类型无效")?;
    let q = number(v, "quantity")?;
    let mark = trade::references::fresh_spot(c, market.symbol).await?.0;
    let r = borrow(c, &u.id, market, coin, q, mark, Cause::MANUAL).await?;
    Ok(json!({"id":r,"symbol":market.symbol,"wallet":market.wallet,"asset":coin,"amount":fmt(q)}))
}
pub async fn transfer(_: &App, c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.active()?;
    let coin = asset(v)?;
    crate::native_deposits::asset_available(c, coin).await?;
    let q = number(v, "quantity")?;
    let f = text(v, "from", 32)?;
    let t = text(v, "to", 32)?;
    let (r, _, _) = post_transfer(c, u, f, t, coin, q).await?;
    Ok(json!({"id":r}))
}
fn transfer_route(f: &str, t: &str, coin: &str) -> Result<()> {
    ensure(wallet(f) && wallet(t) && f != t, "请选择不同的有效账户")?;
    for w in [f, t] {
        ensure(
            w != "futures" || matches!(coin, "USDT" | "BNB"),
            "合约账户支持 USDT 保证金和 BNB 手续费",
        )?;
        if w.starts_with("margin:") {
            ensure(
                Market::wallet(w).is_some_and(|market| market.coins().contains(&coin)),
                "不支持的逐仓账户或资产",
            )?;
        }
    }
    Ok(())
}
async fn post_transfer(
    c: &mut SqliteConnection,
    u: &User,
    f: &str,
    t: &str,
    coin: &str,
    q: i64,
) -> Result<(String, i64, i64)> {
    transfer_route(f, t, coin)?;
    let r = id();
    if let Some(m) = Market::wallet(f) {
        limits::authorize(c, &u.id, m, coin, -q, &r, None, now_ms()).await?;
    }
    let debit = change_recorded(c, &u.id, f, coin, (-q, 0), &r, "账户划出")
        .await?
        .ok_or_else(|| bad("缺少划出流水"))?;
    let credit = change_recorded(c, &u.id, t, coin, (q, 0), &r, "账户划入")
        .await?
        .ok_or_else(|| bad("缺少划入流水"))?;
    if let Some(market) = Market::wallet(f) {
        let p = Portfolio::read(c, &u.id, market).await?;
        if p.coins.iter().any(|h| h.loan.owed() > 0) {
            ensure(
                p.within(
                    trade::references::fresh_spot(c, market.symbol).await?.0,
                    150,
                ),
                "保证金不足或账户进入清算状态",
            )?;
        }
    }
    Ok((r, debit, credit))
}

pub async fn staff_loans(c: &mut SqliteConnection, offset: usize) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT uid,symbol,asset,principal,interest,updated,carry FROM loans ORDER BY updated DESC,uid,asset,symbol LIMIT 100 OFFSET ?")
        .bind(offset as i64).fetch_all(c).await?;
    let at = now();
    rows.iter().map(|r|{
        let updated:i64=r.get("updated");
        let loan=Loan{principal:r.get("principal"),interest:r.get("interest"),updated,carry:r.get("carry")}.accrue(at)?;
        Ok(json!({"uid":r.get::<&str,_>("uid"),"symbol":r.get::<&str,_>("symbol"),"asset":r.get::<&str,_>("asset"),
            "principal":fmt(loan.principal),"interest":fmt(loan.interest),"owed":fmt(loan.owed()),"updated":updated,"as_of":at}))
    }).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    symbol: Option<String>,
    plan: Option<String>,
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let limit = q.limit.unwrap_or(30);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|v| v > 0),
        "分页参数无效",
    )?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => false,
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("借还流水范围无效")),
    };
    let before = q.before.unwrap_or(i64::MAX);
    let market = q.symbol.as_deref().map(Market::get).transpose()?;
    let (owner, rows) = if let Some(plan) = q.plan.as_deref() {
        let (owner,plan_symbol):(String,String)=sqlx::query_as("SELECT p.uid,p.symbol FROM spot_margin_plans g JOIN spot_plans p ON p.id=g.plan WHERE g.plan=? AND (p.uid=? OR ?)")
            .bind(plan).bind(&u.id).bind(platform).fetch_optional(&mut *tx).await?.ok_or_else(||Error(StatusCode::NOT_FOUND,"没有可查询的条件借还回执".into()))?;
        ensure(
            market.is_none_or(|m| m.symbol == plan_symbol),
            "条件单不属于所选逐仓交易对",
        )?;
        if q.before.is_some() {
            let anchor:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_margin_events WHERE plan=?1 AND event=?2 UNION ALL SELECT 1 FROM spot_margin_allocations WHERE plan=?1 AND event=?2)").bind(plan).bind(before).fetch_one(&mut *tx).await?;
            ensure(anchor, "流水翻页位置不属于本组条件")?;
        }
        let rows=sqlx::query("WITH recent AS MATERIALIZED (
            SELECT event FROM (SELECT event FROM spot_margin_events WHERE plan=?1 AND event<?2 ORDER BY event DESC LIMIT ?3)
            UNION SELECT event FROM (SELECT event FROM spot_margin_allocations WHERE plan=?1 AND event<?2 ORDER BY event DESC LIMIT ?3) ORDER BY event DESC LIMIT ?3)
            SELECT e.*,(SELECT batch FROM margin_repay_lines l WHERE l.repayment=e.reference) batch_id,m.plan,f.seq fill_seq,a.principal allocation,f.price fill_price,f.quantity fill_quantity,f.created*1000+COALESCE(f.subsecond_ms,0) fill_ms
            FROM recent r JOIN margin_loan_events e ON e.seq=r.event LEFT JOIN spot_margin_events m ON m.event=e.seq
            LEFT JOIN spot_margin_allocations a ON a.plan=?1 AND a.event=e.seq LEFT JOIN fills f ON f.seq=COALESCE(m.fill_seq,a.fill_seq) ORDER BY r.event DESC")
            .bind(plan).bind(before).bind(limit as i64+1).fetch_all(&mut *tx).await?;
        (owner, rows)
    } else {
        ensure(!platform, "请选择要核对的逐仓条件")?;
        let mut builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT e.*, (SELECT batch FROM margin_repay_lines l WHERE l.repayment=e.reference) batch_id,m.plan,f.seq fill_seq,NULL AS allocation,f.price fill_price,f.quantity fill_quantity,f.created*1000+COALESCE(f.subsecond_ms,0) fill_ms FROM margin_loan_events e LEFT JOIN spot_margin_events m ON m.event=e.seq LEFT JOIN fills f ON f.seq=COALESCE(m.fill_seq,(SELECT a.fill_seq FROM spot_margin_allocations a WHERE a.event=e.seq LIMIT 1)) WHERE e.uid=",
        );
        builder.push_bind(&u.id);
        if let Some(m) = market {
            builder.push(" AND e.symbol=").push_bind(m.symbol);
        }
        builder
            .push(" AND e.seq<")
            .push_bind(before)
            .push(" ORDER BY e.seq DESC LIMIT ")
            .push_bind(limit as i64 + 1);
        if let (Some(anchor), Some(m)) = (q.before, market) {
            let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE seq=? AND uid=? AND symbol=?)").bind(anchor).bind(&u.id).bind(m.symbol).fetch_one(&mut *tx).await?;
            ensure(valid, "翻页位置不属于本逐仓账户")?;
        }
        let rows = builder.build().fetch_all(&mut *tx).await?;
        (u.id, rows)
    };
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items:Vec<_>=rows.iter().take(limit).map(|r|json!({"id":r.get::<&str,_>("reference"),"seq":r.get::<i64,_>("seq").to_string(),
        "symbol":r.get::<&str,_>("symbol"),"asset":r.get::<&str,_>("asset"),"action":r.get::<&str,_>("action"),"source":r.get::<&str,_>("source"),"allocatedPrincipal":r.get::<Option<i64>,_>("allocation").map(fmt),
        "amount":fmt(r.get("amount")),"principal":fmt(r.get("principal_part")),"interest":fmt(r.get("interest_part")),
        "principalAfter":fmt(r.get("principal_after")),"interestAfter":fmt(r.get("interest_after")),"repayment":r.get::<Option<&str>,_>("batch_id"),
        "order":r.get::<Option<String>,_>("order_id"),"plan":r.get::<Option<&str>,_>("plan"),"fill":r.get::<Option<i64>,_>("fill_seq").map(|seq|json!({"seq":seq.to_string(),"price":fmt(r.get("fill_price")),"quantity":fmt(r.get("fill_quantity")),"atMs":r.get::<i64,_>("fill_ms")})),"created":r.get::<i64,_>("created")})).collect();
    Ok(Json(
        json!({"owner":owner,"plan":q.plan,"symbol":q.symbol,"items":items,"next":next}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    fn holding(free: i64, held: i64, principal: i64) -> Holding {
        Holding {
            free,
            held,
            loan: Loan {
                principal,
                ..Default::default()
            },
        }
    }

    #[test]
    fn ratios_compare_exact_units_at_the_threshold_and_wallet_limits() {
        let mut p = Portfolio {
            coins: [holding(110, 0, 100), holding(0, 0, 0)],
        };
        assert!(!p.within(SCALE, 110));
        p.coins[1].free = 1;
        assert!(p.within(1, 110));
        p.coins = [holding(149, 0, 100), holding(1, 0, 0)];
        assert!(!p.within(SCALE - 1, 150));
        assert!(p.within(SCALE, 150));
        p.coins = [
            holding(i64::MAX, i64::MAX, i64::MAX),
            holding(i64::MAX, i64::MAX, i64::MAX),
        ];
        assert!(p.within(MAX_FIXED, 150));
    }

    #[tokio::test]
    async fn risk_reader_visits_each_borrower_once_across_pages() -> Result<()> {
        let mut c = SqliteConnection::connect(":memory:").await?;
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&mut c)
            .await?;
        install(&mut c).await?;
        let at = now();
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<520)
                     INSERT INTO users(id,login,nick,hash,created) SELECT printf('%03d',i),printf('%03d',i),'test','test',0 FROM n").execute(&mut c).await?;
        for coin in MARKETS[0].coins() {
            sqlx::query(
                "INSERT INTO loans(uid,symbol,asset,principal,interest,updated,carry)
                         SELECT id,'ETH',?,100,0,?,0 FROM users",
            )
            .bind(coin)
            .bind(at)
            .execute(&mut c)
            .await?;
            sqlx::query("INSERT INTO wallets(uid,wallet,asset,free,held)
                         SELECT id,'margin:ETH',?,CASE WHEN id IN ('256','257','520') THEN 110 ELSE 150 END,0 FROM users")
                .bind(coin).execute(&mut c).await?;
        }
        let mut cursor = String::new();
        let mut risky = Vec::new();
        let mut pages = 0;
        loop {
            let (rows, next) = candidates(&mut c, MARKETS[0], &cursor, SCALE).await?;
            pages += 1;
            risky.extend(rows);
            match next {
                Some(after) => cursor = after,
                None => break,
            }
        }
        assert_eq!(risky, ["256", "257", "520"]);
        assert_eq!(pages, 3);
        let plan:Vec<(i64,i64,i64,String)>=sqlx::query_as(
            "EXPLAIN QUERY PLAN SELECT DISTINCT uid FROM loans WHERE symbol='ETH' AND (principal>0 OR interest>0) AND uid>? ORDER BY uid LIMIT 256")
            .bind("").fetch_all(&mut c).await?;
        assert!(plan.iter().any(|r| r.3.contains("margin_open_debt")));
        Ok(())
    }
}
