//! One signed preview and one atomic posting for a customer's own subaccounts.
use super::*;
use crate::{auth, native_deposits};
use ring::hmac;
use rusqlite::{Connection as Db, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

type Reply = Result<Json<Value>>;
const KIND: &str = "transfer_batch";
const TTL: i64 = 60_000;
const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('transfer_batches','transfer_legs')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='transfer_batch') OR EXISTS(SELECT 1 FROM commands WHERE nonce GLOB 'bt-*' AND result LIKE '%\"kind\":\"transfer_batch\"%')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n != 2 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?,
            "批量划转数据表缺失，请恢复原账本",
        )?
    }
    sqlx::raw_sql(include_str!("../../transfer_batches.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn touches_futures(v: &Value) -> bool {
    v["terms"]["items"].as_array().is_some_and(|a| {
        a.iter()
            .any(|s| s["from"] == "futures" || s["to"] == "futures")
    })
}
#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Item {
    from: String,
    to: String,
    asset: String,
    amount: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    items: Vec<Item>,
}
#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Pocket {
    wallet: String,
    asset: String,
    free: String,
    held: String,
    after: String,
    last: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Terms {
    id: String,
    owner: String,
    quoted_ms: i64,
    expires_ms: i64,
    items: Vec<Item>,
    balances: Vec<Pocket>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pair {
    reference: String,
    debit: String,
    credit: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    kind: String,
    seq: String,
    id: String,
    owner: String,
    at_ms: i64,
    terms: Terms,
    postings: Vec<Pair>,
}
type Deltas = BTreeMap<(String, String), i64>;

// A wallet/asset can be split among destinations or receive from several sources.
// No leg can spend the incoming proceeds of another leg in the same instruction.
fn deltas(items: &[Item]) -> Result<Deltas> {
    ensure((1..=12).contains(&items.len()), "一次请选择 1 至 12 笔划转")?;
    let mut routes = BTreeSet::new();
    let mut delta = Deltas::new();
    for item in items {
        let Item {
            from,
            to,
            asset,
            amount,
        } = item;
        ensure(
            matches!(asset.as_str(), "BTC" | "ETH" | "SOL" | "BNB" | "USDT"),
            "不支持的划转币种",
        )?;
        transfer_route(from, to, asset)?;
        ensure(
            routes.insert((from, to, asset)),
            "同一币种和方向请合并为一笔",
        )?;
        let q = fixed(amount)?;
        ensure(fmt(q) == *amount, "请使用标准小数填写数量")?;
        for (account, change) in [(from, -q), (to, q)] {
            let d = delta.entry((account.clone(), asset.clone())).or_default();
            ensure(
                *d == 0 || d.signum() == change.signum(),
                "同币种不能在同一账户同时划入和划出",
            )?;
            *d = d
                .checked_add(change)
                .ok_or_else(|| bad("合计划转数量超出范围"))?;
        }
    }
    Ok(delta)
}
fn projected(free: i64, d: i64, w: &str, a: &str) -> Result<i64> {
    let n = free
        .checked_add(d)
        .ok_or_else(|| bad("划入后余额超出范围"))?;
    ensure(n >= 0, &format!("{w} 的 {a} 可用余额不足，请核对各笔合计"))?;
    Ok(n)
}
async fn balances(c: &mut SqliteConnection, uid: &str, items: &[Item]) -> Result<Vec<Pocket>> {
    let changes = deltas(items)?;
    let mut result = vec![];
    let mut checked = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for ((w, a), &d) in &changes {
        if checked.insert(a) {
            native_deposits::asset_available(c, a).await?;
        }
        let (free, held) = balance(c, uid, w, a).await?;
        let after = projected(free, d, w, a)?;
        let last: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=? AND wallet=? AND asset=?",
        )
        .bind(uid)
        .bind(w)
        .bind(a)
        .fetch_one(&mut *c)
        .await?;
        result.push(Pocket {
            wallet: w.clone(),
            asset: a.clone(),
            free: fmt(free),
            held: fmt(held),
            after: fmt(after),
            last: last.to_string(),
        });
        if d < 0 && w.starts_with("margin:") {
            sources.insert(w);
        }
    }
    // Test the aggregate debit against current debt without relying on incoming assets.
    for w in sources {
        let m = Market::wallet(w).ok_or_else(|| bad("请选择有效的逐仓账户"))?;
        let mut p = Portfolio::read(c, uid, m).await?;
        if p.coins.iter().all(|h| h.loan.owed() == 0) {
            continue;
        }
        for (coin, h) in m.coins().iter().zip(&mut p.coins) {
            if let Some(&d) = changes.get(&(w.clone(), coin.to_string()))
                && d < 0
            {
                h.free = projected(h.free, d, w, coin)?;
            }
        }
        let price = trade::references::fresh_spot(c, m.symbol).await?.0;
        let k = limits::factor(c, uid, m).await?;
        if k < 6 {
            limits::guard(&p, price, k)?;
        }
        ensure(
            p.within(price, 150),
            &format!("{} 逐仓合计划出后保证金不足，请减少数量", m.symbol),
        )?;
    }
    Ok(result)
}
impl Terms {
    fn seal(&self, a: &App, h: &HeaderMap) -> Result<Vec<u8>> {
        serde_json::to_vec(&("transfer-batch/1", a.environment(), auth::secret(h)?, self))
            .map_err(|_| bad("批量划转预览无效"))
    }
}
fn customer(u: &User) -> Result<()> {
    u.active()?;
    ensure(u.role == "customer", "仅限本人顾客账户划转")
}
pub async fn preview(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&app, format!("transfer-batch-preview:{}", u.id), 40)?;
    let Request { items } = serde_json::from_value(v).map_err(|_| bad("请核对划转明细"))?;
    let balances = balances(&mut tx, &u.id, &items).await?;
    let at = now_ms();
    let terms = Terms {
        id: id(),
        owner: u.id,
        quoted_ms: at,
        expires_ms: at + TTL,
        items,
        balances,
    };
    let stamp = hex::encode(hmac::sign(&app.market_cursor_key, &terms.seal(&app, &h)?).as_ref());
    Ok(Json(
        json!({"terms":terms,"stamp":stamp,"serverMs":now_ms()}),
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
    customer(u)?;
    let t: Terms =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新预览批量划转"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        t.owner == u.id
            && nonce == format!("bt-{}", t.id)
            && t.quoted_ms.checked_add(TTL) == Some(t.expires_ms)
            && v == &json!({"kind":KIND,"terms":t,"stamp":stamp})
            && hmac::verify(
                &a.market_cursor_key,
                &t.seal(a, h)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "批量划转预览与当前账户、设备或明细不符",
    )?;
    ensure(
        t.balances == balances(c, &u.id, &t.items).await?,
        "余额或相关流水已变化，请重新预览",
    )?;
    let at = now_ms();
    ensure(
        (t.quoted_ms..t.expires_ms).contains(&at),
        "批量划转预览已过期",
    )?;
    let seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0)+1 FROM transfer_batches")
        .fetch_one(&mut *c)
        .await?;
    let mut postings = vec![];
    for item in &t.items {
        let (reference, debit, credit) = post_transfer(
            c,
            u,
            &item.from,
            &item.to,
            &item.asset,
            fixed(&item.amount)?,
        )
        .await?;
        postings.push(Pair {
            reference,
            debit: debit.to_string(),
            credit: credit.to_string(),
        });
    }
    let r = Receipt {
        kind: KIND.into(),
        owner: u.id.clone(),
        id: t.id.clone(),
        seq: seq.to_string(),
        at_ms: at,
        terms: t,
        postings,
    };
    let out = json!(r);
    sqlx::query("INSERT INTO transfer_batches(seq,id,uid,nonce,at_ms,size,intent,receipt) VALUES(?,?,?,?,?,?,?,?)")
    .bind(seq).bind(&r.id).bind(&u.id).bind(nonce).bind(at).bind(r.postings.len() as i64).bind(v.to_string()).bind(out.to_string()).execute(&mut *c).await?;
    for (position, (item, p)) in r.terms.items.iter().zip(&r.postings).enumerate() {
        sqlx::query("INSERT INTO transfer_legs(batch,position,reference,debit,credit,asset,source,destination,amount) VALUES(?,?,?,?,?,?,?,?,?)")
    .bind(&r.id).bind(position as i64).bind(&p.reference).bind(&p.debit).bind(&p.credit).bind(&item.asset).bind(&item.from).bind(&item.to).bind(fixed(&item.amount)?).execute(&mut *c).await?;
    }
    audit(c, &u.id, KIND, &r.id, &r.postings.len().to_string()).await?;
    Ok(out)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    scope: Option<String>,
    uid: Option<String>,
    asset: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<Search>, axum::extract::rejection::QueryRejection>,
) -> Reply {
    let Query(q) = params.map_err(|_| bad("批量划转查询参数无效"))?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let uid = match scope {
        "mine" => {
            ensure(u.role == "customer" && q.uid.is_none(), "只可查询本人划转")?;
            Some(u.id.as_str())
        }
        "platform" => {
            u.admin()?;
            q.uid.as_deref()
        }
        _ => return Err(bad("查询范围无效")),
    };
    let limit = q.limit.unwrap_or(20);
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=50).contains(&limit)
            && before > 0
            && [uid, q.reference.as_deref()]
                .into_iter()
                .flatten()
                .all(|s| !s.is_empty() && s.len() <= 64),
        "请核对批次、账户与分页参数",
    )?;
    let mut sql = sqlx::QueryBuilder::new(
        "SELECT b.seq,b.id,b.uid,b.receipt FROM transfer_batches b WHERE b.seq<",
    );
    sql.push_bind(before);
    if let Some(uid) = uid {
        sql.push(" AND b.uid=").push_bind(uid);
    }
    if let Some(reference) = q.reference.as_deref() {
        sql.push(" AND b.id IN (SELECT ")
            .push_bind(reference)
            .push(" UNION ALL SELECT batch FROM transfer_legs WHERE reference=")
            .push_bind(reference)
            .push(")");
    }
    if let Some(asset) = q.asset.as_deref() {
        ensure(
            matches!(asset, "USDT" | "ETH" | "BTC" | "BNB" | "SOL"),
            "划转币种无效",
        )?;
        sql.push(" AND EXISTS(SELECT 1 FROM transfer_legs l WHERE l.batch=b.id AND l.asset=")
            .push_bind(asset)
            .push(")");
    }
    sql.push(" ORDER BY b.seq DESC LIMIT ")
        .push_bind(limit as i64 + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = vec![];
    for row in rows.iter().take(limit) {
        let receipt: Receipt =
            serde_json::from_str(row.get("receipt")).map_err(|_| bad("批量划转回执无效"))?;
        ensure(
            receipt.owner == row.get::<&str, _>("uid")
                && receipt.terms.owner == receipt.owner
                && receipt.id == row.get::<&str, _>("id")
                && receipt.seq == row.get::<i64, _>("seq").to_string(),
            "回执归属不符",
        )?;
        items.push(receipt);
    }
    let next = (rows.len() > limit).then(|| &items[limit - 1].seq);
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":items,"next":next}),
    ))
}
// Persist only the batch identifier on the device. A late confirm cannot post
// after resolve commits an abandonment under the identical owner and nonce.
pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let key = text(&v, "id", 36)?;
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        uuid::Uuid::parse_str(key).is_ok_and(|i| i.to_string() == key)
            && nonce == format!("bt-{key}"),
        "批量划转编号无效",
    )?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(
        u.role == "customer" && v == json!({"id":key,"owner":u.id}),
        "仅可核对本人批次",
    )?;
    let dead = format!("abandoned/{KIND}/{key}");
    let item = match session.record {
        Some((k, _)) if k == dead => None,
        Some((_, s)) => {
            let r: Receipt = serde_json::from_str(&s).map_err(|_| bad("原请求不是批量划转"))?;
            ensure(
                r.kind == KIND && r.owner == u.id && r.id == key && r.terms.owner == u.id,
                "原申请不符",
            )?;
            Some(r)
        }
        None => {
            auth::rate(&app, format!("transfer-batch-resolution:{}", u.id), 50)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"id":key,"owner":u.id,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
fn verify(db: &Db, row: &rusqlite::Row) -> Result<bool> {
    let raw: String = row.get("receipt")?;
    let intent: String = row.get("intent")?;
    let r: Receipt = serde_json::from_str(&raw).map_err(|_| bad("批量划转回执损坏"))?;
    let command: Value = serde_json::from_str(&intent).map_err(|_| bad("批量划转申请损坏"))?;
    let t = &r.terms;
    let changes = deltas(&t.items)?;
    let stamp = command["stamp"].as_str().unwrap_or("");
    if r.kind != KIND
        || r.owner != t.owner
        || r.id != t.id
        || r.id != row.get::<_, String>("id")?
        || r.owner != row.get::<_, String>("uid")?
        || r.seq != row.get::<_, i64>("seq")?.to_string()
        || r.at_ms != row.get::<_, i64>("at_ms")?
        || r.postings.len() != t.items.len()
        || r.postings.len() as i64 != row.get::<_, i64>("size")?
        || changes.len() != t.balances.len()
        || t.quoted_ms.checked_add(TTL) != Some(t.expires_ms)
        || !(t.quoted_ms..t.expires_ms).contains(&r.at_ms)
        || stamp.len() != 64
        || !stamp.bytes().all(|b| b.is_ascii_hexdigit())
        || intent
            != json!({"kind":KIND,"terms":t,"stamp":stamp})
                .to_string()
                .as_str()
        || json!(r).to_string().as_str() != raw
        || row.get::<_, Option<String>>("fingerprint")? != Some(digest(intent.as_bytes()))
        || row.get::<_, Option<String>>("result")? != Some(raw)
        || row.get::<_, String>("nonce")? != format!("bt-{}", r.id)
    {
        return Ok(false);
    }
    let mut state = BTreeMap::new();
    for (((w, a), &delta), p) in changes.iter().zip(&t.balances) {
        let free = decimal_atoms(&p.free)?;
        if &p.wallet != w || &p.asset != a || fmt(projected(free, delta, w, a)?) != p.after {
            return Ok(false);
        }
        state.insert((w, a), (free, decimal_atoms(&p.held)?, p.last.clone()));
    }
    let mut previous = 0;
    let mut legs=db.prepare_cached("SELECT EXISTS(SELECT 1 FROM transfer_legs WHERE batch=? AND position=? AND reference=? AND source=? AND destination=? AND asset=? AND amount=? AND debit=? AND credit=?)")?;
    let mut check=db.prepare_cached("SELECT EXISTS(SELECT 1 FROM movements m WHERE seq=?1 AND uid=?2 AND wallet=?3 AND asset=?4 AND ref=?5 AND free_delta=?6 AND held_delta=0 AND free_after=?7 AND held_after=?8 AND reason=?9
    AND CAST(COALESCE((SELECT MAX(x.seq) FROM movements x WHERE x.uid=?2 AND x.wallet=?3 AND x.asset=?4 AND x.seq<?1),0) AS TEXT)=?10)")?;
    for (i, (s, p)) in t.items.iter().zip(&r.postings).enumerate() {
        let n = fixed(&s.amount)?;
        if !legs.query_row(
            params![
                r.id,
                i as i64,
                p.reference,
                s.from,
                s.to,
                s.asset,
                n,
                p.debit,
                p.credit
            ],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
        for (seq, w, delta, reason) in [
            (&p.debit, &s.from, -n, "账户划出"),
            (&p.credit, &s.to, n, "账户划入"),
        ] {
            let index = seq.parse::<i64>().unwrap_or(0);
            if index <= previous || index.to_string() != *seq {
                return Ok(false);
            }
            previous = index;
            let Some((free, held, last)) = state.get_mut(&(w, &s.asset)) else {
                return Ok(false);
            };
            *free = projected(*free, delta, w, &s.asset)?;
            if !check.query_row(
                params![
                    index,
                    r.owner,
                    w,
                    s.asset,
                    p.reference,
                    delta,
                    *free,
                    *held,
                    reason,
                    *last
                ],
                |row| row.get::<_, bool>(0),
            )? {
                return Ok(false);
            }
            *last = seq.clone();
        }
    }
    Ok(true)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let tables: i64 = db.query_row(TABLES, [], |r| r.get(0))?;
    if tables != 2 {
        return Ok((
            0,
            0,
            tables == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let (count,legs,valid):(i64,i64,bool)=db.query_row("SELECT (SELECT count(*) FROM transfer_batches),(SELECT count(*) FROM transfer_legs),
    (SELECT count(*) FROM transfer_legs)=COALESCE((SELECT sum(size) FROM transfer_batches),0)
    AND (SELECT count(*) FROM audit WHERE action='transfer_batch')=(SELECT count(*) FROM transfer_batches)
    AND NOT EXISTS(SELECT 1 FROM audit a LEFT JOIN transfer_batches b ON b.id=a.target WHERE a.action='transfer_batch'
       AND (a.actor IS NOT b.uid OR a.reason IS NOT CAST(b.size AS TEXT)))
    AND NOT EXISTS(SELECT 1 FROM commands c WHERE nonce GLOB 'bt-*' AND result LIKE '%\"kind\":\"transfer_batch\"%'
        AND NOT EXISTS(SELECT 1 FROM transfer_batches b WHERE b.uid=c.uid AND b.nonce=c.nonce))",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if !valid {
        return Ok((count, legs, false));
    }
    let mut stmt=db.prepare("SELECT b.*,c.fingerprint,c.result FROM transfer_batches b LEFT JOIN commands c ON c.uid=b.uid AND c.nonce=b.nonce ORDER BY b.seq")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if !verify(db, r)? {
            return Ok((count, legs, false));
        }
    }
    Ok((count, legs, true))
}
