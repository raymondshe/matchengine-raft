//! Registration-bound, single level fee sharing. A code is never a credential.
//! A program or device change belongs to the next fill, including deferred BNB.
use crate::{auth, core::*, trade::commissions::TREASURY};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod evidence;
mod pages;
mod settlement;
pub use evidence::{inspect, install, ledger};
pub use pages::{page, receipt, resolve};
pub use settlement::settle;

const POLICY: &str = "set_invite_program";
const CREATE: &str = "invite_create";
const STOP: &str = "invite_retire";
const JOIN: &str = "invite_register";
const OWNER: &str = "邀请成交返佣";
const FRIEND: &str = "好友交易返费";
const RETURN: &str = "平台划出邀请分成";
const INVALID: &str = "邀请码无效、已停用或不适用于此设备，请核对后重试";
const LIMIT: i64 = 20;

pub fn scope(d: &str, code: &str) -> String {
    if code.is_empty() {
        d.to_owned()
    } else {
        format!("{d}/invite/{code}")
    }
}
fn valid_code(code: &str) -> bool {
    code.len() == 14
        && code.starts_with("XL")
        && code.as_bytes()[2..]
            .iter()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
}
pub async fn invitation(c: &mut SqliteConnection, d: &str, code: &str) -> Result<Value> {
    if code.is_empty() {
        return Ok(Value::Null);
    }
    ensure(valid_code(code), INVALID)?;
    let r=sqlx::query("SELECT l.spot,l.perp FROM invite_links l JOIN users u ON l.owner=u.id JOIN account_devices a ON a.uid=l.owner
 WHERE code=?1 AND u.role='customer' AND NOT u.frozen AND NOT u.banned AND a.device_hash<>'' AND a.device_hash<>?2
 AND (SELECT active FROM invite_programs ORDER BY seq DESC LIMIT 1)=1
 AND NOT EXISTS(SELECT 1 FROM invite_retired WHERE code=l.code)
 AND NOT EXISTS(SELECT 1 FROM invite_risk WHERE uid=l.owner AND device=?2)")
 .bind(code).bind(d).fetch_optional(c).await?.ok_or_else(||bad(INVALID))?;
    Ok(json!({"code":code,"spot":r.get::<i64,_>("spot"),"perp":r.get::<i64,_>("perp")}))
}

pub async fn join(c: &mut SqliteConnection, uid: &str, d: &str, code: &str) -> Result<()> {
    if code.is_empty() {
        return Ok(());
    }
    invitation(c, d, code).await?;
    let seq=sqlx::query("INSERT INTO invite_members(uid,code,policy,after_fill,created_ms) VALUES(?,?,(SELECT MAX(seq) FROM invite_programs),COALESCE((SELECT MAX(seq) FROM fills),0),?)")
 .bind(uid).bind(code).bind(now_ms()).execute(&mut *c).await?.last_insert_rowid();
    audit(c, uid, JOIN, &seq.to_string(), code).await
}
fn status(active: bool, seq: i64, after: i64, at: i64) -> Value {
    json!({"active":active,"revision":seq.to_string(),"afterFill":after.to_string(),"atMs":at,"version":1})
}
async fn current(c: &mut SqliteConnection) -> Result<Value> {
    let (active, seq, after, at): (bool, i64, i64, i64) = sqlx::query_as(
        "SELECT active,seq,after_fill,created_ms FROM invite_programs ORDER BY seq DESC LIMIT 1",
    )
    .fetch_optional(c)
    .await?
    .unwrap_or_default();
    Ok(status(active, seq, after, at))
}
fn ack(uid: &str, kind: &str, code: &str, at: i64) -> Value {
    json!({"owner":uid,"kind":kind,"code":code,"atMs":at})
}
pub async fn command(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    let kind = text(v, "kind", 30)?;
    let at = now_ms();
    let policy = current(c).await?;
    if kind == POLICY {
        u.admin()?;
        let active = v["active"]
            .as_bool()
            .ok_or_else(|| bad("请选择邀请活动状态"))?;
        ensure(
            v == &json!({"kind":POLICY,"expected":policy["revision"],"active":active,"version":1})
                && policy["active"] != active,
            "活动状态已变化，请重新核对",
        )?;
        let n=sqlx::query("INSERT INTO invite_programs(actor,nonce,active,after_fill,created_ms) VALUES(?,?,?,COALESCE((SELECT MAX(seq) FROM fills),0),?)")
 .bind(&u.id).bind(nonce).bind(active).bind(at).execute(&mut *c).await?.last_insert_rowid();
        audit(
            c,
            &u.id,
            POLICY,
            &n.to_string(),
            if active { "enable" } else { "pause" },
        )
        .await?;
        return current(c).await;
    }
    ensure(u.role == "customer", "仅限本人管理邀请码")?;
    let code = if kind == CREATE {
        let rate = |k: &str| {
            v[k].as_i64()
                .filter(|x| (0..=10).contains(x))
                .ok_or_else(|| bad("好友返费比例为 0 至 10 的整数"))
        };
        let (spot, perp) = (rate("spot")?, rate("perp")?);
        ensure(
            policy["active"] == true
                && v == &json!({"kind":CREATE,"spot":spot,"perp":perp,"expected":policy["revision"]}),
            "活动状态已变更，请刷新后再试",
        )?;
        let n:i64=sqlx::query_scalar("SELECT COUNT(*) FROM invite_links l WHERE owner=? AND NOT EXISTS(SELECT 1 FROM invite_retired WHERE code=l.code)").bind(&u.id).fetch_one(&mut *c).await?;
        ensure(n < LIMIT, "最多保留 20 个有效邀请码")?;
        let code = format!("XL{}", &id().replace('-', "")[..12].to_ascii_uppercase());
        sqlx::query("INSERT INTO invite_links(code,owner,policy,nonce,spot,perp,created_ms) VALUES(?,?,(SELECT MAX(seq) FROM invite_programs),?,?,?,?)")
 .bind(&code).bind(&u.id).bind(nonce).bind(spot).bind(perp).bind(at).execute(&mut *c).await?;
        code
    } else {
        let code = text(v, "code", 14)?;
        ensure(
            kind == STOP && valid_code(code) && v == &json!({"kind":STOP,"code":code}),
            "请核对邀请码",
        )?;
        let n=sqlx::query("INSERT INTO invite_retired(code,nonce,last_member,created_ms) SELECT code,?,COALESCE((SELECT MAX(seq) FROM invite_members),0),?
 FROM invite_links l WHERE code=? AND owner=? AND NOT EXISTS(SELECT 1 FROM invite_retired t WHERE t.code=l.code)")
 .bind(nonce).bind(at).bind(code).bind(&u.id).execute(&mut *c).await?.rows_affected();
        ensure(n == 1, "该邀请码不可用或已经停用")?;
        code.to_string()
    };
    audit(c, &u.id, kind, &code, "管理邀请链接").await?;
    Ok(ack(&u.id, kind, &code, at))
}
// Only the customer's own share belongs in their fill and CSV.
pub fn attach(row: &SqliteRow, fee: &mut Value) {
    if let Some(id) = row.get::<Option<&str>, _>("invite_id") {
        let amount = row.get::<i64, _>("invite_amount");
        let pct = row.get::<i64, _>("invite_pct");
        let state = if row.get::<&str, _>("invite_reason") != "ok" {
            "excluded"
        } else if pct == 0 {
            "zero"
        } else if amount == 0 {
            "dust"
        } else {
            "credited"
        };
        fee["invite"] = json!({"id":id,"asset":row.get::<&str,_>("invite_asset"),"amount":fmt(amount),"state":state,"pct":pct});
    }
}
