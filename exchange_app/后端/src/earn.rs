//! Pre-funded, same-asset flexible savings. All mutations use the command's
//! IMMEDIATE transaction or a short, independently retriable worker transaction.
use crate::{core::*, native_deposits};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod evidence;
mod history;
pub mod reinvest;
mod roll_audit;
mod settlement;
pub use evidence::{install, ledger};
pub use history::{events, overview, resolve, support_card};
pub use settlement::worker;
const COINS: [&str; 5] = ["USDT", "BTC", "ETH", "BNB", "SOL"];
const YEAR: i64 = 365 * 86400;
const DEN: i128 = YEAR as i128 * 10000;

#[derive(Debug, Clone, PartialEq)]
struct Product {
    id: String,
    asset: String,
    admin: String,
    cap: i64,
    personal: i64,
    bps: i64,
    start: i64,
    ends: i64,
    budget: i64,
    enabled: bool,
    revision: i64,
    principal: i64,
    paid: i64,
    updated: i64,
    closed: Option<i64>,
}
impl Product {
    fn from(r: &SqliteRow) -> Self {
        Self {
            id: r.get("id"),
            asset: r.get("asset"),
            admin: r.get("admin"),
            cap: r.get("cap"),
            personal: r.get("personal"),
            bps: r.get("bps"),
            start: r.get("start"),
            ends: r.get("ends"),
            budget: r.get("budget"),
            enabled: r.get("enabled"),
            revision: r.get("revision"),
            principal: r.get("principal"),
            paid: r.get("paid"),
            updated: r.get("updated"),
            closed: r.get("closed"),
        }
    }
    fn required(&self) -> Result<i64> {
        ensure(
            (1..=MAX_FIXED).contains(&self.cap) && (1..=self.cap).contains(&self.personal),
            "请核对产品总额度与个人上限",
        )?;
        ensure(
            self.start > 0
                && self.ends > self.start
                && self.ends - self.start <= YEAR
                && (self.ends - self.start) % 60 == 0
                && (1..=2000).contains(&self.bps),
            "期限或年化奖励率超出范围",
        )?;
        let n = self.cap as i128 * self.bps as i128 * (self.ends - self.start) as i128;
        Ok(((n + DEN - 1) / DEN) as i64)
    }
    async fn reserve(&self, c: &mut SqliteConnection) -> Result<()> {
        ensure(
            self.closed.is_none()
                && self.budget == self.required()?
                && (0..=self.budget).contains(&self.paid)
                && balance(c, &self.admin, "earn_budget", &self.asset).await?
                    == (self.budget - self.paid, 0),
            "奖励专户与产品记录不符",
        )
    }
    async fn read(c: &mut SqliteConnection, key: &str) -> Result<Self> {
        let r = sqlx::query("SELECT * FROM earn_products WHERE id=? AND closed IS NULL")
            .bind(key)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("该期活期产品已结束或不存在"))?;
        let p = Self::from(&r);
        p.reserve(c).await?;
        Ok(p)
    }
    async fn save(&self, c: &mut SqliteConnection) -> Result<()> {
        sqlx::query("UPDATE earn_products SET principal=?,paid=?,updated=?,enabled=?,revision=?,closed=? WHERE id=?")
          .bind(self.principal).bind(self.paid).bind(self.updated).bind(self.enabled).bind(self.revision)
          .bind(self.closed).bind(&self.id).execute(c).await?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Position {
    principal: i64,
    paid: i64,
    carry: i64,
    updated: i64,
    due: Option<i64>,
}
impl Position {
    async fn read(c: &mut SqliteConnection, product: &str, uid: &str) -> Result<Self> {
        Ok(
            sqlx::query("SELECT * FROM earn_positions WHERE product=? AND uid=?")
                .bind(product)
                .bind(uid)
                .fetch_optional(c)
                .await?
                .map(|r| Self {
                    principal: r.get("principal"),
                    paid: r.get("paid"),
                    carry: r.get("carry"),
                    updated: r.get("updated"),
                    due: r.get("due"),
                })
                .unwrap_or_default(),
        )
    }
    // Preserve the fraction across partial redemptions and re-subscriptions.
    // Delayed settlement accrues through the end of the offer, never beyond.
    fn accrued(&self, p: &Product, time: i64) -> Result<(i64, i64)> {
        ensure(
            (0..=p.personal).contains(&self.principal)
                && (0..DEN as i64).contains(&self.carry)
                && (self.principal == 0 || self.updated >= p.start)
                && self.updated >= 0
                && self.updated <= time.min(p.ends),
            "持仓时间或数量异常",
        )?;
        let n = self.carry as i128
            + self.principal as i128 * p.bps as i128 * (time.min(p.ends) - self.updated) as i128;
        Ok(((n / DEN) as i64, (n % DEN) as i64))
    }
    fn next(&self, p: &Product) -> Option<i64> {
        if self.principal == 0 {
            return None;
        }
        // Skip empty hourly ticks when the amount is smaller than one ledger atom.
        let hourly = self.principal as i128 * p.bps as i128 * 3600;
        let hours = (DEN - self.carry as i128 + hourly - 1) / hourly;
        Some((self.updated as i128 + hours * 3600).min(p.ends as i128) as i64)
    }
    async fn save(&self, c: &mut SqliteConnection, p: &Product, uid: &str) -> Result<()> {
        sqlx::query("INSERT INTO earn_positions(product,uid,principal,paid,carry,updated,due) VALUES(?,?,?,?,?,?,?)
           ON CONFLICT(product,uid) DO UPDATE SET principal=excluded.principal,paid=excluded.paid,carry=excluded.carry,updated=excluded.updated,due=excluded.due")
        .bind(&p.id).bind(uid).bind(self.principal).bind(self.paid).bind(self.carry).bind(self.updated).bind(self.due).execute(c).await?;
        Ok(())
    }
}
struct Action<'a> {
    op: &'a str,
    uid: &'a str,
    nonce: Option<&'a str>,
    account: &'a str,
    amount: i64,
    time: i64,
}
impl Action<'_> {
    async fn principal_legs(
        &self,
        c: &mut SqliteConnection,
        a: &str,
        reference: &str,
    ) -> Result<(Option<i64>, Option<i64>)> {
        let (from, to, memo) = legs(self.op, self.account)?;
        let debit =
            change_recorded(c, self.uid, from, a, (-self.amount, 0), reference, memo).await?;
        let credit = change_recorded(c, self.uid, to, a, (self.amount, 0), reference, memo).await?;
        Ok((debit, credit))
    }
    async fn record(
        &self,
        c: &mut SqliteConnection,
        p: &Product,
        pos: &Position,
        reward: i64,
    ) -> Result<String> {
        let reference = id();
        let a = &p.asset;
        // Only a reward reinvestment may use this receipt's spot credit.
        let initial = if matches!(self.op, "reward" | "collect") {
            None
        } else {
            Some(self.principal_legs(c, a, &reference).await?)
        };
        let rd = change_recorded(
            c,
            &p.admin,
            "earn_budget",
            a,
            (-reward, 0),
            &reference,
            "活期奖励拨付",
        )
        .await?;
        let rc = change_recorded(
            c,
            self.uid,
            "spot",
            a,
            (reward, 0),
            &reference,
            "活期奖励到账",
        )
        .await?;
        let (debit, credit) = match initial {
            Some(x) => x,
            None => self.principal_legs(c, a, &reference).await?,
        };
        let through = self.time.min(p.ends);
        sqlx::query("INSERT INTO earn_events(id,product,uid,op,nonce,account,amount,reward,principal,paid,carry,through,created,debit,credit,reward_debit,reward_credit)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
         .bind(&reference).bind(&p.id).bind(self.uid).bind(self.op).bind(self.nonce).bind(self.account)
         .bind(self.amount).bind(reward).bind(pos.principal).bind(pos.paid).bind(pos.carry).bind(through).bind(self.time)
         .bind(debit).bind(credit).bind(rd).bind(rc).execute(&mut *c).await?;
        audit(c, self.uid, &format!("earn_{}", self.op), &reference, &p.id).await?;
        Ok(reference)
    }
}
fn legs<'a>(op: &str, w: &'a str) -> Result<(&'a str, &'a str, &'static str)> {
    Ok(match op {
        "publish" => ("funding", "earn_budget", "活期奖励备付"),
        "close" => ("earn_budget", "funding", "活期预算返还"),
        "subscribe" => (w, "earn", "活期申购"),
        "redeem" => ("earn", w, "活期赎回"),
        "mature" => ("earn", "spot", "活期到期转回"),
        "collect" | "reward" => ("spot", "earn", "活期奖励复投"),
        "pause" | "resume" => ("", "", ""),
        _ => return Err(bad("活期操作无效")),
    })
}
fn integer(v: &Value, k: &str) -> Result<i64> {
    v[k].as_i64().ok_or_else(|| bad("请核对产品参数"))
}
async fn publish(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
    time: i64,
) -> Result<String> {
    u.admin()?;
    let coin = asset(v)?;
    native_deposits::asset_available(c, coin).await?;
    let mins = integer(v, "minutes")?;
    ensure((1..=525600).contains(&mins), "请选择 1 分钟至 365 天")?;
    let p = Product {
        id: id(),
        admin: u.id.clone(),
        asset: coin.into(),
        cap: number(v, "cap")?,
        personal: number(v, "personal")?,
        bps: integer(v, "bps")?,
        start: time,
        ends: time + mins * 60,
        budget: number(v, "budget")?,
        enabled: true,
        revision: 1,
        principal: 0,
        paid: 0,
        updated: time,
        closed: None,
    };
    ensure(
        p.required()? == p.budget,
        "奖励预算已变化，请核对额度、期限及利率",
    )?;
    ensure(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM earn_products WHERE asset=? AND closed IS NULL)",
        )
        .bind(coin)
        .fetch_one(&mut *c)
        .await?,
        "该币种已有产品在运行或结算",
    )?;
    ensure(
        balance(c, &u.id, "earn_budget", coin).await? == (0, 0),
        "该币种已有未清算的奖励余额",
    )?;
    sqlx::query("INSERT INTO earn_products(id,asset,admin,cap,personal,bps,start,ends,budget,enabled,revision,principal,paid,updated) VALUES(?,?,?,?,?,?,?,?,?,1,1,0,0,?)")
      .bind(&p.id).bind(coin).bind(&u.id).bind(p.cap).bind(p.personal).bind(p.bps).bind(p.start).bind(p.ends).bind(p.budget).bind(time).execute(&mut *c).await?;
    Action {
        op: "publish",
        uid: &u.id,
        nonce: Some(nonce),
        account: "funding",
        amount: p.budget,
        time,
    }
    .record(c, &p, &Position::default(), 0)
    .await
}

pub async fn command(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    kind: &str,
    nonce: &str,
) -> Result<Value> {
    let time = now();
    let op = kind
        .strip_prefix("earn_")
        .ok_or_else(|| bad("请选择活期业务"))?;
    if op == "auto" {
        return reinvest::authorize(c, u, v, nonce).await;
    }
    let reference = if op == "publish" {
        publish(c, u, v, nonce, time).await?
    } else {
        u.active()?;
        let admin = matches!(op, "pause" | "resume");
        if admin {
            u.admin()?
        } else {
            ensure(u.role == "customer" && u.id != POOL, "仅顾客可操作活期持仓")?
        }
        let mut p = Product::read(c, text(v, "product", 36)?).await?;
        ensure(
            time >= p.updated && time < p.ends,
            "本期已进入结算或时间异常，请刷新",
        )?;
        if admin || matches!(op, "subscribe" | "reinvest") {
            ensure(
                integer(v, "revision")? == p.revision,
                "申购状态已变化，请重新核对",
            )?;
        }
        if admin {
            ensure(p.enabled == (op == "pause"), "当前申购状态已变化")?;
            p.enabled = op == "resume";
            p.revision += 1;
            p.updated = time;
            p.save(c).await?;
            Action {
                op,
                uid: &u.id,
                nonce: Some(nonce),
                account: "funding",
                amount: 0,
                time,
            }
            .record(c, &p, &Position::default(), 0)
            .await?
        } else {
            native_deposits::asset_available(c, &p.asset).await?;
            let (account, amount) = if op == "collect" {
                ("spot", 0)
            } else if op == "reinvest" {
                ensure(
                    v["latest"] == reinvest::latest(c, &p, &u.id).await?.to_string().as_str(),
                    "持仓已变化，请刷新并重新核对",
                )?;
                ("spot", number(v, "amount")?)
            } else {
                (
                    choice(v, "account", &["spot", "funding"])?,
                    number(v, "amount")?,
                )
            };
            let action = Action {
                op,
                uid: &u.id,
                nonce: Some(nonce),
                account,
                amount,
                time,
            };
            let mut pos = Position::read(c, &p.id, &u.id).await?;
            settlement::apply(c, &mut p, &mut pos, action).await?
        }
    };
    history::one(c, &u.id, &reference, false)
        .await?
        .ok_or_else(|| bad("未生成活期凭证"))
}
