//! Retrospective, fully funded rewards for holding XLAN. No XLAN debit, lien
//! or supply change. Only a confirmed, signed snapshot may reserve funds.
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
mod history;
mod settlement;
mod weights;
pub use evidence::{install, ledger};
pub use history::{basis, campaigns, receipts, support_card};
pub use settlement::worker;
use weights::{Plan, Share, Window};
type Reply = Result<Json<Value>>;
const COINS: [&str; 5] = ["USDT", "BTC", "ETH", "BNB", "SOL"];
const SUPPLY: i64 = crate::trade::commissions::xlan::CAP;
const VAULT: &str = "xlan_pool";
const AGE: i64 = 120_000;
const POST: &str = "xlan_drop_publish";
const FUND: &str = "持币空投备付";
const REWARD: &str = "持币空投奖励";
const REFUND: &str = "持币空投余数退回";

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    owner: String,
    asset: String,
    budget: String,
    cap: String,
    start_ms: i64,
    end_ms: i64,
    expires_ms: i64,
    through: String,
    previous: String,
    holders: i64,
    recipients: i64,
    total_weight: String,
    planned: String,
    refund: String,
    largest: String,
    commitment: String,
}
impl Terms {
    fn build(owner: &str, asset: &str, w: Window, previous: i64, plan: &Plan) -> Self {
        Self {
            owner: owner.to_owned(),
            asset: asset.to_owned(),
            budget: fmt(w.budget),
            cap: fmt(w.cap),
            start_ms: w.start,
            end_ms: w.end,
            expires_ms: w.end + AGE,
            through: w.through.to_string(),
            previous: previous.to_string(),
            holders: plan.rows.len() as i64,
            recipients: plan.recipients,
            total_weight: plan.total.to_string(),
            planned: fmt(plan.pay),
            refund: fmt(w.budget - plan.pay),
            largest: fmt(plan.largest),
            commitment: plan.hash.clone(),
        }
    }
    fn window(&self) -> Result<Window> {
        let w = Window {
            start: self.start_ms,
            end: self.end_ms,
            through: self.through.parse().unwrap_or_default(),
            budget: fixed(&self.budget)?,
            cap: fixed(&self.cap)?,
        };
        w.check()?;
        ensure(
            COINS.contains(&self.asset.as_str())
                && w.end.checked_add(AGE) == Some(self.expires_ms)
                && self.holders >= self.recipients
                && self.recipients >= 1
                && fixed(&self.planned)? + nonnegative_fixed(&self.refund)? == w.budget,
            "空投试算参数不符",
        )?;
        Ok(w)
    }
    fn verify(&self, w: Window, plan: &Plan) -> Result<()> {
        let prev = self
            .previous
            .parse::<i64>()
            .map_err(|_| bad("空投版本不符"))?;
        ensure(
            prev >= 0 && &Self::build(&self.owner, &self.asset, w, prev, plan) == self,
            "空投分配与历史持仓快照不一致",
        )
    }
    fn public(&self) -> Value {
        let mut v = json!(self);
        for k in ["owner", "previous", "expiresMs"] {
            v.as_object_mut().unwrap().remove(k);
        }
        v
    }
}
fn seal(terms: &Terms) -> Vec<u8> {
    json!(["xlan-distribution/1", terms])
        .to_string()
        .into_bytes()
}
fn read_terms(raw: &str) -> Result<Terms> {
    serde_json::from_str(raw).map_err(|_| bad("空投历史条款不可用"))
}
async fn eligible(c: &mut SqliteConnection, u: &User, asset: &str, budget: i64) -> Result<i64> {
    u.admin()?;
    ensure(COINS.contains(&asset), "不支持该奖励资产")?;
    ensure(
        auth::protection::outbound_until(c, &u.id).await? == 0,
        "账户处于恢复保护期，暂停发布空投",
    )?;
    native_deposits::asset_available(c, asset).await?;
    ensure(
        balance(c, &u.id, "funding", asset).await?.0 >= budget,
        "管理员资金账户可用余额不足",
    )?;
    let (prev,busy):(i64,bool)=sqlx::query_as("SELECT COALESCE(MAX(seq),0),COALESCE(MAX(completed_ms IS NULL),0) FROM xlan_drops WHERE asset=?")
 .bind(asset).fetch_one(&mut *c).await?;
    ensure(
        !busy && balance(c, &u.id, VAULT, asset).await? == (0, 0),
        "该币种还有空投待结算",
    )?;
    Ok(prev)
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    auth::rate(&a, format!("xlan-preview:{}", u.id), 30)?;
    ensure(
        v.as_object().is_some_and(|o| o.len() == 4),
        "请核对空投字段",
    )?;
    let asset = choice(&v, "asset", &COINS)?;
    let budget = number(&v, "budget")?;
    let cap = number(&v, "cap")?;
    ensure(cap <= SUPPLY, "计入上限不能超过星澜币发行上限")?;
    let hours = v["hours"].as_i64().unwrap_or(0);
    ensure(
        matches!(hours, 1 | 24 | 168 | 720),
        "请选择近 1 小时、1 天、7 天或 30 天",
    )?;
    let previous = eligible(&mut tx, &u, asset, budget).await?;
    // This flag only controls the prompt. The command checks the current
    // enrollment again inside the same writer transaction as the debit.
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let end = now_ms();
    let through = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(seq),0) FROM xlan_settlements WHERE delta<>0",
    )
    .fetch_one(&mut *tx)
    .await?;
    ensure(
        through > 0,
        "尚无持币记录。请先核对费率和顾客的 XLAN 获得记录",
    )?;
    let w = Window {
        start: end - hours * 3_600_000,
        end,
        through,
        budget,
        cap,
    };
    let plan = weights::read(&mut tx, w).await?;
    let t = Terms::build(&u.id, asset, w, previous, &plan);
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&t)).as_ref());
    let now = now_ms();
    ensure(now < t.expires_ms, "试算超过有效时间，请重试")?;
    Ok(Json(
        json!({"serverMs":now,"terms":t,"stamp":stamp,"authenticatorRequired":factor}),
    ))
}
fn ack(key: &str, seq: i64, t: &Terms, at: i64, debit: i64, reserve: i64) -> Value {
    json!({"id":key,"seq":seq.to_string(),"terms":t,"createdMs":at,"owner":t.owner,"debit":debit.to_string(),"reserve":reserve.to_string()})
}
async fn send(
    c: &mut SqliteConnection,
    from: (&str, &str),
    to: (&str, &str),
    asset: &str,
    n: i64,
    key: &str,
    reason: &str,
) -> Result<(Option<i64>, Option<i64>)> {
    ensure(n >= 0, "空投金额异常")?;
    let debit = change_recorded(c, from.0, from.1, asset, (-n, 0), key, reason).await?;
    let credit = change_recorded(c, to.0, to.1, asset, (n, 0), key, reason).await?;
    Ok((debit, credit))
}
pub async fn publish(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    u.admin()?;
    let t: Terms = serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算空投"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        t.owner == u.id
            && v == &json!({"kind":POST,"terms":t,"stamp":stamp})
            && hmac::verify(
                &a.market_cursor_key,
                &seal(&t),
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "空投签名不符，请重新试算",
    )?;
    let w = t.window()?;
    let created = now_ms();
    ensure(
        (w.end..t.expires_ms).contains(&created),
        "空投试算已过期，请重新试算",
    )?;
    let prev = eligible(c, u, &t.asset, w.budget).await?;
    ensure(
        prev.to_string() == t.previous,
        "该币种已发布新一期，请先核对记录",
    )?;
    let key = id();
    let (Some(debit), Some(reserve)) = send(
        c,
        (&u.id, "funding"),
        (&u.id, VAULT),
        &t.asset,
        w.budget,
        &key,
        FUND,
    )
    .await?
    else {
        return Err(bad("空投备付失败"));
    };
    let seq=sqlx::query("INSERT INTO xlan_drops(id,sponsor,asset,terms,stamp,nonce,created_ms,budget,debit,reserve) VALUES(?,?,?,?,?,?,?,?,?,?)")
 .bind(&key).bind(&u.id).bind(&t.asset).bind(v["terms"].to_string()).bind(stamp).bind(nonce).bind(created).bind(w.budget).bind(debit).bind(reserve)
 .execute(&mut *c).await?.last_insert_rowid();
    audit(c, &u.id, POST, &key, &t.commitment).await?;
    Ok(ack(&key, seq, &t, created, debit, reserve))
}
// A disconnected client can atomically recover the exact operation or preclude
// late arrival of an unacknowledged POST before creating another distribution.
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(v["kind"] == POST, "仅能核对空投发布请求")?;
    let expected = digest(v.to_string().as_bytes());
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    u.admin()?;
    let tag = format!("drop-abandoned/{expected}");
    let item = match session.record {
        Some((key, _)) if key == tag => None,
        Some((key, body)) => Some(crate::api::stored_result(&key, &body, &expected)?),
        None => {
            auth::rate(&a, format!("xlan-resolution:{}", u.id), 48)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
