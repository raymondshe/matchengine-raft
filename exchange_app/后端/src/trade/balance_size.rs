use super::{commissions, price_match, quantity_step, quote_market, spot_peg};
use crate::{auth, core::*, margin, margin_orders, order_policy::Policy};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub(crate) mod audit;

pub fn order_kind(v: &Value) -> Result<&str> {
    let raw = text(v, "kind", 40)?;
    if raw == "balance_order" {
        ensure(v["balanceLimit"].is_object(), "缺少已确认的资金比例")?;
        return choice(
            v,
            "orderKind",
            &[
                "order",
                "iceberg_order",
                "spot_peg_order",
                "spot_order_list",
                "spot_peg_list",
                "spot_trailing_list",
                "perp_entry_order",
            ],
        );
    }
    ensure(
        v.get("orderKind").is_none() && v.get("balanceLimit").is_none(),
        "请使用资金比例委托入口",
    )?;
    Ok(raw)
}

pub(crate) struct Reserve<'a> {
    pub venue: &'a str,
    pub side: &'a str,
    pub symbol: &'a str,
    pub leverage: i64,
    pub price: i64,
    pub fees: commissions::Rates,
}
impl Reserve<'_> {
    pub fn amount(&self, qty: i64, cash: i64) -> Result<i64> {
        if self.venue == "perp" {
            return ((cash - 1) / self.leverage + 1)
                .checked_add(self.fees.buffer(self.symbol, qty, self.price)?)
                .ok_or_else(|| bad("保证金与手续费预留超过账本上限"));
        }
        Ok(if self.side == "buy" { cash } else { qty })
    }
    pub(super) fn lots(&self, budget: i64, close: bool) -> i64 {
        let step = quantity_step(self.venue, self.symbol);
        let mut low = 0;
        let mut high = MAX_FIXED / step;
        while low < high {
            let mid = low + (high - low + 1) / 2;
            let qty = mid * step;
            let used = notional(qty, self.price).and_then(|cash| {
                if close {
                    Ok(qty)
                } else {
                    self.amount(qty, cash)
                }
            });
            if used.is_ok_and(|need| need <= budget) {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        low * step
    }
}

struct Funds {
    asset: String,
    free: i64,
    borrowable: i64,
}
impl Funds {
    fn budget(&self, percent: i64) -> i64 {
        ((i128::from(self.free) + i128::from(self.borrowable)) * i128::from(percent) / 100) as i64
    }
}
fn percent(v: &Value) -> Result<i64> {
    v["percent"]
        .as_i64()
        .filter(|p| (1..=100).contains(p))
        .ok_or_else(|| bad("请选择 1% 至 100% 的资金比例"))
}
async fn funds(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    wallet: &str,
    symbol: &str,
    outgoing: &str,
    mark: Option<i64>,
) -> Result<Funds> {
    if v["intent"] == "close" {
        ensure(wallet == "futures", "现货不支持只减仓")?;
        let id = text(v, "contract", 64)?;
        let row=sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open' AND symbol=? AND (buyer=? OR seller=?)")
            .bind(id).bind(symbol).bind(&u.id).bind(&u.id).fetch_optional(&mut *c).await?.ok_or_else(||bad("仓位不可用"))?;
        ensure(
            row.get::<&str, _>(if v["side"] == "buy" {
                "seller"
            } else {
                "buyer"
            }) == u.id,
            "不可平此方向仓位",
        )?;
        ensure(
            !crate::position_risk::Terms::read(&row)
                .triggered(mark.ok_or_else(|| unavailable("标记价待更新"))?),
            "仓位已触及维持保证金线，等待风控结算",
        )?;
        return Ok(Funds {
            asset: symbol.into(),
            free: super::closeable(c, id, &u.id, row.get("quantity")).await?,
            borrowable: 0,
        });
    }
    let (effect, _) = margin_orders::options(v, wallet)?;
    let (free, borrowable) = if margin_orders::borrowing(effect) {
        margin::order_funds(
            c,
            &u.id,
            margin::Market::get(symbol)?,
            outgoing,
            mark.ok_or_else(|| unavailable("标记价待更新"))?,
        )
        .await?
    } else {
        (balance(c, &u.id, wallet, outgoing).await?.0, 0)
    };
    Ok(Funds {
        asset: outgoing.into(),
        free,
        borrowable,
    })
}

pub async fn preview(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut tx = app.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.active()?;
    ensure(
        v.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "percent"
                        | "unit"
                        | "venue"
                        | "wallet"
                        | "symbol"
                        | "side"
                        | "type"
                        | "price"
                        | "leverage"
                        | "intent"
                        | "contract"
                        | "pegPriceType"
                        | "pegOffsetType"
                        | "pegOffsetValue"
                        | "priceMatch"
                        | "sideEffectType"
                        | "timeInForce"
                        | "selfTradePreventionMode"
                )
            })
        }),
        "资金比例试算参数无效",
    )?;
    let percent = percent(&v)?;
    let venue = choice(&v, "venue", &["spot", "perp"])?;
    let side = choice(&v, "side", &["buy", "sell"])?;
    let symbol = base(&v)?;
    let kind = choice(&v, "type", &["limit", "limit_maker", "market"])?;
    let unit = choice(&v, "unit", &["base", "quote"])?;
    let close = v["intent"] == "close";
    if venue == "perp" && !close {
        crate::cooling::allow(&mut tx, &u.id, "futures").await?;
    }
    let contract = v
        .get("contract")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    ensure(
        (v["intent"].is_null() || v["intent"] == "open" || close)
            && (v["contract"].is_null() || v["contract"].is_string())
            && close == contract.is_some(),
        "仓位与委托用途不符",
    )?;
    let wallet = if venue == "perp" {
        choice(&v, "wallet", &["futures"])?
    } else {
        margin::Market::spot_wallet(symbol, text(&v, "wallet", 32)?)?
    };
    ensure(
        unit == "base" || (venue == "spot" && kind == "market" && !close),
        "按金额试算仅适用于现货或逐仓市价委托",
    )?;
    let leverage = match v.get("leverage") {
        None => 1,
        Some(value) => value
            .as_i64()
            .filter(|n| [1, 2, 3, 5, 10].contains(n))
            .ok_or_else(|| bad("不支持的杠杆倍数"))?,
    };
    let policy = Policy::read(venue, kind, &v)?;
    let stp = super::prevention::Mode::read(venue, &v)?;
    let peg =
        spot_peg::resolve(&mut tx, &v, venue, kind, policy.name(), symbol, side, None).await?;
    let price = if let Some(q) = &peg {
        q.price
    } else {
        price_match::resolve(&mut tx, &v, venue, kind, symbol, side)
            .await?
            .0
    };
    let step = quantity_step(venue, symbol);
    super::order_steps(venue, symbol, price, step)?;
    if venue == "spot" {
        crate::native_deposits::asset_available(&mut tx, symbol).await?;
    }
    let mark = if venue == "perp" || wallet != "spot" {
        let mark = super::references::fresh_for_venue(&mut tx, venue, symbol)
            .await?
            .0;
        let (low, high) = super::order_price_band(mark);
        ensure((low..=high).contains(&price), "委托价格超出标记价上下 10%")?;
        if venue == "spot" {
            margin::healthy(&mut tx, &u.id, symbol, mark, 120).await?;
        }
        Some(mark)
    } else {
        None
    };
    let outgoing = if side == "buy" || venue == "perp" {
        "USDT"
    } else {
        symbol
    };
    let funds = funds(&mut tx, &u, &v, wallet, symbol, outgoing, mark).await?;
    let budget = funds.budget(percent);
    let rates = commissions::current(&mut tx, venue, symbol).await?;
    let reserve = Reserve {
        venue,
        side,
        symbol,
        price,
        leverage,
        fees: rates,
    };
    let (input, used, enough) = if unit == "quote" && side == "sell" {
        let cap = budget.min(MAX_FIXED) / step * step;
        let (target, base) = if cap == 0 {
            (0, 0)
        } else {
            quote_market::sell_target(&mut tx, &u.id, symbol, price, mark, cap, stp).await?
        };
        (target, base, target >= 5 * SCALE)
    } else if unit == "quote" {
        let target = budget.min(MAX_FIXED);
        (target, target, target >= 5 * SCALE)
    } else {
        let qty = reserve.lots(budget, close);
        let cash = notional(qty, price)?;
        let used = if close || qty == 0 {
            qty
        } else {
            reserve.amount(qty, cash)?
        };
        (qty, used, qty > 0 && (close || cash >= 5 * SCALE))
    };
    if enough && let Some(peg) = peg {
        peg.validate_price(symbol, input, mark)?;
    }
    tx.commit().await?;
    let note = if enough {
        ""
    } else if budget == 0 {
        "当前比例可用额度为零"
    } else if close {
        "可平数量不足一个交易单位"
    } else if unit == "quote" && side == "sell" {
        "保护价内可卖金额不足 5 USDT"
    } else {
        "当前比例不足最小手数或 5 USDT"
    };
    Ok(Json(
        json!({"owner":u.id,"wallet":wallet,"symbol":symbol,"venue":venue,"side":side,"type":kind,"unit":unit,
        "contract":contract,"price":fmt(price),"step":fmt(step),"percent":percent,"asset":funds.asset,
        "available":fmt(funds.free),"borrowable":fmt(funds.borrowable),"limit":fmt(budget),"used":fmt(used),
        "borrow":fmt((used-funds.free).max(0)),"input":fmt(input),"usable":enough,"notice":note,
        "feeRevision":rates.revision.to_string()}),
    ))
}

pub(super) struct Authorization {
    funds: Funds,
    percent: i64,
    allowed: i64,
    used: i64,
}
pub(super) async fn check(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    w: &str,
    outgoing: &str,
    mark: Option<i64>,
    used: i64,
) -> Result<Authorization> {
    let symbol = base(v)?;
    let limit = &v["balanceLimit"];
    ensure(
        limit.as_object().is_some_and(|o| o.len() == 3),
        "资金比例授权字段不符",
    )?;
    let percent = percent(limit)?;
    let allowed = decimal_atoms(text(limit, "amount", 40)?)?;
    let funds = funds(c, u, v, w, symbol, outgoing, mark).await?;
    ensure(
        limit["asset"] == funds.asset && allowed > 0,
        "授权币种或金额无效",
    )?;
    if margin_orders::borrowing(v["sideEffectType"].as_str().unwrap_or("")) {
        ensure(v.get("maxBorrow").is_some(), "请核对比例委托的借款上限")?;
    }
    ensure(
        used > 0 && used <= allowed.min(funds.budget(percent)),
        "价格、余额或可平数量已变化，超过已选比例，请重新选择",
    )?;
    Ok(Authorization {
        funds,
        percent,
        allowed,
        used,
    })
}
impl Authorization {
    pub async fn save(
        self,
        c: &mut SqliteConnection,
        id: &str,
        reserve: &Reserve<'_>,
        qty: i64,
        borrowed: i64,
        movement: Option<i64>,
    ) -> Result<Value> {
        let row=sqlx::query("INSERT INTO order_balance_sizes(order_id,percent,asset,authorized,available,borrowable,used,borrowed,price,quantity,fee_revision,hold_move)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?) RETURNING *")
            .bind(id).bind(self.percent).bind(&self.funds.asset).bind(self.allowed).bind(self.funds.free)
            .bind(self.funds.borrowable).bind(self.used).bind(borrowed).bind(reserve.price).bind(qty).bind(reserve.fees.revision).bind(movement)
            .fetch_one(c).await?;
        Ok(receipt(&row))
    }
}
fn receipt(r: &SqliteRow) -> Value {
    json!({"percent":r.get::<i64,_>("percent"),"asset":r.get::<&str,_>("asset"),"limit":fmt(r.get("authorized")),
        "available":fmt(r.get("available")),"borrowable":fmt(r.get("borrowable")),"used":fmt(r.get("used")),
        "borrowed":fmt(r.get("borrowed")),"price":fmt(r.get("price")),"quantity":fmt(r.get("quantity")),
        "feeRevision":r.get::<i64,_>("fee_revision").to_string()})
}
pub(crate) async fn detail(c: &mut SqliteConnection, id: &str) -> Result<Option<Value>> {
    match sqlx::query("SELECT * FROM order_balance_sizes WHERE order_id=?")
        .bind(id)
        .fetch_optional(c)
        .await
    {
        Ok(r) => Ok(r.as_ref().map(receipt)),
        // Read-only recovery also opens archives written before this feature existed.
        Err(sqlx::Error::Database(e)) if e.message() == "no such table: order_balance_sizes" => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
