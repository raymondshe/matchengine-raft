use crate::core::*;
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

mod audit;
mod deposit_check;
pub mod photos;
pub mod quality;
pub use audit::cli;
mod inbox;
mod records;
pub use records::records;
pub mod receipts;
pub use inbox::{has_unread, install, legacy as threads, list as inbox_page};

pub async fn new_ticket(
    c: &mut SqliteConnection,
    u: &User,
    subject: &str,
    body: &str,
    linked: &str,
) -> Result<String> {
    let full: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tickets WHERE uid=? AND state='open' LIMIT 1 OFFSET 29)",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(!full, "请先处理已有会话")?;
    create_room(c, &u.id, subject, body, linked).await
}

// Callers supply either the ordinary open-room allowance or a unique room
// enforced by the owning business record in this same write transaction.
pub(crate) async fn create_room(
    c: &mut SqliteConnection,
    owner: &str,
    subject: &str,
    body: &str,
    linked: &str,
) -> Result<String> {
    let id = id();
    let ts = now();
    sqlx::query("INSERT INTO tickets(id,uid,subject,linked,created,updated) VALUES(?,?,?,?,?,?)")
        .bind(&id)
        .bind(owner)
        .bind(subject)
        .bind(linked)
        .bind(ts)
        .bind(ts)
        .execute(&mut *c)
        .await?;
    insert(c, &id, owner, body).await?;
    Ok(id)
}
pub(crate) async fn insert(c: &mut SqliteConnection, t: &str, who: &str, s: &str) -> Result<i64> {
    let n = sqlx::query("INSERT INTO messages(ticket,sender,body,created) VALUES(?,?,?,?)")
        .bind(t)
        .bind(who)
        .bind(s)
        .bind(now())
        .execute(&mut *c)
        .await?
        .last_insert_rowid();
    sqlx::query("UPDATE tickets SET updated=? WHERE id=?")
        .bind(now())
        .bind(t)
        .execute(&mut *c)
        .await?;
    read(c, t, who, n).await?;
    Ok(n)
}
pub async fn read(c: &mut SqliteConnection, t: &str, uid: &str, n: i64) -> Result<()> {
    sqlx::query("INSERT INTO reads VALUES(?,?,?) ON CONFLICT(uid,ticket) DO UPDATE SET seq=MAX(seq,excluded.seq)").bind(uid).bind(t).bind(n).execute(c).await?;
    Ok(())
}
pub struct Room {
    pub owner: String,
    pub state: String,
    pub agent: Option<String>,
    pub agent_name: Option<String>,
}
impl Room {
    pub fn visible(&self, u: &User) -> bool {
        u.role != "support" || self.owner == u.id || self.agent.as_deref() == Some(&u.id)
    }
}
pub async fn access(c: &mut SqliteConnection, u: &User, t: &str) -> Result<Room> {
    let r = sqlx::query("SELECT t.uid,t.state,t.agent,a.nick AS agent_name FROM tickets t LEFT JOIN users a ON a.id=t.agent WHERE t.id=?")
        .bind(t)
        .fetch_one(c)
        .await?;
    let room = Room {
        owner: r.get("uid"),
        state: r.get("state"),
        agent: r.get("agent"),
        agent_name: r.get("agent_name"),
    };
    ensure(room.owner == u.id || u.staff(), "无权查看该会话")?;
    Ok(room)
}
pub async fn sightings(c: &mut SqliteConnection, t: &str) -> Result<(i64, i64)> {
    Ok(
        sqlx::query_as("SELECT customer_seq,staff_seq FROM support_seen WHERE ticket=?")
            .bind(t)
            .fetch_optional(c)
            .await?
            .unwrap_or_default(),
    )
}
async fn acknowledge(
    c: &mut SqliteConnection,
    u: &User,
    t: &str,
    room: &Room,
    n: i64,
) -> Result<Value> {
    ensure(room.visible(u), "请先接入会话")?;
    if n == 0 {
        return Ok(json!({"ok":true}));
    }
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE ticket=? AND seq=?)")
            .bind(t)
            .bind(n)
            .fetch_one(&mut *c)
            .await?;
    ensure(n > 0 && exists, "阅读位置不属于当前会话")?;
    read(c, t, &u.id, n).await?;
    let (customer, staff) = if u.id == room.owner { (n, 0) } else { (0, n) };
    sqlx::query("INSERT INTO support_seen VALUES(?,?,?) ON CONFLICT(ticket) DO UPDATE SET customer_seq=MAX(customer_seq,excluded.customer_seq),staff_seq=MAX(staff_seq,excluded.staff_seq)")
        .bind(t).bind(customer).bind(staff).execute(c).await?;
    Ok(json!({"ok":true}))
}
#[derive(Deserialize)]
#[serde(untagged)]
pub enum ReadSeq {
    Number(i64),
    Text(String),
}
impl ReadSeq {
    fn number(self) -> Result<i64> {
        match self {
            Self::Number(n) => Ok(n),
            Self::Text(s) => s.parse().map_err(|_| bad("阅读序号无效")),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    seq: ReadSeq,
}
pub async fn submission(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    ensure(
        matches!(
            text(&v, "kind", 40)?,
            "ticket"
                | "message"
                | "end_ticket"
                | "support_rate"
                | "support_return"
                | "support_confirm"
        ),
        "只可查询本人的客服操作回执",
    )?;
    let mut tx = app.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let item = crate::api::committed(
        &mut tx,
        &u.id,
        crate::api::command_nonce(&h)?,
        &digest(v.to_string().as_bytes()),
    )
    .await?;
    Ok(Json(json!({"owner":u.id,"item":item})))
}
pub async fn seen(
    State(app): State<App>,
    h: HeaderMap,
    Path(t): Path<String>,
    Json(data): Json<Read>,
) -> Result<Json<Value>> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let room = access(&mut tx, &u, &t).await?;
    let mut result = acknowledge(&mut tx, &u, &t, &room, data.seq.number()?).await?;
    result["owner"] = json!(u.id);
    result["supportUnread"] = json!(has_unread(&mut tx, &u).await?);
    tx.commit().await?;
    Ok(Json(result))
}
pub async fn mutate(c: &mut SqliteConnection, u: &User, v: &Value, k: &str) -> Result<Value> {
    if k == "ticket" && v.get("receipt").is_some() {
        return receipts::start(c, u, v).await;
    }
    if k == "ticket" {
        let t = new_ticket(c, u, text(v, "subject", 80)?, text(v, "body", 3000)?, "").await?;
        return Ok(json!({"id":t}));
    }
    if k == "staff_contact" {
        u.admin()?;
        let target = text(v, "target", 64)?;
        let subject = text(v, "subject", 80)?;
        let body = text(v, "body", 3000)?;
        let customer: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND id<>? AND role='customer' AND banned=0)")
            .bind(target).bind(POOL).fetch_one(&mut *c).await?;
        ensure(customer, "请选择可以接收会话的客户账户")?;
        let t = id();
        sqlx::query(
            "INSERT INTO tickets(id,uid,subject,agent,created,updated) VALUES(?,?,?,?,?,?)",
        )
        .bind(&t)
        .bind(target)
        .bind(subject)
        .bind(&u.id)
        .bind(now())
        .bind(now())
        .execute(&mut *c)
        .await?;
        insert(c, &t, &u.id, body).await?;
        audit(c, &u.id, k, target, subject).await?;
        return Ok(json!({"id":t}));
    }
    let t = text(v, "id", 64)?;
    let room = access(c, u, t).await?;
    if k == "chat_read" {
        return acknowledge(
            c,
            u,
            t,
            &room,
            v["seq"].as_i64().ok_or_else(|| bad("阅读序号无效"))?,
        )
        .await;
    }
    let Room { state, agent, .. } = room;
    ensure(state == "open", "会话已结束，可新建会话")?;
    if k == "claim_ticket" {
        ensure(
            u.staff() && (agent.is_none() || agent.as_deref() == Some(&u.id)),
            "该会话已有接待客服",
        )?;
        sqlx::query("UPDATE tickets SET agent=? WHERE id=?")
            .bind(&u.id)
            .bind(t)
            .execute(c)
            .await?;
        return Ok(json!({"id":t}));
    }
    if matches!(k, "end_ticket" | "unclaim_ticket") {
        quality::require_ordinary(c, t).await?;
    }
    if k == "unclaim_ticket" {
        ensure(
            u.staff() && (agent.as_deref() == Some(&u.id) || u.role == "admin") && agent.is_some(),
            "仅可交回已接待的会话",
        )?;
        sqlx::query("UPDATE tickets SET agent=NULL,updated=? WHERE id=?")
            .bind(now())
            .bind(t)
            .execute(&mut *c)
            .await?;
        audit(c, &u.id, "unclaim_ticket", t, "交回待接待队列").await?;
        return Ok(json!({"id":t}));
    }
    if u.staff() {
        ensure(
            agent.as_deref() == Some(&u.id) || u.role == "admin",
            "请先接入会话",
        )?
    }
    if k == "end_ticket" {
        sqlx::query("UPDATE tickets SET state='closed' WHERE id=?")
            .bind(t)
            .execute(c)
            .await?;
        return Ok(json!({"id":t}));
    }
    let n = insert(c, t, &u.id, text(v, "body", 3000)?).await?;
    Ok(json!({"seq":n}))
}
