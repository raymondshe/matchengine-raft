// An order identifies its two participants. Public feedback uses an independent opaque ID.
use crate::{auth, core::*, support};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod files;
mod read;
pub use read::{cases, order, public, received, score};

const SCHEMA: &str = include_str!("../c2c_feedback.sql");
const POSITIVE: &[&str] = &["fast_payment", "fast_release", "responsive", "smooth"];
const NEGATIVE: &[&str] = &["slow_payment", "slow_release", "no_response", "terms"];

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let installed: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_feedback','c2c_feedback_events','c2c_feedback_cases','c2c_feedback_totals','c2c_feedback_files')").fetch_one(&mut *c).await?;
    ensure(
        installed == 5 || (installed == 0 && !audit::evidence(c).await?),
        "C2C 评价账本结构不完整，请核对备份",
    )?;
    sqlx::raw_sql(SCHEMA).execute(c).await?;
    Ok(())
}

fn message(v: &Value, field: &str, min: usize, max: usize) -> Result<String> {
    let s = v
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| bad("请填写交易评价内容"))?
        .trim();
    ensure(
        s.chars().count() <= max
            && s.chars().filter(|c| !c.is_whitespace()).count() >= min
            && !s.chars().any(|c| c.is_control() && c != '\n'),
        "文字长度或格式有误，差评须至少填写 10 个非空白字符",
    )?;
    Ok(s.to_owned())
}
fn content(v: &Value) -> Result<Value> {
    let rating = choice(v, "rating", &["positive", "negative"])?;
    let body = message(v, "text", if rating == "negative" { 10 } else { 0 }, 500)?;
    let anonymous = v["anonymous"]
        .as_bool()
        .ok_or_else(|| bad("请选择是否匿名"))?;
    let allowed = if rating == "positive" {
        POSITIVE
    } else {
        NEGATIVE
    };
    let mut tags = Vec::new();
    for item in v["tags"].as_array().ok_or_else(|| bad("评价标签无效"))? {
        let tag = item
            .as_str()
            .filter(|t| allowed.contains(t))
            .ok_or_else(|| bad("标签与好评或差评不一致"))?;
        ensure(
            tags.len() < 3 && !tags.contains(&tag),
            "最多选三个不同的标签",
        )?;
        tags.push(tag);
    }
    Ok(json!({"rating":rating,"text":body,"tags":tags,"anonymous":anonymous}))
}

async fn parties(c: &mut SqliteConnection, order: &str, viewer: &str) -> Result<(String, bool)> {
    sqlx::query_as("SELECT CASE WHEN buyer=?2 THEN seller ELSE buyer END,
        state IN('filled','disputed','refunded') OR (state IN('pending','paid') AND EXISTS(SELECT 1 FROM c2c_reviews r WHERE r.order_id=o.id AND r.phase='escrow'))
        FROM p2p_orders o WHERE id=?1 AND ?2 IN(buyer,seller)")
        .bind(order).bind(viewer).fetch_optional(c).await?.ok_or_else(||Error(StatusCode::NOT_FOUND,"没有可查询的本人订单".into()))
}

const CURRENT: &str = "SELECT f.*,a.state case_state,a.ticket case_ticket FROM c2c_feedback f LEFT JOIN c2c_feedback_cases a ON a.appeal=f.appeal";

pub(super) fn receipt(row: &SqliteRow) -> Result<Value> {
    let data: Value = serde_json::from_str(row.get("data")).map_err(|_| bad("评价事件格式无效"))?;
    let seq = row.get::<i64, _>("seq").to_string();
    let action = row.get::<&str, _>("action");
    let owner = row.get::<&str, _>("actor");
    let id = row.get::<&str, _>("feedback");
    let ticket = row.get::<Option<&str>, _>("ticket");
    let commitment = json!([
        "c2c-feedback-v1",
        id,
        seq,
        owner,
        action,
        row.get::<i64, _>("previous"),
        row.get::<Option<i64>, _>("source"),
        row.get::<&str, _>("nonce"),
        row.get::<i64, _>("at"),
        ticket,
        data
    ]);
    Ok(
        json!({"type":"c2cFeedback","owner":owner,"feedback":id,"revision":seq,"action":action,"ticket":ticket,"commitment":digest(commitment.to_string().as_bytes())}),
    )
}

pub async fn change(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
    action: &str,
) -> Result<Value> {
    let order_action = matches!(action, "write" | "delete");
    let row = if order_action {
        let order = text(v, "order", 36)?;
        let (subject, eligible) = parties(c, order, &u.id).await?;
        let existing = sqlx::query_scalar::<_, String>(
            "SELECT id FROM c2c_feedback WHERE order_id=? AND author=?",
        )
        .bind(order)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?;
        let feedback = match existing {
            Some(f) => f,
            None => {
                ensure(
                    eligible && action == "write",
                    "订单成交或进入托管申诉后可评价",
                )?;
                let f = id();
                sqlx::query("INSERT INTO c2c_feedback(id,order_id,author,subject) VALUES(?,?,?,?)")
                    .bind(&f)
                    .bind(order)
                    .bind(&u.id)
                    .bind(subject)
                    .execute(&mut *c)
                    .await?;
                f
            }
        };
        sqlx::query(&format!("{CURRENT} WHERE f.id=?"))
            .bind(feedback)
            .fetch_one(&mut *c)
            .await?
    } else {
        let f = text(v, "feedback", 36)?;
        let row = sqlx::query(&format!("{CURRENT} WHERE f.id=?"))
            .bind(f)
            .fetch_optional(&mut *c)
            .await?;
        row.filter(|r| {
            if matches!(action, "keep" | "remove") {
                u.staff()
                    && ![r.get::<&str, _>("author"), r.get("subject")].contains(&u.id.as_str())
            } else {
                r.get::<&str, _>("subject") == u.id
            }
        })
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可办理的交易评价".into()))?
    };
    let head = row.get::<i64, _>("head");
    if v["expected"] != head.to_string().as_str() {
        return Err(Error(
            StatusCode::CONFLICT,
            "评价已有新版本，请刷新后核对".into(),
        ));
    }
    let state = row.get::<&str, _>("state");
    let feedback = row.get::<&str, _>("id");
    let mut ticket = None;
    let data = match action {
        "write" => {
            u.active()?;
            ensure(state != "removed", "这笔评价已由平台移除")?;
            content(v)?
        }
        "delete" => {
            ensure(state == "visible", "当前没有可删除的评价")?;
            json!({})
        }
        "reply" => {
            u.active()?;
            ensure(state == "visible", "评价已撤下，请刷新")?;
            let body = message(v, "text", 0, 500)?;
            ensure(
                !body.is_empty() || row.get::<Option<i64>, _>("reply").is_some(),
                "请输入回复内容",
            )?;
            json!({"text":body})
        }
        "appeal" => {
            ensure(
                state == "visible" && row.get::<Option<i64>, _>("appeal").is_none(),
                "本版评价已申请过复核或已撤下",
            )?;
            let reason = message(v, "reason", 1, 500)?;
            ticket = Some(support::new_ticket(c, u, "C2C 交易评价复核", &reason, "").await?);
            json!({"reason":reason})
        }
        "keep" | "remove" => {
            let appeal = row.get::<Option<i64>, _>("appeal");
            ensure(
                row.get::<Option<&str>, _>("case_state") == Some("open")
                    && appeal.is_some()
                    && v["appeal"] == json!(appeal.map(|n| n.to_string())),
                "请核对待处理的原评价版本",
            )?;
            let files: i64 = sqlx::query_scalar(
                "SELECT coalesce(max(seq),0) FROM c2c_feedback_files WHERE appeal=?",
            )
            .bind(appeal)
            .fetch_one(&mut *c)
            .await?;
            if !(files == 0 && v["evidenceHead"].is_null()
                || v["evidenceHead"] == files.to_string().as_str())
            {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "复核凭证已更新，请核对后重新提交".into(),
                ));
            }
            let room = row.get::<&str, _>("case_ticket");
            let access = support::access(c, u, room).await?;
            if !access.visible(u) {
                return Err(denied("请先接待本案客服会话"));
            }
            let reason = message(v, "reason", 1, 500)?;
            let label = if action == "keep" {
                "保留原评价"
            } else {
                "移除原评价"
            };
            support::insert(c, room, &u.id, &format!("平台复核结果为{label}。{reason}")).await?;
            json!({"appeal":v["appeal"],"reason":reason,"evidenceHead":files.to_string()})
        }
        _ => return Err(bad("未知的评价操作")),
    };
    let event=sqlx::query("INSERT INTO c2c_feedback_events(feedback,previous,source,action,actor,nonce,at,data,ticket)
        VALUES(?,?,?,?,?,?,?,?,?) RETURNING *").bind(feedback).bind(head).bind(row.get::<Option<i64>,_>("content")).bind(action)
        .bind(&u.id).bind(nonce).bind(now_ms()).bind(data.to_string()).bind(ticket).fetch_one(c).await?;
    receipt(&event)
}
