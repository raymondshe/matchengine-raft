//! Customer-to-customer settlement. A code identifies a request, never authority to debit.
use crate::{api, auth, core::*, withdrawals};
use auth::action_mail::{Binding, Issue};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

mod evidence;
mod history;
pub mod refund;
pub use evidence::{install, ledger};
pub use history::{admin, mine, support_card};
type Reply = Result<Json<Value>>;
const PURPOSE: &str = "wallet_pay";
const DOMAIN: &str = "funding-payment-v1";
const PREFIX: &str = "XLP1-";

pub(crate) fn parse_code(raw: &str) -> Result<&str> {
    let key = raw
        .strip_prefix(PREFIX)
        .ok_or_else(|| bad("请使用本站的站内收款码"))?;
    ensure(
        key.len() == 36 && uuid::Uuid::parse_str(key).is_ok_and(|id| id.to_string() == key),
        "收款码格式无效",
    )?;
    Ok(key)
}
fn customer(u: &User) -> Result<()> {
    ensure(u.role == "customer" && u.id != POOL, "仅限顾客资金账户")
}
pub async fn create(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    customer(u)?;
    u.active()?;
    let coin = asset(v)?;
    let amount = number(v, "amount")?;
    let t = now();
    let active:i64=sqlx::query_scalar("SELECT count(*) FROM pay_requests r WHERE r.recipient=? AND cancelled IS NULL AND expires>? AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=r.id)")
        .bind(&u.id).bind(t).fetch_one(&mut *c).await?;
    ensure(
        active < 10,
        "最多同时保留 10 个待收款码，请先取消不用的收款码",
    )?;
    let key = id();
    sqlx::query(
        "INSERT INTO pay_requests(id,recipient,asset,amount,created,expires) VALUES(?,?,?,?,?,?)",
    )
    .bind(&key)
    .bind(&u.id)
    .bind(coin)
    .bind(amount)
    .bind(t)
    .bind(t + 1800)
    .execute(&mut *c)
    .await?;
    audit(c, &u.id, "pay_request", &key, "生成站内收款码").await?;
    Ok(json!({"id":key,"recipient":u.id,"amount":fmt(amount),"asset":coin,"expires":t+1800}))
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    customer(u)?;
    let key = text(v, "id", 36)?;
    let t = now();
    let n=sqlx::query("UPDATE pay_requests SET cancelled=?1 WHERE id=?2 AND recipient=?3 AND cancelled IS NULL AND created<=?1 AND expires>?1 AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=?2)")
        .bind(t).bind(key).bind(&u.id).execute(&mut *c).await?.rows_affected();
    ensure(n == 1, "收款码不存在或已结束，请刷新记录")?;
    audit(c, &u.id, "pay_cancel", key, "取消站内收款码").await?;
    Ok(json!({"id":key,"state":"cancelled","cancelled":t}))
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    id: String,
    recipient: String,
    asset: String,
    amount: String,
    expires: i64,
}
impl Terms {
    fn fingerprint(&self) -> String {
        digest(json!([DOMAIN, self]).to_string().as_bytes())
    }
    fn from_row(r: &SqliteRow) -> Self {
        Self {
            id: r.get("id"),
            recipient: r.get("recipient"),
            asset: r.get("asset"),
            amount: fmt(r.get("amount")),
            expires: r.get("expires"),
        }
    }
    async fn open(c: &mut SqliteConnection, key: &str) -> Result<Self> {
        let r=sqlx::query("SELECT p.* FROM pay_requests p JOIN users u ON u.id=p.recipient WHERE p.id=?1 AND p.cancelled IS NULL AND p.created<=?2 AND p.expires>?2
            AND u.role='customer' AND u.id<>'@reserve' AND u.frozen=0 AND u.banned=0 AND NOT EXISTS(SELECT 1 FROM pay_receipts WHERE id=?1)")
            .bind(key).bind(now()).fetch_optional(c).await?.ok_or_else(||bad("收款码无效、已结束或收款账户不可用，请核对收付记录"))?;
        Ok(Self::from_row(&r))
    }
    async fn check(&self, c: &mut SqliteConnection, u: &User) -> Result<i64> {
        u.active()?;
        customer(u)?;
        ensure(self.recipient != u.id, "不能给自己的收款码付款")?;
        ensure(
            Self::open(c, &self.id).await? == *self,
            "收款人、币种、金额或有效期与原收款码不符",
        )?;
        debit_policy(c, u, &self.asset, fixed(&self.amount)?).await
    }
}
async fn debit_policy(c: &mut SqliteConnection, u: &User, asset: &str, amount: i64) -> Result<i64> {
    let (revision, blocked, until) = policy(c, u).await?;
    ensure(!blocked, "已开启提币白名单，站内付款受限")?;
    ensure(until == 0, "账户仍在资金保护期，暂不能站内付款")?;
    crate::outbound::allow(c, &u.id, asset, amount).await?;
    crate::native_deposits::asset_available(c, asset).await?;
    if asset == "USDT" {
        for network in ["ERC20", "TRC20"] {
            crate::native_deposits::network_available(c, network).await?;
        }
    }
    ensure(
        balance(c, &u.id, "funding", asset).await?.0 >= amount,
        "资金账户可用余额不足，请先划入",
    )?;
    Ok(revision)
}
async fn policy(c: &mut SqliteConnection, u: &User) -> Result<(i64, bool, i64)> {
    let (revision, enabled, hold): (i64, bool, i64) = sqlx::query_as(
        "SELECT revision,enabled,hold_until FROM withdrawal_book_settings WHERE uid=?",
    )
    .bind(&u.id)
    .fetch_optional(&mut *c)
    .await?
    .unwrap_or_default();
    let until = withdrawals::cooldown(c, &u.id).await?.max(hold);
    Ok((revision, enabled, if until > now() { until } else { 0 }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ById {
    id: String,
}
pub async fn picture(State(a): State<App>, h: HeaderMap, Query(q): Query<ById>) -> Reply {
    let owner = auth::user(&mut *a.db.acquire().await?, &h).await?;
    customer(&owner)?;
    owner.active()?;
    auth::rate(&a, format!("wallet-code/{}", owner.id), 100)?;
    ensure(q.id.len() == 36, "收款码格式无效")?;
    let code = format!("{PREFIX}{}", q.id);
    parse_code(&code)?;
    let png = crate::c2c_payees::qr::picture(code.clone()).await?;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let terms = Terms::open(&mut tx, &q.id).await?;
    ensure(
        u.id == owner.id && terms.recipient == u.id,
        "只能打开自己的收款码",
    )?;
    Ok(Json(
        json!({"owner":u.id,"terms":terms,"code":code,"mime":"image/png","base64":png,"serverNow":now()}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    code: String,
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Lookup>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    u.active()?;
    auth::rate(&a, format!("wallet-preview/{}", u.id), 80)?;
    let terms = Terms::open(&mut tx, parse_code(v.code.trim())?).await?;
    ensure(terms.recipient != u.id, "不能给自己的收款码付款")?;
    let nick: String = sqlx::query_scalar("SELECT nick FROM users WHERE id=?")
        .bind(&terms.recipient)
        .fetch_one(&mut *tx)
        .await?;
    let free = balance(&mut tx, &u.id, "funding", &terms.asset).await?.0;
    let (_, blocked, until) = policy(&mut tx, &u).await?;
    Ok(Json(
        json!({"owner":u.id,"terms":terms,"recipientName":nick,"available":fmt(free),"whitelist":blocked,"holdUntil":until,
        "sufficient":free>=fixed(&terms.amount)?,"serverNow":now()}),
    ))
}
fn verification(mut out: Json<Value>, a: &App, u: &User, q: &Terms, factor: bool) -> Json<Value> {
    out.0["authenticatorRequired"] = json!(factor);
    out.0["delivery"] = json!(a.mail.mode());
    out.0["owner"] = json!(u.id);
    out.0["terms"] = json!(q);
    out.0["expires"] = json!(q.expires.min(out.0["expires"].as_i64().unwrap_or(0)));
    out
}
pub async fn challenge(State(a): State<App>, h: HeaderMap, Json(q): Json<Terms>) -> Reply {
    let key = api::command_nonce(&h)?;
    let fingerprint = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = history::stored(&mut tx, &u, key, &fingerprint).await? {
        return Ok(Json(json!({"owner":u.id,"item":r})));
    }
    q.check(&mut tx, &u).await?;
    let binding = Binding::new(&mut tx, &h, &u, key, &fingerprint, PURPOSE, DOMAIN).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let letter = match binding.issue(&mut tx, &a, &u).await? {
        Issue::Ready(r) => return Ok(verification(r, &a, &u, &q, factor)),
        Issue::Send(l) => l,
    };
    tx.commit().await?;
    let description = format!(
        "你正在从资金账户向另一位顾客付款。\r\n收款 UID {}\r\n付款数量 {} {}\r\n手续费 0\r\n收款单号 {}\r\n\r\n验证码 {}\r\n付款会立即到账。请核对完整 UID 和数量，切勿向任何人提供验证码。仅用于本次站内付款，10 分钟内有效，收款单结束后失效。",
        q.recipient, q.amount, q.asset, q.id, letter.code
    );
    binding
        .deliver(&a, &letter, "站内付款确认", description)
        .await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "当前会话已变化")?;
    q.check(&mut tx, &current).await?;
    let live = Binding::new(&mut tx, &h, &current, key, &fingerprint, PURPOSE, DOMAIN).await?;
    ensure(
        live.generation() == binding.generation(),
        "设备已变更，请重新确认",
    )?;
    let out = binding.ready(&mut tx, &letter).await?;
    tx.commit().await?;
    Ok(verification(out, &a, &u, &q, factor))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Authorization {
    terms: Terms,
    challenge: String,
    code: String,
    #[serde(default)]
    authenticator_code: String,
}
pub async fn confirm(State(a): State<App>, h: HeaderMap, Json(v): Json<Authorization>) -> Reply {
    let q = &v.terms;
    let key = api::command_nonce(&h)?;
    let fingerprint = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = history::stored(&mut tx, &u, key, &fingerprint).await? {
        return Ok(Json(r));
    }
    let policy = q.check(&mut tx, &u).await?;
    let binding = Binding::new(&mut tx, &h, &u, key, &fingerprint, PURPOSE, DOMAIN).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let mail = auth::Login::mail_code(v.challenge.clone(), v.code);
    if let Some(error) = binding
        .authorize(&mut tx, &a, &u, &mail, &v.authenticator_code)
        .await?
    {
        tx.commit().await?;
        return Err(error);
    }
    post(
        &mut tx,
        &u,
        q,
        key,
        &fingerprint,
        &v.challenge,
        binding.generation(),
        factor,
        policy,
    )
    .await?;
    let receipt = history::stored(&mut tx, &u, key, &fingerprint)
        .await?
        .ok_or_else(|| bad("缺少付款回执"))?;
    tx.commit().await?;
    Ok(Json(receipt))
}
async fn post(
    c: &mut SqliteConnection,
    u: &User,
    q: &Terms,
    key: &str,
    fingerprint: &str,
    challenge: &str,
    generation: i64,
    factor: bool,
    policy: i64,
) -> Result<()> {
    let amount = fixed(&q.amount)?;
    let debit = change_recorded(
        &mut *c,
        &u.id,
        "funding",
        &q.asset,
        (-amount, 0),
        &q.id,
        "站内付款",
    )
    .await?;
    let credit = change_recorded(
        &mut *c,
        &q.recipient,
        "funding",
        &q.asset,
        (amount, 0),
        &q.id,
        "站内收款",
    )
    .await?;
    let t = now();
    ensure(t < q.expires, "收款码已过期")?;
    sqlx::query("INSERT INTO pay_receipts(id,sender,recipient,nonce,fingerprint,challenge,generation,factor,policy_revision,debit,credit,created)
          VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&q.id).bind(&u.id).bind(&q.recipient).bind(key).bind(fingerprint)
        .bind(challenge).bind(generation).bind(factor).bind(policy).bind(debit).bind(credit).bind(t)
        .execute(&mut *c).await?;
    audit(&mut *c, &u.id, "wallet_pay", &q.id, "站内付款已到账").await?;

    Ok(())
}
pub async fn receipt(State(a): State<App>, h: HeaderMap, Json(q): Json<Terms>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    let item = history::stored(&mut tx, &u, api::command_nonce(&h)?, &q.fingerprint()).await?;
    Ok(Json(json!({"owner":u.id,"item":item})))
}
