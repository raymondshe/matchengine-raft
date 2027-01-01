//! Isolated repayment and closing. No remote liquidity, no new borrowing,
//! no collateral from another pair. The outer command owns the transaction.
use super::*;
use crate::{auth, trade::commissions};
use ring::hmac;
use serde::Serialize;
mod evidence;
mod history;
mod planner;
pub use evidence::{install, ledger};
pub use history::{history, resolve, support_card};

type Reply = Result<Json<Value>>;
const KIND: &str = "margin_exit";
const LIFE: i64 = 45_000;
const OUT: &str = "逐仓结算转出";
const IN: &str = "逐仓结算转入";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    symbol: String,
    mode: String,
    settle: String,
    sweep: bool,
    band_bps: i64,
}
impl Request {
    fn band(&self, mark: i64) -> Result<(i64, i64)> {
        let delta = mul(mark, self.band_bps, 10000)?;
        Ok((mark - delta, mark + delta))
    }
    fn market(&self) -> Result<Market> {
        let m = Market::get(&self.symbol)?;
        ensure(
            (self.mode == "repay" && self.settle.is_empty())
                || (self.mode == "close" && m.coins().contains(&self.settle.as_str())),
            "请选择还清或平仓结算币种",
        )?;
        ensure(
            matches!(self.band_bps, 50 | 100 | 300 | 500 | 1000),
            "请检查允许的标记价偏离范围",
        )?;
        Ok(m)
    }
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Leg {
    asset: String,
    free: String,
    principal: String,
    interest: String,
    ceiling: String,
    tip: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Trade {
    side: String,
    quantity: String,
    price: String,
    best: String,
    mark: String,
    observed_ms: i64,
    cash: String,
    fee: String,
    levels: i64,
    revision: String,
    rate: i64,
}
impl Trade {
    fn command(&self, m: Market) -> Value {
        json!({"kind":"order","venue":"spot","symbol":m.symbol,"wallet":m.wallet,"side":self.side,
            "type":"market","price":self.price,"quantity":self.quantity,"feeRevision":self.revision})
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    id: String,
    owner: String,
    request: Request,
    quoted_ms: i64,
    expires_ms: i64,
    legs: [Leg; 2],
    loan_tip: String,
    bnb: Value,
    xlan: Value,
    trade: Option<Trade>,
}
fn seal(app: &App, h: &HeaderMap, t: &Review) -> Result<Vec<u8>> {
    serde_json::to_vec(&("isolated-exit/1", app.environment(), auth::secret(h)?, t))
        .map_err(|_| bad("逐仓确认内容无效"))
}
fn customer(u: &User) -> Result<()> {
    u.active()?;
    if u.role != "customer" {
        return Err(denied("仅限顾客本人操作逐仓账户"));
    }
    Ok(())
}

async fn snapshot(
    c: &mut SqliteConnection,
    uid: &str,
    m: Market,
    at: i64,
) -> Result<([Leg; 2], String)> {
    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM twap_plans WHERE uid=? AND wallet=? AND state IN ('running','paused'))")
        .bind(uid).bind(m.wallet).fetch_one(&mut *c).await?;
    ensure(!pending, "请先结束该逐仓账户的 TWAP 分时委托，再核对结算")?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM orders WHERE uid=?1 AND wallet=?2 AND state='open')
     OR EXISTS(SELECT 1 FROM spot_plans WHERE uid=?1 AND wallet=?2 AND state IN('armed','queued','working'))")
        .bind(uid).bind(m.wallet).fetch_one(&mut *c).await?;
    ensure(!busy, "该逐仓仍有挂单或条件单，请先核对并撤单")?;
    let start = Portfolio::read_at(c, uid, m, at / 1000).await?;
    let end = Portfolio::read_at(c, uid, m, (at + LIFE) / 1000).await?;
    let mut legs = Vec::new();
    for (i, asset) in m.coins().into_iter().enumerate() {
        let h = &start.coins[i];
        ensure(h.held == 0, "仍有逐仓资产被冻结，请先核对委托")?;
        let tip: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=? AND wallet=? AND asset=?",
        )
        .bind(uid)
        .bind(m.wallet)
        .bind(asset)
        .fetch_one(&mut *c)
        .await?;
        legs.push(Leg {
            asset: asset.into(),
            free: fmt(h.free),
            principal: fmt(h.loan.principal),
            interest: fmt(h.loan.interest),
            ceiling: fmt(end.coins[i].loan.owed()),
            tip: tip.to_string(),
        })
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq),0) FROM margin_loan_events WHERE uid=? AND symbol=?",
    )
    .bind(uid)
    .bind(m.symbol)
    .fetch_one(c)
    .await?;
    Ok((
        legs.try_into().map_err(|_| bad("逐仓币种不完整"))?,
        n.to_string(),
    ))
}
pub async fn preview(State(app): State<App>, h: HeaderMap, Json(req): Json<Request>) -> Reply {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    auth::rate(&app, format!("margin-exit:{}", u.id), 90)?;
    let m = req.market()?;
    let at = now_ms();
    let (legs, loan_tip) = snapshot(&mut tx, &u.id, m, at).await?;
    let mut due = [0; 2];
    let mut cap = [0; 2];
    let mut free = [0; 2];
    for (i, x) in legs.iter().enumerate() {
        due[i] = nonnegative_fixed(&x.principal)?
            .checked_add(nonnegative_fixed(&x.interest)?)
            .ok_or_else(|| bad("本息超出范围"))?;
        cap[i] = nonnegative_fixed(&x.ceiling)?;
        free[i] = nonnegative_fixed(&x.free)?;
    }
    let debt = due != [0, 0];
    ensure(req.mode != "repay" || debt, "本交易对没有未还借款")?;
    let trade = planner::plan(&mut tx, &u, m, &req, due, cap, free).await?;
    ensure(
        debt || trade.is_some() || (req.sweep && free != [0, 0]),
        "没有待还本息或达到最小委托金额的可结算余额",
    )?;
    if trade.is_some() || req.sweep {
        crate::native_deposits::asset_available(&mut tx, m.symbol).await?;
    }
    let bnb = commissions::bnb::preference(&mut tx, &u.id).await?;
    let xlan = commissions::xlan::preference(&mut tx, &u.id).await?;
    let terms = Review {
        id: id(),
        owner: u.id,
        request: req,
        quoted_ms: at,
        expires_ms: at + LIFE,
        legs,
        loan_tip,
        bnb,
        xlan,
        trade,
    };
    let stamp = hex::encode(hmac::sign(&app.market_cursor_key, &seal(&app, &h, &terms)?).as_ref());
    let now = now_ms();
    ensure(now < terms.expires_ms, "试算已超时，请重新读取")?;
    Ok(Json(json!({"terms":terms,"stamp":stamp,"serverMs":now})))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Execution {
    order: String,
    side: String,
    quantity: String,
    price: String,
    cash: String,
    fee: String,
    fee_asset: String,
    rate: i64,
    revision: String,
    fills: i64,
    first: String,
    last: String,
}
fn check_change(t: &Review, m: Market, q: &Trade, cash: i64) -> Result<()> {
    if q.side == "buy" && t.request.mode == "close" && t.request.settle == m.symbol {
        let leg = &t.legs[0];
        let budget = nonnegative_fixed(&leg.free)? - nonnegative_fixed(&leg.ceiling)?;
        ensure(
            planner::whole_buy(
                budget,
                cash,
                trade::quantity_step("spot", m.symbol),
                fixed(&q.price)?,
            )?,
            "盘口变化导致仍有可交易的 USDT 结余，整笔已撤回，请重新试算",
        )?;
    }
    Ok(())
}
async fn execute(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    m: Market,
    t: &Review,
    q: &Trade,
) -> Result<Execution> {
    ensure(
        commissions::bnb::preference(c, &u.id).await? == t.bnb
            && commissions::xlan::preference(c, &u.id).await? == t.xlan,
        "手续费抵扣设置已更新，请重新试算",
    )?;
    let body = q.command(m);
    let admission = crate::order_limits::Admission::prepare(c, u, &body, "order")
        .await?
        .ok_or_else(|| bad("未核对委托名额"))?;
    let (low, high) = t.request.band(fixed(&q.mark)?)?;
    let mut out = trade::submit(
        app,
        c,
        u,
        &body,
        trade::Placement::IsolatedExit { low, high },
    )
    .await?;
    admission.finish(c, &mut out).await?;
    ensure(
        out["state"] == "filled" && out["filled"] == q.quantity,
        "盘口已变化，整笔结算已撤回，请重新试算",
    )?;
    let order = text(&out, "id", 64)?;
    let buy = q.side == "buy";
    let rows =
        sqlx::query("SELECT seq,price,quantity FROM fills WHERE buy=?1 OR sell=?1 ORDER BY seq")
            .bind(order)
            .fetch_all(&mut *c)
            .await?;
    let mut cash = 0i64;
    for r in &rows {
        let price = r.get::<i64, _>("price");
        ensure((low..=high).contains(&price), "实际成交超出试算保护范围")?;
        cash = cash
            .checked_add(notional(r.get("quantity"), price)?)
            .ok_or_else(|| bad("实际成交额超过范围"))?;
    }
    check_change(t, m, q, cash)?;
    let expected = fixed(&q.cash)?;
    ensure(
        !rows.is_empty()
            && if buy {
                cash <= expected
            } else {
                cash >= expected
            },
        "盘口成交总额不及试算，已撤回整笔结算",
    )?;
    let fee = mul(
        if buy { fixed(&q.quantity)? } else { cash },
        q.rate,
        commissions::DEN,
    )?;
    Ok(Execution {
        order: order.into(),
        side: q.side.clone(),
        quantity: q.quantity.clone(),
        price: q.price.clone(),
        cash: fmt(cash),
        fee: fmt(fee),
        fee_asset: if buy { m.symbol } else { "USDT" }.into(),
        rate: q.rate,
        revision: q.revision.clone(),
        fills: rows.len() as i64,
        first: rows[0].get::<i64, _>("seq").to_string(),
        last: rows[rows.len() - 1].get::<i64, _>("seq").to_string(),
    })
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settlement {
    asset: String,
    opening: String,
    principal: String,
    interest: String,
    paid: String,
    repayment: Option<String>,
    remaining: String,
    transferred: String,
    debit: Option<String>,
    credit: Option<String>,
    tip: String,
}
async fn settle(
    c: &mut SqliteConnection,
    u: &User,
    m: Market,
    t: &Review,
    x: &Leg,
) -> Result<Settlement> {
    let coin = x.asset.as_str();
    let (paid, r) = repay(
        c,
        &u.id,
        m,
        coin,
        i64::MAX,
        Cause {
            source: "exit",
            order: None,
        },
        false,
    )
    .await?;
    let principal = nonnegative_fixed(&x.principal)?;
    ensure(
        paid >= principal
            && paid <= nonnegative_fixed(&x.ceiling)?
            && owed(c, &u.id, m, coin).await? == 0,
        "提交时本息已变化，未完成结算",
    )?;
    let (free, held) = balance(c, &u.id, m.wallet, coin).await?;
    ensure(held == 0, "仍有逐仓资产被冻结")?;
    let moved = if t.request.sweep { free } else { 0 };
    let mut debit = None;
    let mut credit = None;
    if moved > 0 {
        crate::native_deposits::asset_available(c, coin).await?;
        debit = change_recorded(c, &u.id, m.wallet, coin, (-moved, 0), &t.id, OUT)
            .await?
            .map(|n| n.to_string());
        credit = change_recorded(c, &u.id, "spot", coin, (moved, 0), &t.id, IN)
            .await?
            .map(|n| n.to_string());
    }
    let tip: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=? AND wallet=? AND asset=?",
    )
    .bind(&u.id)
    .bind(m.wallet)
    .bind(coin)
    .fetch_one(c)
    .await?;
    Ok(Settlement {
        asset: coin.into(),
        opening: x.free.clone(),
        principal: x.principal.clone(),
        interest: fmt(paid - principal),
        paid: fmt(paid),
        repayment: r,
        remaining: fmt(free - moved),
        transferred: fmt(moved),
        debit,
        credit,
        tip: tip.to_string(),
    })
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    id: String,
    owner: String,
    symbol: String,
    mode: String,
    settle: String,
    sweep: bool,
    created_ms: i64,
    trade: Option<Execution>,
    legs: [Settlement; 2],
}
pub async fn confirm(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    customer(u)?;
    let t: Review =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新预览逐仓结算"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        t.owner == u.id
            && v == &json!({"kind":KIND,"terms":t,"stamp":stamp})
            && hmac::verify(
                &app.market_cursor_key,
                &seal(app, h, &t)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "确认内容与账户、设备或试算不符",
    )?;
    ensure(
        (t.quoted_ms..t.expires_ms).contains(&now_ms()),
        "试算已到期，请重新读取",
    )?;
    let m = t.request.market()?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM margin_exits WHERE id=?)")
        .bind(&t.id)
        .fetch_one(&mut *c)
        .await?;
    ensure(!exists, "已完成该笔结算，请查看结算记录")?;
    let (legs, tip) = snapshot(c, &u.id, m, t.quoted_ms).await?;
    ensure(
        legs == t.legs && tip == t.loan_tip,
        "逐仓余额、委托或负债已变化，请重新试算",
    )?;
    let trade = if let Some(q) = &t.trade {
        Some(execute(app, c, u, m, &t, q).await?)
    } else {
        None
    };
    let legs = [
        settle(c, u, m, &t, &legs[0]).await?,
        settle(c, u, m, &t, &legs[1]).await?,
    ];
    let r = Receipt {
        id: t.id,
        owner: u.id.clone(),
        symbol: m.symbol.into(),
        mode: t.request.mode,
        settle: t.request.settle,
        sweep: t.request.sweep,
        created_ms: now_ms(),
        trade,
        legs,
    };
    ensure(r.created_ms < t.expires_ms, "结算超时，整笔已撤回")?;
    reconcile(&r)?;
    let result = serde_json::to_value(&r).map_err(|_| bad("结算回执生成失败"))?;
    sqlx::query("INSERT INTO margin_exits(id,uid,symbol,created_ms,nonce,request,receipt,order_id,quote_loan,base_loan) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(&r.id).bind(&r.owner).bind(m.symbol).bind(r.created_ms).bind(nonce).bind(v.to_string()).bind(result.to_string())
        .bind(r.trade.as_ref().map(|x|&x.order)).bind(&r.legs[0].repayment).bind(&r.legs[1].repayment).execute(&mut *c).await?;
    audit(c, &u.id, KIND, &r.id, &r.mode).await?;
    Ok(result)
}
fn reconcile(r: &Receipt) -> Result<()> {
    let mut diff = [0i128; 2];
    if let Some(ref e) = r.trade {
        let q = i128::from(fixed(&e.quantity)?);
        let cash = i128::from(fixed(&e.cash)?);
        let fee = i128::from(nonnegative_fixed(&e.fee)?);
        diff = if e.side == "buy" {
            [-cash, q - fee]
        } else {
            [cash - fee, -q]
        };
    }
    for (i, l) in r.legs.iter().enumerate() {
        let n = |s: &str| nonnegative_fixed(s).map(i128::from);
        ensure(
            n(&l.opening)? + diff[i] == n(&l.paid)? + n(&l.transferred)? + n(&l.remaining)?
                && n(&l.paid)? == n(&l.principal)? + n(&l.interest)?,
            "结算回执与实际资金不符",
        )?;
    }
    Ok(())
}
