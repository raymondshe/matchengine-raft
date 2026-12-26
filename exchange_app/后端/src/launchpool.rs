//! Opt-in XLAN staking against a fixed, pre-funded reward budget.
//! Principal never leaves the customer's own funding wallet. Participation
//! modifies spendable units only, not supply or historical holding benefits.
use crate::{auth, core::*, native_deposits};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod evidence;
mod pages;
mod settlement;
pub use evidence::{install, ledger};
pub use pages::{history, pools, resolve, support_card};
pub use settlement::worker;
const VAULT: &str = "launch_pool";
const CAP: i64 = crate::trade::commissions::xlan::CAP;
const TTL: i64 = 90_000;
const COINS: [&str; 5] = ["USDT", "BTC", "ETH", "BNB", "SOL"];
type Reply = Result<Json<Value>>;
fn reason(action: &str) -> &'static str {
    match action {
        "publish" => "奖励池备付",
        "stake" => "奖励池投入",
        "redeem" => "奖励池赎回",
        "settle" => "奖励池发奖",
        "return" => "奖励池余款退回",
        "pause" => "奖励池暂停投入",
        "resume" => "奖励池恢复投入",
        _ => "",
    }
}
fn kind(action: &str) -> String {
    format!("launch_{action}")
}
fn admin_action(s: &str) -> bool {
    matches!(s, "publish" | "pause" | "resume")
}
fn permit(u: &User, s: &str) -> Result<()> {
    if admin_action(s) {
        return u.admin();
    }
    ensure(
        matches!(s, "stake" | "redeem") && u.role == "customer" && u.id != POOL,
        "仅顾客可投入或赎回",
    )?;
    u.active()
}
fn parse(s: &str) -> Result<i128> {
    s.parse::<i128>()
        .ok()
        .filter(|&x| x >= 0 && x.to_string() == s)
        .ok_or_else(|| bad("奖励池权重异常"))
}
fn accrue(previous: i128, n: i64, from: i64, to: i64) -> Result<i128> {
    ensure(
        (0..=CAP).contains(&n) && from > 0 && to >= from && to - from <= 2592000000,
        "奖励池时间或投入数量异常",
    )?;
    previous
        .checked_add(i128::from(n) * i128::from(to - from))
        .ok_or_else(|| bad("权重超出范围"))
}
fn share(budget: i64, weight: i128, total: i128) -> Result<i64> {
    ensure(
        weight >= 0 && weight <= total && budget > 0,
        "奖励池权重不符",
    )?;
    if weight == 0 {
        return Ok(0);
    }
    use num_bigint::BigUint;
    i64::try_from(
        BigUint::from(budget as u64) * BigUint::from(weight as u128) / BigUint::from(total as u128),
    )
    .map_err(|_| bad("奖励金额过大"))
}
#[derive(Debug, Clone, Default, PartialEq)]
struct Member {
    id: String,
    amount: i64,
    weight: i128,
    since: i64,
    revision: String,
    settled: bool,
    created: i64,
}
impl Member {
    fn row(r: &SqliteRow) -> Result<Self> {
        Ok(Self {
            id: r.get("id"),
            amount: r.get("amount"),
            weight: parse(r.get("weight"))?,
            since: r.get("since_ms"),
            revision: r.get("revision"),
            settled: r.get("settled"),
            created: r.get("created_ms"),
        })
    }
    fn value(&self, at: i64) -> Result<i128> {
        if self.since == 0 {
            Ok(0)
        } else {
            accrue(self.weight, self.amount, self.since, at)
        }
    }
    async fn load(c: &mut SqliteConnection, pool: &str, uid: &str) -> Result<Self> {
        Ok(
            sqlx::query("SELECT * FROM launch_members WHERE pool=? AND uid=?")
                .bind(pool)
                .bind(uid)
                .fetch_optional(c)
                .await?
                .as_ref()
                .map(Self::row)
                .transpose()?
                .unwrap_or_default(),
        )
    }
}
struct Pool {
    id: String,
    sponsor: String,
    asset: String,
    budget: i64,
    cap: i64,
    start: i64,
    end: i64,
    through: i64,
    policy: String,
    paused: bool,
    locked: i64,
    weight: i128,
    paid: i64,
    done: i64,
    participants: i64,
    completed: Option<i64>,
    returned: i64,
}
impl Pool {
    fn row(r: &SqliteRow) -> Result<Self> {
        Ok(Self {
            id: r.get("id"),
            sponsor: r.get("sponsor"),
            asset: r.get("asset"),
            budget: r.get("budget"),
            cap: r.get("cap"),
            start: r.get("start_ms"),
            end: r.get("end_ms"),
            through: r.get("through_ms"),
            policy: r.get("policy"),
            paused: r.get("paused"),
            locked: r.get("locked"),
            weight: parse(r.get("weight"))?,
            paid: r.get("paid"),
            done: r.get("done"),
            participants: r.get("participants"),
            completed: r.get("completed_ms"),
            returned: r.get("returned"),
        })
    }
    fn value(&self, at: i64) -> Result<i128> {
        accrue(self.weight, self.locked, self.through, at.min(self.end))
    }
    async fn load(c: &mut SqliteConnection, id: &str) -> Result<Self> {
        let row = sqlx::query("SELECT * FROM launch_pools WHERE id=?")
            .bind(id)
            .fetch_optional(c)
            .await?
            .ok_or_else(|| bad("奖励池不存在"))?;
        Self::row(&row)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    id: String,
    owner: String,
    action: String,
    pool: String,
    asset: String,
    budget: String,
    cap: String,
    minutes: i64,
    amount: String,
    available: String,
    locked: String,
    position: String,
    remaining: String,
    revision: String,
    policy: String,
    quoted_ms: i64,
    expires_ms: i64,
    end_ms: Option<i64>,
}
impl Terms {
    fn body(&self) -> Value {
        match self.action.as_str() {
            "publish" => {
                json!({"action":self.action,"asset":self.asset,"budget":self.budget,"cap":self.cap,"minutes":self.minutes})
            }
            "stake" | "redeem" => {
                json!({"action":self.action,"pool":self.pool,"amount":self.amount})
            }
            _ => json!({"action":self.action,"pool":self.pool}),
        }
    }
    fn seal(&self, a: &App, h: &HeaderMap) -> Result<Vec<u8>> {
        serde_json::to_vec(&("launchpool/1", a.environment(), auth::secret(h)?, self))
            .map_err(|_| bad("奖励池确认参数有误"))
    }
}
async fn terms(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    identity: String,
    quoted_ms: i64,
) -> Result<Terms> {
    let action = choice(
        v,
        "action",
        &["publish", "stake", "redeem", "pause", "resume"],
    )?;
    permit(u, action)?;
    let now = now_ms();
    ensure(
        (quoted_ms..quoted_ms + TTL).contains(&now),
        "试算已过期，请重新核对",
    )?;
    let mut t = Terms {
        id: identity.clone(),
        owner: u.id.clone(),
        action: action.into(),
        pool: identity,
        asset: String::new(),
        budget: String::new(),
        cap: String::new(),
        minutes: 0,
        amount: "0".into(),
        available: "0".into(),
        locked: "0".into(),
        position: "0".into(),
        remaining: "0".into(),
        revision: String::new(),
        policy: String::new(),
        quoted_ms,
        expires_ms: quoted_ms + TTL,
        end_ms: None,
    };
    if action == "publish" {
        let asset = choice(v, "asset", &COINS)?;
        let budget = number(v, "budget")?;
        let cap = number(v, "cap")?;
        let minutes = v["minutes"].as_i64().unwrap_or(0);
        ensure(
            (1..=43200).contains(&minutes) && cap <= CAP,
            "期限为 1 至 43200 分钟，个人上限不能超过 XLAN 发行上限",
        )?;
        ensure(
            auth::protection::outbound_until(c, &u.id).await? == 0,
            "安全保护期内暂停发布奖励池",
        )?;
        native_deposits::asset_available(c, asset).await?;
        let free = balance(c, &u.id, "funding", asset).await?.0;
        ensure(free >= budget, "管理员资金账户可用余额不足")?;
        let (previous,busy):(i64,bool)=sqlx::query_as("SELECT COALESCE(MAX(seq),0),COALESCE(MAX(completed_ms IS NULL),0) FROM launch_pools WHERE asset=?").bind(asset).fetch_one(&mut *c).await?;
        ensure(
            !busy && balance(c, &u.id, VAULT, asset).await? == (0, 0),
            "该奖励币种还有活动未结算",
        )?;
        t.asset = asset.into();
        t.budget = fmt(budget);
        t.cap = fmt(cap);
        t.minutes = minutes;
        t.available = fmt(free);
        t.policy = previous.to_string();
    } else {
        let p = Pool::load(c, text(v, "pool", 36)?).await?;
        ensure(
            now >= p.through && now < p.end && p.completed.is_none(),
            "活动已结束或时钟异常，请刷新",
        )?;
        if admin_action(action) {
            ensure(
                p.sponsor == u.id && p.paused == (action == "resume"),
                "仅出资人可操作，请刷新活动状态",
            )?;
        } else {
            let member = Member::load(c, &p.id, &u.id).await?;
            let (free, locked) = units(c, &u.id).await?;
            let n = number(v, "amount")?;
            ensure(
                locked >= member.amount && !member.settled,
                "请核对 XLAN 冻结记录",
            )?;
            let remaining = if action == "stake" {
                ensure(!p.paused, "已暂停新投入，原有份额仍可赎回")?;
                ensure(
                    n <= free && n <= p.cap - member.amount,
                    "超过可用 XLAN 或本池个人额度",
                )?;
                member.amount + n
            } else {
                ensure(n <= member.amount, "赎回数量超过当前投入")?;
                member.amount - n
            };
            t.amount = fmt(n);
            t.available = fmt(free);
            t.locked = fmt(locked);
            t.position = fmt(member.amount);
            t.remaining = fmt(remaining);
            t.revision = member.revision;
        }
        t.pool = p.id;
        t.asset = p.asset;
        t.budget = fmt(p.budget);
        t.cap = fmt(p.cap);
        t.end_ms = Some(p.end);
        t.policy = p.policy;
        t.minutes = (p.end - p.start) / 60000;
        t.expires_ms = t.expires_ms.min(p.end);
    }
    ensure(
        v.as_object().map(|o| o.len()) == t.body().as_object().map(|o| o.len()),
        "请核对奖励池参数",
    )?;
    Ok(t)
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    auth::rate(&a, format!("launch-preview:{}", u.id), 40)?;
    let t = terms(&mut tx, &u, &v, id(), now_ms()).await?;
    let factor = admin_action(&t.action) && auth::authenticator::enabled(&mut tx, &u.id).await?;
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &t.seal(&a, &h)?).as_ref());
    Ok(Json(
        json!({"terms":t,"stamp":stamp,"serverMs":now_ms(),"authenticatorRequired":factor}),
    ))
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    let t: Terms =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算奖励池"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        v == &json!({"kind":kind(&t.action),"terms":t,"stamp":stamp})
            && u.id == t.owner
            && hmac::verify(
                &a.market_cursor_key,
                &t.seal(a, h)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "确认与原试算或设备不符",
    )?;
    let current = terms(c, u, &t.body(), t.id.clone(), t.quoted_ms).await?;
    ensure(current == t, "余额、额度或活动状态已变化，请重新试算")?;
    let at = now_ms();
    ensure((t.quoted_ms..t.expires_ms).contains(&at), "试算已过期")?;
    settlement::apply(c, &t, at, nonce, v).await
}
pub use evidence::BAD_LOCKS;
pub(crate) async fn units(c: &mut SqliteConnection, uid: &str) -> Result<(i64, i64)> {
    let (free, held) = balance(c, uid, "funding", "XLAN").await?;
    let pledged: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount),0) FROM launch_members WHERE uid=? AND settled=0",
    )
    .bind(uid)
    .fetch_one(c)
    .await?;
    ensure(
        held == pledged && (0..=CAP).contains(&held) && (0..=CAP - held).contains(&free),
        "XLAN 冻结余额与奖励池不符",
    )?;
    Ok((free, held))
}
