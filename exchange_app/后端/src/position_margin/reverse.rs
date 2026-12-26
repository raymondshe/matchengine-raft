//! Same-size perpetual reversal. Run the actual matcher twice in a single
//! transaction. A preview always rolls back; only a signed review can commit.
use super::{execution::*, *};
use crate::{order_limits::Admission, trade::commissions, trading_queue::Lane};
use serde::Serialize;
mod evidence;
mod history;
pub use evidence::{install, ledger};
pub use history::{history, resolve, support_card};

const KIND: &str = "position_reverse";
const LIFE: i64 = 45_000;
type Reply = Result<Json<Value>>;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    contract: String,
    leverage: i64,
    band_bps: i64,
}
impl Request {
    fn limits(&self, mark: i64) -> Result<(i64, i64)> {
        ensure(
            !self.contract.is_empty()
                && self.contract.len() <= 64
                && matches!(self.leverage, 1 | 2 | 3 | 5 | 10),
            "请核对仓位和开仓杠杆",
        )?;
        price_limits(mark, self.band_bps)
    }
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    id: String,
    owner: String,
    request: Request,
    symbol: String,
    side: String,
    direction: String,
    quantity: String,
    entry: String,
    prior_leverage: Option<i64>,
    prior_trigger: Option<String>,
    nearest_trigger: Option<String>,
    quoted_ms: i64,
    expires_ms: i64,
    mark: String,
    observed_ms: i64,
    low: String,
    high: String,
    price: String,
    revision: String,
    fee_revision: String,
    taker_ppm: i64,
    guard: String,
    stops: i64,
    entry_protections: i64,
    free_before: String,
    held_before: String,
    free_after: String,
    held_after: String,
    close: Leg,
    open: Leg,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Lot {
    id: String,
    fill: String,
    entry: String,
    quantity: String,
    margin: String,
    own_trigger: Option<String>,
}
// A reversal can match multiple makers. The first boundary is the highest
// long threshold or the lowest short threshold of any resulting lot.
fn first_trigger(lots: &[Lot], long: bool) -> Result<Option<String>> {
    let values: Vec<_> = lots
        .iter()
        .filter_map(|l| l.own_trigger.as_deref())
        .map(fixed)
        .collect::<Result<_>>()?;
    Ok(if long {
        values.into_iter().max()
    } else {
        values.into_iter().min()
    }
    .map(fmt))
}
fn own_trigger(t: Terms, long: bool) -> Option<String> {
    let (lo, hi) = t.bounds();
    if long { lo } else { hi }.map(fmt)
}
struct Deal {
    order: String,
    first: String,
    last: String,
    leg: Leg,
    lots: Vec<Lot>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    id: String,
    owner: String,
    symbol: String,
    contract: String,
    direction: String,
    quantity: String,
    created_ms: i64,
    terms: Review,
    close_order: String,
    open_order: String,
    close_first: String,
    close_last: String,
    open_first: String,
    open_last: String,
    before: String,
    between: String,
    after: String,
    lots: Vec<Lot>,
}
fn customer(u: &User) -> Result<()> {
    ensure(u.role == "customer", "仅可操作本人持仓")?;
    u.active()
}
fn seal(a: &App, h: &HeaderMap, t: &Review) -> Result<Vec<u8>> {
    serde_json::to_vec(&("perp-reversal/1", a.environment(), auth::secret(h)?, t))
        .map_err(|_| bad("反手确认无效"))
}
struct Execution<'a> {
    s: &'a Snapshot,
    request: &'a Request,
    bound: i64,
    limits: (i64, i64),
    rates: commissions::Rates,
}
impl Execution<'_> {
    async fn trade(
        &self,
        app: &App,
        c: &mut SqliteConnection,
        u: &User,
        close: bool,
    ) -> Result<Deal> {
        let s = self.s;
        let quantity = fmt(s.terms.quantity);
        let mut v = json!({"kind":"order","venue":"perp","symbol":s.symbol,"type":"market","side":if s.long{"sell"}else{"buy"},
    "intent":if close{"close"}else{"open"},"quantity":quantity,"price":fmt(self.bound),"feeRevision":self.rates.revision.to_string()});
        if close {
            v["contract"] = json!(s.id);
        } else {
            v["leverage"] = json!(self.request.leverage);
        }
        let admission = Admission::prepare(c, u, &v, "order")
            .await?
            .ok_or_else(|| bad("无法核对委托名额"))?;
        let mut out = trade::submit(app, c, u, &v, trade::Placement::Reverse)
            .await
            .map_err(|e| {
                if e.1 == "保护价内没有可成交的对手单" {
                    bad(if close {
                        "保护范围内的平仓深度不足"
                    } else {
                        "平仓后剩余深度不足以开立反向仓位，整笔已撤回"
                    })
                } else {
                    e
                }
            })?;
        admission.finish(c, &mut out).await?;
        ensure(
            out["state"] == "filled" && out["filled"] == quantity,
            if close {
                "平仓深度不足，整笔反手已撤回"
            } else {
                "反向开仓深度不足，整笔反手已撤回"
            },
        )?;
        let order = text(&out, "id", 64)?.to_owned();
        let rows = sqlx::query(FILLS).bind(&order).fetch_all(&mut *c).await?;
        let mut sums = Sums::default();
        let mut lots = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let p = r.get("price");
            let q = r.get("quantity");
            let (margin, pnl) = if close {
                (r.try_get("margin")?, r.try_get("pnl")?)
            } else {
                let id = out["paired"][i]
                    .as_str()
                    .ok_or_else(|| bad("缺少反向开仓配对"))?;
                let row = open_lot(c, id).await?;
                let t = Terms::read(&row);
                let margin = if s.long {
                    t.short_margin
                } else {
                    t.long_margin
                };
                ensure(
                    row.get::<&str, _>(if s.long { "seller" } else { "buyer" }) == u.id
                        && t.entry == p
                        && t.quantity == q
                        && row.get::<&str, _>("symbol") == s.symbol
                        && rules(&row)[usize::from(s.long)].leverage == Some(self.request.leverage)
                        && !t.triggered(s.mark.unwrap().0),
                    "反向新仓已变化或触及维持线，请重新试算",
                )?;
                lots.push(Lot {
                    id: id.into(),
                    fill: r.get::<i64, _>("seq").to_string(),
                    quantity: fmt(q),
                    entry: fmt(p),
                    margin: fmt(margin),
                    own_trigger: own_trigger(t, !s.long),
                });
                (margin, 0)
            };
            sums.add(p, q, margin, pnl, COLUMNS.map(|k| r.get(k)), self.limits)?;
        }
        let leg = sums.finish(s.terms.quantity)?;
        Ok(Deal {
            order,
            first: rows[0].get::<i64, _>("seq").to_string(),
            last: rows.last().unwrap().get::<i64, _>("seq").to_string(),
            leg,
            lots,
        })
    }
}
fn check_balances(t: &Review, mid: (i64, i64)) -> Result<()> {
    let free = signed(&t.free_before)?;
    let held = signed(&t.held_before)?;
    let midfree = i128::from(mid.0);
    let midheld = i128::from(mid.1);
    ensure(
        free + signed(&t.close.margin)? + signed(&t.close.pnl)? - signed(&t.close.fee)? == midfree
            && held - signed(&t.close.margin)? == midheld
            && midfree - signed(&t.open.margin)? - signed(&t.open.fee)? == signed(&t.free_after)?
            && midheld + signed(&t.open.margin)? == signed(&t.held_after)?,
        "本次撮合还影响了其他仓位或委托，整笔反手已撤回",
    )
}
async fn run(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    request: Request,
    prior: Option<&Review>,
) -> Result<Receipt> {
    customer(u)?;
    let s = Snapshot::load(c, u, &request.contract).await?;
    if let Some(reason) = s.blocker() {
        return Err(bad(reason));
    }
    let live = s.mark.unwrap();
    let (mark, observed_ms) = if let Some(t) = prior {
        (fixed(&t.mark)?, t.observed_ms)
    } else {
        live
    };
    let (low, high) = request.limits(mark)?;
    let (latest_low, latest_high) = request.limits(live.0)?;
    let at = now_ms();
    let quoted_ms = prior.map_or(at, |t| t.quoted_ms);
    let expires_ms = quoted_ms + LIFE;
    let identity = prior.map_or_else(id, |t| t.id.clone());
    ensure(
        (quoted_ms..expires_ms).contains(&at) && trade::fresh_mark(observed_ms),
        "反手试算已过期，请重新核对",
    )?;
    ensure((low..=high).contains(&live.0), "标记价已超出确认范围")?;
    ensure(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM close_batches WHERE uid=? AND state='running')",
        )
        .bind(&u.id)
        .fetch_one(&mut *c)
        .await?,
        "正在执行全部平仓，请稍后再试",
    )?;
    ensure(
        trade::closeable(c, &s.id, &u.id, s.terms.quantity).await? == s.terms.quantity,
        "原仓有平仓挂单，请先核对并撤回挂单",
    )?;
    let price = if s.long { low } else { high };
    let rates = commissions::current(c, "perp", &s.symbol).await?;
    let guard=sqlx::query_scalar::<_,String>("SELECT r.mode FROM perp_guard_watch w JOIN perp_guard_rules r ON r.seq=w.rule WHERE w.uid=? AND w.contract=?").bind(&u.id).bind(&s.id).fetch_optional(&mut *c).await?.unwrap_or_else(||"off".into());
    let (stops,entry_protections,charts,guard_tip,vip):(i64,i64,i64,i64,i64)=sqlx::query_as("SELECT
   (SELECT COUNT(*) FROM exit_plans WHERE uid=?1 AND contract_id=?2 AND state='armed'),
   (SELECT COUNT(*) FROM perp_entry_exits WHERE uid=?1 AND symbol=?3 AND is_long=?4 AND state='armed'),
   COALESCE((SELECT revision FROM account_chart_versions WHERE uid=?1 AND wallet='futures' AND symbol=?3),0),
   (SELECT COALESCE(MAX(seq),0) FROM perp_guard_rules WHERE uid=?1 AND contract=?2),
   (SELECT COALESCE(MAX(seq),0) FROM vip_policies)").bind(&u.id).bind(&s.id).bind(&s.symbol).bind(!s.long).fetch_one(&mut *c).await?;
    let before = tip(c, &u.id).await?;
    let bnb = commissions::bnb::preference(c, &u.id).await?;
    let xlan = commissions::xlan::preference(c, &u.id).await?;
    let revision = digest(
        json!([
            before,
            charts,
            guard_tip,
            vip,
            bnb["futures"],
            xlan,
            s.latest,
            s.leverage_revision,
            s.terms.long_margin,
            s.terms.short_margin
        ])
        .to_string()
        .as_bytes(),
    );
    if let Some(t) = prior {
        ensure(
            t.revision == revision
                && t.quantity == fmt(s.terms.quantity)
                && t.fee_revision == rates.revision.to_string(),
            "持仓、委托、资金或费率已变动，请重新试算",
        )?;
    }
    let exec = Execution {
        s: &s,
        request: &request,
        bound: price,
        limits: (low.max(latest_low), high.min(latest_high)),
        rates,
    };
    let close = exec.trade(a, c, u, true).await?;
    ensure(close.leg.margin == fmt(s.margin()), "原仓保证金未全额结算")?;
    let mid = balance(c, &u.id, "futures", "USDT").await?;
    let between = tip(c, &u.id).await?;
    let open = exec.trade(a, c, u, false).await?;
    let after = tip(c, &u.id).await?;
    let (free, held) = balance(c, &u.id, "futures", "USDT").await?;
    let direction = if s.long { "short" } else { "long" }.to_owned();
    let terms = Review {
        id: identity.clone(),
        owner: u.id.clone(),
        request,
        symbol: s.symbol.clone(),
        side: s.side().into(),
        direction: direction.clone(),
        quantity: fmt(s.terms.quantity),
        entry: fmt(s.terms.entry),
        prior_leverage: s.rule().leverage,
        prior_trigger: own_trigger(s.terms, s.long),
        nearest_trigger: first_trigger(&open.lots, !s.long)?,
        quoted_ms,
        expires_ms,
        mark: fmt(mark),
        observed_ms,
        low: fmt(low),
        high: fmt(high),
        price: fmt(price),
        revision,
        fee_revision: rates.revision.to_string(),
        taker_ppm: rates.taker,
        guard,
        stops,
        entry_protections,
        free_before: fmt(s.free),
        held_before: fmt(s.held),
        free_after: fmt(free),
        held_after: fmt(held),
        close: close.leg,
        open: open.leg,
    };
    check_balances(&terms, mid)?;
    ensure(
        prior.is_none_or(|t| t == &terms),
        "成交价格、数量、费用或保证金已变化，整笔已撤回，请重新试算",
    )?;
    let created_ms = now_ms();
    ensure(
        (quoted_ms..expires_ms).contains(&created_ms) && trade::fresh_mark(live.1),
        "反手试算已超时，请重试",
    )?;
    Ok(Receipt {
        id: identity,
        owner: u.id.clone(),
        symbol: s.symbol,
        contract: s.id,
        direction,
        quantity: terms.quantity.clone(),
        created_ms,
        terms,
        close_order: close.order,
        open_order: open.order,
        close_first: close.first,
        close_last: close.last,
        open_first: open.first,
        open_last: open.last,
        before,
        between,
        after,
        lots: open.lots,
    })
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(input): Json<Value>) -> Reply {
    let owner = {
        let mut c = a.db.acquire().await?;
        let u = auth::user(&mut c, &h).await?;
        customer(&u)?;
        crate::cooling::allow(&mut c, &u.id, "futures").await?;
        u.id
    };
    auth::rate(&a, format!("reverse-preview:{owner}"), 24)?;
    let q: Request =
        serde_json::from_value(input).map_err(|_| bad("请核对仓位、杠杆和价格保护条件"))?;
    q.limits(SCALE)?;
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
    let body = json!({"contract":q.contract});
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
    crate::cooling::allow(c, &u.id, "futures").await?;
    let terms: Review =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算反手委托"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        v == &json!({"kind":KIND,"contract":terms.request.contract,"terms":terms,"stamp":stamp})
            && terms.owner == u.id
            && hmac::verify(
                &a.market_cursor_key,
                &seal(a, h, &terms)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "反手试算与账户、设备或委托不符",
    )?;
    let q = Request {
        contract: terms.request.contract.clone(),
        leverage: terms.request.leverage,
        band_bps: terms.request.band_bps,
    };
    let r = run(a, c, u, q, Some(&terms)).await?;
    let result = serde_json::to_value(&r).map_err(|_| bad("反手回执生成失败"))?;
    sqlx::query("INSERT INTO position_reversals(id,uid,symbol,origin,direction,quantity,created_ms,nonce,close_order,open_order,request,receipt)
 VALUES(?,?,?,?,?,?,?,?,?,?,?,?)").bind(&r.id).bind(&u.id).bind(&r.symbol).bind(&r.contract).bind(&r.direction)
 .bind(fixed(&r.quantity)?).bind(r.created_ms).bind(nonce).bind(&r.close_order).bind(&r.open_order)
 .bind(v.to_string()).bind(result.to_string()).execute(&mut *c).await?;
    for l in &r.lots {
        sqlx::query(
            "INSERT INTO position_reverse_lots(reversal,fill_seq,contract,margin) VALUES(?,?,?,?)",
        )
        .bind(&r.id)
        .bind(&l.fill)
        .bind(&l.id)
        .bind(fixed(&l.margin)?)
        .execute(&mut *c)
        .await?;
    }
    crate::core::audit(c, &u.id, KIND, &r.id, &r.direction).await?;
    Ok(result)
}
