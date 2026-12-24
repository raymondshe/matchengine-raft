//! Signed, durable TWAP instructions. Every slice uses the same order engine
//! as a customer's IOC limit order. The scheduler never manages a shadow wallet.
use crate::{auth, core::*, margin, order_limits::Admission, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};
use trade::commissions::{self, Rates};

mod engine;
mod evidence;
mod history;
pub use engine::{stop, worker};
pub use evidence::{install, ledger};
pub use history::{card, events, list, resolve};

const KIND: &str = "twap";
const DAY: i64 = 86_400_000;
type Reply = Result<Json<Value>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Spec {
    market: String,
    symbol: String,
    side: String,
    quantity: String,
    price: String,
    parts: i64,
    interval: i64,
    delay: i64,
    carry: bool,
    leverage: i64,
    contract: Option<String>,
    auto_repay: bool,
}
impl Spec {
    fn venue(&self) -> &'static str {
        if self.market == "futures" {
            "perp"
        } else {
            "spot"
        }
    }
    fn wallet(&self) -> String {
        if self.market == "margin" {
            format!("margin:{}", self.symbol)
        } else {
            self.market.clone()
        }
    }
    fn intent(&self) -> &'static str {
        if self.contract.is_some() {
            "close"
        } else {
            "open"
        }
    }
    fn step(&self) -> i64 {
        trade::quantity_step(self.venue(), &self.symbol)
    }
    fn validate(&self, lab: bool) -> Result<(i64, i64)> {
        ensure(
            matches!(self.market.as_str(), "spot" | "margin" | "futures")
                && BASES.contains(&self.symbol.as_str())
                && matches!(self.side.as_str(), "buy" | "sell"),
            "交易市场、币种或方向无效",
        )?;
        ensure(
            (2..=1440).contains(&self.parts)
                && matches!(self.interval, 10 | 30 | 60 | 300 | 900)
                && (if lab { 20 } else { 300 }..=86400).contains(&(self.parts * self.interval)),
            "请核对执行期数和总时长，最长 24 小时",
        )?;
        ensure(
            self.delay == 0 || (60..=604800).contains(&self.delay),
            "延迟开始时间可选 1 分钟至 7 天",
        )?;
        ensure(
            self.market == "margin" || !self.auto_repay,
            "自动还款仅适用于逐仓账户",
        )?;
        ensure(
            if self.venue() == "perp" {
                [1, 2, 3, 5, 10].contains(&self.leverage)
                    && self
                        .contract
                        .as_ref()
                        .is_none_or(|s| s.len() == 36 && self.leverage == 1)
            } else {
                self.leverage == 1 && self.contract.is_none()
            },
            "请核对杠杆倍数或要平仓的合约",
        )?;
        let (q, p) = (fixed(&self.quantity)?, fixed(&self.price)?);
        trade::order_steps(self.venue(), &self.symbol, p, q)?;
        let least = self.target(q, 1);
        ensure(least > 0, "拆分后每期数量不足一个交易单位")?;
        ensure(
            self.contract.is_some() || notional(least, p)? >= 5 * SCALE,
            "拆分后每期金额至少 5 USDT，请提高数量或减少期数",
        )?;
        ensure(
            (1..=MAX_FIXED).contains(&notional(q, p)?),
            "委托总额超出范围",
        )?;
        Ok((q, p))
    }
    fn target(&self, q: i64, n: i64) -> i64 {
        let step = self.step();
        ((q / step) as i128 * n as i128 / self.parts as i128) as i64 * step
    }
    fn order(&self, qty: i64) -> Value {
        let mut v = json!({"kind":"order","venue":self.venue(),"wallet":self.wallet(),"side":self.side,"symbol":self.symbol,"type":"limit","price":self.price,"quantity":fmt(qty),
 "intent":self.intent(),"leverage":self.leverage,"timeInForce":"IOC","selfTradePreventionMode":"EXPIRE_TAKER"});
        if let Some(ref id) = self.contract {
            v["contract"] = json!(id)
        }
        if self.auto_repay {
            v["sideEffectType"] = json!("AUTO_REPAY")
        }
        v
    }
}
fn customer(u: &User) -> Result<()> {
    if u.role != "customer" {
        return Err(denied("仅顾客本人可操作分时委托"));
    }
    u.active()
}
fn spec(v: &Value) -> Result<Spec> {
    serde_json::from_value(v.clone()).map_err(|_| bad("请核对分时委托参数"))
}
async fn funds(
    c: &mut SqliteConnection,
    u: &User,
    s: &Spec,
    q: i64,
    p: i64,
    fees: Rates,
) -> Result<Value> {
    let w = s.wallet();
    let coin = if s.market == "futures" || s.side == "buy" {
        "USDT"
    } else {
        &s.symbol
    };
    if s.market == "futures" {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
        )
        .bind(&u.id)
        .fetch_one(&mut *c)
        .await?;
        ensure(!pending, "请在全部平仓结算后创建分时委托")?;
    }
    if s.market == "futures" && s.contract.is_none() {
        crate::cooling::allow(c, &u.id, "futures").await?;
    }
    if s.venue() == "spot" {
        crate::native_deposits::asset_available(c, &s.symbol).await?;
    }
    let mark = if s.market != "spot" {
        let (mark, _) = trade::references::fresh_for_venue(c, s.venue(), &s.symbol).await?;
        let (low, high) = trade::order_price_band(mark);
        ensure((low..=high).contains(&p), "委托限价超出当前标记价上下 10%")?;
        if s.market == "margin" {
            margin::healthy(c, &u.id, &s.symbol, mark, 120).await?;
        }
        Some(mark)
    } else {
        None
    };
    let (asset, need, free) = if let Some(id) = &s.contract {
        let r = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open' AND symbol=?")
            .bind(id)
            .bind(&s.symbol)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("指定仓位已关闭或不存在"))?;
        ensure(
            r.get::<&str, _>(if s.side == "buy" { "seller" } else { "buyer" }) == u.id,
            "只能按原方向减少本人持仓",
        )?;
        ensure(
            !crate::position_risk::Terms::read(&r).triggered(mark.unwrap()),
            "指定仓位正在风险处置",
        )?;
        let n = trade::closeable(c, id, &u.id, r.get("quantity")).await?;
        ensure(q <= n, "分时委托总量超过当前可平数量")?;
        (s.symbol.as_str(), q, n)
    } else {
        let rule = trade::balance_size::Reserve {
            venue: s.venue(),
            side: &s.side,
            symbol: &s.symbol,
            leverage: s.leverage,
            price: p,
            fees,
        };
        let min = s.target(q, 1);
        let extra = (q - min * s.parts) / s.step();
        let unit = |qty| rule.amount(qty, notional(qty, p)?);
        let need = unit(min)? * (s.parts - extra)
            + if extra > 0 {
                unit(min + s.step())? * extra
            } else {
                0
            };
        let (free, _) = balance(c, &u.id, &w, coin).await?;
        ensure(need <= free, "账户可用余额不足以按限价执行整个计划")?;
        (coin, need, free)
    };
    let body = s.order(s.target(q, 1));
    Admission::prepare(c, u, &body, "order").await?;
    Ok(json!({"asset":asset,"required":fmt(need),"available":fmt(free),"mark":mark.map(fmt)}))
}
fn seal(a: &App, h: &HeaderMap, terms: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("twap-v1", a.environment(), auth::secret(h)?, terms))
        .map_err(|_| bad("分时委托核验失败"))
}
async fn capacity(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM twap_plans WHERE uid=? AND state IN('running','paused')",
    )
    .bind(uid)
    .fetch_one(c)
    .await?;
    ensure(n < 12, "最多保留 12 个运行中或暂停的分时委托")
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("twap-quote:{}", u.id), 100)?;
    capacity(&mut tx, &u.id).await?;
    let mut s = spec(&v)?;
    let (q, p) = s.validate(a.sandbox)?;
    s.quantity = fmt(q);
    s.price = fmt(p);
    let fees = commissions::current(&mut tx, s.venue(), &s.symbol).await?;
    let funds = funds(&mut tx, &u, &s, q, p, fees).await?;
    let min = s.target(q, 1);
    let at = now_ms();
    let terms = json!({"id":id(),"owner":u.id,"previewMs":at,"expiresMs":at+60000,"spec":s,
 "minimum":fmt(min),"maximum":fmt(q-s.target(q,s.parts-1)),"step":fmt(s.step()),"notional":fmt(notional(q,p)?),"fees":fees.json(),"funds":funds});
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
    Ok(Json(json!({"terms":terms,"stamp":stamp,"serverMs":at})))
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    ensure(
        v == &json!({"kind":KIND,"terms":v["terms"],"stamp":v["stamp"]}),
        "请按原分时委托预览确认",
    )?;
    let t = &v["terms"];
    let stamp = hex::decode(text(v, "stamp", 64)?).unwrap_or_default();
    ensure(
        t["owner"] == u.id && hmac::verify(&a.market_cursor_key, &seal(a, h, t)?, &stamp).is_ok(),
        "请在原设备核对本次分时委托",
    )?;
    let id = text(t, "id", 36)?;
    let s = spec(&t["spec"])?;
    let (q, p) = s.validate(a.sandbox)?;
    let fees = commissions::current(c, s.venue(), &s.symbol).await?;
    ensure(t["fees"] == fees.json(), "费率已变更，请重新确认")?;
    capacity(c, &u.id).await?;
    funds(c, u, &s, q, p, fees).await?;
    let at = now_ms();
    ensure(
        t["previewMs"]
            .as_i64()
            .is_some_and(|n| n <= at && at < n + 60000),
        "预览已过期，请重新核对",
    )?;
    let step = Progress::initial(&s, at);
    sqlx::query("INSERT INTO twap_plans(id,uid,nonce,created_ms,request,wallet,symbol,side,intent,quantity,progress) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
 .bind(id).bind(&u.id).bind(nonce).bind(at).bind(v.to_string()).bind(s.wallet()).bind(&s.symbol).bind(&s.side).bind(s.intent()).bind(q).bind(step.encode()?).execute(&mut *c).await?;
    audit(c, &u.id, KIND, id, "create").await?;
    Ok(receipt(id, &u.id, &step, "create"))
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Progress {
    state: String,
    revision: i64,
    done: i64,
    missed: i64,
    filled: i64,
    attempts: i64,
    // Decimal integer strings keep large accumulated notional exact through JSON storage.
    weighted: String,
    cash: String,
    next_ms: i64,
    updated_ms: i64,
    resume_ms: i64,
    reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Event {
    action: String,
    at_ms: i64,
    due_ms: i64,
    first: i64,
    count: i64,
    quantity: i64,
    filled: i64,
    weighted: String,
    cash: String,
    order: Option<String>,
    note: String,
}
impl Event {
    fn new(p: &Progress, at: i64, action: &str, note: &str) -> Event {
        Event {
            action: action.into(),
            at_ms: at,
            due_ms: p.next_ms,
            first: p.done + 1,
            count: 0,
            quantity: 0,
            filled: 0,
            weighted: "0".into(),
            cash: "0".into(),
            order: None,
            note: note.into(),
        }
    }
}
fn wide(text: &str) -> Result<i128> {
    text.parse::<i128>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(|| bad("成交统计金额异常"))
}
fn average(value: &str, size: i64) -> Option<String> {
    if size == 0 {
        return None;
    }
    let q = i128::from(size);
    Some(fmt_wide((wide(value).ok()?.checked_add(q / 2)?) / q))
}
impl Progress {
    fn initial(s: &Spec, at: i64) -> Self {
        Self {
            state: "running".into(),
            revision: 0,
            done: 0,
            missed: 0,
            attempts: 0,
            filled: 0,
            weighted: "0".into(),
            cash: "0".into(),
            next_ms: at + s.delay * 1000,
            updated_ms: at,
            resume_ms: 0,
            reason: String::new(),
        }
    }
    fn encode(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|_| bad("分时委托进度无法保存"))
    }
    fn active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "paused")
    }
    fn due(&self, s: &Spec, total: i64) -> i64 {
        if s.carry {
            s.target(total, self.done + 1) - self.filled - self.missed
        } else {
            s.target(total, self.done + 1) - s.target(total, self.done)
        }
    }
    fn transition(&self, s: &Spec, q: i64, e: &Event) -> Result<Self> {
        let at = e.at_ms;
        let running = self.state == "running";
        let interval = s.interval * 1000;
        ensure(
            self.active()
                && self.done < s.parts
                && at >= self.updated_ms
                && at < 253400000000000
                && e.due_ms == self.next_ms
                && e.first == self.done + 1,
            "分时委托已变化或时间异常",
        )?;
        let mut n = self.clone();
        n.updated_ms = at;
        n.revision += 1;
        n.reason.clone_from(&e.note);
        if e.action != "slice" {
            ensure(
                e.order.is_none()
                    && e.filled == 0
                    && e.weighted == "0"
                    && e.cash == "0"
                    && (e.action == "missed" || (e.quantity == 0 && e.count == 0)),
                "分时委托操作记录异常",
            )?;
        }
        match e.action.as_str() {
            "pause" | "blocked" => {
                ensure(running, "仅可暂停运行中的委托")?;
                n.resume_ms = self.next_ms;
                n.next_ms = at + 7 * DAY;
                n.state = "paused".into();
            }
            "resume" => {
                ensure(!running && at < self.next_ms, "仅可恢复未过期的暂停委托")?;
                n.state = "running".into();
                n.next_ms = at.max(self.resume_ms);
                n.resume_ms = 0;
            }
            "cancel" => n.state = "cancelled".into(),
            "stop" => n.state = "stopped".into(),
            "missed" => {
                ensure(
                    running
                        && at >= self.next_ms + interval
                        && e.count == ((at - self.next_ms) / interval).min(s.parts - self.done)
                        && e.quantity == s.target(q, self.done + e.count) - s.target(q, self.done),
                    "错过的期数不符",
                )?;
                n.done += e.count;
                n.missed += e.quantity;
                n.next_ms += interval * e.count;
            }
            "slice" => {
                ensure(
                    running
                        && at >= self.next_ms
                        && at < self.next_ms + interval
                        && e.count == 1
                        && e.order.is_some()
                        && e.quantity == self.due(s, q)
                        && e.quantity > 0
                        && (0..=e.quantity).contains(&e.filled),
                    "子单数量或时间不符",
                )?;
                n.attempts += 1;
                n.done += 1;
                n.filled += e.filled;
                n.next_ms += interval;
                n.cash = wide(&self.cash)?
                    .checked_add(wide(&e.cash)?)
                    .ok_or_else(|| bad("成交金额异常"))?
                    .to_string();
                n.weighted = wide(&self.weighted)?
                    .checked_add(wide(&e.weighted)?)
                    .ok_or_else(|| bad("成交金额异常"))?
                    .to_string();
            }
            _ => return Err(bad("分时委托操作无效")),
        }
        if n.done == s.parts {
            n.state = if n.filled == q {
                "filled"
            } else if n.filled == 0 {
                "expired"
            } else {
                "partial"
            }
            .into();
        }
        if !n.active() {
            n.next_ms = 0;
            n.resume_ms = 0;
        }
        Ok(n)
    }
}
fn receipt(id: &str, owner: &str, p: &Progress, op: &str) -> Value {
    json!({"kind":KIND,"id":id,"owner":owner,"action":op,"state":p.state,"revision":p.revision,"atMs":p.updated_ms,"nextMs":p.next_ms})
}
struct Plan {
    seq: i64,
    id: String,
    owner: String,
    created: i64,
    q: i64,
    terms: Value,
    s: Spec,
    p: Progress,
}
impl Plan {
    fn read(r: SqliteRow) -> Result<Self> {
        let v: Value =
            serde_json::from_str(r.get("request")).map_err(|_| bad("分时委托授权不可用"))?;
        let s = spec(&v["terms"]["spec"])?;
        let p = serde_json::from_str(r.get("progress")).map_err(|_| bad("分时委托进度异常"))?;
        Ok(Self {
            seq: r.get("seq"),
            id: r.get("id"),
            owner: r.get("uid"),
            created: r.get("created_ms"),
            q: r.get("quantity"),
            terms: v["terms"].clone(),
            s,
            p,
        })
    }
    async fn post(
        &self,
        c: &mut SqliteConnection,
        e: Event,
        request: Option<(&str, &Value)>,
    ) -> Result<Value> {
        let n = self.p.transition(&self.s, self.q, &e)?;
        let data = serde_json::to_string(&e).map_err(|_| bad("分时委托回执异常"))?;
        sqlx::query(
            "INSERT INTO twap_events(plan,revision,child,data,nonce,request) VALUES(?,?,?,?,?,?)",
        )
        .bind(&self.id)
        .bind(n.revision)
        .bind(&e.order)
        .bind(data)
        .bind(request.map(|p| p.0))
        .bind(request.map(|p| p.1.to_string()))
        .execute(&mut *c)
        .await?;
        let changed = sqlx::query(
            "UPDATE twap_plans SET progress=? WHERE id=? AND json_extract(progress,'$.revision')=?",
        )
        .bind(n.encode()?)
        .bind(&self.id)
        .bind(self.p.revision)
        .execute(&mut *c)
        .await?;
        ensure(changed.rows_affected() == 1, "请刷新分时委托进度")?;
        if request.is_some() {
            audit(c, &self.owner, KIND, &self.id, &e.action).await?;
        }
        Ok(receipt(&self.id, &self.owner, &n, &e.action))
    }
    fn fees(&self) -> Result<Rates> {
        let r = &self.terms["fees"];
        let n = |name: &str| {
            r[name]
                .as_i64()
                .filter(|v| (0..=1000000).contains(v))
                .ok_or_else(|| bad("分时委托费率无效"))
        };
        Ok(Rates {
            revision: text(r, "revision", 20)?
                .parse()
                .map_err(|_| bad("费率版本异常"))?,
            maker: n("makerPpm")?,
            taker: n("takerPpm")?,
        })
    }
}
pub async fn control(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    customer(u)?;
    let id = text(v, "id", 36)?;
    let op = choice(v, "action", &["pause", "resume", "cancel"])?;
    let plan = Plan::read(
        sqlx::query("SELECT * FROM twap_plans WHERE id=? AND uid=?")
            .bind(id)
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?,
    )?;
    ensure(plan.p.active(), "此分时委托已经结束")?;
    if op == "resume" {
        ensure(v["revision"] == plan.p.revision, "请刷新暂停进度后再恢复")?;
        let remaining = plan.q
            - if plan.s.carry {
                plan.p.filled + plan.p.missed
            } else {
                plan.s.target(plan.q, plan.p.done)
            };
        let mut rest = plan.s.clone();
        rest.parts -= plan.p.done;
        funds(c, u, &rest, remaining, fixed(&rest.price)?, plan.fees()?).await?;
    }
    let e = Event::new(&plan.p, now_ms(), op, "");
    plan.post(c, e, Some((nonce, v))).await
}
#[cfg(test)]
mod tests {
    use super::*;
    fn args() -> Spec {
        spec(&json!({"market":"spot","symbol":"ETH","price":"2000","quantity":"0.0513","leverage":1,"side":"buy","carry":true,"interval":60,"parts":5,"delay":0,"autoRepay":false})).unwrap()
    }
    #[test]
    fn all_steps_are_even_and_sum_exactly() {
        let mut s = args();
        for intervals in [2, 3, 7, 31, 59, 1440] {
            s.parts = intervals;
            for steps in [intervals, intervals + 1, intervals * 3 - 1, 122222222222i64] {
                let size = steps * s.step();
                let mut n = 0;
                for i in 1..=intervals {
                    let q = s.target(size, i) - s.target(size, i - 1);
                    assert!(
                        q % s.step() == 0
                            && q >= s.target(size, 1)
                            && q <= s.target(size, 1) + s.step()
                    );
                    n += q;
                }
                assert_eq!(n, size);
            }
        }
    }
    #[test]
    fn gaps_do_not_bunch_orders_and_only_submitted_remainders_carry() -> Result<()> {
        let s = args();
        let (q, _) = s.validate(false)?;
        let start = Progress::initial(&s, 1000);
        let mut first = Event::new(&start, 1000, "slice", "");
        first.order = Some(id());
        first.quantity = start.due(&s, q);
        first.count = 1;
        first.filled = 300000;
        let p = start.transition(&s, q, &first)?;
        assert!(p.transition(&s, q, &first).is_err());
        let mut miss = Event::new(&p, 181000, "missed", "");
        miss.count = 2;
        miss.quantity = s.target(q, 3) - s.target(q, 1);
        let next = p.transition(&s, q, &miss)?;
        assert_eq!(next.done, 3);
        assert_eq!(next.next_ms, 181000);
        assert_eq!(
            next.due(&s, q),
            s.target(q, 4) - s.target(q, 3) + first.quantity - first.filled
        );
        let mut no = s.clone();
        no.carry = false;
        assert_eq!(next.due(&no, q), no.target(q, 4) - no.target(q, 3));
        let mut rest = Event::new(&next, 600000, "missed", "");
        rest.count = 2;
        rest.quantity = q - s.target(q, 3);
        let end = next.transition(&s, q, &rest)?;
        assert_eq!(end.state, "partial");
        assert_eq!(end.next_ms, 0);
        Ok(())
    }
    #[test]
    fn pauses_keep_delayed_start_and_expire_after_a_week() -> Result<()> {
        let mut s = args();
        s.delay = 600;
        let (q, _) = s.validate(false)?;
        let p = Progress::initial(&s, 1000);
        let wait = p.transition(&s, q, &Event::new(&p, 2000, "pause", ""))?;
        assert_eq!(
            wait.transition(&s, q, &Event::new(&wait, 3000, "resume", ""))?
                .next_ms,
            601000
        );
        assert!(
            wait.transition(&s, q, &Event::new(&wait, 2000 + 7 * DAY, "resume", ""))
                .is_err()
        );
        s.interval = 10;
        assert!(s.validate(false).is_err());
        assert!(s.validate(true).is_ok());
        Ok(())
    }
}
