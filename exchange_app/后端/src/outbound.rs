//! Customer-selected limits on exits from custody. Escrowed obligations keep
//! their original authorization. A debit and its limit event commit together.
use crate::{api, auth, core::*};
use auth::action_mail::{Binding, Issue};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod evidence;
mod history;
pub use evidence::{install, ledger};
pub use history::{card, list, usage};
type Reply = Result<Json<Value>>;
const DOMAIN: &str = "outbound-policy-v1";
const PURPOSE: &str = "outbound_rule";
const DAY: i64 = 86_400;
const ASSETS: [&str; 5] = ["USDT", "BTC", "ETH", "BNB", "SOL"];

async fn locked_until(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT ends FROM outbound_latest WHERE uid=? AND asset='ALL' AND ends>unixepoch()",
    )
    .bind(uid)
    .fetch_optional(c)
    .await?
    .unwrap_or(0))
}
pub async fn unlocked(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    ensure(
        locked_until(c, uid).await? == 0,
        "已锁定转出，请在转出保护中查看解除时间",
    )
}
async fn room(c: &mut SqliteConnection, uid: &str, coin: &str) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar("SELECT room FROM outbound_room WHERE uid=? AND asset=?")
            .bind(uid)
            .bind(coin)
            .fetch_optional(c)
            .await?,
    )
}
pub async fn allow(c: &mut SqliteConnection, uid: &str, coin: &str, qty: i64) -> Result<()> {
    unlocked(c, uid).await?;
    ensure(
        room(c, uid, coin).await?.is_none_or(|max| qty <= max),
        "超出个人 24 小时转出限额，请在转出保护中查看用量",
    )
}
pub async fn sale_cap(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    if locked_until(c, uid).await? > 0 {
        return Ok(0);
    }
    Ok(room(c, uid, "USDT").await?.unwrap_or(MAX_FIXED) / 100 * 100)
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    revision: String,
    asset: String,
    action: String,
    amount: String,
    days: i64,
}
#[derive(Default, Clone, Copy, PartialEq, Debug)]
struct Rule {
    prior: Option<i64>,
    amount: Option<i64>,
    starts: i64,
    ends: i64,
}
impl Rule {
    fn read(r: &SqliteRow) -> Self {
        Self {
            prior: r.get("prior"),
            amount: r.get("amount"),
            starts: r.get("starts"),
            ends: r.get("ends"),
        }
    }
    fn cap(self, at: i64) -> Option<i64> {
        if self.starts > at {
            self.prior
        } else {
            self.amount
        }
    }
    fn describe(self, q: &Terms, at: i64) -> String {
        if self.ends > 0 {
            return format!("锁定所有币种的转出 {} 天，到期前无法提前解除。", q.days);
        }
        if q.action == "cancel" {
            return format!("撤销尚未生效的 {} 限额变更，保留原限额。", q.asset);
        }
        let effect = if self.starts > at {
            "24 小时后"
        } else {
            "立即"
        };
        match self.amount {
            Some(v) => format!(
                "{effect}将 {} 的滚动 24 小时转出限额设为 {} {}。",
                q.asset,
                fmt(v),
                q.asset
            ),
            None => format!("24 小时后取消 {} 个人转出限额。", q.asset),
        }
    }
}
impl Terms {
    fn fingerprint(&self) -> String {
        digest(json!([DOMAIN, self]).to_string().as_bytes())
    }
    fn plan(&self, rev: i64, last: Rule, t: i64) -> Result<Rule> {
        ensure(
            self.revision == rev.to_string(),
            "保护设置已变化，请刷新后重试",
        )?;
        if self.action == "lock" {
            ensure(
                self.asset == "ALL" && self.amount.is_empty() && (1..=7).contains(&self.days),
                "请选择 1 至 7 天的全币种锁定",
            )?;
            ensure(last.ends <= t, "转出仍在锁定期")?;
            return Ok(Rule {
                starts: t,
                ends: t + self.days * DAY,
                ..Default::default()
            });
        }
        ensure(
            ASSETS.contains(&self.asset.as_str()) && self.days == 0,
            "请检查币种和限额操作",
        )?;
        let prior = last.cap(t);
        if self.action == "cancel" {
            ensure(
                self.amount.is_empty() && last.starts > t,
                "当前没有待生效的变更",
            )?;
            return Ok(Rule {
                prior,
                amount: prior,
                starts: t,
                ends: 0,
            });
        }
        ensure(
            self.action == "limit" && last.starts <= t,
            "请先撤销待生效的变更",
        )?;
        let amount = if self.amount == "none" {
            None
        } else {
            let n = nonnegative_fixed(&self.amount)?;
            ensure(fmt(n) == self.amount, "请使用标准十进制限额，最多八位小数")?;
            Some(n)
        };
        ensure(prior != amount, "与当前个人限额相同")?;
        let delayed = prior.is_some_and(|old| amount.is_none_or(|next| next > old));
        Ok(Rule {
            prior,
            amount,
            starts: t + if delayed { DAY } else { 0 },
            ends: 0,
        })
    }
    async fn check(&self, c: &mut SqliteConnection, u: &User, t: i64) -> Result<(i64, Rule)> {
        u.active()?;
        let rev = revision(c, &u.id).await?;
        let last = latest(c, &u.id, &self.asset).await?;
        Ok((rev + 1, self.plan(rev, last, t)?))
    }
}
async fn revision(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE(MAX(revision),0) FROM outbound_rules WHERE uid=?")
            .bind(uid)
            .fetch_one(c)
            .await?,
    )
}
async fn latest(c: &mut SqliteConnection, uid: &str, coin: &str) -> Result<Rule> {
    Ok(sqlx::query(
        "SELECT * FROM outbound_rules WHERE uid=? AND asset=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(uid)
    .bind(coin)
    .fetch_optional(c)
    .await?
    .as_ref()
    .map(Rule::read)
    .unwrap_or_default())
}
fn customer(u: &User) -> Result<()> {
    if u.role != "customer" || u.id == POOL {
        return Err(denied("仅限顾客设置本人转出保护"));
    }
    Ok(())
}
async fn stored(
    c: &mut SqliteConnection,
    u: &User,
    key: &str,
    fingerprint: &str,
) -> Result<Option<Value>> {
    customer(u)?;
    let r = sqlx::query("SELECT * FROM outbound_rules WHERE uid=? AND nonce=?")
        .bind(&u.id)
        .bind(key)
        .fetch_optional(&mut *c)
        .await?;
    if let Some(r) = r {
        ensure(
            r.get::<&str, _>("fingerprint") == fingerprint,
            "操作编号与上次设置不一致",
        )?;
        return Ok(Some(history::item(&r)));
    }
    Ok(None)
}
async fn closed(c: &mut SqliteConnection, uid: &str, key: &str, fp: &str) -> Result<bool> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT fingerprint FROM outbound_void WHERE uid=? AND nonce=?")
            .bind(uid)
            .bind(key)
            .fetch_optional(c)
            .await?;
    ensure(
        row.as_deref().is_none_or(|v| v == fp),
        "操作编号已用于另一笔核对",
    )?;
    Ok(row.is_some())
}
async fn open(c: &mut SqliteConnection, uid: &str, key: &str, fp: &str) -> Result<()> {
    if closed(c, uid, key, fp).await? {
        return Err(Error(
            StatusCode::CONFLICT,
            "本次请求已关闭，请重新核对".into(),
        ));
    }
    Ok(())
}
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(q): Json<Terms>) -> Reply {
    let key = api::command_nonce(&h)?;
    let fp = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let found = stored(&mut tx, &u, key, &fp).await?;
    if found.is_none() && !closed(&mut tx, &u.id, key, &fp).await? {
        sqlx::query("INSERT INTO outbound_void(uid,nonce,fingerprint,created) VALUES(?,?,?,?)")
            .bind(&u.id)
            .bind(key)
            .bind(&fp)
            .bind(now())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(Json(
        json!({"owner":u.id,"item":found,"closed":found.is_none()}),
    ))
}
fn verification(
    mut r: Json<Value>,
    a: &App,
    u: &User,
    q: &Terms,
    factor: bool,
    description: &str,
) -> Json<Value> {
    r.0["owner"] = json!(u.id);
    r.0["terms"] = json!(q);
    r.0["delivery"] = json!(a.mail.mode());
    r.0["authenticatorRequired"] = json!(factor);
    r.0["description"] = json!(description);
    r
}
pub async fn challenge(State(a): State<App>, h: HeaderMap, Json(q): Json<Terms>) -> Reply {
    let key = api::command_nonce(&h)?;
    let fp = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = stored(&mut tx, &u, key, &fp).await? {
        return Ok(Json(json!({"owner":u.id,"item":r})));
    }
    open(&mut tx, &u.id, key, &fp).await?;
    let t = now();
    let (_, rule) = q.check(&mut tx, &u, t).await?;
    let description = rule.describe(&q, t);
    let binding = Binding::new(&mut tx, &h, &u, key, &fp, PURPOSE, DOMAIN).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let letter = match binding.issue(&mut tx, &a, &u).await? {
        Issue::Ready(r) => return Ok(verification(r, &a, &u, &q, factor, &description)),
        Issue::Send(l) => l,
    };
    tx.commit().await?;
    let message = format!(
        "{description}\r\n范围包括链上提币（含费用）、站内付款和新建 C2C 卖单。已托管的订单仍可完成。\r\n\r\n验证码 {}\r\n仅用于本次设置，10 分钟内有效。请勿向任何人提供验证码。",
        letter.code
    );
    binding
        .deliver(&a, &letter, "转出保护变更", message)
        .await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "当前会话已变化")?;
    open(&mut tx, &u.id, key, &fp).await?;
    q.check(&mut tx, &current, now()).await?;
    let live = Binding::new(&mut tx, &h, &current, key, &fp, PURPOSE, DOMAIN).await?;
    ensure(
        live.generation() == binding.generation(),
        "设备已变更，请重新确认",
    )?;
    let out = binding.ready(&mut tx, &letter).await?;
    tx.commit().await?;
    Ok(verification(out, &a, &u, &q, factor, &description))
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
    let key = api::command_nonce(&h)?;
    let q = &v.terms;
    let fp = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = stored(&mut tx, &u, key, &fp).await? {
        return Ok(Json(json!({"owner":u.id,"item":r})));
    }
    open(&mut tx, &u.id, key, &fp).await?;
    q.check(&mut tx, &u, now()).await?;
    let binding = Binding::new(&mut tx, &h, &u, key, &fp, PURPOSE, DOMAIN).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let mail = auth::Login::mail_code(v.challenge.clone(), v.code);
    if let Some(error) = binding
        .authorize(&mut tx, &a, &u, &mail, &v.authenticator_code)
        .await?
    {
        tx.commit().await?;
        return Err(error);
    }
    let t = now();
    let (seq, r) = q.check(&mut tx, &u, t).await?;
    let reference = id();
    let row=sqlx::query("INSERT INTO outbound_rules(id,uid,revision,asset,action,prior,amount,starts,ends,created,after_event,nonce,fingerprint,challenge,generation,factor,request)
 VALUES(?,?,?,?,?,?,?,?,?,?,(SELECT COALESCE(MAX(seq),0) FROM outbound_events),?,?,?,?,?,?) RETURNING *")
 .bind(&reference).bind(&u.id).bind(seq).bind(&q.asset).bind(&q.action).bind(r.prior).bind(r.amount).bind(r.starts).bind(r.ends).bind(t)
 .bind(key).bind(&fp).bind(&v.challenge).bind(binding.generation()).bind(factor).bind(json!(q).to_string()).fetch_one(&mut *tx).await?;
    audit(&mut tx, &u.id, PURPOSE, &reference, "本人修改转出保护").await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":history::item(&row)})))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn request(rev: i64, amount: &str) -> Terms {
        Terms {
            revision: rev.to_string(),
            action: "limit".into(),
            asset: "USDT".into(),
            amount: amount.into(),
            days: 0,
        }
    }
    #[test]
    fn raising_removal_and_cancellation_at_boundary() {
        let now = 1764400000;
        let first = request(0, "0").plan(0, Rule::default(), now).unwrap();
        let second = request(1, "1").plan(1, first, now).unwrap();
        assert_eq!(second.cap(now + DAY - 1), Some(0));
        assert_eq!(second.cap(now + DAY), Some(SCALE));
        let mut cancel = request(2, "");
        cancel.action = "cancel".into();
        assert_eq!(
            cancel.plan(2, second, now + DAY - 1).unwrap().amount,
            Some(0)
        );
        assert!(cancel.plan(2, second, now + DAY).is_err());
        let removal = request(2, "none").plan(2, second, now + DAY).unwrap();
        assert_eq!(removal.cap(now + DAY * 2 - 1), Some(SCALE));
        assert_eq!(removal.cap(now + DAY * 2), None);
        assert_eq!(
            request(3, "0")
                .plan(3, removal, now + DAY * 2)
                .unwrap()
                .starts,
            now + DAY * 2
        );
    }
    #[test]
    fn lock_has_no_early_release_or_shortening() {
        let now = 1700000000;
        let mut lock = request(0, "");
        lock.asset = "ALL".into();
        lock.action = "lock".into();
        lock.days = 7;
        let active = lock.plan(0, Rule::default(), now).unwrap();
        lock.revision = "1".into();
        lock.days = 1;
        assert!(lock.plan(1, active, active.ends - 1).is_err());
        assert!(lock.plan(1, active, active.ends).is_ok());
        lock.action = "cancel".into();
        lock.days = 0;
        assert!(lock.plan(1, active, now).is_err());
    }
}
