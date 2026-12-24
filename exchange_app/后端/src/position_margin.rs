use crate::{auth, core::*, position_risk::Terms, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod execution;
pub mod guard;
pub mod leverage;
pub mod reduce;
pub mod reverse;

fn initial_at(quantity: i64, mark: i64, leverage: i64) -> i128 {
    let numerator = i128::from(quantity) * i128::from(mark);
    let denominator = i128::from(SCALE) * i128::from(leverage);
    (numerator + denominator - 1) / denominator
}

#[derive(Clone, Copy)]
pub(super) struct Rule {
    pub leverage: Option<i64>,
    floor: i64,
}
impl Rule {
    pub fn opening(leverage: i64) -> Self {
        Self {
            leverage: Some(leverage),
            floor: 0,
        }
    }
    pub fn split(self, quantity: i64, total: i64) -> Result<(Self, Self)> {
        let slice = mul(self.floor, quantity, total)?;
        Ok((
            Self {
                floor: slice,
                ..self
            },
            Self {
                floor: self.floor - slice,
                ..self
            },
        ))
    }
}
pub(super) fn rules(row: &SqliteRow) -> [Rule; 2] {
    [
        ("long_leverage", "long_floor", "long_margin"),
        ("short_leverage", "short_floor", "short_margin"),
    ]
    .map(|(lev, floor, margin)| Rule {
        leverage: row.get(lev),
        floor: row
            .get::<Option<i64>, _>(floor)
            .unwrap_or_else(|| row.get(margin)),
    })
}
pub(super) async fn store_rules(
    c: &mut SqliteConnection,
    lot: &str,
    [long, short]: [Rule; 2],
) -> Result<()> {
    let sql = "INSERT INTO position_margin_terms(contract_id,long_leverage,short_leverage,long_floor,short_floor)
               VALUES(?,?,?,?,?) ON CONFLICT(contract_id) DO UPDATE SET
               long_leverage=excluded.long_leverage, short_leverage=excluded.short_leverage,
               long_floor=excluded.long_floor, short_floor=excluded.short_floor";
    sqlx::query(sql)
        .bind(lot)
        .bind(long.leverage)
        .bind(short.leverage)
        .bind(long.floor)
        .bind(short.floor)
        .execute(c)
        .await?;
    Ok(())
}
pub(super) async fn open_lot(c: &mut SqliteConnection, id: &str) -> Result<SqliteRow> {
    sqlx::query(
        "SELECT c.*,t.long_leverage,t.short_leverage,t.long_floor,t.short_floor FROM contracts c
        LEFT JOIN position_margin_terms t ON t.contract_id=c.id WHERE c.id=? AND c.state='open'",
    )
    .bind(id)
    .fetch_optional(c)
    .await?
    .ok_or_else(|| bad("仓位已结束或不可访问"))
}
struct Snapshot {
    id: String,
    symbol: String,
    long: bool,
    terms: Terms,
    rules: [Rule; 2],
    latest: i64,
    leverage_revision: i64,
    mark: Option<(i64, i64)>,
    free: i64,
    held: i64,
    frozen: bool,
}
impl Snapshot {
    async fn load(c: &mut SqliteConnection, u: &User, id: &str) -> Result<Self> {
        ensure(!id.is_empty() && id.len() <= 64, "仓位编号无效")?;
        let lot = open_lot(c, id).await?;
        let long = lot.get::<&str, _>("buyer") == u.id;
        ensure(
            long || lot.get::<&str, _>("seller") == u.id,
            "仓位已结束或不可访问",
        )?;
        let symbol = lot.get::<String, _>("symbol");
        let mark = trade::stored_mark(c, &symbol).await?;
        let latest = sqlx::query_scalar::<_, i64>(
            "SELECT seq FROM position_margin_changes WHERE contract_id=? ORDER BY seq DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
        .unwrap_or(0);
        let leverage_revision = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(seq),0) FROM position_leverage_changes WHERE contract_id=?",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        let (free, held) = balance(c, &u.id, "futures", "USDT").await?;
        Ok(Self {
            id: id.into(),
            symbol,
            long,
            terms: Terms::read(&lot),
            rules: rules(&lot),
            latest,
            leverage_revision,
            mark,
            free,
            held,
            frozen: u.frozen,
        })
    }
    fn margin(&self) -> i64 {
        if self.long {
            self.terms.long_margin
        } else {
            self.terms.short_margin
        }
    }
    fn side(&self) -> &'static str {
        if self.long { "long" } else { "short" }
    }
    fn rule(&self) -> Rule {
        self.rules[usize::from(!self.long)]
    }
    fn trigger(&self, terms: Terms) -> Option<i64> {
        let (lo, hi) = terms.bounds();
        if self.long { lo } else { hi }
    }
    fn blocker(&self) -> Option<&'static str> {
        if self.frozen {
            return Some("账户资金操作已冻结");
        }
        let Some((mark, _)) = self.mark.filter(|&(p, t)| p > 0 && trade::fresh_mark(t)) else {
            return Some("标记行情未更新，请刷新后重试");
        };
        if self.terms.triggered(mark) {
            return Some("已触及维持保证金线，等待合约风控结算");
        }
        None
    }
    // Ordered quantities and prices each have eight decimals. Round initial collateral up to one atom.
    fn initial(&self, mark: i64) -> i128 {
        let rule = self.rule();
        if let Some(lev) = rule.leverage {
            initial_at(self.terms.quantity, mark, lev)
        } else {
            i128::from(rule.floor)
        }
    }
    fn capacity(&self) -> (i64, i64) {
        if self.blocker().is_some() {
            return (0, 0);
        }
        let mark = self.mark.unwrap().0;
        let current = self.margin();
        let v = self.terms.at(mark);
        let equity = if self.long {
            v.long_equity
        } else {
            v.short_equity
        };
        let add = self
            .free
            .min(i64::MAX - self.held)
            .min(i64::MAX - current)
            .min(MAX_FIXED);
        let mut remove = (i128::from(current) - v.maintenance).min(equity - self.initial(mark));
        if self.rule().leverage.is_none() {
            remove = remove.min(i128::from(current - self.rule().floor));
        }
        let wallet_limit = (i64::MAX - self.free).min(self.held).min(MAX_FIXED);
        (add, remove.clamp(0, i128::from(wallet_limit)) as i64)
    }
    fn describe(&self) -> Value {
        let blocker = self.blocker();
        let (add, remove) = self.capacity();
        let valid = self
            .mark
            .filter(|&(_, t)| trade::fresh_mark(t))
            .map(|(p, _)| p);
        let own = self.trigger(self.terms);
        json!({"contract":self.id,"symbol":self.symbol,"side":self.side(),"quantity":fmt(self.terms.quantity),"entry":fmt(self.terms.entry),
            "margin":fmt(self.margin()),"free":fmt(self.free),"leverage":self.rule().leverage,"legacyFloor":self.rule().leverage.is_none().then(||fmt(self.rule().floor)),
            "mark":self.mark.map(|(p,t)|json!({"price":fmt(p),"atMs":t,"fresh":trade::fresh_mark(t)})),
            "initial":valid.map(|p|fmt_wide(self.initial(p))),"maintenance":valid.map(|p|fmt_wide(self.terms.at(p).maintenance)),
            "ownTrigger":own.map(fmt),"maxAdd":fmt(add),"maxRemove":fmt(remove),"blocked":blocker})
    }
    fn proposal(&self, app: &App, uid: &str, direction: &str, amount: i64) -> Result<Proposal> {
        if let Some(why) = self.blocker() {
            return Err(bad(why));
        }
        let (add, remove) = self.capacity();
        let delta = match direction {
            "add" => {
                ensure(amount <= add, "超过合约钱包可追加额度")?;
                amount
            }
            "remove" => {
                ensure(amount <= remove, "超过该仓位当前可取回额度")?;
                -amount
            }
            _ => return Err(bad("保证金调整方向无效")),
        };
        let mut terms = self.terms;
        let after = self.margin() + delta;
        if self.long {
            terms.long_margin = after
        } else {
            terms.short_margin = after
        }
        let (mark, at) = self.mark.unwrap();
        ensure(!terms.triggered(mark), "调整后会触及维持保证金线")?;
        let auth = json!([
            "position-margin-v1",
            uid,
            self.id,
            self.terms.quantity,
            self.terms.entry,
            self.terms.long_margin,
            self.terms.short_margin,
            self.rule().leverage,
            self.rule().floor,
            self.latest,
            self.leverage_revision,
            mark,
            direction,
            amount
        ])
        .to_string();
        let tag = hex::encode(hmac::sign(&app.market_cursor_key, auth.as_bytes()).as_ref());
        Ok(Proposal {
            direction: direction.into(),
            amount,
            delta,
            after,
            free: self.free - delta,
            mark,
            marked_ms: at,
            bounds: terms.bounds(),
            tag,
        })
    }
}
struct Proposal {
    direction: String,
    amount: i64,
    delta: i64,
    after: i64,
    free: i64,
    mark: i64,
    marked_ms: i64,
    bounds: (Option<i64>, Option<i64>),
    tag: String,
}
impl Proposal {
    fn own_trigger(&self, long: bool) -> Option<i64> {
        if long { self.bounds.0 } else { self.bounds.1 }
    }
    fn describe(&self, long: bool) -> Value {
        json!({"direction":self.direction,"amount":fmt(self.amount),"marginAfter":fmt(self.after),"freeAfter":fmt(self.free),
            "triggerAfter":self.own_trigger(long).map(fmt),"quote":self.tag})
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteQuery {
    contract: String,
    direction: Option<String>,
    amount: Option<String>,
}
pub async fn quote(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<QuoteQuery>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &headers).await?;
    let snapshot = Snapshot::load(&mut c, &u, &q.contract).await?;
    let mut body = snapshot.describe();
    body["owner"] = json!(u.id);
    // Use the same snapshot and deadline rules as order submission.
    let free = trade::closeable(&mut c, &q.contract, &u.id, snapshot.terms.quantity).await?;
    body["closeable"] = json!(fmt(free));
    body["pendingClose"] = json!(fmt(snapshot.terms.quantity - free));
    match (q.direction.as_deref(), q.amount.as_deref()) {
        (None, None) => {}
        (Some(dir), Some(n)) => {
            if dir == "remove" {
                crate::cooling::allow(&mut c, &u.id, "futures").await?;
            }
            body["proposal"] = snapshot
                .proposal(&app, &u.id, dir, fixed(n)?)?
                .describe(snapshot.long)
        }
        _ => return Err(bad("请同时指定调整方向和数量")),
    }
    Ok(Json(body))
}
pub async fn adjust(app: &App, c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.active()?;
    if v["direction"] == "remove" {
        crate::cooling::allow(c, &u.id, "futures").await?;
    }
    let snapshot = Snapshot::load(c, u, text(v, "contract", 64)?).await?;
    let p = snapshot.proposal(
        app,
        &u.id,
        choice(v, "direction", &["add", "remove"])?,
        number(v, "amount")?,
    )?;
    ensure(
        text(v, "quote", 64)? == p.tag,
        "行情或仓位已变化，请重新核对调整结果",
    )?;
    let reference = id();
    let (seq, _) = apply_margin(c, u, &snapshot, &p, &reference, Origin::Manual).await?;
    Ok(
        json!({"id":reference,"seq":seq.to_string(),"contract":snapshot.id,"direction":p.direction,"amount":fmt(p.amount),
        "marginAfter":fmt(p.after),"freeAfter":fmt(p.free),"triggerAfter":p.own_trigger(snapshot.long).map(fmt)}),
    )
}
enum Origin {
    Manual,
    Leverage,
    Automatic,
}
async fn apply_margin(
    c: &mut SqliteConnection,
    u: &User,
    snapshot: &Snapshot,
    p: &Proposal,
    reference: &str,
    origin: Origin,
) -> Result<(i64, i64)> {
    let movement = change_recorded(
        c,
        &u.id,
        "futures",
        "USDT",
        (-p.delta, p.delta),
        reference,
        match origin {
            Origin::Automatic => "合约自动追加保证金",
            Origin::Leverage if p.delta > 0 => "调杠杆追加保证金",
            Origin::Leverage => "调杠杆取回保证金",
            Origin::Manual if p.delta > 0 => "逐仓合约追加保证金",
            Origin::Manual => "逐仓合约取回保证金",
        },
    )
    .await?
    .ok_or_else(|| bad("保证金数量不可为零"))?;
    if snapshot.rules.iter().any(|r| r.leverage.is_none()) {
        store_rules(c, &snapshot.id, snapshot.rules).await?;
    }
    let update = if snapshot.long {
        "UPDATE contracts SET long_margin=? WHERE id=?"
    } else {
        "UPDATE contracts SET short_margin=? WHERE id=?"
    };
    sqlx::query(update)
        .bind(p.after)
        .bind(&snapshot.id)
        .execute(&mut *c)
        .await?;
    sqlx::query("UPDATE position_risk_bounds SET long_price=?,short_price=?,ready=1 WHERE id=?")
        .bind(p.bounds.0)
        .bind(p.bounds.1)
        .bind(&snapshot.id)
        .execute(&mut *c)
        .await?;
    let sql = "INSERT INTO position_margin_changes(
        ref,quote_tag,contract_id,uid,symbol,side,direction,amount,margin_before,margin_after,
        free_after,lot_quantity,mark,marked_ms,trigger_before,trigger_after,created_ms)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)";
    let seq = sqlx::query(sql)
        .bind(reference)
        .bind(&p.tag)
        .bind(&snapshot.id)
        .bind(&u.id)
        .bind(&snapshot.symbol)
        .bind(snapshot.side())
        .bind(&p.direction)
        .bind(p.amount)
        .bind(snapshot.margin())
        .bind(p.after)
        .bind(p.free)
        .bind(snapshot.terms.quantity)
        .bind(p.mark)
        .bind(p.marked_ms)
        .bind(snapshot.trigger(snapshot.terms))
        .bind(p.own_trigger(snapshot.long))
        .bind(now_ms())
        .execute(c)
        .await?
        .last_insert_rowid();
    Ok((seq, movement))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    contract: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    scope: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>> {
    list_changes(app, h, q, "position_margin_changes", record).await
}
async fn list_changes(
    app: App,
    h: HeaderMap,
    q: HistoryQuery,
    table: &'static str,
    format: fn(&SqliteRow) -> Value,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let all = match q.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            u.admin()?;
            true
        }
        _ => return Err(bad("记录范围无效")),
    };
    let before = q.before.unwrap_or(i64::MAX);
    let limit = q.limit.unwrap_or(25);
    ensure(
        before > 0 && (1..=100).contains(&limit),
        "调整记录分页参数无效",
    )?;
    if let Some(id) = q.contract.as_deref() {
        ensure(!id.is_empty() && id.len() <= 64, "仓位编号无效")?;
        if !all {
            let owns: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM contracts WHERE id=? AND (buyer=? OR seller=?))",
            )
            .bind(id)
            .bind(&u.id)
            .bind(&u.id)
            .fetch_one(&mut *c)
            .await?;
            ensure(owns, "仓位不可访问")?;
        }
    }
    let mut sql = format!("SELECT * FROM {table} WHERE seq<?");
    if !all {
        sql.push_str(" AND uid=?")
    }
    if q.contract.is_some() {
        sql.push_str(" AND contract_id=?")
    }
    sql.push_str(" ORDER BY seq DESC LIMIT ?");
    let mut query = sqlx::query(&sql).bind(before);
    if !all {
        query = query.bind(&u.id)
    }
    if let Some(id) = q.contract.as_deref() {
        query = query.bind(id)
    }
    let rows = query.bind((limit + 1) as i64).fetch_all(&mut *c).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items = rows.iter().take(limit).map(format).collect::<Vec<_>>();
    Ok(Json(json!({"owner":u.id,"items":items,"next":next})))
}
fn record(r: &SqliteRow) -> Value {
    json!({
        "seq": r.get::<i64,_>("seq").to_string(),
        "id": r.get::<&str,_>("ref"),
        "automatic": r.get::<&str,_>("quote_tag").starts_with("guard/"),
        "contract": r.get::<&str,_>("contract_id"),
        "owner": r.get::<&str,_>("uid"),
        "symbol": r.get::<&str,_>("symbol"),
        "side": r.get::<&str,_>("side"),
        "direction": r.get::<&str,_>("direction"),
        "amount": fmt(r.get("amount")),
        "marginBefore": fmt(r.get("margin_before")),
        "marginAfter": fmt(r.get("margin_after")),
        "freeAfter": fmt(r.get("free_after")),
        "positionQuantity": fmt(r.get("lot_quantity")),
        "mark": fmt(r.get("mark")),
        "markAt": r.get::<i64,_>("marked_ms"),
        "triggerBefore": r.get::<Option<i64>,_>("trigger_before").map(fmt),
        "triggerAfter": r.get::<Option<i64>,_>("trigger_after").map(fmt),
        "createdMs": r.get::<i64,_>("created_ms")
    })
}
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let lot = text(&v, "contract", 64)?;
    let tag = text(&v, "quote", 64)?;
    ensure(
        tag.len() == 64 && tag.bytes().all(|ch| ch.is_ascii_hexdigit()),
        "回执识别码无效",
    )?;
    let r = sqlx::query(
        "SELECT * FROM position_margin_changes WHERE quote_tag=? AND contract_id=? AND uid=?",
    )
    .bind(tag)
    .bind(lot)
    .bind(&u.id)
    .fetch_optional(&mut *c)
    .await?;
    Ok(Json(
        json!({"owner":u.id,"contract":lot,"item":r.as_ref().map(record)}),
    ))
}
