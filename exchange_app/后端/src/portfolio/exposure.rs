//! Aggregate isolated perpetual lots without changing their individual risk
//! boundaries. Risk equity uses raw mark P&L; displayed P&L respects both
//! posted collaterals, just as the portfolio and settlement endpoints do.
use super::*;
use crate::position_risk::Terms;
use axum::extract::State;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{digest, hmac};
use serde::Serialize;
use sqlx::sqlite::SqliteRow;
use std::cmp::Reverse;

const PAGE: usize = 20;
const STALE: &str = "仓位、占用或报价已变化，请刷新风险总览";
const RISK_GAP: &str = "合约持仓数据不一致，请联系平台核对";
const SC: i128 = SCALE as i128;
type Marks = [Option<(i64, i64)>; 4];
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Scenario {
    Move { bps: i64 },
    Price { symbol: String, price: String },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Focus {
    symbol: String,
    side: String,
    filter: String,
    page: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    scope: Option<String>,
    uid: Option<String>,
    scenario: Option<Scenario>,
    detail: Option<Focus>,
    snapshot: Option<String>,
}
fn market(s: &str) -> Result<usize> {
    BASES
        .iter()
        .position(|x| *x == s)
        .ok_or_else(|| bad("请核对合约交易对"))
}
impl Request {
    fn check(&self) -> Result<()> {
        if let Some(s) = &self.scenario {
            match s {
                Scenario::Move { bps } => ensure(
                    (-9999..=10000).contains(bps) && *bps != 0,
                    "假设变动在 -99.99% 到 +100% 之间，不能为零",
                )?,
                Scenario::Price { symbol, price } => {
                    market(symbol)?;
                    ensure(
                        price.len() <= 32 && fmt(fixed(price)?) == *price,
                        "请核对假设标记价",
                    )?;
                }
            }
        }
        if let Some(d) = &self.detail {
            market(&d.symbol)?;
            ensure(
                matches!(d.side.as_str(), "long" | "short")
                    && matches!(
                        d.filter.as_str(),
                        "all" | "watch" | "critical" | "paired" | "locked"
                    )
                    && (d.page == 0 || self.snapshot.is_some())
                    && d.page.checked_mul(PAGE).is_some(),
                "请选择持仓方向和有效的页码",
            )?;
        }
        Ok(())
    }
    fn trial(&self, symbol: &str, mark: i64) -> Result<Option<i64>> {
        let Some(s) = &self.scenario else {
            return Ok(None);
        };
        let n = match s {
            Scenario::Move { bps } => mul(mark, 10_000 + *bps, 10_000)?,
            Scenario::Price { symbol: s, price } if s == symbol => fixed(price)?,
            _ => mark,
        };
        ensure(
            (1..=MAX_FIXED).contains(&n),
            "试算价格超出范围，请缩小变动幅度",
        )?;
        Ok(Some(n))
    }
}
// Quotes are pinned when drilling into a group. New ticks do not shuffle pages.
// An earlier GTD release or a change to any lot invalidates the snapshot.
#[derive(Serialize, Deserialize)]
struct Pin {
    at: i64,
    until: i64,
    quotes: Marks,
}
impl Pin {
    fn seal(&self, key: &hmac::Key, identity: &str, version: &[u8]) -> Result<String> {
        let bytes = serde_json::to_vec(self).map_err(|_| bad(STALE))?;
        let mut mac = hmac::Context::with_key(key);
        mac.update(identity.as_bytes());
        mac.update(version);
        mac.update(&bytes);
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(bytes),
            hex::encode(mac.sign().as_ref())
        ))
    }
    fn unseal(s: &str, key: &hmac::Key, identity: &str, version: &[u8], at: i64) -> Result<Self> {
        let invalid = || bad(STALE);
        ensure(s.len() <= 700, STALE)?;
        let (data, tag) = s.split_once('.').ok_or_else(invalid)?;
        let raw = URL_SAFE_NO_PAD.decode(data).map_err(|_| invalid())?;
        let mac = [identity.as_bytes(), version, &raw].concat();
        hmac::verify(key, &mac, &hex::decode(tag).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        let p: Self = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        ensure(p.at <= at && at < p.until, STALE)?;
        Ok(p)
    }
}

#[derive(Clone, Copy)]
struct Metrics {
    mark: i64,
    nominal: i128,
    pnl: i128,
    maintenance: i128,
    equity: i128,
    warning: bool,
    critical: bool,
    paired: bool,
}
impl Metrics {
    fn new(t: Terms, long: bool, mark: i64) -> Self {
        let v = t.at(mark);
        let (equity, other) = if long {
            (v.long_equity, v.short_equity)
        } else {
            (v.short_equity, v.long_equity)
        };
        let nominal = t.quantity as i128 * mark as i128 / SC;
        let pnl =
            trade::collateralized_pnl(t.quantity, mark - t.entry, t.long_margin, t.short_margin);
        let critical = equity <= v.maintenance;
        Self {
            mark,
            nominal,
            pnl: if long { pnl as i128 } else { -(pnl as i128) },
            maintenance: v.maintenance,
            equity,
            warning: !critical && equity <= nominal / 100,
            critical,
            paired: other <= v.maintenance,
        }
    }
    fn ratio(&self) -> Option<i128> {
        (self.equity > 0).then(|| (self.maintenance * 10000 + self.equity - 1) / self.equity)
    }
    fn rank(&self) -> (bool, bool, bool, i128) {
        (
            self.critical,
            self.warning,
            self.paired,
            self.ratio().unwrap_or(i128::MAX),
        )
    }
    fn json(&self) -> Value {
        json!({"price":fmt(self.mark),"notional":fmt_wide(self.nominal),"pnl":fmt_wide(self.pnl),
         "equity":fmt_wide(self.equity),"maintenance":fmt_wide(self.maintenance),
         "ratio":self.ratio().map(|v|format!("{}.{:02}",v/100,v%100)),
         "level":if self.critical{"critical"}else if self.warning{"warning"}else{"normal"},"paired":self.paired})
    }
}
#[derive(Default)]
struct Sum {
    nominal: i128,
    net: i128,
    pnl: i128,
    maintenance: i128,
    critical: usize,
    warning: usize,
    paired: usize,
    valued: usize,
}
impl Sum {
    fn add(&mut self, x: Option<Metrics>, long: bool) -> Result<()> {
        let Some(m) = x else { return Ok(()) };
        self.valued += 1;
        self.nominal = self
            .nominal
            .checked_add(m.nominal)
            .ok_or_else(|| bad(RISK_GAP))?;
        self.net += if long { m.nominal } else { -m.nominal };
        self.pnl += m.pnl;
        self.maintenance += m.maintenance;
        self.critical += usize::from(m.critical);
        self.warning += usize::from(m.warning);
        self.paired += usize::from(m.paired);
        Ok(())
    }
    fn value(&self, count: usize, enabled: bool) -> Value {
        if !enabled || self.valued != count || count == 0 {
            return Value::Null;
        }
        json!({"notional":fmt_wide(self.nominal),"net":fmt_wide(self.net),"pnl":fmt_wide(self.pnl),
        "maintenance":fmt_wide(self.maintenance),"critical":self.critical,"warning":self.warning,"paired":self.paired})
    }
}
struct Lot {
    id: String,
    symbol: String,
    created: i64,
    long: bool,
    t: Terms,
    locked: i64,
    leverage: Option<i64>,
    live: Option<Metrics>,
    trial: Option<Metrics>,
}
impl Lot {
    fn read(r: SqliteRow, hash: &mut digest::Context) -> Result<Self> {
        let t = Terms::read(&r);
        let locked = r.get("locked");
        let long = r.get::<i64, _>("is_long") == 1;
        let id: String = r.get("id");
        let symbol: String = r.get("symbol");
        let leverage = r.get::<Option<i64>, _>("leverage");
        let created = r.get("created");
        ensure(
            !id.is_empty()
                && id.len() <= 64
                && t.quantity > 0
                && t.entry > 0
                && t.long_margin >= 0
                && t.short_margin >= 0
                && locked >= 0
                && locked <= t.quantity
                && leverage.is_none_or(|v| matches!(v, 1 | 2 | 3 | 5 | 10)),
            RISK_GAP,
        )?;
        market(&symbol)?;
        hash.update(&(id.len() as i64).to_be_bytes());
        hash.update(id.as_bytes());
        hash.update(&[market(&symbol)? as u8, u8::from(long)]);
        for n in [
            created,
            t.quantity,
            t.entry,
            t.long_margin,
            t.short_margin,
            locked,
            leverage.unwrap_or(0),
        ] {
            hash.update(&n.to_be_bytes());
        }
        Ok(Self {
            id,
            symbol,
            created,
            long,
            t,
            locked,
            leverage,
            live: None,
            trial: None,
        })
    }
    fn margin(&self) -> i64 {
        if self.long {
            self.t.long_margin
        } else {
            self.t.short_margin
        }
    }
    fn side(&self) -> &'static str {
        if self.long { "long" } else { "short" }
    }
    fn matches(&self, d: &Focus) -> bool {
        if self.symbol != d.symbol || self.side() != d.side {
            return false;
        }
        let m = self.trial.or(self.live);
        match d.filter.as_str() {
            "watch" => m.is_some_and(|x| x.warning || x.critical),
            "critical" => m.is_some_and(|x| x.critical),
            "paired" => m.is_some_and(|x| x.paired),
            "locked" => self.locked > 0,
            _ => true,
        }
    }
    fn json(&self) -> Value {
        let (lo, hi) = self.t.bounds();
        let (a, b) = self.t.warning_bounds();
        json!({"id":self.id,"symbol":self.symbol,"side":self.side(),"created":self.created,"leverage":self.leverage,
        "quantity":fmt(self.t.quantity),"entry":fmt(self.t.entry),"margin":fmt(self.margin()),
        "locked":fmt(self.locked),"available":fmt(self.t.quantity-self.locked),
        "boundary":(if self.long{lo}else{hi}).map(fmt),"warningPrice":(if self.long{a}else{b}).map(fmt),
        "live":self.live.map(|m|m.json()),"trial":self.trial.map(|m|m.json())})
    }
}
#[derive(Default)]
struct Group {
    count: usize,
    margin: i128,
    qty: i128,
    locked: i128,
    entry: i128,
    live: Sum,
    trial: Sum,
    leverages: BTreeMap<i64, usize>,
}
impl Group {
    fn collect(&mut self, l: &Lot) -> Result<()> {
        self.count += 1;
        self.margin += l.margin() as i128;
        self.qty += l.t.quantity as i128;
        self.locked += l.locked as i128;
        self.entry = self
            .entry
            .checked_add(l.t.quantity as i128 * l.t.entry as i128)
            .ok_or_else(|| bad(RISK_GAP))?;
        *self.leverages.entry(l.leverage.unwrap_or(0)).or_default() += 1;
        self.live.add(l.live, l.long)?;
        self.trial.add(l.trial, l.long)
    }
    fn summary(&self, trial: bool) -> Value {
        json!({"count":self.count,"margin":fmt_wide(self.margin),"live":self.live.value(self.count,true),
       "trial":self.trial.value(self.count,trial),"unpriced":self.count-self.live.valued})
    }
    fn row(
        &self,
        symbol: &str,
        side: &str,
        mark: Option<(i64, i64)>,
        price: Option<i64>,
        trial: bool,
    ) -> Value {
        let mut v = self.summary(trial);
        for (k, x) in [
            ("symbol", json!(symbol)),
            ("side", json!(side)),
            ("quantity", json!(fmt_wide(self.qty))),
            ("locked", json!(fmt_wide(self.locked))),
            ("available", json!(fmt_wide(self.qty - self.locked))),
            ("entry", json!(fmt_wide(self.entry / self.qty))),
            ("mark", json!(mark.map(|(m, _)| fmt(m)))),
            ("markAt", json!(mark.map(|(_, t)| t))),
            ("assumed", json!(price.map(fmt))),
            ("leverages", json!(self.leverages)),
        ] {
            v[k] = x;
        }
        v
    }
}
pub async fn report(State(a): State<App>, h: HeaderMap, Json(q): Json<Request>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let (actor, owner, scope) =
        authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    q.check()?;
    auth::rate(&a, format!("exposure:{actor}"), 120)?;
    let at = now_ms();
    let restricted: bool = sqlx::query_scalar("SELECT frozen OR banned FROM users WHERE id=?")
        .bind(&owner)
        .fetch_one(&mut *c)
        .await?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut lots = Vec::new();
    let mut used = [false; 4];
    {
        let mut rows = sqlx::query(include_str!("exposure.sql"))
            .bind(&owner)
            .bind(at)
            .fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            let lot = Lot::read(r, &mut hash)?;
            used[market(&lot.symbol)?] = true;
            lots.push(lot);
        }
    }
    let version = hash.finish();
    let identity = json!([
        "perp-exposure-v1",
        actor,
        owner,
        scope,
        restricted,
        auth::secret(&h)?,
        q.scenario
    ])
    .to_string();
    let pin = if let Some(ref signed) = q.snapshot {
        Pin::unseal(
            signed,
            &a.market_cursor_key,
            &identity,
            version.as_ref(),
            at,
        )?
    } else {
        let deadline:Option<i64>=sqlx::query_scalar("SELECT MIN(d.good_till_ms) FROM order_deadlines d WHERE d.owner=? AND d.active=1 AND d.good_till_ms>? AND EXISTS(SELECT 1 FROM orders o WHERE o.id=d.order_id AND o.intent='close' AND o.state='open')")
        .bind(&owner).bind(at).fetch_one(&mut *c).await?;
        let mut until = (at + 60_000).min(deadline.unwrap_or(i64::MAX));
        let mut quotes = [None; 4];
        for (i, symbol) in BASES.iter().enumerate() {
            if used[i] {
                quotes[i] = trade::stored_mark(&mut c, symbol)
                    .await?
                    .filter(|&(m, t)| m > 0 && (0..90_000).contains(&at.saturating_sub(t)));
                if let Some((_, t)) = quotes[i] {
                    until = until.min(t + 90_000);
                }
            }
        }
        Pin { at, until, quotes }
    };
    c.commit().await?;
    let snapshot = pin.seal(&a.market_cursor_key, &identity, version.as_ref())?;
    let mut total = Group::default();
    let mut groups = BTreeMap::<(usize, &'static str), Group>::new();
    let mut selected = Vec::new();
    for mut l in lots {
        let i = market(&l.symbol)?;
        if let Some((p, _)) = pin.quotes[i] {
            l.live = Some(Metrics::new(l.t, l.long, p));
            l.trial = q.trial(&l.symbol, p)?.map(|m| Metrics::new(l.t, l.long, m));
        }
        total.collect(&l)?;
        groups.entry((i, l.side())).or_default().collect(&l)?;
        if q.detail.as_ref().is_some_and(|d| l.matches(d)) {
            selected.push(l);
        }
    }
    let trial = q.scenario.is_some();
    let mut result = vec![];
    for ((i, side), group) in groups {
        let symbol = BASES[i];
        let mark = pin.quotes[i];
        let price = if let Some((p, _)) = mark {
            q.trial(symbol, p)?
        } else {
            None
        };
        result.push(group.row(symbol, side, mark, price, trial));
    }
    let count = selected.len();
    let mut items = vec![];
    let mut more = false;
    if let Some(d) = &q.detail {
        ensure(
            result
                .iter()
                .any(|g| g["symbol"] == d.symbol && g["side"] == d.side),
            "当前方向无持仓，请刷新",
        )?;
        let start = d.page * PAGE;
        ensure(start == 0 || start < count, "仓位分页超过范围")?;
        selected.sort_unstable_by(|l, r| {
            let key = |x: &Lot| {
                Reverse((
                    x.trial.or(x.live).map(|m| m.rank()),
                    x.live.map(|m| m.rank()),
                    x.created,
                ))
            };
            key(l).cmp(&key(r)).then_with(|| l.id.cmp(&r.id))
        });
        items = selected
            .iter()
            .skip(start)
            .take(PAGE)
            .map(Lot::json)
            .collect();
        more = start + items.len() < count;
    }
    let checked = now_ms();
    ensure(checked >= pin.at && checked < pin.until, STALE)?;
    Ok(Json(
        json!({"actor":actor,"owner":owner,"scope":scope,"restricted":restricted,
  "asOfMs":pin.at,"validUntilMs":pin.until,"serverMs":checked,"snapshot":snapshot,"scenario":q.scenario,
  "total":total.summary(trial),"groups":result,"detail":q.detail,"matches":count,"items":items,"more":more}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn terms() -> Terms {
        Terms {
            entry: 100 * SCALE,
            quantity: 2 * SCALE,
            long_margin: 20 * SCALE,
            short_margin: 40 * SCALE,
        }
    }
    #[test]
    fn both_sides_use_guard_boundaries_and_capped_wallet_pnl() {
        let t = terms();
        for price in [75, 90, 91, 100, 119, 120, 134] {
            for long in [false, true] {
                let m = Metrics::new(t, long, price * SCALE);
                let g = crate::position_margin::guard::risk(t, long, price * SCALE);
                for key in ["equity", "maintenance", "level"] {
                    assert_eq!(m.json()[key], g[key]);
                }
                assert_eq!(m.json()["ratio"], g["ratioPercent"]);
                assert_eq!(m.critical || m.paired, t.triggered(price * SCALE));
            }
        }
        let m = Metrics::new(t, true, 50 * SCALE);
        assert_eq!((m.pnl, m.equity), (-20 * SC, -80 * SC));
        assert!(Metrics::new(t, false, 50 * SCALE).paired);
    }
    #[test]
    fn missing_prices_do_not_silently_value_a_subset() {
        let mut s = Sum::default();
        let m = Metrics::new(terms(), true, 100 * SCALE);
        s.add(Some(m), true).unwrap();
        s.add(None, false).unwrap();
        assert!(s.value(2, true).is_null());
        let mut opposite = Sum::default();
        opposite.add(Some(m), true).unwrap();
        opposite.add(Some(m), false).unwrap();
        assert_eq!(opposite.net, 0);
        assert_eq!(opposite.nominal, 400 * SC);
    }
}
