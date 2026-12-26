// A reverse market order keeps its authorization in quote atoms. Its exchange-sized
// base quantity and spending limit are independently enforced during actual matching.
use super::{OppositeBook, Order, commissions, prevention::Mode};
use crate::{auth, core::*, margin};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

mod audit;
pub use audit::{audit, cli};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Target,
    Step,
    Liquidity,
    Prevention,
    Sized,
}
impl Stop {
    fn name(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Step => "step",
            Self::Liquidity => "liquidity",
            Self::Prevention => "prevention",
            Self::Sized => "sized",
        }
    }
}
fn lots(cash: i64, price: i64, step: i64, max_qty: i64) -> Result<i64> {
    let unit = notional(step, price)?;
    ensure(
        unit > 0 && i128::from(price) * i128::from(step) % i128::from(SCALE) == 0,
        "盘口价格和最小交易单位不符",
    )?;
    Ok((cash / unit).min(max_qty / step) * step)
}
pub struct Plan {
    pub target: i64,
    pub quantity: i64,
    base: i64,
    gross: i64,
    prevented: i64,
    stop: Stop,
    at: i64,
    levels: Vec<(i64, i64)>,
    level_count: usize,
    last_price: i64,
}
impl Plan {
    fn new(target: i64) -> Self {
        Self {
            target,
            quantity: 0,
            base: 0,
            gross: 0,
            prevented: 0,
            stop: Stop::Liquidity,
            at: now_ms(),
            levels: vec![],
            level_count: 0,
            last_price: 0,
        }
    }
    fn add_base(&mut self, q: i64) -> Result<()> {
        self.quantity = self
            .quantity
            .checked_add(q)
            .filter(|v| *v <= MAX_FIXED)
            .ok_or_else(|| bad("金额对应的币数量超过下单上限"))?;
        Ok(())
    }
    fn take(&mut self, price: i64, q: i64) -> Result<()> {
        self.add_base(q)?;
        self.base += q;
        self.gross += notional(q, price)?;
        if self.last_price == price {
            if self.level_count <= 12
                && let Some(row) = self.levels.last_mut()
            {
                row.1 += q;
            }
        } else {
            self.last_price = price;
            self.level_count += 1;
            if self.level_count <= 12 {
                self.levels.push((price, q))
            }
        }
        Ok(())
    }
    pub fn budget(&self, step: i64) -> Budget {
        Budget {
            target: self.target,
            step,
            gross: 0,
            prevented: 0,
            stopped_at_step: false,
        }
    }
}
pub struct Budget {
    target: i64,
    step: i64,
    pub gross: i64,
    pub prevented: i64,
    pub stopped_at_step: bool,
}
impl Budget {
    pub fn available(&self) -> i64 {
        self.target - self.gross - self.prevented
    }
    pub fn fit(&self, price: i64, qty: i64) -> Result<i64> {
        lots(self.available(), price, self.step, qty)
    }
    pub fn traded(&mut self, price: i64, q: i64) -> Result<()> {
        let value = notional(q, price)?;
        ensure(value <= self.available(), "成交超过授权 USDT 金额")?;
        self.gross += value;
        Ok(())
    }
    pub fn decrement(&mut self, price: i64, q: i64) -> Result<()> {
        let value = i128::from(q) * i128::from(price) / i128::from(SCALE);
        self.prevented += value.min(i128::from(self.available())) as i64;
        Ok(())
    }
}

// A maker can move out of margin coverage after a previous fill in the same order.
// Both the read-only estimate and the writer use this eligibility rule.
pub(crate) async fn margin_maker_ok(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    price: i64,
) -> Result<bool> {
    let mark = super::references::fresh_spot(c, symbol).await?.0;
    match margin::healthy(c, uid, symbol, mark, 110).await {
        Ok(()) => Ok((price - mark).abs() <= mark / 10),
        Err(e) if e.0 == axum::http::StatusCode::UNPROCESSABLE_ENTITY => Ok(false),
        Err(e) => Err(e),
    }
}
pub(super) async fn plan(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    side: &str,
    price: i64,
    index: Option<i64>,
    target: i64,
    mode: Mode,
) -> Result<Plan> {
    walk(
        c,
        uid,
        symbol,
        side,
        price,
        index,
        Limits {
            target,
            base: None,
            public_only: false,
            mode,
        },
    )
    .await
}

struct Limits {
    target: i64,
    base: Option<i64>,
    public_only: bool,
    mode: Mode,
}

// Convert an authorized base amount to a quote target using the same queue and
// self-trade rules as execution. Nothing is reserved during this read.
pub(super) async fn sell_target(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    price: i64,
    index: Option<i64>,
    cap: i64,
    mode: Mode,
) -> Result<(i64, i64)> {
    let p = walk(
        c,
        uid,
        symbol,
        "sell",
        price,
        index,
        Limits {
            target: MAX_FIXED,
            base: Some(cap),
            public_only: true,
            mode,
        },
    )
    .await?;
    Ok(if p.gross > 0 {
        (p.gross + p.prevented, p.quantity)
    } else {
        (0, 0)
    })
}

async fn walk(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    side: &str,
    price: i64,
    index: Option<i64>,
    limits: Limits,
) -> Result<Plan> {
    let mode = limits.mode;
    let target = limits.target;
    ensure(target >= 5 * SCALE, "最小委托金额为 5 USDT")?;
    let step = super::quantity_step("spot", symbol);
    super::order_steps("spot", symbol, price, step)?;
    let book = OppositeBook::new(side, price, index);
    let (sort, cmp) = if side == "buy" {
        ("ASC", ">")
    } else {
        ("DESC", "<")
    };
    let base_sql="SELECT o.uid,o.wallet,o.price,o.remaining,o.book_left,o.iceberg_turn,coalesce(o.queue_anchor,o.seq) anchor,o.amend_seq,o.seq
      FROM orders o JOIN users u ON u.id=o.uid WHERE o.venue='spot' AND o.symbol=?1 AND o.side=?2 AND o.state='open'
      AND u.banned=0 AND u.frozen=0 AND o.price BETWEEN ?3 AND ?4
      AND NOT EXISTS(SELECT 1 FROM order_deadlines d WHERE d.order_id=o.id AND d.good_till_ms<=?5)";
    let after = format!(
        " AND (o.price{cmp}?6 OR (o.price=?6 AND (coalesce(o.queue_anchor,o.seq),o.iceberg_turn,o.amend_seq,o.seq)>(?7,?8,?9,?10)))"
    );
    let order = format!(
        " ORDER BY o.price {sort},coalesce(o.queue_anchor,o.seq),o.iceberg_turn,o.amend_seq,o.seq LIMIT 128"
    );
    let first = format!("{base_sql}{order}");
    let next = format!("{base_sql}{after}{order}");
    let mut cursor: Option<(i64, i64, i64, i64, i64)> = None;
    let mut p = Plan::new(target);
    let mut own_price = None;
    'book: loop {
        let mut query = sqlx::query(if cursor.is_some() { &next } else { &first })
            .bind(symbol)
            .bind(book.side)
            .bind(book.low)
            .bind(book.high)
            .bind(now_ms());
        if let Some((pr, a, turn, am, s)) = cursor {
            query = query.bind(pr).bind(a).bind(turn).bind(am).bind(s)
        }
        let rows = query.fetch_all(&mut *c).await?;
        let more = rows.len() == 128;
        for r in rows {
            let px: i64 = r.get("price");
            let who: &str = r.get("uid");
            let left: i64 = r.get(if limits.public_only && who != uid {
                "book_left"
            } else {
                "remaining"
            });
            cursor = Some((
                px,
                r.get("anchor"),
                r.get("iceberg_turn"),
                r.get("amend_seq"),
                r.get("seq"),
            ));
            if r.get::<&str, _>("wallet") != "spot" && !margin_maker_ok(c, who, symbol, px).await? {
                continue;
            }
            let available = target - p.gross - p.prevented;
            if who == uid && matches!(mode, Mode::Maker) {
                own_price.get_or_insert(px);
                continue;
            }
            let eligible = limits.base.map_or(left, |n| left.min(n - p.quantity));
            let q = lots(available, px, step, eligible)?;
            if q == 0 {
                p.stop = Stop::Step;
                break 'book;
            }
            if who == uid {
                own_price.get_or_insert(px);
                match mode {
                    Mode::Maker => continue,
                    Mode::Taker | Mode::Both => {
                        if limits.base.is_none() {
                            let remaining = lots(available, px, step, MAX_FIXED - p.quantity)?;
                            p.add_base(remaining)?;
                        }
                        p.stop = Stop::Prevention;
                        break 'book;
                    }
                    Mode::Decrement => {
                        p.add_base(q)?;
                        p.prevented += notional(q, px)?;
                    }
                }
            } else {
                p.take(px, q)?;
            }
            if limits.base == Some(p.quantity) {
                p.stop = Stop::Sized;
                break 'book;
            }
            if p.gross + p.prevented == target {
                p.stop = if p.prevented == 0 {
                    Stop::Target
                } else {
                    Stop::Prevention
                };
                break 'book;
            }
            if q < left {
                p.stop = Stop::Step;
                break 'book;
            }
        }
        if !more {
            break;
        }
    }
    if limits.base.is_none()
        && p.quantity == 0
        && let Some(px) = own_price
    {
        p.quantity = lots(target, px, step, MAX_FIXED)?;
        p.stop = Stop::Prevention;
    }
    Ok(p)
}
pub(super) fn target(v: &Value, venue: &str, kind: &str, new: bool) -> Result<Option<i64>> {
    let Some(_) = v.get("quoteOrderQty") else {
        return Ok(None);
    };
    ensure(
        new && venue == "spot"
            && kind == "market"
            && v.get("quantity").is_none()
            && v.get("entryExit").is_none()
            && v.get("followUp").is_none(),
        "按 USDT 金额仅适用于单笔现货或逐仓市价委托，不能同时指定币数量",
    )?;
    Ok(Some(number(v, "quoteOrderQty")?))
}
pub(super) fn sell_cap(
    v: &Value,
    plan: Option<&Plan>,
    side: &str,
    symbol: &str,
) -> Result<Option<i64>> {
    if v.get("maxSellQuantity").is_none() {
        return Ok(None);
    }
    let p = plan
        .filter(|_| side == "sell")
        .ok_or_else(|| bad("卖币数量上限仅用于按金额市价卖出"))?;
    let cap = number(v, "maxSellQuantity")?;
    ensure(
        cap % super::quantity_step("spot", symbol) == 0,
        "卖币上限不符合数量步长",
    )?;
    ensure(
        p.quantity <= cap,
        "所需卖币数量超过已确认上限，请重新核对盘口",
    )?;
    Ok(Some(cap))
}
pub(super) fn finish(plan: &Plan, taker: &Order, stopped: bool) -> (&'static str, &'static str) {
    let b = taker.quote.as_ref().expect("quote market order");
    let stop = if b.gross == plan.target {
        Stop::Target
    } else if stopped || taker.prevented > 0 || (b.gross == 0 && plan.stop == Stop::Prevention) {
        Stop::Prevention
    } else if b.stopped_at_step {
        Stop::Step
    } else if taker.left > 0 {
        Stop::Liquidity
    } else if b.gross == plan.gross {
        plan.stop
    } else {
        Stop::Sized
    };
    // A triggered OCO can remove a projected maker after the first fill.
    // Remaining base is then unused sizing; the customer's target is denominated in USDT.
    let state = if stopped {
        "expired_in_match"
    } else if b.gross > 0 && matches!(stop, Stop::Target | Stop::Step | Stop::Sized) {
        "filled"
    } else {
        "expired"
    };
    (state, stop.name())
}
pub(super) async fn store(
    c: &mut SqliteConnection,
    plan: &Plan,
    taker: &Order,
    filled: i64,
    max_sell: Option<i64>,
    outcome: &str,
    hold: i64,
    returned: Option<i64>,
) -> Result<Value> {
    let budget = taker.quote.as_ref().expect("quote market order");
    let fee: i64 =
        sqlx::query_scalar("SELECT coalesce(sum(paid),0) FROM trade_fill_fees WHERE order_id=?")
            .bind(&taker.id)
            .fetch_one(&mut *c)
            .await?;
    let fee_asset = if taker.side == "buy" {
        taker.symbol.as_str()
    } else {
        "USDT"
    };
    sqlx::query("INSERT INTO spot_quote_orders(order_id,requested,estimated_base,estimated_quote,gross,executed,prevented_quote,outcome,hold_move,return_move,returned,at_ms,fee,fee_asset,max_base,sized_base) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
      .bind(&taker.id).bind(plan.target).bind(plan.base).bind(plan.gross).bind(budget.gross).bind(filled).bind(budget.prevented).bind(outcome).bind(hold).bind(returned).bind(taker.reserve).bind(plan.at).bind(fee).bind(fee_asset).bind(max_sell).bind(plan.quantity).execute(&mut *c).await?;
    let row = sqlx::query("SELECT q.*,COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid FROM spot_quote_orders q LEFT JOIN orders source_order ON source_order.id=q.order_id LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=q.order_id AND source_order.wallet='spot' WHERE q.order_id=?")
        .bind(&taker.id)
        .fetch_one(c)
        .await?;
    receipt(&row)
}
pub fn receipt(r: &sqlx::sqlite::SqliteRow) -> Result<Value> {
    let requested: i64 = r.get("requested");
    let gross: i64 = r.get("gross");
    let fee: i64 = r.get("fee");
    let asset: &str = r.get("fee_asset");
    let executed: i64 = r.get("executed");
    let mut data = json!({"sizedBase":fmt(r.get("sized_base")),"fee":fmt(fee),"feeAsset":asset,"net":fmt((if asset=="USDT"{gross}else{executed})-fee),"maxSellQuantity":r.get::<Option<i64>,_>("max_base").map(fmt),"requested":fmt(requested),"gross":fmt(gross),"unfilled":fmt(requested-gross),"baseFilled":fmt(r.get("executed")),"preventedQuote":fmt(r.get("prevented_quote")),"estimatedBase":fmt(r.get("estimated_base")),"estimatedQuote":fmt(r.get("estimated_quote")),
      "outcome":r.get::<&str,_>("outcome"),"holdMovement":r.get::<i64,_>("hold_move").to_string(),"returnMovement":r.get::<Option<i64>,_>("return_move").map(|v|v.to_string()),"returned":fmt(r.get("returned")),"asset":"USDT","atMs":r.get::<i64,_>("at_ms")});
    if r.get::<&str, _>("bnb_paid") != "0" {
        data["paidByAsset"] = json!(commissions::paid_amounts(r, asset, i128::from(fee))?);
    }
    Ok(data)
}
pub async fn detail(c: &mut SqliteConnection, id: &str) -> Result<Option<Value>> {
    sqlx::query("SELECT q.*,COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid FROM spot_quote_orders q LEFT JOIN orders source_order ON source_order.id=q.order_id LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=q.order_id AND source_order.wallet='spot' WHERE q.order_id=?")
            .bind(id)
            .fetch_optional(c)
            .await?
            .as_ref()
            .map(receipt).transpose()
}
pub async fn attach_page(c: &mut SqliteConnection, orders: &mut [Value]) -> Result<()> {
    let ids: Vec<&str> = orders
        .iter()
        .filter(|r| r["venue"] == "spot" && (r["kind"] == "market" || r["type"] == "market"))
        .filter_map(|r| r["id"].as_str())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows = sqlx::query(
        "SELECT q.*,COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid
         FROM json_each(?) t CROSS JOIN spot_quote_orders q ON q.order_id=t.value LEFT JOIN orders source_order ON source_order.id=q.order_id LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=q.order_id AND source_order.wallet='spot'",
    )
    .bind(json!(ids).to_string())
    .fetch_all(c)
    .await?;
    let mut quotes: std::collections::HashMap<String, Value> = rows
        .iter()
        .map(|r| Ok((r.get("order_id"), receipt(r)?)))
        .collect::<Result<_>>()?;
    for order in orders {
        if let Some(q) = order["id"].as_str().and_then(|id| quotes.remove(id)) {
            order["quoteOrder"] = q
        }
    }
    Ok(())
}
pub async fn preview(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    u.active()?;
    ensure(
        v.as_object().is_some_and(|obj| {
            obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "venue"
                        | "symbol"
                        | "side"
                        | "type"
                        | "price"
                        | "quoteOrderQty"
                        | "wallet"
                        | "selfTradePreventionMode"
                        | "sideEffectType"
                        | "autoRepayAtCancel"
                )
            })
        }),
        "金额试算参数无效",
    )?;
    let quantity = target(&v, text(&v, "venue", 8)?, text(&v, "type", 8)?, true)?
        .ok_or_else(|| bad("请填写 USDT 金额"))?;
    let symbol = base(&v)?;
    let side = choice(&v, "side", &["buy", "sell"])?;
    let price = number(&v, "price")?;
    let wallet = margin::Market::spot_wallet(symbol, text(&v, "wallet", 32)?)?;
    crate::native_deposits::asset_available(&mut c, symbol).await?;
    let (effect, _) = crate::margin_orders::options(&v, wallet)?;
    let mark = if wallet == "spot" {
        None
    } else {
        let m = super::references::fresh_spot(&mut c, symbol).await?.0;
        let (low, high) = super::order_price_band(m);
        ensure((low..=high).contains(&price), "委托价格超出标记价上下 10%")?;
        margin::healthy(&mut c, &u.id, symbol, m, 120).await?;
        Some(m)
    };
    let mode = Mode::read("spot", &v)?;
    let p = walk(
        &mut c,
        &u.id,
        symbol,
        side,
        price,
        mark,
        Limits {
            target: quantity,
            base: None,
            mode,
            public_only: true,
        },
    )
    .await?;
    let rates = commissions::current(&mut c, "spot", symbol).await?;
    let buy = side == "buy";
    let basis = if buy { p.base } else { p.gross };
    let fee = mul(basis, rates.taker, 1_000_000)?;
    let outgoing = if buy { "USDT" } else { symbol };
    let locked = if buy { quantity } else { p.quantity };
    let free = balance(&mut c, &u.id, wallet, outgoing).await?.0;
    Ok(Json(
        json!({"owner":u.id,"wallet":wallet,"symbol":symbol,"side":side,"mode":mode.name(),"effect":effect,"price":fmt(price),"requested":fmt(quantity),
        "sizedBase":fmt(p.quantity),"base":fmt(p.base),"gross":fmt(p.gross),"unfilled":fmt(quantity-p.gross),"preventedQuote":fmt(p.prevented),
        "levels":p.levels.iter().map(|(px,q)|json!({"price":fmt(*px),"quantity":fmt(*q)})).collect::<Vec<_>>(),"levelCount":p.level_count,"outcome":p.stop.name(),"atMs":p.at,
        "feeSchedule":rates.json(),"fee":fmt(fee),"net":fmt(basis-fee),"feeAsset":if buy{symbol}else{"USDT"},"locked":fmt(locked),"lockAsset":outgoing,"available":fmt(free),"shortfall":fmt((locked-free).max(0))}),
    ))
}
