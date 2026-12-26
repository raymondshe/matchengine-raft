use crate::{api, auth, core::*, sandbox};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod qr;
pub mod settlement;
pub mod verification;
const MAX_METHODS: i64 = 20;
const CURRENT: &str =
    "SELECT p.id,p.owner,p.channel,p.revision,p.removed_ms,v.label,v.account,v.bank,v.qr,v.at_ms
 FROM c2c_payees p JOIN c2c_payee_versions v ON v.method=p.id AND v.revision=p.revision";

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub revision: i64,
}
impl Selection {
    pub fn read(v: &Value) -> Result<Self> {
        let s: Self =
            serde_json::from_value(v.clone()).map_err(|_| bad("请选择有效的收款方式及版本"))?;
        ensure(
            uuid::Uuid::parse_str(&s.id).is_ok() && s.revision > 0,
            "收款方式编号或版本无效",
        )?;
        Ok(s)
    }
}

#[derive(Default, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Fields {
    label: String,
    account: String,
    bank: String,
    qr: String,
}
fn clean(value: &mut String, max: usize) -> Result<()> {
    ensure(
        !value.chars().any(char::is_control) && value.chars().count() <= max,
        "收款资料长度或字符无效",
    )?;
    *value = value.trim().to_owned();
    Ok(())
}
impl Fields {
    fn validate(&mut self, channel: &str) -> Result<()> {
        clean(&mut self.label, 40)?;
        clean(&mut self.account, 96)?;
        clean(&mut self.bank, 80)?;
        clean(&mut self.qr, 512)?;
        if channel == "bank" {
            self.account.retain(|c| c != ' ' && c != '-');
            ensure(
                !self.bank.is_empty()
                    && (6..=34).contains(&self.account.len())
                    && self.account.bytes().all(|b| b.is_ascii_digit()),
                "请填写银行名称和有效的银行账号",
            )?;
            ensure(self.qr.is_empty(), "银行卡使用银行名称与账号收款")?;
        } else {
            ensure(
                self.bank.is_empty() && (!self.account.is_empty() || !self.qr.is_empty()),
                "请填写收款账号或添加收款码",
            )?;
            if !self.qr.is_empty() {
                qr::validate(channel, &self.qr)?;
            }
        }
        Ok(())
    }
    fn from_row(r: &SqliteRow) -> Self {
        Self {
            label: r.get("label"),
            account: r.get("account"),
            bank: r.get("bank"),
            qr: r.get("qr"),
        }
    }
    fn masked(&self) -> String {
        if self.account.is_empty() {
            return "收款码".into();
        }
        let n = self.account.chars().count();
        format!(
            "••••{}",
            self.account
                .chars()
                .skip(n.saturating_sub(4).max(1))
                .collect::<String>()
        )
    }
    fn payinfo(&self, channel: &str) -> Result<String> {
        let mut fields = vec![sandbox::name(channel)?];
        if !self.bank.is_empty() {
            fields.push(&self.bank);
        }
        if !self.account.is_empty() {
            fields.push(&self.account);
        }
        if !self.qr.is_empty() {
            fields.push("收款码见本单回执");
        }
        Ok(fields.join(" · "))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    kind: String,
    action: String,
    id: String,
    revision: i64,
    channel: String,
    fields: Option<Fields>,
}
impl Change {
    pub fn parse(v: &Value) -> Result<Self> {
        let mut t: Self =
            serde_json::from_value(v.clone()).map_err(|_| bad("收款方式变更格式无效"))?;
        ensure(
            t.kind == "c2c_payee" && uuid::Uuid::parse_str(&t.id).is_ok() && t.id.len() == 36,
            "收款方式编号无效",
        )?;
        sandbox::name(&t.channel)?;
        match (t.action.as_str(), t.fields.as_mut()) {
            ("add", Some(f)) if t.revision == 0 => f.validate(&t.channel)?,
            ("edit", Some(f)) if t.revision > 0 => f.validate(&t.channel)?,
            ("remove", None) if t.revision > 0 => {}
            _ => return Err(bad("收款方式操作与版本不符")),
        }
        Ok(t)
    }
    async fn check(&self, c: &mut SqliteConnection, u: &User) -> Result<()> {
        u.active()?;
        ensure(u.role == "customer", "请使用顾客账户管理收款方式")?;
        if self.action == "add" {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM c2c_payees WHERE owner=? AND removed_ms IS NULL",
            )
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?;
            ensure(n < MAX_METHODS, "最多保存 20 种收款方式")?;
            let used: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_payees WHERE id=?)")
                    .bind(&self.id)
                    .fetch_one(c)
                    .await?;
            ensure(!used, "此收款方式编号已使用，请核对原操作")?;
        } else {
            let r = current(c, &u.id, &self.id).await?;
            if self.revision != r.get::<i64, _>("revision") {
                return Err(stale());
            }
            ensure(
                self.channel == r.get::<&str, _>("channel"),
                "请为新通道另添收款方式",
            )?;
            if let Some(new) = &self.fields {
                ensure(new != &Fields::from_row(&r), "收款资料没有变化")?;
            }
            if self.action == "remove" {
                let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_ad_payees x JOIN c2c_ad_editions e ON e.ad=x.ad WHERE x.method=? AND e.state='online')")
                    .bind(&self.id).fetch_one(c).await?;
                ensure(
                    !active,
                    "在线广告正在使用此方式，请先暂停广告或更换收款方式",
                )?;
            }
        }
        Ok(())
    }
    pub async fn apply(&self, c: &mut SqliteConnection, u: &User, nonce: &str) -> Result<Value> {
        let t = now_ms();
        let rev = if self.action == "remove" {
            sqlx::query(
                "UPDATE c2c_payees SET removed_ms=?,removed_nonce=? WHERE id=? AND owner=? AND removed_ms IS NULL",
            )
            .bind(t)
            .bind(nonce)
            .bind(&self.id)
            .bind(&u.id)
            .execute(&mut *c)
            .await?;
            self.revision
        } else {
            let f = self.fields.as_ref().ok_or_else(|| bad("收款资料缺失"))?;
            let rev = self.revision + 1;
            if self.action == "add" {
                sqlx::query("INSERT INTO c2c_payees(id,owner,channel,revision,created_ms) VALUES(?,?,?,?,?)")
                    .bind(&self.id).bind(&u.id).bind(&self.channel).bind(rev).bind(t).execute(&mut *c).await?;
            } else {
                sqlx::query("UPDATE c2c_payees SET revision=? WHERE id=?")
                    .bind(rev)
                    .bind(&self.id)
                    .execute(&mut *c)
                    .await?;
            }
            sqlx::query("INSERT INTO c2c_payee_versions(method,revision,label,account,bank,qr,at_ms,nonce) VALUES(?,?,?,?,?,?,?,?)")
                .bind(&self.id).bind(rev).bind(&f.label).bind(&f.account).bind(&f.bank).bind(&f.qr).bind(t).bind(nonce).execute(&mut *c).await?;
            rev
        };
        Ok(
            json!({"paymentMethodAction":self.action,"id":self.id,"revision":rev,"channel":self.channel,"atMs":t}),
        )
    }
}
fn stale() -> Error {
    Error(
        StatusCode::CONFLICT,
        "收款资料已变化，请刷新后重新核对".into(),
    )
}
async fn current(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<SqliteRow> {
    sqlx::query(&format!(
        "{CURRENT} WHERE p.id=? AND p.owner=? AND p.removed_ms IS NULL"
    ))
    .bind(id)
    .bind(owner)
    .fetch_optional(c)
    .await?
    .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可用的收款方式".into()))
}
fn card(r: &SqliteRow, details: bool) -> Value {
    let f = Fields::from_row(r);
    let mut out = json!({"id":r.get::<&str,_>("id"),"revision":r.get::<i64,_>("revision"),"channel":r.get::<&str,_>("channel"),
        "label":f.label,"masked":f.masked(),"hasQr":!f.qr.is_empty(),"updatedMs":r.get::<i64,_>("at_ms")});
    if details {
        out["account"] = json!(f.account);
        out["bank"] = json!(f.bank);
        out["qr"] = json!(f.qr);
    }
    out
}
pub async fn list(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    let rows = sqlx::query(&format!(
        "{CURRENT} WHERE p.owner=? AND p.removed_ms IS NULL ORDER BY p.channel,p.created_ms,p.id"
    ))
    .bind(&u.id)
    .fetch_all(&mut *tx)
    .await?;
    Ok(Json(
        json!({"owner":u.id,"limit":MAX_METHODS,"items":rows.iter().map(|r|card(r,false)).collect::<Vec<_>>()}),
    ))
}
pub async fn detail(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let row = current(&mut tx, &u.id, &id).await?;
    Ok(Json(json!({"owner":u.id,"item":card(&row,true)})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    id: String,
    action: String,
    revision: i64,
    #[serde(default)]
    abandon: bool,
}
pub async fn receipt(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Operation>,
) -> Result<Json<Value>> {
    let nonce = api::command_nonce(&h)?;
    ensure(
        v.id.len() == 36
            && uuid::Uuid::parse_str(&v.id).is_ok()
            && ((v.action == "add" && v.revision == 0)
                || (matches!(v.action.as_str(), "edit" | "remove")
                    && v.revision > 0
                    && v.revision < i64::MAX)),
        "收款方式操作编号无效",
    )?;
    let mut tx = if v.abandon {
        a.writer.begin_with("BEGIN IMMEDIATE").await?
    } else {
        a.db.begin().await?
    };
    let u = auth::user(&mut tx, &h).await?;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT result FROM commands WHERE uid=? AND nonce=?")
            .bind(&u.id)
            .bind(nonce)
            .fetch_optional(&mut *tx)
            .await?;
    let receipt = if let Some(raw) = previous {
        let r: Value = serde_json::from_str(&raw).map_err(|_| unavailable("操作回执暂不可读取"))?;
        let rev = if r["abandoned"] == true || v.action == "remove" {
            v.revision
        } else {
            v.revision + 1
        };
        ensure(
            r["id"] == v.id && r["paymentMethodAction"] == v.action && r["revision"] == rev,
            "操作与所选收款方式不符",
        )?;
        Some(r)
    } else if v.abandon {
        let marker = json!({"id":v.id,"paymentMethodAction":v.action,"revision":v.revision,"abandoned":true});
        sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,?)")
            .bind(&u.id)
            .bind(nonce)
            .bind(digest(format!("payee-abandon-v1/{nonce}").as_bytes()))
            .bind(marker.to_string())
            .execute(&mut *tx)
            .await?;
        Some(marker)
    } else {
        None
    };
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":receipt})))
}
