//! Account-wide, user-authorized PnL exits. Only the existing close-all
//! executor can place reduce orders. There is no second settlement path.
use super::*;
use axum::extract::Query;
use std::collections::BTreeMap;
mod evidence;
mod history;
mod watch;
pub use evidence::{install, ledger};
pub use history::{card, list, resolve};
pub use watch::worker;

type Reply = Result<Json<Value>>;
const CREATE: &str = "pnl_target";
const CANCEL: &str = "pnl_target_cancel";
const STALE: &str = "合约报价不完整或已过期，暂停盈亏判断";
const CHANGED: &str = "持仓、委托或费率已变化，请重新试算";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Spec {
    source: String,
    profit: Option<String>,
    loss: Option<String>,
    days: i64,
    previous: Option<String>,
}
impl Spec {
    fn normalize(mut self) -> Result<Self> {
        ensure(
            matches!(self.source.as_str(), "mark" | "contract"),
            "选择标记价或本站成交价",
        )?;
        ensure(
            matches!(self.days, 1 | 7 | 30 | 90),
            "期限可选 1、7、30 或 90 天",
        )?;
        ensure(
            self.profit.is_some() || self.loss.is_some(),
            "请至少填写止盈或止损金额",
        )?;
        for d in [&mut self.profit, &mut self.loss].into_iter().flatten() {
            ensure(d.len() <= 32, "金额无效")?;
            *d = fmt(fixed(d)?);
        }
        ensure(
            self.previous.as_ref().is_none_or(|k| k.len() == 36),
            "原计划编号无效",
        )?;
        Ok(self)
    }
    fn hit(&self, total: i128) -> Result<Option<&'static str>> {
        Ok(
            if self
                .profit
                .as_deref()
                .map(fixed)
                .transpose()?
                .is_some_and(|n| total >= i128::from(n))
            {
                Some("profit")
            } else if self
                .loss
                .as_deref()
                .map(fixed)
                .transpose()?
                .is_some_and(|n| total <= -i128::from(n))
            {
                Some("loss")
            } else {
                None
            },
        )
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Lot {
    id: String,
    symbol: String,
    long: bool,
    quantity: i64,
    entry: i64,
    buy: i64,
    sell: i64,
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct Tick {
    price: i64,
    at: i64,
    fill: Option<i64>,
}
impl Tick {
    fn valid(self, time: i64) -> bool {
        self.price > 0 && (0..=90_000).contains(&time.saturating_sub(self.at))
    }
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Market {
    mark: Option<Tick>,
    last: Option<Tick>,
}
type Tape = BTreeMap<String, Market>;
fn selected(m: &Market, source: &str, at: i64) -> Option<Tick> {
    let mark = m.mark.filter(|x| x.valid(at) && x.fill.is_none())?;
    if source == "mark" {
        Some(mark)
    } else {
        m.last.filter(|x| x.valid(at) && x.fill.is_some())
    }
}
fn valid(t: &Tape, source: &str, at: i64) -> bool {
    !t.is_empty() && t.values().all(|m| selected(m, source, at).is_some())
}
async fn lots(c: &mut SqliteConnection, owner: &str) -> Result<Vec<Lot>> {
    let rows=sqlx::query("SELECT id,symbol,buyer,quantity,entry,long_margin,short_margin FROM contracts WHERE buyer=?1 AND state='open'
 UNION ALL SELECT id,symbol,buyer,quantity,entry,long_margin,short_margin FROM contracts WHERE seller=?1 AND state='open' AND buyer<>?1 ORDER BY id")
 .bind(owner).fetch_all(c).await?;
    Ok(rows
        .into_iter()
        .map(|r| Lot {
            id: r.get("id"),
            symbol: r.get("symbol"),
            long: r.get::<&str, _>("buyer") == owner,
            quantity: r.get("quantity"),
            entry: r.get("entry"),
            buy: r.get("long_margin"),
            sell: r.get("short_margin"),
        })
        .collect())
}
async fn prices(c: &mut SqliteConnection, book: &[Lot], source: &str) -> Result<Tape> {
    let mut tape = Tape::new();
    for l in book {
        if tape.contains_key(&l.symbol) {
            continue;
        }
        let mark = trade::stored_mark(c, &l.symbol)
            .await?
            .map(|(price, at)| Tick {
                price,
                at,
                fill: None,
            });
        let last = if source == "contract" {
            crate::position_exits::last_trade(c, &l.symbol)
                .await?
                .map(|(price, at, i)| Tick {
                    price,
                    at,
                    fill: Some(i),
                })
        } else {
            None
        };
        tape.insert(l.symbol.clone(), Market { mark, last });
    }
    Ok(tape)
}
#[derive(Default)]
struct Group {
    lots: usize,
    quantity: i128,
    margin: i128,
    pnl: i128,
}
fn measure(book: &[Lot], tape: &Tape, source: &str, at: i64) -> Result<(i128, Value)> {
    ensure(valid(tape, source, at), STALE)?;
    let mut groups = BTreeMap::<(&str, bool), Group>::new();
    let mut total = 0i128;
    for r in book {
        let m = tape
            .get(&r.symbol)
            .and_then(|m| selected(m, source, at))
            .ok_or_else(|| bad(STALE))?;
        ensure(
            r.quantity > 0 && r.entry > 0 && r.buy >= 0 && r.sell >= 0,
            "持仓数据无效",
        )?;
        let gross = i128::from(trade::collateralized_pnl(
            r.quantity,
            m.price - r.entry,
            r.buy,
            r.sell,
        ));
        let own = if r.long { gross } else { -gross };
        let g = groups.entry((&r.symbol, r.long)).or_default();
        g.lots += 1;
        g.quantity += i128::from(r.quantity);
        g.pnl += own;
        g.margin += i128::from(if r.long { r.buy } else { r.sell });
        total += own;
    }
    let mut items = Vec::new();
    for ((symbol, long), g) in groups {
        let m = &tape[symbol];
        let mark = m.mark.ok_or_else(|| bad(STALE))?;
        let price = selected(m, source, at).ok_or_else(|| bad(STALE))?;
        items.push(json!({"symbol":symbol,"side":if long{"long"}else{"short"},"lots":g.lots,
     "quantity":fmt_wide(g.quantity),"margin":fmt_wide(g.margin),"pnl":fmt_wide(g.pnl),
     "price":fmt(price.price),"atMs":price.at,"fill":price.fill.map(|v|v.to_string()),
     "mark":fmt(mark.price),"markMs":mark.at,"bound":fmt(protected_market_price(mark.price,long)?)}));
    }
    Ok((
        total,
        json!({"atMs":at,"total":fmt_wide(total),"lots":book.len(),"items":items}),
    ))
}
async fn fees(c: &mut SqliteConnection, tape: &Tape) -> Result<Value> {
    let mut map = serde_json::Map::new();
    for s in tape.keys() {
        map.insert(
            s.clone(),
            trade::commissions::current(c, "perp", s).await?.json(),
        );
    }
    Ok(Value::Object(map))
}
pub(crate) async fn plan(c: &mut SqliteConnection, uid: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM pnl_targets WHERE uid=? AND state='armed'")
            .bind(uid)
            .fetch_optional(c)
            .await?,
    )
}
async fn pending(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let (orders,held,conditions,twap):(i64,i64,i64,i64)=sqlx::query_as("SELECT count(*),COALESCE(sum(reserve),0),
 (SELECT count(*) FROM exit_plans WHERE uid=?1 AND state='armed')+(SELECT count(*) FROM perp_entry_exits WHERE uid=?1 AND state IN('armed','waiting'))+
 (SELECT count(*) FROM perp_conditional_orders WHERE uid=?1 AND state IN('armed','queued')),
 (SELECT count(*) FROM twap_plans WHERE uid=?1 AND wallet='futures' AND state IN('running','paused')) FROM orders WHERE uid=?1 AND venue='perp' AND state='open'")
 .bind(uid).fetch_one(c).await?;
    Ok(json!({"orders":orders,"reserve":fmt(held),"conditions":conditions,"twap":twap}))
}
fn fingerprint(book: &[Lot]) -> Result<String> {
    let scope: Vec<_> = book
        .iter()
        .map(|x| (&x.id, &x.symbol, x.long, x.entry, x.quantity))
        .collect();
    serde_json::to_vec(&scope)
        .map(|b| digest(&b))
        .map_err(|_| bad(CHANGED))
}
fn seal(a: &App, h: &HeaderMap, terms: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(&("pnl-target/v1", a.environment(), auth::secret(h)?, terms))
        .map_err(|_| bad(CHANGED))
}
fn pack(key: &hmac::Key, plan: &str, kind: &str, mut data: Value) -> Value {
    let proof = json!(["pnl-trigger-evidence/v1", plan, kind, data]).to_string();
    data["proof"] = json!(hex::encode(hmac::sign(key, proof.as_bytes()).as_ref()));
    data
}
fn unpack(key: &hmac::Key, plan: &str, kind: &str, mut data: Value) -> Result<Value> {
    let invalid = || bad("全平依据与原记录不符");
    let raw = data
        .as_object_mut()
        .and_then(|v| v.remove("proof"))
        .ok_or_else(invalid)?;
    let tag = hex::decode(raw.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let proof = json!(["pnl-trigger-evidence/v1", plan, kind, data]).to_string();
    hmac::verify(key, proof.as_bytes(), &tag).map_err(|_| invalid())?;
    Ok(data)
}
fn parse(v: &Value) -> Result<Spec> {
    serde_json::from_value::<Spec>(v.clone())
        .map_err(|_| bad("请核对盈亏金额、触发价格和期限"))?
        .normalize()
}
async fn check(c: &mut SqliteConnection, u: &User, s: &Spec) -> Result<(Value, Vec<Lot>, Tape)> {
    ensure(u.role == "customer", "仅限顾客设置合约盈亏全平")?;
    u.active()?;
    ensure(
        plan(c, &u.id).await? == s.previous,
        "原计划已变化，请刷新后重新核对",
    )?;
    let ongoing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
    )
    .bind(&u.id)
    .fetch_one(&mut *c)
    .await?;
    ensure(!ongoing, "已有全平任务正在执行")?;
    let book = lots(c, &u.id).await?;
    ensure(!book.is_empty(), "当前没有可监控的合约仓位")?;
    let tape = prices(c, &book, &s.source).await?;
    let fees = fees(c, &tape).await?;
    let pending = pending(c, &u.id).await?;
    let revision = revision(c, &u.id).await?;
    let at = now_ms();
    let (total, frame) = measure(&book, &tape, &s.source, at)?;
    ensure(
        s.hit(total)?.is_none(),
        "总盈亏已达到目标，请调整条件或使用市价全平",
    )?;
    let value = json!({"positions":fingerprint(&book)?,"fees":fees,"pending":pending,"revision":revision,"frame":frame});
    Ok((value, book, tape))
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    auth::rate(&a, format!("pnl-preview:{}", u.id), 45)?;
    let s = parse(&v)?;
    let (snapshot, _, _) = check(&mut c, &u, &s).await?;
    let at = now_ms();
    let terms = json!({"owner":u.id,"id":id(),"spec":s,"snapshot":snapshot,"previewMs":at,"expiresMs":at+QUOTE_MS});
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
    Ok(Json(json!({"terms":terms,"stamp":stamp,"serverMs":at})))
}
fn ack(id: &str, uid: &str, kind: &str, at: i64) -> Value {
    json!({"id":id,"owner":uid,"kind":kind,"atMs":at})
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    let t = &v["terms"];
    let stamp = hex::decode(text(v, "stamp", 64)?).unwrap_or_default();
    ensure(
        *v == json!({"kind":CREATE,"terms":t,"stamp":v["stamp"]})
            && t["owner"] == u.id
            && hmac::verify(&a.market_cursor_key, &seal(a, h, t)?, &stamp).is_ok(),
        "请用原账户和设备核对本次盈亏全平",
    )?;
    let id = text(t, "id", 36)?;
    let s = parse(&t["spec"])?;
    let (current, book, tape) = check(c, u, &s).await?;
    ensure(
        ["positions", "fees", "pending", "revision"]
            .iter()
            .all(|k| current[*k] == t["snapshot"][*k]),
        CHANGED,
    )?;
    let at = now_ms();
    ensure(
        t["previewMs"].as_i64().is_some_and(|x| x <= at)
            && t["expiresMs"].as_i64().is_some_and(|x| at < x),
        "全平试算已过期，请重新预览",
    )?;
    if let Some(old) = s.previous.as_deref() {
        let n=sqlx::query("UPDATE pnl_targets SET state='replaced',reason='用户已修改条件',finished_ms=? WHERE uid=? AND id=? AND state='armed' AND expires_ms>?")
        .bind(at).bind(&u.id).bind(old).bind(at).execute(&mut *c).await?.rows_affected();
        ensure(n == 1, "原计划已结束，请刷新后重试")?;
    }
    let initial = pack(
        &a.market_cursor_key,
        id,
        "start",
        json!({"request":digest(v.to_string().as_bytes()),"nonce":nonce,"frame":current["frame"],"lots":book,"tape":tape,"created":at}),
    );
    sqlx::query("INSERT INTO pnl_targets(id,uid,nonce,request,created_ms,source,profit,loss,expires_ms,previous,initial) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
   .bind(id).bind(&u.id).bind(nonce).bind(v.to_string()).bind(at).bind(&s.source)
   .bind(s.profit.as_deref().map(fixed).transpose()?).bind(s.loss.as_deref().map(fixed).transpose()?)
   .bind(at+s.days*86_400_000).bind(&s.previous).bind(initial.to_string()).execute(&mut *c).await?;
    for symbol in tape.keys() {
        let rev = current["fees"][symbol]["revision"]
            .as_str()
            .and_then(|x| x.parse::<i64>().ok())
            .ok_or_else(|| bad(CHANGED))?;
        sqlx::query("INSERT INTO pnl_scopes(plan,symbol,revision) VALUES(?,?,?)")
            .bind(id)
            .bind(symbol)
            .bind(rev)
            .execute(&mut *c)
            .await?;
    }
    let resume = watch::samples(&a.market_cursor_key, id, &tape, watch::latest(c).await?);
    sqlx::query("INSERT INTO pnl_watch(plan,uid,source,cursor,samples) VALUES(?,?,?,?,?)")
        .bind(id)
        .bind(&u.id)
        .bind(&s.source)
        .bind(resume.0)
        .bind(resume.1)
        .execute(&mut *c)
        .await?;
    crate::core::audit(c, &u.id, CREATE, id, "确认总盈亏触发条件").await?;
    Ok(ack(id, &u.id, CREATE, at))
}
pub async fn cancel(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    let id = text(v, "id", 36)?;
    ensure(
        u.role == "customer" && *v == json!({"kind":CANCEL,"id":id}),
        "取消申请无效",
    )?;
    let at = now_ms();
    let n=sqlx::query("UPDATE pnl_targets SET state='cancelled',finished_ms=?,reason='已主动取消，保留当前持仓和委托',cancel_nonce=? WHERE uid=? AND id=? AND state='armed' AND expires_ms>?")
   .bind(at).bind(nonce).bind(&u.id).bind(id).bind(at).execute(&mut *c).await?.rows_affected();
    ensure(n == 1, "该计划已结束或已触发，请核对执行记录")?;
    crate::core::audit(c, &u.id, CANCEL, id, "用户撤回全平授权").await?;
    Ok(ack(id, &u.id, CANCEL, at))
}
