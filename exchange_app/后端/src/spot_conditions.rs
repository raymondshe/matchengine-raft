use crate::{auth, core::*, order_policy::Policy, position_exits::PriceEvent, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Connection, QueryBuilder, Row, Sqlite, SqliteConnection, sqlite::SqliteRow};
pub mod credit;
pub mod lists;
pub mod pegs;
pub mod reductions;
pub mod trailing;

const NO_REFERENCE: &str = "尚无本站现货成交，暂不能设置条件委托";

fn record_query(credit: bool) -> String {
    let base="SELECT p.*,f.created*1000+COALESCE(f.subsecond_ms,0) AS reference_ms,
      COALESCE((SELECT MAX(s.seq) FROM spot_condition_reductions s WHERE s.plan=p.id),0) size_revision,
      o.id AS visible_id,o.quantity AS order_quantity,o.stp_prevented AS order_prevented,o.price AS order_price,
      o.remaining,o.reserve AS order_reserve,o.state AS order_state,o.time_in_force,o.borrow_reserve order_credit";
    let from = "FROM spot_plans p JOIN fills f ON f.seq=p.reference_seq
      LEFT JOIN orders o ON o.id=CASE WHEN p.winner IS NULL THEN p.maker_id ELSE p.child_id END";
    if credit {
        format!("{base},{},{},ss.snapshot as peg_snapshot,ss.reason as peg_failure,ss.at_ms peg_at,ss.fill peg_fill,g.effect credit_effect,g.repay_cancel credit_cancel,g.borrow_cap credit_cap,g.initial_hold credit_hold,
         g.borrowed credit_borrowed,g.loan credit_loan,g.extra_credit,loan.open_principal credit_open {from}
         LEFT JOIN spot_condition_peg_samples ss ON ss.plan=p.id AND ss.leg=COALESCE(p.winner,'takeProfit')
         LEFT JOIN spot_margin_plans g ON g.plan=p.id LEFT JOIN margin_loan_events loan ON loan.reference=g.loan",pegs::COLUMNS,trailing::COLUMNS)
    } else {
        format!("{base} {from}")
    }
}

struct Leg<'a> {
    kind: &'a str,
    trigger: Option<i64>,
    price: i64,
    tif: &'a str,
    peg: Option<Value>,
    trailing: Option<i64>,
}

impl<'a> Leg<'a> {
    fn read(
        value: &'a Value,
        symbol: &str,
        qty: Option<i64>,
        maker_allowed: bool,
        reference: Option<i64>,
    ) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        let kind = choice(value, "execution", &["maker", "market", "limit"])?;
        let order_kind = if kind == "maker" { "limit_maker" } else { kind };
        let tif = Policy::read("spot", order_kind, value)?.name();
        let trailing = trailing::delta(value, kind)?;
        let peg = if trade::spot_peg::requested(value) {
            ensure(
                kind != "market" && value.get("priceMatch").is_none(),
                "保护市价不支持盘口取价",
            )?;
            let mode = trade::spot_peg::Instruction::read(value)?;
            mode.policy(tif)?;
            Some(mode.terms(value)?)
        } else {
            None
        };
        let price = if peg.is_none() || value.get("price").is_some() {
            number(value, "price")?
        } else if kind == "maker" {
            0
        } else if trailing.is_some() && value.get("trigger").is_none() {
            reference.ok_or_else(|| bad(NO_REFERENCE))?
        } else {
            number(value, "trigger")?
        };
        if price != 0 {
            trade::order_steps("spot", symbol, price, qty.unwrap_or(0))?;
            if let Some(qty) = qty {
                ensure(
                    notional(qty, price)? >= 5 * SCALE,
                    "每侧执行金额须至少 5 USDT",
                )?;
            }
        }
        let trigger = if kind == "maker" {
            ensure(
                maker_allowed && value.get("trigger").is_none(),
                "只挂单须搭配止损，并使用挂单价格",
            )?;
            None
        } else if trailing.is_some() && value.get("trigger").is_none() {
            None
        } else {
            let t = number(value, "trigger")?;
            trade::order_steps("spot", symbol, t, qty.unwrap_or(0))?;
            Some(t)
        };
        Ok(Some(Self {
            kind,
            trigger,
            price,
            tif,
            peg,
            trailing,
        }))
    }
    fn body(&self, symbol: &str, wallet: &str, side: &str, qty: i64, mode: Option<&str>) -> Value {
        let mut body = json!({"venue":"spot","symbol":symbol,"wallet":if wallet=="spot" {"spot"}else{"margin"},
            "side":side,"quantity":fmt(qty),"type":if self.kind=="maker" {"limit_maker"} else {self.kind},"price":fmt(self.price)});
        if let Some(mode) = mode {
            body["selfTradePreventionMode"] = json!(mode);
        }
        if self.kind == "limit" {
            body["timeInForce"] = json!(self.tif);
        }
        body
    }
}

fn collateral<'a>(side: &str, symbol: &'a str) -> &'a str {
    if side == "buy" { "USDT" } else { symbol }
}

fn legs<'a>(
    v: &'a Value,
    symbol: &str,
    qty: Option<i64>,
    reference: Option<i64>,
) -> Result<(Option<Leg<'a>>, Option<Leg<'a>>)> {
    let stop = Leg::read(&v["stopLoss"], symbol, qty, false, reference)?;
    let take = Leg::read(&v["takeProfit"], symbol, qty, stop.is_some(), reference)?;
    ensure(
        stop.is_some() || take.is_some(),
        "至少设置一个止盈或止损条件",
    )?;
    Ok((take, stop))
}
fn check_declared_bands(take: Option<&Leg<'_>>, stop: Option<&Leg<'_>>, mark: i64) -> Result<()> {
    for leg in take.into_iter().chain(stop) {
        if leg
            .peg
            .as_ref()
            .and_then(|terms| terms.get("price"))
            .is_some()
        {
            trade::spot_peg::validate_submitted_band(leg.price, mark)?;
        }
    }
    Ok(())
}
fn check_reference(
    take: Option<&Leg<'_>>,
    stop: Option<&Leg<'_>>,
    side: &str,
    reference: i64,
    label: &str,
    pending: bool,
) -> Result<()> {
    let correct_side = |p: i64, upper: bool| if upper { p > reference } else { p < reference };
    if let Some(t) = take {
        ensure(
            (t.trailing.is_some() && t.trigger.is_none())
                || (pending && t.kind == "maker" && t.peg.is_some())
                || correct_side(t.trigger.unwrap_or(t.price), side == "sell"),
            &format!("止盈价须位于{label}的止盈方向"),
        )?;
        if stop.is_some() && t.kind == "limit" && t.trailing.is_none() {
            ensure(
                correct_side(t.price, side == "sell"),
                &format!("OCO 止盈限价须位于{label}的止盈方向"),
            )?;
        }
    }
    if let Some(s) = stop {
        ensure(
            s.trigger.is_none_or(|p| correct_side(p, side == "buy")),
            &format!("止损触发价须位于{label}的止损方向"),
        )?;
    }
    Ok(())
}
pub async fn place(_app: &App, c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    let symbol = base(v)?;
    let fees = trade::commissions::quoted(c, "spot", symbol, v).await?;
    place_with_fees(c, u, v, fees, None).await
}
async fn place_with_fees(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    fees: trade::commissions::Rates,
    inflight: Option<&str>,
) -> Result<Value> {
    u.active()?;
    let symbol = base(v)?;
    let protection = trade::prevention::Mode::read("spot", v)?.name();
    crate::native_deposits::asset_available(c, symbol).await?;
    let side = choice(v, "side", &["buy", "sell"])?;
    let wallet = crate::margin::Market::spot_wallet(symbol, text(v, "wallet", 32)?)?;
    let credit_terms = credit::Terms::read(v, wallet)?;
    let qty = number(v, "quantity")?;
    let latest: Option<(i64, i64)> = sqlx::query_as(
        "SELECT price,seq FROM fills WHERE venue='spot' AND symbol=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(symbol)
    .fetch_optional(&mut *c)
    .await?;
    let (mut take, stop) = legs(v, symbol, Some(qty), latest.map(|(price, _)| price))?;
    let (reference, ref_seq) = latest.ok_or_else(|| bad(NO_REFERENCE))?;
    let mark = if wallet != "spot" {
        let mark = trade::references::fresh_spot(c, symbol).await?.0;
        check_declared_bands(take.as_ref(), stop.as_ref(), mark)?;
        crate::margin::healthy(c, &u.id, symbol, mark, 120).await?;
        Some(mark)
    } else {
        None
    };
    let replaces = if v.get("replace").is_some() {
        let old = text(v, "replace", 64)?;
        let can:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_plans WHERE id=? AND uid=? AND symbol=? AND wallet=? AND side=? AND state='armed')")
            .bind(old).bind(&u.id).bind(symbol).bind(wallet).bind(side).fetch_one(&mut *c).await?;
        ensure(can, "原条件单已触发、已结束或与当前账户方向不符，请刷新")?;
        if v.get("sideEffectType").is_none() {
            let financed: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_margin_plans WHERE plan=?)")
                    .bind(old)
                    .fetch_one(&mut *c)
                    .await?;
            ensure(!financed, "请核对替换条件单的借还方式")?;
        }
        reductions::guard_replace(c, &u.id, old, v.get("expectedSize")).await?;
        cancel(c, &u.id, old, "已由新的条件委托替换").await?;
        Some(old)
    } else {
        None
    };
    let maker_quote = if let Some(m) = take.as_mut().filter(|l| l.kind == "maker")
        && let Some(terms) = &m.peg
    {
        let q = trade::spot_peg::condition_quote(c, terms, symbol, side, inflight).await?;
        q.validate_price(symbol, qty, mark)?;
        m.price = q.price;
        Some(q)
    } else {
        None
    };
    check_reference(
        take.as_ref(),
        stop.as_ref(),
        side,
        reference,
        "本站最新成交价",
        false,
    )?;
    let max_price = take
        .iter()
        .chain(stop.iter())
        .map(|leg| leg.price)
        .max()
        .unwrap();
    let total = if side == "buy" {
        notional(qty, max_price)?
    } else {
        qty
    };
    let id = id();
    let maker_leg = take.as_ref().filter(|m| m.kind == "maker");
    let book = match maker_leg {
        Some(m) if side == "buy" => notional(qty, m.price)?,
        Some(_) => qty,
        None => 0,
    };
    let extra = total - book;
    let coin = collateral(side, symbol);
    let book_credit = if let (Some(terms), Some(mark)) = (&credit_terms, mark) {
        terms
            .prepare(
                c,
                &u.id,
                crate::margin::Market::get(symbol)?,
                coin,
                &id,
                credit::Reserve {
                    total,
                    standby: extra,
                },
                mark,
            )
            .await?
    } else {
        0
    };
    let mut maker_id = None;
    if let Some(m) = maker_leg {
        let mut body = m.body(symbol, wallet, side, qty, Some(protection));
        let placement = if let Some(terms) = &credit_terms {
            terms.apply(&mut body);
            trade::Placement::Condition {
                plan: &id,
                borrowed: book_credit,
            }
        } else {
            trade::Placement::New
        };
        let (maker, _) = trade::match_with_fees(c, u, &body, placement, Some(fees)).await?;
        maker_id = Some(text(&maker, "id", 64)?.to_owned());
    }
    change(
        c,
        &u.id,
        wallet,
        collateral(side, symbol),
        (-extra, extra),
        &id,
        "条件委托冻结",
    )
    .await?;
    let time = now_ms();
    sqlx::query("INSERT INTO spot_plans(id,uid,symbol,wallet,side,quantity,take_kind,take_trigger,take_price,take_tif,stop_kind,stop_trigger,stop_price,stop_tif,reference_price,reference_seq,created_ms,updated_ms,maker_id,reserve,replaces,stp_mode,state) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'armed')")
        .bind(&id).bind(&u.id).bind(symbol).bind(wallet).bind(side).bind(qty)
        .bind(take.as_ref().map(|l|l.kind)).bind(take.as_ref().filter(|l|l.trailing.is_none()).and_then(|l|l.trigger)).bind(take.as_ref().map(|l|l.price)).bind(take.as_ref().map(|l|l.tif))
        .bind(stop.as_ref().map(|l|l.kind)).bind(stop.as_ref().filter(|l|l.trailing.is_none()).and_then(|l|l.trigger)).bind(stop.as_ref().map(|l|l.price)).bind(stop.as_ref().map(|l|l.tif))
        .bind(reference).bind(ref_seq).bind(time).bind(time).bind(&maker_id).bind(extra).bind(replaces).bind(protection).execute(&mut *c).await?;
    let peg_terms = pegs::authorization(take.as_ref(), stop.as_ref());
    if peg_terms.as_object().is_some_and(|o| !o.is_empty()) {
        pegs::enroll(c, &id, take.as_ref(), stop.as_ref()).await?;
    }
    if let (Some(q), Some(oid)) = (&maker_quote, maker_id.as_deref()) {
        pegs::sample(c, &id, "takeProfit", ref_seq, Some(q), "").await?;
        q.save(c, oid, None).await?;
    }
    trade::commissions::Binding::Spot(&id).save(c, fees).await?;
    let mut result = json!({"id":id,"owner":u.id,"state":"armed","reserved":fmt(total),"asset":coin,"referencePrice":fmt(reference),"referenceSeq":ref_seq.to_string(),"makerId":maker_id,"replaces":replaces});
    if let Some(terms) =
        trailing::enroll(c, &id, symbol, side, take.as_ref(), stop.as_ref()).await?
    {
        result["trailingLegs"] = terms;
    }
    if peg_terms.as_object().is_some_and(|o| !o.is_empty()) {
        result["pegLegs"] = peg_terms;
        if let Some(q) = maker_quote {
            result["makerPricing"] = q.snapshot;
        }
    }
    if credit_terms.is_some() {
        let r = sqlx::query(&format!("{} WHERE p.id=?", record_query(true)))
            .bind(&id)
            .fetch_one(c)
            .await?;
        result["marginCredit"] = json!(credit::summary(&r));
    }
    Ok(result)
}

async fn release_extra(c: &mut SqliteConnection, r: &SqliteRow, reason: &str) -> Result<()> {
    let reserve = r.get::<i64, _>("reserve");
    change(
        c,
        r.get("uid"),
        r.get("wallet"),
        collateral(r.get("side"), r.get("symbol")),
        (reserve, -reserve),
        r.get("id"),
        reason,
    )
    .await
}
async fn refund_extra(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    reason: &str,
    source: &str,
) -> Result<()> {
    release_extra(c, r, reason).await?;
    if r.get::<i64, _>("reserve") > 0 && crate::margin::Market::wallet(r.get("wallet")).is_some() {
        credit::release(
            c,
            credit::Released {
                plan: r.get("id"),
                owner: r.get("uid"),
                coin: collateral(r.get("side"), r.get("symbol")),
                kept: 0,
                book: 0,
                source,
                adjustment: None,
            },
        )
        .await?;
    }
    Ok(())
}
pub async fn cancel(c: &mut SqliteConnection, uid: &str, id: &str, reason: &str) -> Result<Value> {
    let r = sqlx::query(
        "SELECT * FROM spot_plans WHERE id=? AND uid=? AND state IN ('armed','queued','working')",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *c)
    .await?
    .ok_or_else(|| bad("条件委托已结束或不存在"))?;
    if let Some(oid) = r.get::<Option<&str>, _>(if r.get::<&str, _>("state") == "armed" {
        "maker_id"
    } else {
        "child_id"
    }) {
        trade::cancel_only(c, uid, oid).await?;
    }
    refund_extra(c, &r, reason, "cancel").await?;
    sqlx::query(
        "UPDATE spot_plans SET state='cancelled',reserve=0,reason=?,updated_ms=? WHERE id=?",
    )
    .bind(reason)
    .bind(now_ms())
    .bind(id)
    .execute(c)
    .await?;
    Ok(json!({"id":id,"owner":uid,"state":"cancelled"}))
}
pub async fn order_cancelled(c: &mut SqliteConnection, uid: &str, oid: &str) -> Result<()> {
    if let Some(r) =
        sqlx::query("SELECT * FROM spot_plans WHERE maker_id=? AND uid=? AND state='armed'")
            .bind(oid)
            .bind(uid)
            .fetch_optional(&mut *c)
            .await?
    {
        let reason = "挂单已撤销，同组条件结束";
        refund_extra(c, &r, reason, "cancel").await?;
        sqlx::query(
            "UPDATE spot_plans SET state='cancelled',reserve=0,reason=?,updated_ms=? WHERE id=?",
        )
        .bind(reason)
        .bind(now_ms())
        .bind(r.get::<&str, _>("id"))
        .execute(c)
        .await?;
    }
    Ok(())
}
pub async fn ensure_independent(c: &mut SqliteConnection, oid: &str) -> Result<()> {
    let (linked, waiting): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM spot_plans WHERE maker_id=?1 AND state='armed'
        UNION ALL SELECT 1 FROM spot_plans WHERE child_id=?1 AND state='working'),
        EXISTS(SELECT 1 FROM spot_order_lists WHERE working_id=?1 AND state='waiting')",
    )
    .bind(oid)
    .fetch_one(c)
    .await?;
    ensure(
        !linked,
        "请在条件委托记录中修改整组条件，已触发的子单可撤销余量",
    )?;
    ensure(!waiting, "组合主单须撤销后重新设置")
}
pub async fn clear(c: &mut SqliteConnection, uid: &str, wallet: Option<&str>) -> Result<()> {
    let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM spot_plans WHERE uid=? AND (? IS NULL OR wallet=?) AND state IN ('armed','queued','working')")
        .bind(uid).bind(wallet).bind(wallet).fetch_all(&mut *c).await?;
    for id in ids {
        cancel(c, uid, &id, "账户风控撤销条件委托").await?;
    }
    Ok(())
}

// Observe every committed match in order. A partially filled resting OCO leg wins
// before another price condition can claim the same collateral in this transaction.
pub async fn observe_fill(
    c: &mut SqliteConnection,
    symbol: &str,
    maker: &str,
    inflight: &str,
    event: &PriceEvent,
) -> Result<bool> {
    let seq = event
        .seq
        .ok_or_else(|| Error(StatusCode::INTERNAL_SERVER_ERROR, "缺少现货成交序号".into()))?;
    if let Some(r) = sqlx::query(
        "SELECT p.*,o.state AS order_state FROM spot_plans p JOIN orders o ON o.id=p.maker_id
         WHERE p.maker_id=? AND p.state='armed'",
    )
    .bind(maker)
    .fetch_optional(&mut *c)
    .await?
    {
        refund_extra(c, &r, "止盈挂单首次成交，释放备用冻结", "condition_surplus").await?;
        let state = if r.get::<&str, _>("order_state") == "open" {
            "working"
        } else {
            "filled"
        };
        sqlx::query(
            "UPDATE spot_plans SET state=?,reserve=0,winner='takeProfit',child_id=maker_id,
             observed_price=?,observed_seq=?,observed_ms=?,updated_ms=? WHERE id=?",
        )
        .bind(state)
        .bind(event.price)
        .bind(seq)
        .bind(event.at)
        .bind(event.at)
        .bind(r.get::<&str, _>("id"))
        .execute(&mut *c)
        .await?;
    }
    let due = sqlx::query(
        "WITH candidates(id,leg) AS (
           SELECT id,CASE side WHEN 'sell' THEN 'takeProfit' ELSE 'stopLoss' END FROM spot_plans WHERE symbol=?1 AND state='armed' AND high_trigger<=?2
           UNION ALL SELECT id,CASE side WHEN 'sell' THEN 'stopLoss' ELSE 'takeProfit' END FROM spot_plans WHERE symbol=?1 AND state='armed' AND low_trigger>=?2
           UNION ALL SELECT plan,leg FROM spot_trail_hits WHERE fill=?3
         ), winners AS (SELECT id,CASE MAX(leg='stopLoss') WHEN 1 THEN 'stopLoss' ELSE 'takeProfit' END leg FROM candidates GROUP BY id)
         SELECT p.id,p.uid,p.wallet,p.side,p.maker_id,w.leg,g.terms peg_terms FROM winners w JOIN spot_plans p ON p.id=w.id
         LEFT JOIN spot_condition_peg_legs g ON g.plan=p.id AND g.leg=w.leg WHERE p.state='armed' ORDER BY p.seq",
    )
    .bind(symbol).bind(event.price).bind(seq)
    .fetch_all(&mut *c)
    .await?;
    let triggered = !due.is_empty();
    let mut pending = Vec::with_capacity(due.len());
    for r in due {
        let side: &str = r.get("side");
        let id: &str = r.get("id");
        let uid: &str = r.get("uid");
        let mut returned = 0;
        if let Some(oid) = r.get::<Option<&str>, _>("maker_id") {
            let (released, loan) = trade::retire_oco_maker(c, uid, oid).await?;
            returned = released;
            credit::move_to_standby(c, id, loan).await?;
            change(
                c,
                uid,
                r.get("wallet"),
                collateral(side, symbol),
                (-returned, returned),
                id,
                "OCO 转入触发侧冻结",
            )
            .await?;
        }
        pending.push((r, returned));
    }
    let mut book = pegs::TriggerBook::new(symbol, inflight, seq);
    for (r, returned) in pending {
        let side = r.get::<&str, _>("side");
        let id = r.get::<&str, _>("id");
        let key = r.get::<&str, _>("leg");
        book.capture(c, id, key, side, r.get("peg_terms")).await?;
        sqlx::query("UPDATE spot_plans SET state='queued',reserve=reserve+?,winner=?,observed_price=?,observed_seq=?,observed_ms=?,updated_ms=? WHERE id=?")
            .bind(returned).bind(key).bind(event.price).bind(seq).bind(event.at).bind(event.at).bind(id).execute(&mut *c).await?;
    }
    Ok(triggered)
}

pub async fn drain(_app: &App, c: &mut SqliteConnection, symbol: &str) -> Result<()> {
    while let Some(r) = sqlx::query(
        "SELECT p.*,g.effect credit_effect,g.repay_cancel credit_cancel,g.borrow_cap credit_cap,s.snapshot peg_snapshot,s.reason peg_failure FROM spot_plans p LEFT JOIN spot_margin_plans g ON g.plan=p.id LEFT JOIN spot_condition_peg_samples s ON s.plan=p.id AND s.leg=p.winner WHERE p.symbol=? AND p.state='queued' ORDER BY p.observed_seq,p.seq LIMIT 1",
    )
    .bind(symbol)
    .fetch_optional(&mut *c)
    .await?
    {
        let id: &str = r.get("id");
        let (kind, price, tif) = if r.get::<&str,_>("winner") == "takeProfit" {
            ("take_kind", "take_price", "take_tif")
        } else {
            ("stop_kind", "stop_price", "stop_tif")
        };
        let leg = Leg { kind:r.get(kind), price:r.get(price), trigger:None, tif:r.get(tif),peg:None,trailing:None };
        let owner = sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
            .bind(r.get::<&str,_>("uid")).fetch_one(&mut *c).await?;
        let protection=r.get::<Option<&str>,_>("stp_mode");
        let qty=r.get::<i64,_>("quantity")-r.get::<i64,_>("stp_prevented");
        let side=r.get::<&str,_>("side");
        let coin=collateral(side,symbol);
        let uid=r.get::<&str,_>("uid");
        let mut body=leg.body(symbol,r.get("wallet"),side,qty,protection);
        let terms=credit::Terms::from_row(&r);
        release_extra(c, &r, "条件触发，转入执行委托").await?;
        let mut trial = c.begin().await?;
        let result=async {
            let quote=pegs::captured(&r)?;
            let actual=quote.as_ref().map_or(leg.price,|q|q.price);
            if let Some(q)=&quote{
                let mark=if r.get::<&str,_>("wallet")!="spot"{Some(trade::references::fresh_spot(&mut trial,symbol).await?.0)}else{None};
                q.validate_price(symbol,qty,mark)?;
                body["price"]=json!(fmt(actual));
            }
            let placement=if let Some(t)=&terms {
                t.apply(&mut body);
                let needed=if side=="buy"{notional(qty,actual)?}else{qty};
                credit::release(&mut trial,credit::Released{plan:id,owner:uid,coin,kept:needed,book:0,source:"condition_surplus",adjustment:None}).await?;
                let borrowed=credit::take_for_child(&mut trial,id).await?;
                trade::Placement::Condition{plan:id,borrowed}
            }else if protection.is_some(){trade::Placement::New}else{trade::Placement::ExternalOnly};
            let fees=trade::commissions::Binding::Spot(id).read(&mut trial).await?;
            let (out,prints)=trade::match_with_fees(&mut trial,&auth::user_from_row(&owner),&body,placement,Some(fees)).await?;
            if let Some(q)=quote{q.save(&mut trial,text(&out,"id",64)?,None).await?;}
            Ok::<_,Error>((out,prints))
        }.await;
        let (state, order, reason) = match result {
            Ok((out, _)) => {
                trial.commit().await?;
                let (state, reason) = match out["state"].as_str() {
                    Some("open") => ("working", ""),
                    Some("filled") => ("filled", ""),
                    Some("expired_in_match") => ("expired", "子单因自成交保护到期"),
                    Some("expired") => ("expired", "即时限价委托到期，释放余量"),
                    Some("cancelled") => ("cancelled", "保护市价部分成交，撤回余量"),
                    _ => return Err(Error(StatusCode::INTERNAL_SERVER_ERROR, "未知子单状态".into())),
                };
                let oid = out["id"].as_str().ok_or_else(|| Error(StatusCode::INTERNAL_SERVER_ERROR, "子单编号缺失".into()))?;
                (state, Some(oid.to_owned()), reason.to_owned())
            }
            Err(e) if matches!(e.0, StatusCode::UNPROCESSABLE_ENTITY | StatusCode::FORBIDDEN | StatusCode::SERVICE_UNAVAILABLE) => {
                trial.rollback().await?;
                if terms.is_some(){
                    credit::release(c,credit::Released{plan:id,owner:uid,coin,kept:0,book:0,source:"expiry",adjustment:None}).await?;
                }
                ("expired", None, e.1)
            }
            Err(e) => return Err(e),
        };
        sqlx::query("UPDATE spot_plans SET state=?,child_id=?,reserve=0,reason=?,updated_ms=? WHERE id=?")
            .bind(state).bind(order).bind(reason).bind(now_ms()).bind(id)
            .execute(&mut *c).await?;
    }
    Ok(())
}

fn leg_json(r: &SqliteRow, take: bool) -> Option<Value> {
    let (kind, trigger, price, tif) = if take {
        ("take_kind", "take_trigger", "take_price", "take_tif")
    } else {
        ("stop_kind", "stop_trigger", "stop_price", "stop_tif")
    };
    let mut leg = json!({"execution":r.get::<Option<&str>,_>(kind)?,"trigger":r.get::<Option<i64>,_>(trigger).map(fmt),"price":fmt(r.get(price)),"timeInForce":r.get::<&str,_>(tif)});
    pegs::enrich_leg(r, take, &mut leg);
    trailing::enrich_leg(r, if take { "takeProfit" } else { "stopLoss" }, &mut leg);
    Some(leg)
}
fn record(r: &SqliteRow) -> Value {
    let qty: i64 = r.get("quantity");
    let child=r.get::<Option<&str>,_>("visible_id").map(|id|{
        let left=r.get::<i64,_>("remaining");
        json!({"id":id,"state":r.get::<&str,_>("order_state"),"price":fmt(r.get("order_price")),"filled":fmt(r.get::<i64,_>("order_quantity")-left-r.get::<i64,_>("order_prevented")),"preventedQuantity":fmt(r.get("order_prevented")),"remaining":fmt(left),"timeInForce":r.get::<&str,_>("time_in_force")})
    });
    let mut item = json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"wallet":r.get::<&str,_>("wallet"),
        "sizeRevision":r.get::<i64,_>("size_revision").to_string(),"reductionTerms":reductions::terms(r),
        "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"quantity":fmt(qty),"preventedQuantity":fmt(r.get("stp_prevented")),"selfTradePreventionMode":r.get::<Option<&str>,_>("stp_mode"),
        "asset":collateral(r.get("side"),r.get("symbol")),"reserved":fmt(r.get::<i64,_>("reserve")+r.get::<Option<i64>,_>("order_reserve").unwrap_or(0)),
        "state":r.get::<&str,_>("state"),"winner":r.get::<Option<&str>,_>("winner"),"reason":r.get::<&str,_>("reason"),
        "takeProfit":leg_json(r,true),"stopLoss":leg_json(r,false),"referencePrice":fmt(r.get("reference_price")),"referenceAt":r.get::<i64,_>("reference_ms"),"referenceSeq":r.get::<i64,_>("reference_seq").to_string(),
        "observedPrice":r.get::<Option<i64>,_>("observed_price").map(fmt),"observedSeq":r.get::<Option<i64>,_>("observed_seq").map(|i|i.to_string()),"observedAt":r.get::<Option<i64>,_>("observed_ms"),
        "createdAt":r.get::<i64,_>("created_ms"),"updatedAt":r.get::<i64,_>("updated_ms"),"makerId":r.get::<Option<&str>,_>("maker_id"),"replaces":r.get::<Option<&str>,_>("replaces"),"order":child});
    if let Some(trail) = trailing::history(r) {
        item["trailing"] = trail;
    }
    if let Some(when) = r.try_get::<Option<i64>, _>("peg_at").ok().flatten() {
        item["executionPricing"] = json!({"leg":r.get::<Option<&str>,_>("winner").unwrap_or("takeProfit"),"atMs":when,
            "fill":r.get::<i64,_>("peg_fill").to_string(),"reason":r.get::<&str,_>("peg_failure"),
            "quote":r.get::<Option<&str>,_>("peg_snapshot").and_then(|raw|serde_json::from_str::<Value>(raw).ok())});
    }
    if let Some(terms) = credit::summary(r) {
        item["marginCredit"] = terms;
    }
    item
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    list: Option<String>,
    symbol: Option<String>,
    scope: Option<String>,
    wallet: Option<String>,
    state: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    id: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    ensure(["mine", "platform"].contains(&scope), "条件委托范围无效")?;
    if scope == "platform" {
        u.admin()?
    }
    let mut sql = QueryBuilder::<Sqlite>::new(record_query(true));
    sql.push(" WHERE 1=1");
    if scope == "mine" {
        sql.push(" AND p.uid=").push_bind(&u.id);
    }
    if let Some(s) = q.symbol.as_deref() {
        ensure(BASES.contains(&s), "交易对无效")?;
        sql.push(" AND p.symbol=").push_bind(s);
    }
    match q.wallet.as_deref().unwrap_or("all") {
        "spot" => {
            sql.push(" AND p.wallet='spot'");
        }
        "margin" => {
            sql.push(" AND p.wallet=('margin:'||p.symbol)");
        }
        "all" => {}
        w if crate::margin::Market::wallet(w).is_some() => {
            sql.push(" AND p.wallet=").push_bind(w);
        }
        _ => return Err(bad("账户范围无效")),
    }
    match q.state.as_deref().unwrap_or("all") {
        "active" => {
            sql.push(" AND p.state IN ('armed','working')");
        }
        "closed" => {
            sql.push(" AND p.state IN ('filled','cancelled','expired')");
        }
        "all" => {}
        _ => return Err(bad("状态范围无效")),
    }
    if let Some(list) = q.list.as_deref() {
        ensure(uuid::Uuid::parse_str(list).is_ok(), "组合编号无效")?;
        sql.push(" AND p.id IN(SELECT plan FROM spot_list_versions WHERE working_id=")
            .push_bind(list)
            .push(")");
    }
    if let Some(id) = q.id.as_deref() {
        ensure(!id.is_empty() && id.len() <= 64, "条件委托编号无效")?;
        sql.push(" AND p.id=").push_bind(id);
    }
    if let Some(before) = q.before {
        ensure(before > 0, "无效记录游标")?;
        sql.push(" AND p.seq<").push_bind(before);
    }
    let limit = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&limit), "每页支持 1 至 100 条")?;
    sql.push(" ORDER BY p.seq DESC LIMIT ")
        .push_bind((limit + 1) as i64);
    let mut rows = sql.build().fetch_all(&mut *tx).await?;
    let next = if rows.len() > limit {
        rows.pop();
        rows.last().map(|r| r.get::<i64, _>("seq").to_string())
    } else {
        None
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"items":rows.iter().map(record).collect::<Vec<_>>(),"next":next}),
    ))
}
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    choice(
        &v,
        "kind",
        &[
            "spot_condition",
            "spot_peg_condition",
            "spot_trailing_condition",
            "cancel_spot_condition",
            "cancel_spot_list",
            "reduce_spot_condition",
            "reduce_spot_list",
        ],
    )?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let item =
        crate::api::committed(&mut tx, &u.id, nonce, &digest(v.to_string().as_bytes())).await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":item})))
}
