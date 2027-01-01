//! Explicit resting-order protection. An armed guard never includes new orders.
use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::BTreeSet;
type Reply = Result<Json<Value>>;
mod engine;
mod history;
pub use engine::worker;
pub use history::{audit, inspect, list, support_card};

const KIND: &str = "disconnect_arm";
const STOP: &str = "disconnect_stop";
const ELIGIBLE: &str = include_str!("disconnect/eligible.sql");
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('disconnect_guards','disconnect_orders','disconnect_results')";
const TRACES:&str="SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dg_block_late')
 OR EXISTS(SELECT 1 FROM movements WHERE reason='断线保护撤单解冻')
 OR EXISTS(SELECT 1 FROM audit WHERE action IN('disconnect_arm','disconnect_stop','disconnect_fired','disconnect_finished'))";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 3
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(TRACES)
                    .fetch_one(&mut *c)
                    .await?),
        "断线保护账本不完整",
    )?;
    sqlx::raw_sql(include_str!("../disconnect.sql"))
        .execute(c)
        .await?;
    Ok(())
}

fn member(row: &SqliteRow) -> Value {
    let venue = row.get::<&str, _>("venue");
    let side = row.get::<&str, _>("side");
    let symbol = row.get::<&str, _>("symbol");
    let asset = if venue == "perp" || side == "buy" {
        "USDT"
    } else {
        symbol
    };
    let (quantity, left, prevented): (i64, i64, i64) = (
        row.get("quantity"),
        row.get("remaining"),
        row.get("stp_prevented"),
    );
    json!({"id":row.get::<&str,_>("id"),"symbol":symbol,"market":venue,"wallet":row.get::<&str,_>("wallet"),"side":side,
        "price":fmt(row.get("price")),"quantity":fmt(quantity),"remaining":fmt(left),"filled":fmt(quantity-left-prevented),
        "asset":asset,"reserved":fmt(row.get("reserve")),"iceberg":fmt(row.get("iceberg_qty")),
        "repayCap":fmt(if row.get::<bool,_>("repay_on_cancel"){row.get("borrow_reserve")}else{0}),
        "revision":row.get::<i64,_>("amend_seq").to_string(),"goodTillMs":row.get::<Option<i64>,_>("good_till_ms")})
}

async fn selected(
    c: &mut SqliteConnection,
    uid: &str,
    ids: &Value,
    at: i64,
) -> Result<Vec<SqliteRow>> {
    let array = ids.as_array().ok_or_else(|| bad("请选择要保护的委托"))?;
    ensure((1..=32).contains(&array.len()), "每次保护 1 至 32 笔挂单")?;
    let mut seen = BTreeSet::new();
    for id in array {
        ensure(
            id.as_str().is_some_and(|s| s.len() == 36 && seen.insert(s)),
            "委托编号无效或重复",
        )?;
    }
    let rows = sqlx::query(&format!(
        "{ELIGIBLE} AND o.id IN (SELECT value FROM json_each(?3)) ORDER BY o.seq DESC"
    ))
    .bind(uid)
    .bind(at)
    .bind(ids.to_string())
    .fetch_all(c)
    .await?;
    ensure(
        array.len() == rows.len(),
        "部分委托已结束或不适用，请刷新后重新选择",
    )?;
    Ok(rows)
}
fn interval(v: &Value) -> Result<i64> {
    let s = v["seconds"].as_i64().unwrap_or(0);
    ensure([15, 30, 60, 120, 300].contains(&s), "请选择有效的断线时长")?;
    Ok(s)
}
fn seal(a: &App, h: &HeaderMap, t: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("disconnect-v1", a.environment(), auth::secret(h)?, t))
        .map_err(|_| bad("无法读取保护范围"))
}
fn session(h: &HeaderMap) -> Result<String> {
    Ok(digest(
        format!("disconnect/{}", auth::secret(h)?).as_bytes(),
    ))
}
fn customer(u: &User) -> Result<()> {
    if u.role != "customer" {
        return Err(denied("仅允许顾客管理本人委托"));
    }
    u.active()
}
async fn available(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    ensure(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM disconnect_guards WHERE uid=? AND state='armed')",
        )
        .bind(uid)
        .fetch_one(c)
        .await?,
        "已有断线保护，请先核对当前记录",
    )
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("disconnect-preview:{}", u.id), 60)?;
    available(&mut c, &u.id).await?;
    let seconds = interval(&v)?;
    ensure(
        v == json!({"seconds":seconds,"ids":v["ids"]}),
        "保护范围参数无效",
    )?;
    let at = now_ms();
    let rows = selected(&mut c, &u.id, &v["ids"], at).await?;
    let terms = json!({"id":id(),"owner":u.id,"seconds":seconds,"atMs":at,"expiresMs":at+60000,
      "orders":rows.iter().map(member).collect::<Vec<_>>()});
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
    Ok(Json(json!({"terms":terms,"stamp":stamp})))
}

pub async fn command(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    if v["kind"] == STOP {
        let gid = text(v, "id", 36)?;
        ensure(*v == json!({"kind":STOP,"id":gid}), "请确认原保护编号")?;
        let g =
            sqlx::query("SELECT * FROM disconnect_guards WHERE id=? AND uid=? AND state='armed'")
                .bind(gid)
                .bind(&u.id)
                .fetch_optional(&mut *c)
                .await?
                .ok_or_else(|| bad("保护已结束，请查询记录"))?;
        let at = now_ms();
        ensure(
            at < g.get("deadline_ms"),
            "已超过断线截止时间，请查看撤单结果",
        )?;
        engine::finish(c, &g, at, Some(nonce)).await?;
        return Ok(json!({"kind":STOP,"owner":u.id,"id":gid,"atMs":at,"state":"stopped"}));
    }
    let t = &v["terms"];
    let signature = hex::decode(text(v, "stamp", 64)?).unwrap_or_default();
    ensure(
        *v == json!({"kind":KIND,"terms":t,"stamp":v["stamp"]})
            && t["owner"] == u.id
            && hmac::verify(&a.market_cursor_key, &seal(a, h, t)?, &signature).is_ok(),
        "请在原设备确认保护范围",
    )?;
    let gid = text(t, "id", 36)?;
    let seconds = interval(t)?;
    available(c, &u.id).await?;
    ensure(
        !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM disconnect_guards WHERE id=?)")
            .bind(gid)
            .fetch_one(&mut *c)
            .await?,
        "该保护已执行",
    )?;
    let ids = json!(
        t["orders"]
            .as_array()
            .ok_or_else(|| bad("没有委托"))?
            .iter()
            .map(|r| &r["id"])
            .collect::<Vec<_>>()
    );
    let at = now_ms();
    ensure(
        at >= t["atMs"].as_i64().unwrap_or(i64::MAX) && at < t["expiresMs"].as_i64().unwrap_or(0),
        "保护预览已到期",
    )?;
    let rows = selected(c, &u.id, &ids, at).await?;
    ensure(
        t["orders"] == json!(rows.iter().map(member).collect::<Vec<_>>()),
        "挂单有新成交或已修改，请重新核对",
    )?;
    let end = at + seconds * 1000;
    sqlx::query("INSERT INTO disconnect_guards(id,uid,nonce,binding,terms,seconds,size,start_ms,seen_ms,deadline_ms) VALUES(?,?,?,?,?,?,?,?,?,?)")
     .bind(gid).bind(&u.id).bind(nonce).bind(session(h)?).bind(t.to_string()).bind(seconds).bind(rows.len() as i64)
     .bind(at).bind(at).bind(end).execute(&mut *c).await?;
    for (i, r) in rows.iter().enumerate() {
        sqlx::query("INSERT INTO disconnect_orders(guard,order_id,pos,initial_left,initial_hold) VALUES(?,?,?,?,?)")
         .bind(gid).bind(r.get::<&str,_>("id")).bind(i as i64).bind(r.get::<i64,_>("remaining")).bind(r.get::<i64,_>("reserve")).execute(&mut *c).await?;
    }
    crate::core::audit(c, &u.id, KIND, gid, &digest(t.to_string().as_bytes())).await?;
    Ok(
        json!({"kind":KIND,"owner":u.id,"id":gid,"state":"armed","atMs":at,"seconds":seconds,"deadlineMs":end,"size":rows.len()}),
    )
}
// A replay acknowledges the already accepted sequence without moving the clock.
pub async fn beat(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let gid = text(&v, "id", 36)?;
    let seq = v["beat"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| bad("保护序号无效"))?;
    ensure(v == json!({"id":gid,"beat":seq}), "保护心跳参数无效")?;
    let mut c = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut c, &h).await?;
    customer(&u)?;
    auth::rate(&a, format!("disconnect-beat:{}", u.id), 80)?;
    let row = sqlx::query(
        "SELECT * FROM disconnect_guards WHERE id=? AND uid=? AND binding=? AND state='armed'",
    )
    .bind(gid)
    .bind(&u.id)
    .bind(session(&h)?)
    .fetch_optional(&mut *c)
    .await?
    .ok_or_else(|| bad("当前会话没有这组断线保护"))?;
    let at = now_ms();
    let mut end: i64 = row.get("deadline_ms");
    let current: i64 = row.get("beat");
    let seconds: i64 = row.get("seconds");
    ensure(
        at < end && at >= row.get("seen_ms"),
        "已到撤单时间，不能续期",
    )?;
    ensure(seq == current || seq == current + 1, "请刷新保护状态")?;
    if seq != current {
        ensure(at - row.get::<i64, _>("seen_ms") >= 1000, "请勿频繁续期")?;
        end = at + seconds * 1000;
        sqlx::query("UPDATE disconnect_guards SET seen_ms=?,deadline_ms=?,beat=? WHERE id=? AND state='armed'")
         .bind(at).bind(end).bind(seq).bind(gid).execute(&mut *c).await?;
    }
    c.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"id":gid,"serverMs":at,"beat":seq,"deadlineMs":end,"seconds":seconds}),
    ))
}
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        v["kind"] == KIND || v["kind"] == STOP,
        "仅可核对断线保护申请",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    ensure(s.user.role == "customer", "仅顾客本人可以核对申请")?;
    let dead = format!("disconnect-abandoned/{hash}");
    let item = match s.record {
        Some((k, _)) if k == dead => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &hash)?),
        None => {
            auth::rate(&app, format!("disconnect-resolve:{}", s.user.id), 40)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&s.user.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":s.user.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
