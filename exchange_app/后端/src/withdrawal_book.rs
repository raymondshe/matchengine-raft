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
pub mod audit;
type Reply = Result<Json<Value>>;
const MAX_LISTED: i64 = 200;
const PURPOSE: &str = "withdrawal_address";
const DOMAIN: &str = "withdrawal-address-v1";
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Policy {
    revision: i64,
    enabled: bool,
    lock_hours: i64,
    hold_until: i64,
}
pub(super) async fn policy(c: &mut SqliteConnection, uid: &str) -> Result<Policy> {
    let row = sqlx::query(
        "SELECT revision,enabled,lock_hours,hold_until FROM withdrawal_book_settings WHERE uid=?",
    )
    .bind(uid)
    .fetch_optional(c)
    .await?;
    Ok(row
        .map(|r| Policy {
            revision: r.get("revision"),
            enabled: r.get("enabled"),
            lock_hours: r.get("lock_hours"),
            hold_until: r.get("hold_until"),
        })
        .unwrap_or_default())
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Fields {
    network: String,
    asset: String,
    address: String,
    label: String,
    listed: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    seq: i64,
    id: String,
    #[serde(flatten)]
    fields: Fields,
    listed_at: Option<i64>,
    removed: bool,
}
impl Entry {
    fn row(r: SqliteRow) -> Self {
        let at = r.get::<Option<i64>, _>("listed_at");
        Self {
            seq: r.get("seq"),
            id: r.get("id"),
            listed_at: at,
            removed: r.get("removed"),
            fields: Fields {
                network: r.get("network"),
                asset: r.get("asset"),
                address: r.get("address"),
                label: r.get("label"),
                listed: at.is_some(),
            },
        }
    }
}
pub struct Permission {
    policy: Policy,
    entry: Option<Entry>,
    at: i64,
}
fn mature(listed_at: i64, hours: i64, at: i64) -> bool {
    listed_at.checked_add(hours * 3600).is_some_and(|t| t <= at)
}
pub async fn allowed(
    c: &mut SqliteConnection,
    uid: &str,
    n: &str,
    asset: &str,
    to: &str,
) -> Result<Permission> {
    let policy = policy(c, uid).await?;
    let at = now();
    ensure(policy.hold_until <= at, "关闭白名单后的提币保护期尚未结束")?;
    let entry = if policy.enabled {
        let r=sqlx::query("SELECT * FROM withdrawal_book_entries WHERE uid=? AND network=? AND address=? AND asset IN (?, '*') AND removed=0 AND listed_at IS NOT NULL ORDER BY listed_at,CASE WHEN asset=? THEN 0 ELSE 1 END,seq LIMIT 1").bind(uid).bind(n).bind(to).bind(asset).bind(asset).fetch_optional(&mut *c).await?.ok_or_else(||bad("此网络和币种的收款地址尚未加入提币白名单"))?;
        let entry = Entry::row(r);
        ensure(
            entry
                .listed_at
                .is_some_and(|t| mature(t, policy.lock_hours, at)),
            "新加入的提币白名单地址仍在锁定期",
        )?;
        Some(entry)
    } else {
        None
    };
    Ok(Permission { policy, entry, at })
}
impl Permission {
    pub async fn record(&self, c: &mut SqliteConnection, uid: &str, wid: &str) -> Result<()> {
        let e = self.entry.as_ref();
        sqlx::query("INSERT INTO withdrawal_book_receipts(wid,uid,revision,enabled,lock_hours,entry,asset_scope,label,listed_at,checked_at) VALUES(?,?,?,?,?,?,?,?,?,?)")
            .bind(wid).bind(uid).bind(self.policy.revision).bind(self.policy.enabled).bind(self.policy.lock_hours).bind(e.map(|x|x.id.as_str())).bind(e.map(|x|x.fields.asset.as_str())).bind(e.map(|x|x.fields.label.as_str())).bind(e.and_then(|x|x.listed_at)).bind(self.at).execute(c).await?;
        Ok(())
    }
}
#[derive(Deserialize)]
struct Terms {
    revision: i64,
    #[serde(flatten)]
    action: Action,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Settings {
        enabled: bool,
        #[serde(rename = "lockHours")]
        lock_hours: i64,
    },
    Add {
        entry: Fields,
    },
    Edit {
        id: String,
        entry: Fields,
    },
    Remove {
        id: String,
    },
}
struct Confirmation<'a> {
    nonce: &'a str,
    fingerprint: &'a str,
    challenge: &'a str,
    generation: i64,
}
impl Terms {
    fn parse(v: &Value, app: &App) -> Result<Self> {
        let mut q: Self = serde_json::from_value(v.clone())
            .map_err(|_| bad("请提供完整的地址或白名单变更条款"))?;
        ensure((0..i64::MAX).contains(&q.revision), "地址簿版本无效")?;
        match &mut q.action {
            Action::Settings {
                enabled,
                lock_hours,
            } => ensure(
                matches!(*lock_hours, 0 | 24 | 48 | 72) && (*enabled || *lock_hours == 0),
                "请选择有效的白名单和锁定时长",
            )?,
            Action::Add { entry } | Action::Edit { entry, .. } => {
                let supported = match entry.network.as_str() {
                    "ERC20" => matches!(entry.asset.as_str(), "USDT" | "ETH" | "*"),
                    "TRC20" => matches!(entry.asset.as_str(), "USDT" | "*"),
                    "BTC" | "SOL" => entry.asset == entry.network || entry.asset == "*",
                    "BSC" => matches!(entry.asset.as_str(), "BNB" | "*"),
                    _ => false,
                };
                ensure(supported, "地址币种与网络不匹配")?;
                entry.address =
                    withdrawals::normalized_address(app, &entry.network, &entry.address)?;
                entry.label = entry.label.trim().to_owned();
                ensure(
                    !entry.label.is_empty()
                        && entry.label.chars().count() <= 40
                        && !entry.label.chars().any(char::is_control),
                    "请输入 1 至 40 个字符的地址备注",
                )?;
            }
            _ => {}
        }
        if let Some(id) = q.id() {
            ensure(uuid::Uuid::parse_str(id).is_ok(), "地址编号无效")?
        }
        Ok(q)
    }
    fn id(&self) -> Option<&str> {
        match &self.action {
            Action::Edit { id, .. } | Action::Remove { id } => Some(id),
            _ => None,
        }
    }
    fn name(&self) -> &'static str {
        match self.action {
            Action::Settings { .. } => "settings",
            Action::Add { .. } => "add",
            Action::Edit { .. } => "edit",
            Action::Remove { .. } => "remove",
        }
    }
    async fn check(
        &self,
        c: &mut SqliteConnection,
        app: &App,
        u: &User,
    ) -> Result<(Policy, Option<Entry>)> {
        u.active()?;
        ensure(u.role == "customer", "请使用顾客账户管理提币地址")?;
        let current = policy(c, &u.id).await?;
        ensure(
            self.revision == current.revision,
            "地址簿已更新，请刷新并重新确认",
        )?;
        let old = if let Some(id) = self.id() {
            Some(Entry::row(
                sqlx::query(
                    "SELECT * FROM withdrawal_book_entries WHERE uid=? AND id=? AND removed=0",
                )
                .bind(&u.id)
                .bind(id)
                .fetch_optional(&mut *c)
                .await?
                .ok_or_else(|| bad("此提币地址不存在"))?,
            ))
        } else {
            None
        };
        match &self.action {
            Action::Settings {
                enabled,
                lock_hours,
            } => ensure(
                *enabled != current.enabled || *lock_hours != current.lock_hours,
                "白名单设置没有变化",
            )?,
            Action::Add { entry } | Action::Edit { entry, .. } => {
                if let Some(prior) = &old {
                    ensure(prior.fields != *entry, "地址资料没有变化")?
                }
                let source = app
                    .payout
                    .lane(&entry.network)
                    .ok()
                    .map(|l| l.address.as_str());
                withdrawals::external_address(c, app, &entry.network, source, &entry.address)
                    .await?;
                let existing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM withdrawal_book_entries WHERE uid=? AND network=? AND address=? AND asset=? AND removed=0 AND id<>?)").bind(&u.id).bind(&entry.network).bind(&entry.address).bind(&entry.asset).bind(self.id().unwrap_or("")).fetch_one(&mut *c).await?;
                ensure(!existing, "此网络和币种已保存相同地址")?;
                if entry.listed {
                    let n:i64=sqlx::query_scalar("SELECT COUNT(*) FROM withdrawal_book_entries WHERE uid=? AND removed=0 AND listed_at IS NOT NULL AND id<>?").bind(&u.id).bind(self.id().unwrap_or("")).fetch_one(&mut *c).await?;
                    ensure(n < MAX_LISTED, "白名单最多保存 200 个地址")?;
                }
            }
            Action::Remove { .. } => {}
        }
        Ok((current, old))
    }
    fn summary(&self, old: Option<&Entry>, p: &Policy) -> String {
        fn description(e: &Fields) -> String {
            format!(
                "{} · {}\r\n{}\r\n备注 {}\r\n白名单 {}",
                e.network,
                if e.asset == "*" {
                    "该网络全部支持币种"
                } else {
                    &e.asset
                },
                e.address,
                e.label,
                if e.listed { "是" } else { "否" }
            )
        }
        match &self.action {
            Action::Settings {
                enabled,
                lock_hours,
            } => format!(
                "白名单 {} → {}\r\n新地址锁定 {} → {} 小时{}",
                if p.enabled { "开启" } else { "关闭" },
                if *enabled { "开启" } else { "关闭" },
                p.lock_hours,
                lock_hours,
                if !enabled && p.lock_hours > 0 {
                    format!("\r\n关闭后暂停提币 {} 小时", p.lock_hours)
                } else {
                    String::new()
                }
            ),
            Action::Add { entry } => format!("新增提币收款地址\r\n{}", description(entry)),
            Action::Edit { entry, .. } => format!(
                "修改前\r\n{}\r\n修改后\r\n{}",
                old.map(|e| description(&e.fields)).unwrap_or_default(),
                description(entry)
            ),
            Action::Remove { .. } => format!(
                "移除提币收款地址\r\n{}",
                old.map(|e| description(&e.fields)).unwrap_or_default()
            ),
        }
    }
    async fn apply(
        &self,
        c: &mut SqliteConnection,
        u: &User,
        checked: (Policy, Option<Entry>),
        confirmation: Confirmation<'_>,
    ) -> Result<Value> {
        let (mut p, old) = checked;
        let Confirmation {
            nonce,
            fingerprint,
            challenge,
            generation,
        } = confirmation;
        let at = now();
        p.revision += 1;
        let entry_id = match &self.action {
            Action::Settings {
                enabled,
                lock_hours,
            } => {
                if !enabled && p.lock_hours > 0 {
                    p.hold_until = p.hold_until.max(at + 3600 * p.lock_hours);
                }
                p.enabled = *enabled;
                p.lock_hours = *lock_hours;
                None
            }
            Action::Remove { id } => {
                sqlx::query("UPDATE withdrawal_book_entries SET removed=1 WHERE uid=? AND id=?")
                    .bind(&u.id)
                    .bind(id)
                    .execute(&mut *c)
                    .await?;
                Some(id.clone())
            }
            Action::Add { entry } | Action::Edit { entry, .. } => {
                let since = if entry.listed {
                    Some(
                        old.as_ref()
                            .filter(|p| {
                                p.fields.network == entry.network
                                    && p.fields.asset == entry.asset
                                    && p.fields.address == entry.address
                            })
                            .and_then(|p| p.listed_at)
                            .unwrap_or(at),
                    )
                } else {
                    None
                };
                let eid = if let Some(before) = old {
                    sqlx::query("UPDATE withdrawal_book_entries SET network=?,asset=?,address=?,label=?,listed_at=? WHERE id=? AND uid=?").bind(&entry.network).bind(&entry.asset).bind(&entry.address).bind(&entry.label).bind(since).bind(&before.id).bind(&u.id).execute(&mut *c).await?;
                    before.id
                } else {
                    let eid = id();
                    sqlx::query("INSERT INTO withdrawal_book_entries(id,uid,network,asset,address,label,listed_at) VALUES(?,?,?,?,?,?,?)").bind(&eid).bind(&u.id).bind(&entry.network).bind(&entry.asset).bind(&entry.address).bind(&entry.label).bind(since).execute(&mut *c).await?;
                    eid
                };
                Some(eid)
            }
        };
        sqlx::query("INSERT INTO withdrawal_book_settings(uid,revision,enabled,lock_hours,hold_until) VALUES(?,?,?,?,?) ON CONFLICT(uid) DO UPDATE SET revision=excluded.revision,enabled=excluded.enabled,lock_hours=excluded.lock_hours,hold_until=excluded.hold_until").bind(&u.id).bind(p.revision).bind(p.enabled).bind(p.lock_hours).bind(p.hold_until).execute(&mut *c).await?;
        let entry = if let Some(eid) = &entry_id {
            Some(Entry::row(
                sqlx::query("SELECT * FROM withdrawal_book_entries WHERE uid=? AND id=?")
                    .bind(&u.id)
                    .bind(eid)
                    .fetch_one(&mut *c)
                    .await?,
            ))
        } else {
            None
        };
        let result = json!({"owner":u.id,"operation":nonce,"action":self.name(),"policy":p,"entry":entry,"at":at});
        sqlx::query("INSERT INTO withdrawal_book_changes(uid,revision,nonce,fingerprint,entry_id,result,at,generation,challenge) VALUES(?,?,?,?,?,?,?,?,?)").bind(&u.id).bind(p.revision).bind(nonce).bind(fingerprint).bind(entry_id).bind(result.to_string()).bind(at).bind(generation).bind(challenge).execute(&mut *c).await?;
        crate::core::audit(c, &u.id, "withdrawal_address_change", nonce, self.name()).await?;
        Ok(result)
    }
}
async fn stored(c: &mut SqliteConnection, u: &User, n: &str, sig: &str) -> Result<Option<Value>> {
    let record = sqlx::query_as::<_, (String, String)>(
        "SELECT fingerprint,result FROM withdrawal_book_changes WHERE uid=? AND nonce=?",
    )
    .bind(&u.id)
    .bind(n)
    .fetch_optional(c)
    .await?;
    record
        .map(|(saved, r)| api::stored_result(&saved, &r, sig))
        .transpose()
}
pub async fn challenge(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = api::command_nonce(&h)?;
    let q = Terms::parse(&v, &app)?;
    let signature = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = stored(&mut tx, &u, nonce, &signature).await? {
        return Ok(Json(json!({"owner":u.id,"operation":nonce,"item":r})));
    }
    let (p, old) = q.check(&mut tx, &app, &u).await?;
    let bound = Binding::new(&mut tx, &h, &u, nonce, &signature, PURPOSE, DOMAIN).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let letter = match bound.issue(&mut tx, &app, &u).await? {
        Issue::Ready(mut r) => {
            r.0["authenticatorRequired"] = json!(factor);
            return Ok(r);
        }
        Issue::Send(l) => l,
    };
    tx.commit().await?;
    let summary = q.summary(old.as_ref(), &p);
    bound.deliver(&app,&letter,"提币地址与白名单变更",format!("你正在更改提币地址安全设置。\r\n{summary}\r\n原操作编号 {nonce}\r\n\r\n验证码 {}\r\n仅用于当前设备的本次变更，10 分钟内有效。",letter.code)).await?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "当前会话已变化")?;
    q.check(&mut tx, &app, &current).await?;
    let live = Binding::new(&mut tx, &h, &current, nonce, &signature, PURPOSE, DOMAIN).await?;
    ensure(
        live.generation() == bound.generation(),
        "设备安全设置已变化，请重新申请本次验证",
    )?;
    let mut out = bound.ready(&mut tx, &letter).await?;
    out.0["authenticatorRequired"] = json!(factor);
    tx.commit().await?;
    Ok(out)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    terms: Value,
    challenge: String,
    code: String,
    #[serde(default, rename = "authenticatorCode")]
    authenticator_code: String,
}
pub async fn confirm(State(app): State<App>, h: HeaderMap, Json(v): Json<Submit>) -> Reply {
    let nonce = api::command_nonce(&h)?;
    let signature = digest(v.terms.to_string().as_bytes());
    let q = Terms::parse(&v.terms, &app)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    if let Some(r) = stored(&mut tx, &u, nonce, &signature).await? {
        return Ok(Json(r));
    }
    let checked = q.check(&mut tx, &app, &u).await?;
    let binding = Binding::new(&mut tx, &h, &u, nonce, &signature, PURPOSE, DOMAIN).await?;
    if let Some(error) = binding
        .authorize(
            &mut tx,
            &app,
            &u,
            &auth::Login::mail_code(v.challenge.clone(), v.code),
            &v.authenticator_code,
        )
        .await?
    {
        tx.commit().await?;
        return Err(error);
    }
    let result = q
        .apply(
            &mut tx,
            &u,
            checked,
            Confirmation {
                nonce,
                fingerprint: &signature,
                challenge: &v.challenge,
                generation: binding.generation(),
            },
        )
        .await?;
    tx.commit().await?;
    Ok(Json(result))
}
pub async fn receipt(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let n = api::command_nonce(&h)?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = stored(&mut tx, &u, n, &digest(v.to_string().as_bytes())).await?;
    Ok(Json(json!({"owner":u.id,"operation":n,"item":r})))
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    before: Option<i64>,
    network: Option<String>,
    asset: Option<String>,
    listed: Option<bool>,
    pick: Option<bool>,
    search: Option<String>,
}
pub async fn list(State(app): State<App>, h: HeaderMap, Query(f): Query<Filter>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let p = policy(&mut tx, &u.id).await?;
    let mut q =
        sqlx::QueryBuilder::new("SELECT * FROM withdrawal_book_entries WHERE removed=0 AND uid=");
    q.push_bind(&u.id)
        .push(" AND seq<")
        .push_bind(f.before.unwrap_or(i64::MAX));
    if let Some(n) = f.network {
        q.push(" AND network=").push_bind(n);
    }
    if let Some(a) = f.asset {
        q.push(" AND asset IN ('*',").push_bind(a).push(")");
    }
    if f.listed == Some(true) || (f.pick == Some(true) && p.enabled) {
        q.push(" AND listed_at IS NOT NULL");
    }
    if let Some(s) = f.search.filter(|s| !s.is_empty()) {
        ensure(s.chars().count() <= 90, "搜索内容过长")?;
        q.push(" AND (instr(label,")
            .push_bind(s.clone())
            .push(")>0 OR instr(address, CASE WHEN network IN ('ERC20','BSC') THEN lower(")
            .push_bind(s.clone())
            .push(") ELSE ")
            .push_bind(s)
            .push(" END)>0)");
    }
    let mut rows = q
        .push(" ORDER BY seq DESC LIMIT 31")
        .build()
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(Entry::row)
        .collect::<Vec<_>>();
    let more = rows.len() > 30;
    rows.truncate(30);
    let next = if more {
        rows.last().map(|e| e.seq)
    } else {
        None
    };
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM withdrawal_book_entries WHERE uid=? AND removed=0 AND listed_at IS NOT NULL").bind(&u.id).fetch_one(&mut *tx).await?;
    Ok(Json(
        json!({"owner":u.id,"policy":p,"listedCount":count,"maxListed":MAX_LISTED,"items":rows,"next":next,"options":withdrawals::options(&app),"environment":app.environment(),"serverNow":now()}),
    ))
}
#[derive(Deserialize)]
pub struct History {
    before: Option<i64>,
}
pub async fn history(State(app): State<App>, h: HeaderMap, Query(q): Query<History>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let mut rows=sqlx::query_as::<_,(i64,String)>("SELECT revision,result FROM withdrawal_book_changes WHERE uid=? AND revision<? ORDER BY revision DESC LIMIT 31").bind(&u.id).bind(q.before.unwrap_or(i64::MAX)).fetch_all(&mut *tx).await?;
    let more = rows.len() > 30;
    rows.truncate(30);
    let next = if more { rows.last().map(|r| r.0) } else { None };
    let items = rows
        .into_iter()
        .map(|(_, s)| serde_json::from_str::<Value>(&s).map_err(|_| bad("地址变更历史不完整")))
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(
        json!({"owner":u.id,"items":items,"next":next,"serverNow":now()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::mature;
    #[test]
    fn allow_exactly_at_the_selected_lock_boundary() {
        let listed = 1_798_847_999;
        for hours in [0, 24, 48, 72] {
            let unlock = listed + hours * 3600;
            assert!(!mature(listed, hours, unlock - 1));
            assert!(mature(listed, hours, unlock));
        }
        assert!(!mature(i64::MAX, 24, i64::MAX));
    }
}
