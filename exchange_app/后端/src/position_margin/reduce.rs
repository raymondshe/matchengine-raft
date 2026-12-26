//! A signed preview and atomic close of multiple lots for one perpetual side.
use super::{execution::*, *};
use crate::{order_limits::Admission, trade::commissions, trading_queue::Lane};
use serde::Serialize;
mod evidence;
mod history;
mod plan;
pub use evidence::{install, ledger};
pub use history::{history, resolve, support_card};
pub use plan::groups;
use plan::{Group, Request};
const KIND: &str = "position_reduce";
const MAX_ORDERS: usize = 32;
const MAX_FILLS: usize = 64;
const LIFE: i64 = 45_000;
type Reply = Result<Json<Value>>;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Line {
    contract: String,
    opened: i64,
    size: String,
    available: String,
    entry: String,
    leverage: Option<i64>,
    margin_before: String,
    stops: i64,
    guard: String,
    quantity: String,
    remaining: String,
    close: Leg,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    id: String,
    owner: String,
    request: Request,
    size: String,
    available: String,
    quantity: String,
    remaining: String,
    positions: usize,
    mark: String,
    low: String,
    high: String,
    price: String,
    quoted_ms: i64,
    expires_ms: i64,
    observed_ms: i64,
    revision: String,
    fee_revision: String,
    taker_ppm: i64,
    free_before: String,
    held_before: String,
    free_after: String,
    held_after: String,
    net: String,
    lines: Vec<Line>,
    total: Leg,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    id: String,
    owner: String,
    symbol: String,
    direction: String,
    quantity: String,
    created_ms: i64,
    terms: Review,
    orders: Vec<String>,
    before: String,
    after: String,
}
fn customer(u: &User) -> Result<()> {
    ensure(u.role == "customer", "仅可操作本人持仓")?;
    u.active()
}
fn seal(a: &App, h: &HeaderMap, t: &Review) -> Result<Vec<u8>> {
    serde_json::to_vec(&("perp-reduce/1", a.environment(), auth::secret(h)?, t))
        .map_err(|_| bad("减仓确认无效"))
}
fn check_balances(t: &Review) -> Result<()> {
    let released = signed(&t.total.margin)?;
    let net = released + signed(&t.total.pnl)? - signed(&t.total.fee)?;
    ensure(
        signed(&t.free_before)? + net == signed(&t.free_after)?
            && signed(&t.held_before)? - released == signed(&t.held_after)?
            && t.net == fmt_wide(net),
        "撮合影响了其他仓位或委托，整组已撤回，请重新试算",
    )
}
struct Execution<'a> {
    request: &'a Request,
    bounds: (i64, i64),
    price: i64,
    fee_revision: String,
    sums: Sums,
}
impl Execution<'_> {
    async fn close(
        &mut self,
        a: &App,
        c: &mut SqliteConnection,
        u: &User,
        lot: &plan::Lot,
        n: i64,
    ) -> Result<(String, Line)> {
        let quantity = fmt(n);
        let v = json!({"kind":"order","venue":"perp","type":"market","side":if self.request.long(){"sell"}else{"buy"},
            "intent":"close","symbol":self.request.symbol,"quantity":quantity,"price":fmt(self.price),"contract":lot.contract,"feeRevision":self.fee_revision});
        let admission = Admission::prepare(c, u, &v, "order")
            .await?
            .ok_or_else(|| bad("无法核对委托额度"))?;
        let mut out = trade::submit(a, c, u, &v, trade::Placement::GroupClose)
            .await
            .map_err(|e| {
                if e.1 == "保护价内没有可成交的对手单" {
                    bad("保护范围内深度不足，整组减仓已撤回")
                } else {
                    e
                }
            })?;
        admission.finish(c, &mut out).await?;
        ensure(
            out["state"] == "filled" && out["filled"] == quantity,
            "成交深度不足，整组减仓已撤回",
        )?;
        let order = text(&out, "id", 64)?.to_owned();
        let rows = sqlx::query(FILLS).bind(&order).fetch_all(&mut *c).await?;
        ensure(
            !rows.is_empty() && self.sums.trades.len() + rows.len() <= MAX_FILLS,
            "每组最多成交 64 笔，请减少数量后重新试算",
        )?;
        let mut sums = Sums::default();
        for r in rows {
            let p = r.get("price");
            let q = r.get("quantity");
            let margin = r.try_get("margin")?;
            let pnl = r.try_get("pnl")?;
            let fees = COLUMNS.map(|k| r.get(k));
            sums.add(p, q, margin, pnl, fees, self.bounds)?;
            self.sums.add(p, q, margin, pnl, fees, self.bounds)?;
        }
        let close = sums.finish(n)?;
        let remaining = lot.size - n;
        // The original ID must retain the untouched part, including any
        // resting close quantity. Do not rely on the response alone.
        let current:Option<(i64,i64)>=sqlx::query_as("SELECT quantity,CASE WHEN buyer=? THEN long_margin ELSE short_margin END FROM contracts WHERE id=? AND state='open'")
            .bind(&u.id).bind(&lot.contract).fetch_optional(&mut *c).await?;
        let margin_left = lot.margin - decimal_atoms(&close.margin)?;
        ensure(
            if remaining == 0 {
                current.is_none() && margin_left == 0
            } else {
                current == Some((remaining, margin_left))
                    && trade::closeable(c, &lot.contract, &u.id, remaining).await?
                        == lot.available - n
            },
            "原仓位或平仓挂单已变化，整组减仓已撤回",
        )?;
        Ok((
            order,
            Line {
                contract: lot.contract.clone(),
                opened: lot.opened,
                size: fmt(lot.size),
                available: fmt(lot.available),
                entry: fmt(lot.entry),
                leverage: lot.leverage,
                margin_before: fmt(lot.margin),
                stops: lot.stops,
                guard: lot.guard.clone(),
                quantity,
                remaining: fmt(remaining),
                close,
            },
        ))
    }
}

async fn run(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    request: Request,
    prior: Option<&Review>,
) -> Result<Receipt> {
    customer(u)?;
    request.validate()?;
    let sym = &request.symbol;
    let (live, ts) = trade::fresh_stored_mark(c, sym).await?;
    let (mark, observed_ms) = if let Some(t) = prior {
        (fixed(&t.mark)?, t.observed_ms)
    } else {
        (live, ts)
    };
    let (low, high) = price_limits(mark, request.band_bps)?;
    let (latest_low, latest_high) = price_limits(live, request.band_bps)?;
    let at = now_ms();
    let quoted_ms = prior.map_or(at, |t| t.quoted_ms);
    let expires_ms = quoted_ms + LIFE;
    let identity = prior.map_or_else(id, |t| t.id.clone());
    ensure(
        (quoted_ms..expires_ms).contains(&at) && trade::fresh_mark(observed_ms),
        "减仓试算已过期，请重新试算",
    )?;
    ensure(
        (low..=high).contains(&live),
        "标记价已超出确认范围，请重新试算",
    )?;
    ensure(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
        )
        .bind(&u.id)
        .fetch_one(&mut *c)
        .await?,
        "正在执行全部平仓，请稍后再试",
    )?;
    let g = Group::load(c, &u.id, sym, request.long(), Some(live)).await?;
    ensure(
        !g.lots.iter().any(|l| l.risk),
        "持仓触及维持保证金线，等待风控结算",
    )?;
    let before = tip(c, &u.id).await?;
    let rates = commissions::current(c, "perp", sym).await?;
    let bnb = commissions::bnb::preference(c, &u.id).await?;
    let xlan = commissions::xlan::preference(c, &u.id).await?;
    let (charts,vip):(i64,i64)=sqlx::query_as("SELECT COALESCE((SELECT revision FROM account_chart_versions WHERE uid=? AND wallet='futures' AND symbol=?),0),(SELECT COALESCE(MAX(seq),0) FROM vip_policies)").bind(&u.id).bind(sym).fetch_one(&mut *c).await?;
    let revision = digest(
        json!([g.revisions(), before, charts, vip, bnb["futures"], xlan])
            .to_string()
            .as_bytes(),
    );
    if let Some(t) = prior {
        ensure(
            t.revision == revision && t.fee_revision == rates.revision.to_string(),
            "持仓、委托、资金或费率已变动，请重新试算",
        )?;
    }
    let step = request.step();
    let target = request.target(g.available)?;
    let units: Vec<_> = g.lots.iter().map(|l| l.available / step).collect();
    let plan = plan::split(&request.allocation, &units, target / step)?;
    let price = if request.long() { low } else { high };
    let (free_before, held_before) = balance(c, &u.id, "futures", "USDT").await?;
    let mut exec = Execution {
        request: &request,
        bounds: (low.max(latest_low), high.min(latest_high)),
        price,
        fee_revision: rates.revision.to_string(),
        sums: Sums::default(),
    };
    let mut lines = Vec::with_capacity(plan.len());
    let mut orders = Vec::with_capacity(plan.len());
    for (i, n) in plan {
        let (order, line) = exec.close(a, c, u, &g.lots[i], n * step).await?;
        orders.push(order);
        lines.push(line);
    }
    let total = exec.sums.finish(target)?;
    let final_group = Group::load(c, &u.id, sym, request.long(), Some(live)).await?;
    ensure(
        final_group.size == g.size - target
            && final_group.available == g.available - target
            && final_group.lots.len() + lines.iter().filter(|l| l.remaining == "0").count()
                == g.lots.len(),
        "余仓或挂单占用与试算不符，整组已撤回",
    )?;
    let (free, held) = balance(c, &u.id, "futures", "USDT").await?;
    let after = tip(c, &u.id).await?;
    let terms = Review {
        id: identity.clone(),
        owner: u.id.clone(),
        size: fmt(g.size),
        available: fmt(g.available),
        positions: g.lots.len(),
        quantity: fmt(target),
        remaining: fmt(g.size - target),
        mark: fmt(mark),
        low: fmt(low),
        high: fmt(high),
        price: fmt(price),
        quoted_ms,
        expires_ms,
        observed_ms,
        revision,
        fee_revision: exec.fee_revision,
        taker_ppm: rates.taker,
        free_before: fmt(free_before),
        held_before: fmt(held_before),
        free_after: fmt(free),
        held_after: fmt(held),
        net: fmt_wide(i128::from(free) - i128::from(free_before)),
        total,
        lines,
        request,
    };
    check_balances(&terms)?;
    ensure(
        prior.is_none_or(|t| t == &terms),
        "成交价格、数量、费用或保证金已变化，整组已撤回，请重新试算",
    )?;
    let created_ms = now_ms();
    ensure(
        (quoted_ms..expires_ms).contains(&created_ms)
            && trade::fresh_mark(ts)
            && trade::fresh_mark(observed_ms),
        "试算超时，请重试",
    )?;
    Ok(Receipt {
        id: identity,
        owner: u.id.clone(),
        symbol: terms.request.symbol.clone(),
        direction: terms.request.direction.clone(),
        quantity: terms.quantity.clone(),
        created_ms,
        terms,
        orders,
        before,
        after,
    })
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(input): Json<Value>) -> Reply {
    let owner = {
        let mut c = a.db.acquire().await?;
        let u = auth::user(&mut c, &h).await?;
        customer(&u)?;
        u.id
    };
    auth::rate(&a, format!("reduce-preview:{owner}"), 24)?;
    let q: Request =
        serde_json::from_value(input).map_err(|_| bad("请核对仓位、数量和价格保护条件"))?;
    q.validate()?;
    let ticket = a
        .trading_queue
        .enter(owner.clone(), Lane::Ordinary, String::new())
        .map_err(|_| unavailable("交易队列繁忙，请稍后重新试算"))?;
    let turn = ticket.turn().await;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    drop(turn);
    a.wal.admit_order()?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.id == owner, "请重新登录后试算")?;
    let body = json!({"symbol":q.symbol});
    ensure(
        trade::clearing::command_barrier(&mut tx, &owner, KIND, &body)
            .await?
            .is_none(),
        "正在结算风险任务，请稍后试算",
    )?;
    ensure(
        !trade::deadlines::settle_owner_batch(&mut tx, &owner).await?,
        "正在清理到期委托，请稍后试算",
    )?;
    crate::perp_funding::advance(&mut tx, now_ms()).await?;
    let trial = run(&a, &mut tx, &u, q, None).await;
    tx.rollback().await?;
    let terms = trial?.terms;
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&a, &h, &terms)?).as_ref());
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
    let terms: Review =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算减仓委托"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        v == &json!({"kind":KIND,"symbol":terms.request.symbol,"terms":terms,"stamp":stamp})
            && terms.owner == u.id
            && hmac::verify(
                &a.market_cursor_key,
                &seal(a, h, &terms)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "减仓试算与账户、设备或委托不符",
    )?;
    let r = run(a, c, u, terms.request.clone(), Some(&terms)).await?;
    let result = serde_json::to_value(&r).map_err(|_| bad("减仓回执生成失败"))?;
    sqlx::query("INSERT INTO position_reductions(id,uid,symbol,direction,quantity,created_ms,nonce,request,receipt)
        VALUES(?,?,?,?,?,?,?,?,?)").bind(&r.id).bind(&u.id).bind(&r.symbol).bind(&r.direction).bind(fixed(&r.quantity)?)
        .bind(r.created_ms).bind(nonce).bind(v.to_string()).bind(result.to_string()).execute(&mut *c).await?;
    for (i, order) in r.orders.iter().enumerate() {
        sqlx::query("INSERT INTO position_reduce_orders(reduction,ordinal,order_id,contract) VALUES(?,?,?,?)")
            .bind(&r.id).bind(i as i64).bind(order).bind(&r.terms.lines[i].contract).execute(&mut *c).await?;
    }
    crate::core::audit(c, &u.id, KIND, &r.id, &r.direction).await?;
    Ok(result)
}
