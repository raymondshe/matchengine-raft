use super::*;
use crate::auth;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='support_inbox')")
            .fetch_one(&mut *c)
            .await?;
    let catalog: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='support_deposits')",
    )
    .fetch_one(&mut *c)
    .await?;
    let old_definition: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name='support_cases'",
    )
    .fetch_optional(&mut *c)
    .await?;
    let extend_cases = old_definition.is_some_and(|s| {
        !s.contains("'deposit_check'")
            || !s.contains("'invite'")
            || !s.contains("'pnl_target'")
            || !s.contains("'reserve'")
            || !s.contains("'scaled'")
            || !s.contains("'outbound'")
            || !s.contains("'spot_grid'")
            || !s.contains("'twap'")
            || !s.contains("'trade_cooling'")
            || !s.contains("'futures_income'")
            || !s.contains("'convert_small'")
            || !s.contains("'position_reverse'")
            || !s.contains("'position_reduce'")
            || !s.contains("'vip'")
            || !s.contains("'margin_exit'")
            || !s.contains("'wallet_repay'")
            || !s.contains("'margin_interest'")
            || !s.contains("'margin_limit'")
            || !s.contains("'funding_cover'")
            || !s.contains("'disconnect'")
            || !s.contains("'exit_ladder'")
            || !s.contains("'xlan_drop'")
            || !s.contains("'launchpool'")
            || !s.contains("'position_guard'")
            || !s.contains("'earn'")
            || !s.contains("'position_leverage'")
            || !s.contains("'wallet_pay'")
            || !s.contains("'xlan'")
            || !s.contains("'statement'")
            || !s.contains("'margin_call'")
            || !s.contains("'margin_topup'")
            || !s.contains("'perp_condition'")
            || !s.contains("'convert'")
            || !s.contains("'liquidation'")
    });
    if extend_cases {
        sqlx::raw_sql(
            "DROP TRIGGER IF EXISTS support_case_state; DROP INDEX IF EXISTS support_case_open;
            ALTER TABLE support_cases RENAME TO support_cases_previous;",
        )
        .execute(&mut *c)
        .await?;
    }
    sqlx::raw_sql(include_str!("../../support_inbox.sql"))
        .execute(&mut *c)
        .await?;
    if extend_cases {
        sqlx::raw_sql("INSERT INTO support_cases(rowid,ticket,owner,kind,reference,network,entry,open,snapshot,recorded)
            SELECT rowid,ticket,owner,kind,reference,network,entry,open,snapshot,recorded FROM support_cases_previous;
            DROP TABLE support_cases_previous;").execute(&mut *c).await?;
    }
    if !catalog {
        sqlx::query("INSERT INTO support_deposits(owner,network,reference,entry)
            SELECT uid,network,txid,idx FROM (SELECT uid,network,txid,idx,created FROM deposits UNION ALL SELECT uid,network,txid,idx,created FROM native_deposit_receipts WHERE amount=0) ORDER BY created,network,txid,idx").execute(&mut *c).await?;
    }
    if !existing {
        sqlx::raw_sql("INSERT INTO support_inbox(ticket,owner,state,agent) SELECT id,uid,state,agent FROM tickets ORDER BY updated,rowid;
        INSERT INTO support_message_positions(seq,ticket,sender,position,sender_position)
           SELECT seq,ticket,sender,row_number() OVER(PARTITION BY ticket ORDER BY seq),row_number() OVER(PARTITION BY ticket,sender ORDER BY seq) FROM messages;
        INSERT INTO support_owner_unread(ticket,owner,through_seq)
           SELECT m.ticket,t.uid,MAX(m.seq) FROM messages m JOIN tickets t ON t.id=m.ticket LEFT JOIN reads r ON r.ticket=t.id AND r.uid=t.uid
           WHERE m.sender<>t.uid AND m.seq>COALESCE(r.seq,0) GROUP BY m.ticket;").execute(c).await?;
    }
    Ok(())
}

const FIELDS:&str="SELECT t.*,CAST(b.seq AS TEXT) priority,CAST(latest.seq AS TEXT) last_cursor,customer.nick AS customer,agent.nick AS agent_name,sc.kind AS receipt_kind,
 CASE WHEN ?2 AND t.agent IS NOT ?1 AND t.uid<>?1 THEN '接待后可查看会话内容' ELSE latest.body END AS latest,
 CASE WHEN ?2 AND t.agent IS NOT ?1 AND t.uid<>?1 THEN 0 ELSE COALESCE(last.position,0)-COALESCE((SELECT position FROM support_message_positions WHERE ticket=t.id AND seq<=r.seq ORDER BY seq DESC LIMIT 1),0)
 -COALESCE((SELECT sender_position FROM support_message_positions WHERE ticket=t.id AND sender=?1 ORDER BY seq DESC LIMIT 1),0)
 +COALESCE((SELECT sender_position FROM support_message_positions WHERE ticket=t.id AND sender=?1 AND seq<=r.seq ORDER BY seq DESC LIMIT 1),0) END AS unread
 FROM page b CROSS JOIN tickets t ON t.id=b.ticket JOIN users customer ON customer.id=t.uid LEFT JOIN users agent ON agent.id=t.agent
 LEFT JOIN reads r ON r.uid=?1 AND r.ticket=t.id LEFT JOIN support_cases sc ON sc.ticket=t.id
 LEFT JOIN messages latest ON latest.seq=(SELECT seq FROM messages WHERE ticket=t.id ORDER BY seq DESC LIMIT 1)
 LEFT JOIN support_message_positions last ON last.seq=latest.seq ORDER BY b.seq DESC";

fn criteria(staff: bool, lane: &str) -> Result<&'static str> {
    Ok(match (staff, lane) {
        (true, "all") => "1=1",
        (true, "open") => "state='open'",
        (true, "closed") => "state='closed'",
        (true, "waiting") => "state='open' AND agent IS NULL",
        (true, "assigned") => "state='open' AND agent=?1",
        (false, "all") => "owner=?1",
        (false, "open") => "owner=?1 AND state='open'",
        (false, "closed") => "owner=?1 AND state='closed'",
        _ => return Err(bad("会话队列不存在或不可查看")),
    })
}
async fn selected(
    c: &mut SqliteConnection,
    u: &User,
    id: &str,
    staff: bool,
) -> Result<Option<Value>> {
    ensure(!id.is_empty() && id.len() <= 64, "会话编号无效")?;
    let sql = format!(
        "WITH page AS (SELECT ticket,seq FROM support_inbox WHERE ticket=?3 AND (owner=?1 OR ?4)) {FIELDS}"
    );
    Ok(sqlx::query(&sql)
        .bind(&u.id)
        .bind(u.role == "support")
        .bind(id)
        .bind(staff)
        .fetch_optional(c)
        .await?
        .map(row))
}
async fn page(
    c: &mut SqliteConnection,
    u: &User,
    rule: &str,
    before: i64,
    watermark: i64,
    changed: bool,
    limit: i64,
) -> Result<Vec<Value>> {
    let current = format!(
        "SELECT ticket,seq FROM support_inbox WHERE {rule} AND seq<?3 AND seq<=?5 ORDER BY seq DESC LIMIT ?4"
    );
    let selection = if changed {
        format!(
            "SELECT * FROM ({current}) UNION ALL SELECT * FROM (SELECT ticket,seq FROM support_queue_history WHERE {rule} AND until_seq>?5 AND seq<?3 AND seq<=?5 ORDER BY seq DESC LIMIT ?4) ORDER BY seq DESC LIMIT ?4"
        )
    } else {
        current
    };
    let sql = format!("WITH page AS MATERIALIZED ({selection}) {FIELDS}");
    Ok(sqlx::query(&sql)
        .bind(&u.id)
        .bind(u.role == "support")
        .bind(before)
        .bind(limit)
        .bind(watermark)
        .fetch_all(c)
        .await?
        .into_iter()
        .map(row)
        .collect())
}
pub async fn legacy(
    c: &mut SqliteConnection,
    u: &User,
    include: Option<&str>,
) -> Result<Vec<Value>> {
    let mut items = page(
        c,
        u,
        criteria(u.staff(), "all")?,
        i64::MAX,
        i64::MAX,
        false,
        250,
    )
    .await?;
    if let Some(id) = include
        && !items.iter().any(|t| t["id"] == id)
        && let Some(t) = selected(c, u, id, u.staff()).await?
    {
        items.push(t)
    }
    Ok(items)
}
pub async fn has_unread(c: &mut SqliteConnection, u: &User) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM support_owner_unread WHERE owner=?)")
            .bind(&u.id)
            .fetch_one(c)
            .await?,
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    scope: Option<String>,
    lane: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
    include: Option<String>,
}
fn scope(u: &User, lane: &str, base: &str) -> String {
    format!(
        "support-inbox-v1\0{}\0{}\0{}\0{lane}\0{base}",
        u.id,
        u.role,
        u.staff()
    )
}
pub(super) fn cursor(key: &hmac::Key, u: &User, lane: &str, water: i64, last: i64) -> String {
    let base = format!("{water}.{last}");
    format!(
        "{base}.{}",
        hex::encode(hmac::sign(key, scope(u, lane, &base).as_bytes()).as_ref())
    )
}
pub(super) fn parse(key: &hmac::Key, u: &User, lane: &str, raw: &str) -> Result<(i64, i64)> {
    let invalid = || bad("翻页位置与当前会话列表不符");
    ensure(raw.len() <= 106, "会话翻页位置无效")?;
    let (base, tag) = raw.rsplit_once('.').ok_or_else(invalid)?;
    hmac::verify(
        key,
        scope(u, lane, base).as_bytes(),
        &hex::decode(tag).map_err(|_| invalid())?,
    )
    .map_err(|_| invalid())?;
    let (a, b) = base.split_once('.').ok_or_else(invalid)?;
    let (water, last) = (
        a.parse::<i64>().map_err(|_| invalid())?,
        b.parse::<i64>().map_err(|_| invalid())?,
    );
    ensure(last > 0 && last <= water, "会话翻页位置无效")?;
    Ok((water, last))
}
pub async fn list(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<List>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = params.map_err(|_| bad("会话分页参数无效"))?;
    let staff = match q.scope.as_deref() {
        None => u.staff(),
        Some("mine") => false,
        Some("staff") if u.staff() => true,
        Some("staff") => return Err(denied("需要接待权限")),
        _ => return Err(bad("会话范围无效")),
    };
    let lane = q.lane.as_deref().unwrap_or("all");
    let rule = criteria(staff, lane)?;
    let scope = if staff { "staff" } else { "mine" };
    let audience = format!("{scope}/{lane}");
    let size = q.limit.unwrap_or(25);
    ensure((1..=100).contains(&size), "会话页大小无效")?;
    let current: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM support_inbox")
        .fetch_one(&mut *tx)
        .await?;
    let (water, before) = if let Some(s) = q.before {
        parse(&app.market_cursor_key, &u, &audience, &s)?
    } else {
        (current, i64::MAX)
    };
    ensure(water <= current, "会话排序已更新，请回到首页")?;
    let mut items = page(
        &mut tx,
        &u,
        rule,
        before,
        water,
        current != water,
        (size + 1) as i64,
    )
    .await?;
    let next = if items.len() > size {
        items.truncate(size);
        let n = items[size - 1]["priority"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| bad("会话排序损坏"))?;
        Some(cursor(&app.market_cursor_key, &u, &audience, water, n))
    } else {
        None
    };
    let chosen = if let Some(id) = q.include {
        if let Some(r) = items.iter().find(|r| r["id"] == id) {
            Some(r.clone())
        } else {
            selected(&mut tx, &u, &id, staff).await?
        }
    } else {
        None
    };
    let unread = if staff {
        None
    } else {
        Some(has_unread(&mut tx, &u).await?)
    };
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"lane":lane,"supportUnread":unread,"items":items,"next":next,"selected":chosen}),
    ))
}
