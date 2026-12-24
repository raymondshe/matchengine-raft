//! One authorization for multiple sides of one perpetual market. A batch
//! never merges lots, never changes a counterparty's election or edits orders.
use super::*;
use serde::Serialize;
use std::collections::BTreeSet;
mod audit;
mod history;
pub use audit::{install, ledger};
pub use history::{history, resolve};
const KIND: &str = "leverage_batch";
const LIMIT: usize = 32;
type Reply = Result<Json<Value>>;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    symbol: String,
    side: String,
    target: i64,
    release: bool,
    contracts: Vec<String>,
}
fn valid_scope(symbol: &str, side: &str) -> bool {
    BASES.contains(&symbol) && matches!(side, "long" | "short" | "all")
}
impl Spec {
    fn valid(&self) -> bool {
        valid_scope(&self.symbol, &self.side)
            && LEVELS.contains(&self.target)
            && self.contracts.len() <= LIMIT
            && self
                .contracts
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 64)
            && self.contracts.iter().collect::<BTreeSet<_>>().len() == self.contracts.len()
    }
    fn accepts(&self, s: &Snapshot) -> bool {
        self.symbol == s.symbol && (self.side == "all" || self.side == s.side())
    }
}
fn customer(u: &User) -> Result<()> {
    ensure(u.role == "customer", "只可调整本人持仓")?;
    u.active()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    symbol: String,
    side: String,
    before: Option<i64>,
}

const SELECT: &str = "SELECT c.rowid AS ordinal,c.id,c.created,c.entry,c.quantity,
 CASE WHEN c.buyer=?1 THEN 'long' ELSE 'short' END AS direction,
 CASE WHEN c.buyer=?1 THEN c.long_margin ELSE c.short_margin END AS margin,
 CASE WHEN c.buyer=?1 THEN t.long_leverage ELSE t.short_leverage END AS leverage
 FROM contracts c LEFT JOIN position_margin_terms t ON t.contract_id=c.id
 WHERE c.state='open' AND c.symbol=?2 AND c.rowid<?4
 AND ((c.buyer=?1 AND ?3 IN ('long','all')) OR (c.seller=?1 AND ?3 IN ('short','all')))
 ORDER BY c.rowid DESC LIMIT ?5";
async fn page(c: &mut SqliteConnection, u: &User, q: &Scope, n: usize) -> Result<Vec<SqliteRow>> {
    ensure(
        valid_scope(&q.symbol, &q.side) && q.before.is_none_or(|k| k > 0),
        "请选择合约和持仓方向",
    )?;
    Ok(sqlx::query(SELECT)
        .bind(&u.id)
        .bind(&q.symbol)
        .bind(&q.side)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind(n as i64 + 1)
        .fetch_all(c)
        .await?)
}
pub async fn lots(State(a): State<App>, h: HeaderMap, Query(q): Query<Scope>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    let rows = page(&mut tx, &u, &q, 12).await?;
    let items:Vec<_>=rows.iter().take(12).map(|r|json!({
       "contract":r.get::<&str,_>("id"),"side":r.get::<&str,_>("direction"),
       "opened":r.get::<i64,_>("created"),"entry":fmt(r.get("entry")),"quantity":fmt(r.get("quantity")),
       "margin":fmt(r.get("margin")),"previous":r.get::<Option<i64>,_>("leverage")
    })).collect();
    let next = (rows.len() > 12).then(|| rows[11].get::<i64, _>("ordinal").to_string());
    Ok(Json(
        json!({"owner":u.id,"symbol":q.symbol,"side":q.side,"items":items,"next":next}),
    ))
}
struct Batch {
    body: Value,
    stamp: Option<Vec<u8>>,
    changes: Vec<(Snapshot, Decision)>,
}
async fn plan(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    spec: &Spec,
    key: &str,
    at: i64,
) -> Result<Batch> {
    customer(u)?;
    let now = now_ms();
    ensure(
        at <= now && at > now - LIFETIME,
        "调杠杆试算已过期，请重新核对",
    )?;
    ensure(spec.valid(), "请核对合约、杠杆倍数和仓位选择")?;
    let origin = json!({"symbol":spec.symbol});
    ensure(
        trade::clearing::command_barrier(c, &u.id, KIND, &origin)
            .await?
            .is_none(),
        "正在结算合约风险任务，请稍后重试",
    )?;
    let ids: Vec<String> = if spec.contracts.is_empty() {
        let q = Scope {
            symbol: spec.symbol.clone(),
            side: spec.side.clone(),
            before: None,
        };
        let rows = page(c, u, &q, LIMIT).await?;
        ensure(
            rows.len() <= LIMIT,
            "该范围超过 32 笔，请改用指定仓位分批调整",
        )?;
        rows.into_iter().map(|r| r.get("id")).collect()
    } else {
        spec.contracts.clone()
    };
    ensure(!ids.is_empty(), "所选方向没有可调整的仓位")?;
    let (free_before, held_before) = balance(c, &u.id, "futures", "USDT").await?;
    let (price, observed) = trade::stored_mark(c, &spec.symbol)
        .await?
        .filter(|&(m, t)| m > 0 && trade::fresh_mark(t))
        .ok_or_else(|| bad("合约标记价已过期，请等待新报价"))?;
    let mut skipped = vec![];
    let mut pending = vec![];
    let mut raises = false;
    for lot in ids {
        let s = Snapshot::load(c, u, &lot).await?;
        ensure(spec.accepts(&s), "仓位与所选交易对或方向不一致")?;
        if let Some(reason) = s.blocker() {
            return Err(bad(reason));
        }
        let old = s
            .rule()
            .leverage
            .ok_or_else(|| bad("包含旧版仓位，请改选有杠杆记录的仓位"))?;
        if old == spec.target {
            skipped.push(json!({"contract":s.id,"side":s.side(),"previous":old,"quantity":fmt(s.terms.quantity),"entry":fmt(s.terms.entry),"margin":fmt(s.margin())}));
            continue;
        }
        raises |= spec.target > old;
        // Only release an actual surplus on a raise. A losing position can
        // still require additional collateral when its leverage is increased.
        let release = spec.release
            && spec.target > old
            && target_margin(s.terms, s.long, price, old, spec.target, true).is_ok();
        pending.push((s, release))
    }
    ensure(!pending.is_empty(), "所选仓位已是目标倍数，无需调整")?;
    if raises {
        crate::cooling::allow(c, &u.id, "futures").await?
    }
    // Apply returns before additions so that the preview and ledger use the
    // exact same intermediate free and held amounts. Nothing is visible mid-batch.
    pending.sort_by_key(|(s, release)| (!*release, s.id.clone()));
    let (mut free, mut held) = (free_before, held_before);
    let (mut add, mut remove) = (0i128, 0i128);
    let mut changes = vec![];
    let mut lines = vec![];
    let mut revisions = vec![];
    let expires = at + LIFETIME;
    for (mut s, release) in pending {
        s.free = free;
        s.held = held;
        let d = s.leverage_plan(a, &u.id, spec.target, release, expires)?;
        let p = &d.p;
        ensure(
            p.amount <= MAX_FIXED && p.mark == price && p.marked_ms == observed,
            "仓位金额或行情不一致",
        )?;
        free = free
            .checked_sub(p.delta)
            .ok_or_else(|| bad("可用余额超出范围"))?;
        held = held
            .checked_add(p.delta)
            .filter(|x| *x >= 0)
            .ok_or_else(|| bad("冻结余额超出范围"))?;
        if p.delta > 0 {
            add += i128::from(p.delta)
        } else {
            remove -= i128::from(p.delta)
        }
        revisions.push(p.tag.clone());
        lines.push(json!({"contract":s.id,"side":s.side(),"quantity":fmt(s.terms.quantity),"entry":fmt(s.terms.entry),
         "previous":d.previous,"target":d.target,"release":release,"direction":p.direction,"amount":fmt(p.amount),
         "marginBefore":fmt(s.margin()),"marginAfter":fmt(p.after),
         "triggerBefore":s.trigger(s.terms).map(fmt),"triggerAfter":p.own_trigger(s.long).map(fmt)}));
        changes.push((s, d))
    }
    let stamp = if free >= 0 {
        let wallet_revision:i64=sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=? AND wallet='futures' AND asset='USDT'").bind(&u.id).fetch_one(&mut *c).await?;
        let seal = json!([
            "leverage-batch/1",
            a.environment(),
            auth::secret(h)?,
            u.id,
            key,
            at,
            spec,
            skipped,
            wallet_revision,
            revisions
        ]);
        Some(
            hmac::sign(&a.market_cursor_key, seal.to_string().as_bytes())
                .as_ref()
                .to_vec(),
        )
    } else {
        None
    };
    let body = json!({"id":key,"kind":KIND,"owner":u.id,"request":spec,"quotedMs":at,"expiresMs":expires,
         "mark":fmt(price),"markAt":observed,"skipped":skipped,"lines":lines,"add":fmt_wide(add),"remove":fmt_wide(remove),
         "freeBefore":fmt(free_before),"freeAfter":(free>=0).then(||fmt(free)),"missing":fmt_wide((-i128::from(free)).max(0))});
    Ok(Batch {
        body,
        stamp,
        changes,
    })
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    auth::rate(&a, format!("leverage-preview:{}", u.id), 60)?;
    let spec: Spec = serde_json::from_value(v).map_err(|_| bad("请核对批量调杠杆参数"))?;
    let b = plan(&a, &mut tx, &u, &h, &spec, &id(), now_ms()).await?;
    Ok(Json(
        json!({"terms":b.body,"stamp":b.stamp.map(hex::encode),"serverMs":now_ms()}),
    ))
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    let key = text(v, "id", 36)?;
    let stamp = text(v, "stamp", 64)?;
    let at = v["quotedMs"].as_i64().ok_or_else(|| bad("试算时间无效"))?;
    let spec: Spec =
        serde_json::from_value(v["request"].clone()).map_err(|_| bad("请重新核对杠杆调整范围"))?;
    ensure(
        history::valid_key(key, nonce)
            && v == &json!({"kind":KIND,"id":key,"symbol":spec.symbol,"request":spec,"quotedMs":at,"stamp":stamp}),
        "批次请求与原试算不符",
    )?;
    let mut b = plan(a, c, u, h, &spec, key, at).await?;
    let expected = b.stamp.ok_or_else(|| bad("合约可用余额不足，请重新试算"))?;
    ensure(
        stamp == hex::encode(expected),
        "仓位、余额、标记价或登录状态已变化，请重新试算",
    )?;
    let mut receipts = vec![];
    for (s, d) in &b.changes {
        let item = post(c, u, s, d).await?;
        receipts.push(item)
    }
    let now = now_ms();
    ensure(
        now >= at && now < at + LIFETIME && trade::fresh_mark(b.changes[0].1.p.marked_ms),
        "调杠杆试算或标记价过期，已撤回整批",
    )?;
    let (free, held) = balance(c, &u.id, "futures", "USDT").await?;
    let initial = &b.changes[0].0;
    ensure(
        b.body["freeAfter"] == fmt(free)
            && i128::from(initial.free) + i128::from(initial.held)
                == i128::from(free) + i128::from(held),
        "合约余额不一致，已撤回整批",
    )?;
    let seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0)+1 FROM leverage_batches")
        .fetch_one(&mut *c)
        .await?;
    b.body["lines"] = json!(receipts);
    b.body["seq"] = json!(seq.to_string());
    b.body["createdMs"] = json!(now);
    sqlx::query("INSERT INTO leverage_batches(seq,id,uid,nonce,symbol,side,target,size,created_ms,intent,result_hash) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
     .bind(seq).bind(key).bind(&u.id).bind(nonce).bind(&spec.symbol).bind(&spec.side).bind(spec.target).bind(receipts.len() as i64).bind(now)
     .bind(v.to_string()).bind(digest(b.body.to_string().as_bytes())).execute(&mut *c).await?;
    for (i, r) in receipts.iter().enumerate() {
        sqlx::query(
            "INSERT INTO leverage_batch_items(batch,ordinal,reference,contract) VALUES(?,?,?,?)",
        )
        .bind(key)
        .bind(i as i64)
        .bind(text(r, "id", 64)?)
        .bind(text(r, "contract", 64)?)
        .execute(&mut *c)
        .await?;
    }
    crate::core::audit(c, &u.id, KIND, key, &receipts.len().to_string()).await?;
    Ok(b.body)
}
