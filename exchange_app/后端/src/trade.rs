use crate::{
    core::*,
    margin_orders,
    order_policy::{Policy, sufficient_depth},
    perp_insurance::{Forced, Sample},
    position_exits::{self, PriceEvent},
    position_margin::{self, Rule},
};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};

pub mod adl;
pub mod balance_size;
pub mod calculator;
pub mod clearing;
pub(crate) mod close_depth;
pub mod commissions;
pub mod deadlines;
pub mod dual;
pub mod iceberg;
pub mod prevention;
pub mod price_match;
pub mod quote_market;
pub mod references;
pub mod sandbox_perp;
pub mod spot_peg;
use prevention::Mode;

pub fn fresh_mark(observed_ms: i64) -> bool {
    (0..=90_000).contains(&now_ms().saturating_sub(observed_ms))
}
pub(crate) fn order_price_band(mark: i64) -> (i64, i64) {
    (mark - mark / 10, mark + mark / 10)
}
pub async fn stored_mark(c: &mut SqliteConnection, symbol: &str) -> Result<Option<(i64, i64)>> {
    Ok(references::perp(c, symbol).await?.map(|(p, t, _)| (p, t)))
}
pub async fn fresh_stored_mark(c: &mut SqliteConnection, symbol: &str) -> Result<(i64, i64)> {
    stored_mark(c, symbol)
        .await?
        .filter(|(p, t)| *p > 0 && fresh_mark(*t))
        .ok_or_else(|| unavailable("标记行情未更新，暂缓涉及价格风险的操作"))
}
pub async fn closeable(
    c: &mut SqliteConnection,
    contract: &str,
    uid: &str,
    size: i64,
) -> Result<i64> {
    closeable_except(c, contract, uid, size, "").await
}
async fn closeable_except(
    c: &mut SqliteConnection,
    contract: &str,
    uid: &str,
    size: i64,
    exclude: &str,
) -> Result<i64> {
    let pending:i64=sqlx::query_scalar("SELECT COALESCE(SUM(remaining),0) FROM deadline_orders WHERE contract_id=? AND uid=? AND state='open' AND intent='close' AND id<>? AND (good_till_ms IS NULL OR good_till_ms>?)")
        .bind(contract).bind(uid).bind(exclude).bind(now_ms()).fetch_one(c).await?;
    Ok((size - pending).max(0))
}
fn publish_mark(app: &App, symbol: &str) {
    app.streams.wake("mark", symbol);
    app.streams.wake("index", symbol);
}
pub struct Order {
    quote: Option<quote_market::Budget>,
    pub id: String,
    pub user: String,
    venue: String,
    symbol: String,
    wallet: String,
    side: String,
    price: i64,
    leverage: i64,
    left: i64,
    total: i64,
    peak: i64,
    reserve: i64,
    effect: String,
    repay_cancel: bool,
    borrowed: i64,
    prevented: i64,
    intent: String,
    contract: String,
}
impl Order {
    fn read(r: SqliteRow) -> Self {
        Self {
            quote: None,
            id: r.get("id"),
            user: r.get("uid"),
            venue: r.get("venue"),
            symbol: r.get("symbol"),
            wallet: r.get("wallet"),
            side: r.get("side"),
            price: r.get("price"),
            leverage: r.get("lev"),
            left: r.get("remaining"),
            total: r.get("quantity"),
            peak: r.get("iceberg_qty"),
            reserve: r.get("reserve"),
            effect: r.get("margin_effect"),
            repay_cancel: r.get("repay_on_cancel"),
            borrowed: r.get("borrow_reserve"),
            prevented: r.get("stp_prevented"),
            intent: r.get("intent"),
            contract: r.get("contract_id"),
        }
    }
    fn asset(&self) -> &str {
        if self.venue == "perp" || self.side == "buy" {
            "USDT"
        } else {
            &self.symbol
        }
    }
    async fn settle_margin(
        &mut self,
        c: &mut SqliteConnection,
        released: i64,
        spent: i64,
        received: i64,
    ) -> Result<[Option<String>; 2]> {
        if self.effect == margin_orders::NONE {
            return Ok([None, None]);
        }
        let mut improvement = None;
        if self.borrowed > 0 {
            let (locked, refund) =
                margin_orders::unspent(self.reserve, self.borrowed, released, spent);
            improvement = margin_orders::release(
                c,
                &self.user,
                &self.symbol,
                self.asset(),
                &self.id,
                refund,
                "price_improvement",
                self.repay_cancel,
            )
            .await?;
            self.borrowed = locked;
        }
        let incoming = if self.side == "buy" {
            self.symbol.as_str()
        } else {
            "USDT"
        };
        let paid = margin_orders::proceeds(
            c,
            &self.user,
            &self.symbol,
            incoming,
            &self.id,
            received,
            &self.effect,
        )
        .await?;
        Ok([improvement, paid])
    }
    async fn save(&self, c: &mut SqliteConnection) -> Result<()> {
        sqlx::query("UPDATE orders SET remaining=?,reserve=?,borrow_reserve=?,state=? WHERE id=?")
            .bind(self.left)
            .bind(self.reserve)
            .bind(self.borrowed)
            .bind(if self.left == 0 { "filled" } else { "open" })
            .bind(&self.id)
            .execute(c)
            .await?;
        Ok(())
    }
}
pub async fn cancel(c: &mut SqliteConnection, uid: &str, oid: &str) -> Result<()> {
    cancel_only(c, uid, oid).await?;
    crate::spot_conditions::order_cancelled(c, uid, oid).await
}
pub(super) async fn cancel_only(c: &mut SqliteConnection, uid: &str, oid: &str) -> Result<()> {
    let row = sqlx::query("SELECT * FROM deadline_orders WHERE id=? AND uid=? AND state='open'")
        .bind(oid)
        .bind(uid)
        .fetch_one(&mut *c)
        .await?;
    let at = now_ms();
    let due = row
        .get::<Option<i64>, _>("good_till_ms")
        .is_some_and(|end| end <= at);
    let o = Order::read(row);
    if due {
        return deadlines::expire(c, &o, at).await;
    }
    release_remainder(c, &o, "cancelled", "撤回剩余委托")
        .await
        .map(|_| ())
}

// A switch between OCO legs keeps the collateral and its outstanding loan in the same group.
pub(crate) async fn retire_oco_maker(
    c: &mut SqliteConnection,
    uid: &str,
    oid: &str,
) -> Result<(i64, i64)> {
    let mut order = Order::read(
        sqlx::query("SELECT * FROM orders WHERE id=? AND uid=? AND venue='spot' AND state='open'")
            .bind(oid)
            .bind(uid)
            .fetch_one(&mut *c)
            .await?,
    );
    order.repay_cancel = false;
    release_remainder(c, &order, "cancelled", "撤回剩余委托").await?;
    Ok((order.reserve, order.borrowed))
}

async fn release_remainder(
    c: &mut SqliteConnection,
    o: &Order,
    state: &str,
    reason: &str,
) -> Result<Option<i64>> {
    Ok(release_funds(c, o, state, reason, false).await?.0)
}
async fn release_funds(
    c: &mut SqliteConnection,
    o: &Order,
    state: &str,
    reason: &str,
    timed_spot: bool,
) -> Result<(Option<i64>, Option<String>)> {
    let movement = change_recorded(
        c,
        &o.user,
        &o.wallet,
        o.asset(),
        (o.reserve, -o.reserve),
        &o.id,
        reason,
    )
    .await?;
    let repayment = margin_orders::release(
        c,
        &o.user,
        &o.symbol,
        o.asset(),
        &o.id,
        o.borrowed,
        if timed_spot {
            "gtd"
        } else if state == "expired" {
            "expiry"
        } else {
            "cancel"
        },
        o.repay_cancel,
    )
    .await?;
    sqlx::query("UPDATE orders SET state=?,reserve=0,borrow_reserve=0 WHERE id=?")
        .bind(state)
        .bind(&o.id)
        .execute(c)
        .await?;
    Ok((movement, repayment))
}
pub(crate) async fn disconnect_cancel(
    c: &mut SqliteConnection,
    row: SqliteRow,
) -> Result<Option<i64>> {
    let o = Order::read(row);
    ensure(o.intent == "open" && o.left > 0, "断线保护委托状态异常")?;
    release_remainder(c, &o, "cancelled", "断线保护撤单解冻").await
}
pub async fn clear_user(c: &mut SqliteConnection, uid: &str, w: Option<&str>) -> Result<()> {
    if w.is_none() || w == Some("spot") {
        crate::grid::restrict(c, uid).await?;
    }
    crate::twap::stop(
        c,
        uid,
        w,
        false,
        if w.is_some() {
            "逐仓风险处置"
        } else {
            "账户已受限"
        },
    )
    .await?;
    crate::spot_conditions::clear(c, uid, w).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM orders WHERE uid=? AND state='open' AND (? IS NULL OR wallet=?)",
    )
    .bind(uid)
    .bind(w)
    .bind(w)
    .fetch_all(&mut *c)
    .await?;
    for oid in ids {
        cancel(c, uid, &oid).await?
    }
    Ok(())
}
#[derive(Clone)]
struct Leg {
    protection: Vec<position_exits::coverage::Part>,
    uid: String,
    margin: i64,
    rule: Rule,
}
struct Pair {
    closed: String,
    long_pnl_move: Option<i64>,
    short_pnl_move: Option<i64>,
    long: Leg,
    short: Leg,
}
pub fn pnl_atoms(quantity: i64, price_change: i64) -> i128 {
    i128::from(quantity) * i128::from(price_change) / i128::from(SCALE)
}
pub fn settlement_pnl(pnl: i128, long_margin: i64, short_margin: i64) -> i64 {
    pnl.clamp(-i128::from(long_margin), i128::from(short_margin)) as i64
}
pub fn collateralized_pnl(
    quantity: i64,
    price_change: i64,
    long_margin: i64,
    short_margin: i64,
) -> i64 {
    settlement_pnl(pnl_atoms(quantity, price_change), long_margin, short_margin)
}
pub(super) fn closing_amounts(
    r: &sqlx::sqlite::SqliteRow,
    quantity: i64,
    price: i64,
) -> Result<(i64, i64, i64)> {
    crate::position_risk::Terms::read(r).close_amounts(quantity, price)
}
async fn cut(
    c: &mut SqliteConnection,
    cid: &str,
    q: i64,
    p: i64,
    reference: &str,
    forced: Option<Forced<'_>>,
    passive_long: Option<bool>,
) -> Result<Pair> {
    let r = position_margin::open_lot(c, cid).await?;
    let size: i64 = r.get("quantity");
    let (lm, sm, pnl) = closing_amounts(&r, q, p)?;
    let [long_rule, short_rule] = position_margin::rules(&r);
    let (long_part, long_rest) = long_rule.split(q, size)?;
    let (short_part, short_rest) = short_rule.split(q, size)?;
    let (long, short): (String, String) = (r.get("buyer"), r.get("seller"));
    let protection = if let Some(is_long) = passive_long {
        position_exits::coverage::capture(c, cid, if is_long { &long } else { &short }, size, q)
            .await?
    } else {
        Vec::new()
    };
    let (long_cover, short_cover) = if passive_long == Some(true) {
        (protection, Vec::new())
    } else {
        (Vec::new(), protection)
    };
    let long_pnl_move = change_recorded(
        c,
        &long,
        "futures",
        "USDT",
        (0, pnl),
        reference,
        "逐仓合约盈亏结算",
    )
    .await?;
    let short_pnl_move = change_recorded(
        c,
        &short,
        "futures",
        "USDT",
        (0, -pnl),
        reference,
        "逐仓合约盈亏结算",
    )
    .await?;
    let closed = if size == q { cid.to_owned() } else { id() };
    let state = if forced.is_some() {
        "liquidated"
    } else {
        "settled"
    };
    if size == q {
        sqlx::query("UPDATE contracts SET state=?,exit=?,pnl=?,closed=? WHERE id=?")
            .bind(state)
            .bind(p)
            .bind(pnl)
            .bind(now())
            .bind(cid)
            .execute(&mut *c)
            .await?;
    } else {
        if long_rule.leverage.is_none() || short_rule.leverage.is_none() {
            position_margin::store_rules(c, cid, [long_rest, short_rest]).await?;
        }
        sqlx::query("UPDATE contracts SET quantity=quantity-?,long_margin=long_margin-?,short_margin=short_margin-? WHERE id=?").bind(q).bind(lm).bind(sm).bind(cid).execute(&mut *c).await?;
        sqlx::query("INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,exit,pnl,created,closed) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(&closed).bind(r.get::<String,_>("symbol")).bind(&long).bind(&short).bind(q).bind(r.get::<i64,_>("entry")).bind(lm).bind(sm).bind(state).bind(p).bind(pnl).bind(r.get::<i64,_>("created")).bind(now()).execute(&mut *c).await?;
    }
    if let Some(reason) = forced {
        crate::perp_insurance::settle(c, &r, &closed, reason, q, p, pnl, reference).await?;
    }
    Ok(Pair {
        closed,
        long_pnl_move,
        short_pnl_move,
        long: Leg {
            protection: long_cover,
            uid: long,
            margin: lm
                .checked_add(pnl)
                .ok_or_else(|| bad("平仓结算金额超过账本上限"))?,
            rule: long_part,
        },
        short: Leg {
            protection: short_cover,
            uid: short,
            margin: sm
                .checked_sub(pnl)
                .ok_or_else(|| bad("平仓结算金额超过账本上限"))?,
            rule: short_part,
        },
    })
}
async fn unlock(c: &mut SqliteConnection, leg: &Leg, r: &str) -> Result<Option<i64>> {
    change_recorded(
        c,
        &leg.uid,
        "futures",
        "USDT",
        (leg.margin, -leg.margin),
        r,
        "平仓返还保证金",
    )
    .await
}
async fn reconcile_carried_orders(
    c: &mut SqliteConnection,
    contract: &str,
    owner: &str,
) -> Result<()> {
    // Only the carried leg lost quantity without filling its own reduce orders. Earlier
    // reservations keep priority on the original lot. A carried lot has its own identity.
    sqlx::query(
        "WITH reserved AS (
          SELECT id, SUM(remaining) OVER (ORDER BY COALESCE(queue_anchor,seq),amend_seq ROWS UNBOUNDED PRECEDING) allocated
          FROM deadline_orders WHERE contract_id=? AND uid=? AND intent='close' AND state='open' AND (good_till_ms IS NULL OR good_till_ms>?))
        UPDATE orders SET state='cancelled' WHERE id IN (
          SELECT id FROM reserved WHERE allocated>(
            SELECT CASE WHEN state='open' THEN quantity ELSE 0 END FROM contracts WHERE id=?))",
    )
    .bind(contract)
    .bind(owner)
    .bind(now_ms())
    .bind(contract)
    .execute(c)
    .await?;
    Ok(())
}
async fn perp_fill(
    c: &mut SqliteConnection,
    b: &Order,
    s: &Order,
    q: i64,
    p: i64,
    (bm, sm): (i64, i64),
    reference: &str,
    forced: Option<Forced<'_>>,
) -> Result<([Option<crate::perp_close::Posting>; 2], Option<String>)> {
    use crate::perp_close::Posting;
    let mut postings = [None, None];
    if b.intent == "close" && s.intent == "close" && b.contract == s.contract {
        let pair = cut(
            c,
            &b.contract,
            q,
            p,
            reference,
            forced.filter(|f| f.origin == b.contract),
            None,
        )
        .await?;
        let long_return = unlock(c, &pair.long, reference).await?;
        let short_return = unlock(c, &pair.short, reference).await?;
        return Ok((
            [
                Some(Posting::new(
                    pair.closed.clone(),
                    pair.short_pnl_move,
                    short_return,
                )),
                Some(Posting::new(pair.closed, pair.long_pnl_move, long_return)),
            ],
            None,
        ));
    }
    let long = if b.intent == "close" {
        let x = cut(
            c,
            &b.contract,
            q,
            p,
            reference,
            forced.filter(|f| f.origin == b.contract),
            Some(true),
        )
        .await?;
        let returned = unlock(c, &x.short, reference).await?;
        postings[0] = Some(Posting::new(x.closed, x.short_pnl_move, returned));
        reconcile_carried_orders(c, &b.contract, &x.long.uid).await?;
        x.long
    } else {
        Leg {
            protection: Vec::new(),
            uid: b.user.clone(),
            margin: bm,
            rule: Rule::opening(b.leverage),
        }
    };
    let short = if s.intent == "close" {
        let x = cut(
            c,
            &s.contract,
            q,
            p,
            reference,
            forced.filter(|f| f.origin == s.contract),
            Some(false),
        )
        .await?;
        let returned = unlock(c, &x.long, reference).await?;
        postings[1] = Some(Posting::new(x.closed, x.long_pnl_move, returned));
        reconcile_carried_orders(c, &s.contract, &x.short.uid).await?;
        x.short
    } else {
        Leg {
            protection: Vec::new(),
            uid: s.user.clone(),
            margin: sm,
            rule: Rule::opening(s.leverage),
        }
    };
    let paired = carry_legs(
        c,
        &b.symbol,
        q,
        p,
        long,
        short,
        (b.intent == "close").then_some(b.contract.as_str()),
        (s.intent == "close").then_some(s.contract.as_str()),
        reference,
    )
    .await?;
    Ok((postings, paired))
}

async fn carry_legs(
    c: &mut SqliteConnection,
    symbol: &str,
    q: i64,
    p: i64,
    long: Leg,
    short: Leg,
    long_origin: Option<&str>,
    short_origin: Option<&str>,
    reference: &str,
) -> Result<Option<String>> {
    if long.uid == short.uid {
        unlock(c, &long, reference).await?;
        unlock(c, &short, reference).await?;
        Ok(None)
    } else {
        let contract = id();
        sqlx::query("INSERT INTO contracts(id,symbol,buyer,seller,quantity,entry,long_margin,short_margin,state,created) VALUES(?,?,?,?,?,?,?,?,'open',?)").bind(&contract).bind(symbol).bind(&long.uid).bind(&short.uid).bind(q).bind(p).bind(long.margin).bind(short.margin).bind(now()).execute(&mut *c).await?;
        position_margin::store_rules(c, &contract, [long.rule, short.rule]).await?;
        position_exits::coverage::carry(c, &long.protection, &contract, reference).await?;
        position_exits::coverage::carry(c, &short.protection, &contract, reference).await?;
        // A counterparty can close or transfer their half while the other holder's
        // previously confirmed close-all is queued. Follow only that carried half.
        if let Some(old) = long_origin {
            crate::position_close_all::carry(c, old, &contract, true, q).await?;
            position_exits::entry::carry(c, old, &contract, true, q).await?;
        }
        if let Some(old) = short_origin {
            crate::position_close_all::carry(c, old, &contract, false, q).await?;
            position_exits::entry::carry(c, old, &contract, false, q).await?;
        }
        Ok(Some(contract))
    }
}
async fn execution_margin(
    c: &mut SqliteConnection,
    order: &Order,
    quantity: i64,
    price: i64,
    reserved: i64,
    reference: &str,
) -> Result<i64> {
    if order.intent == "close" || order.price == price {
        return Ok(reserved);
    }
    let adjustment = notional(quantity, price - order.price)? / order.leverage;
    let required = reserved
        .checked_add(adjustment)
        .ok_or_else(|| bad("保证金超出范围"))?;
    ensure(required >= 0, "保证金超出范围")?;
    change(
        c,
        &order.user,
        "futures",
        "USDT",
        (-adjustment, adjustment),
        reference,
        "按成交价调整初始保证金",
    )
    .await?;
    Ok(required)
}
async fn fill(
    c: &mut SqliteConnection,
    taker: &mut Order,
    maker: &mut Order,
    q: i64,
    executed_ms: i64,
    risk: Option<Sample>,
) -> Result<(PriceEvent, Option<String>)> {
    let p = maker.price;
    let buying = taker.side == "buy";
    let (b, s) = if buying {
        (taker, maker)
    } else {
        (maker, taker)
    };
    let reference = id();
    let (buyer_fees, seller_fees) = commissions::participants(c, &b.id, &s.id).await?;
    let budget = notional(q, p)?;
    let (bm, bfee) = if b.quote.is_some() {
        ensure(b.reserve >= budget, "成交超过本笔已冻结的 USDT")?;
        (budget, 0)
    } else {
        buyer_fees.reserved_slice(b, q)?
    };
    let (sm, sfee) = seller_fees.reserved_slice(s, q)?;
    let (br, sr) = (bm + bfee, sm + sfee);
    let (buy_ref, sell_ref) = (format!("{reference}/buy"), format!("{reference}/sell"));
    let (buyer_charge, seller_charge);
    let mut closing = [None, None];
    let mut paired = None;
    let mut margin_receipts = [[None, None], [None, None]];
    if b.venue == "spot" {
        let value = budget;
        change(
            c,
            &b.user,
            &b.wallet,
            "USDT",
            (br - value, -br),
            &reference,
            "买入成交扣款",
        )
        .await?;
        change(
            c,
            &b.user,
            &b.wallet,
            &b.symbol,
            (q, 0),
            &reference,
            "买入成交交割",
        )
        .await?;
        change(
            c,
            &s.user,
            &s.wallet,
            &s.symbol,
            (0, -sr),
            &reference,
            "卖出成交交割",
        )
        .await?;
        change(
            c,
            &s.user,
            &s.wallet,
            "USDT",
            (value, 0),
            &reference,
            "卖出成交到账",
        )
        .await?;
        buyer_charge = buyer_fees
            .post(c, b, !buying, q, 0, &buy_ref, executed_ms)
            .await?;
        seller_charge = seller_fees
            .post(c, s, buying, value, 0, &sell_ref, executed_ms)
            .await?;
        margin_receipts[0] = b.settle_margin(c, br, value, q - buyer_charge.paid).await?;
        margin_receipts[1] = s
            .settle_margin(c, sr, q, value - seller_charge.paid)
            .await?;
    } else {
        let long_margin = execution_margin(c, b, q, p, bm, &reference).await?;
        let short_margin = execution_margin(c, s, q, p, sm, &reference).await?;
        let taker = if buying { &*b } else { &*s };
        let forced = risk.map(|sample| Forced {
            sample,
            origin: &taker.contract,
            order: Some(&taker.id),
        });
        (closing, paired) = perp_fill(
            c,
            b,
            s,
            q,
            p,
            (long_margin, short_margin),
            &reference,
            forced,
        )
        .await?;
        buyer_charge = buyer_fees
            .post(c, b, !buying, budget, bfee, &buy_ref, executed_ms)
            .await?;
        seller_charge = seller_fees
            .post(c, s, buying, budget, sfee, &sell_ref, executed_ms)
            .await?;
    }
    b.left -= q;
    s.left -= q;
    b.reserve -= br;
    s.reserve -= sr;
    b.save(c).await?;
    s.save(c).await?;
    if b.venue == "perp" {
        position_exits::spread::permit(c, &b.symbol, "contract", &b.id, p).await?;
    }
    let inserted=sqlx::query(
        "INSERT INTO fills(buy,sell,venue,symbol,price,quantity,created,taker_side,subsecond_ms) VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(&b.id)
    .bind(&s.id)
    .bind(&b.venue)
    .bind(&b.symbol)
    .bind(p)
    .bind(q)
    .bind(executed_ms / 1000)
    .bind(if buying { "buy" } else { "sell" })
    .bind(executed_ms % 1000)
    .execute(&mut *c)
    .await?;
    if b.peak > 0 || s.peak > 0 {
        let source = Some(inserted.last_insert_rowid());
        iceberg::refill(c, b, q, source, None, executed_ms).await?;
        iceberg::refill(c, s, q, source, None, executed_ms).await?;
    }
    for receipt in margin_receipts.into_iter().flatten().flatten() {
        sqlx::query("UPDATE spot_margin_events SET fill_seq=? WHERE event=(SELECT seq FROM margin_loan_events WHERE reference=?)")
            .bind(inserted.last_insert_rowid()).bind(&receipt).execute(&mut *c).await?;
        sqlx::query("UPDATE spot_margin_allocations SET fill_seq=? WHERE event=(SELECT seq FROM margin_loan_events WHERE reference=?)")
            .bind(inserted.last_insert_rowid()).bind(&receipt).execute(&mut *c).await?;
    }
    buyer_fees
        .record(c, b, inserted.last_insert_rowid(), &buy_ref, &buyer_charge)
        .await?;
    seller_fees
        .record(
            c,
            s,
            inserted.last_insert_rowid(),
            &sell_ref,
            &seller_charge,
        )
        .await?;
    for (posting, order) in closing.into_iter().zip([&*b, &*s]) {
        if let Some(row) = posting {
            row.record(c, inserted.last_insert_rowid(), order, &reference)
                .await?;
        }
    }
    if risk.is_some() {
        let linked=sqlx::query("UPDATE perp_liquidations SET fill_seq=? WHERE journal=? AND route='book' AND fill_seq IS NULL").bind(inserted.last_insert_rowid()).bind(&reference).execute(&mut *c).await?;
        ensure(linked.rows_affected() == 1, "强平成交缺少对应结算凭证")?;
    }
    let event = PriceEvent {
        price: p,
        at: executed_ms,
        seq: Some(inserted.last_insert_rowid()),
    };
    if b.venue == "perp" {
        position_exits::spread::observe(c, &b.symbol, event).await?;
        position_exits::entry::on_fill(c, &b.symbol, event).await?;
        crate::perp_conditions::observe(c, &b.symbol, event).await?;
    }
    Ok((event, paired))
}
pub(crate) const PERP_LEVERAGES: [i64; 5] = [1, 2, 3, 5, 10];
pub(crate) const PRICE_TICK: i64 = 1_000_000;
pub(crate) const OPEN_MINIMUM: i64 = 5 * SCALE;

pub(crate) fn quantity_step(venue: &str, symbol: &str) -> i64 {
    match (venue, symbol) {
        ("spot", "BTC") => 1_000,
        ("spot", "BNB" | "SOL") => 100_000,
        _ => 10_000,
    }
}
pub(crate) fn order_steps(venue: &str, symbol: &str, price: i64, qty: i64) -> Result<()> {
    let step = quantity_step(venue, symbol);
    ensure(price % PRICE_TICK == 0, "价格最小变动为 0.01 USDT")?;
    if qty % step != 0 {
        return Err(bad(&format!("{} 数量须为 {} 的整数倍", symbol, fmt(step))));
    }
    Ok(())
}
pub struct Requeue<'a> {
    pub id: &'a str,
    pub filled_before: i64,
    pub prevented_before: i64,
    pub reserve: i64,
    pub revision: i64,
}
#[derive(Clone, Copy)]
pub enum Placement<'a> {
    New,
    ConditionalOpen,
    // Only available to the atomic cancel/replace path of an existing spot GTD.
    SpotReplacement { deadline: i64 },
    Condition { plan: &'a str, borrowed: i64 },
    Liquidation,
    ExternalOnly,
    IsolatedExit { low: i64, high: i64 },
    Reverse,
    GroupClose,
    Requeue(&'a Requeue<'a>),
}
impl Placement<'_> {
    fn previous(&self) -> Option<&Requeue<'_>> {
        if let Self::Requeue(order) = self {
            Some(order)
        } else {
            None
        }
    }
}
pub async fn submit(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    placement: Placement<'_>,
) -> Result<Value> {
    submit_with_fees(app, c, u, v, placement, None).await
}
pub(crate) async fn submit_with_fees(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    placement: Placement<'_>,
    fees: Option<commissions::Rates>,
) -> Result<Value> {
    let (mut out, prints) = match_with_fees(c, u, v, placement, fees).await?;
    // Condition children can encounter the just-submitted order as a maker in this transaction.
    let before_children: Option<i64> = if out["state"] == "open" && !prints.is_empty() {
        Some(
            sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM prevented_matches")
                .fetch_one(&mut *c)
                .await?,
        )
    } else {
        None
    };
    let triggered = if prints.is_empty() {
        false
    } else if v["venue"] == "spot" {
        crate::spot_conditions::drain(app, c, base(v)?).await?;
        true
    } else {
        position_exits::process_prices(c, base(v)?, prints).await?
    };
    if let Some(start) = before_children.filter(|_| triggered) {
        // A triggered close may have matched the resting remainder of the original order.
        let r = sqlx::query("SELECT quantity,remaining,state,stp_prevented FROM orders WHERE id=?")
            .bind(out["id"].as_str())
            .fetch_one(&mut *c)
            .await?;
        let left = r.get::<i64, _>("remaining");
        let additional: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM prevented_matches WHERE maker=? AND seq>?")
                .bind(out["id"].as_str())
                .bind(start)
                .fetch_one(&mut *c)
                .await?;
        out["preventedMatchCount"] =
            json!(out["preventedMatchCount"].as_i64().unwrap_or(0) + additional);
        out["state"] = json!(r.get::<&str, _>("state"));
        out["remaining"] = json!(fmt(left));
        let prevented: i64 = r.get("stp_prevented");
        out["preventedQuantity"] = json!(fmt(
            prevented - placement.previous().map_or(0, |p| p.prevented_before)
        ));
        out["filled"] = json!(fmt(r.get::<i64, _>("quantity")
            - prevented
            - left
            - placement.previous().map_or(0, |p| p.filled_before)));
    }
    if v.get("entryExit").is_some() {
        out["entryExit"] = position_exits::entry::reports::detail(c, text(&out, "id", 64)?)
            .await?
            .ok_or_else(|| bad("开仓保护回报缺失"))?;
    }
    if v.get("followUp").is_some() {
        let id = text(&out, "id", 64)?;
        out["followUp"] = crate::spot_conditions::lists::detail(c, id)
            .await?
            .ok_or_else(|| bad("组合委托回执缺失"))?;
    }
    Ok(out)
}
pub(crate) async fn match_with_fees(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    placement: Placement<'_>,
    pinned: Option<commissions::Rates>,
) -> Result<(Value, Vec<PriceEvent>)> {
    let liquidation = matches!(placement, Placement::Liquidation);
    let previous = placement.previous();
    if !liquidation {
        u.active()?
    }
    let venue = choice(v, "venue", &["spot", "perp"])?;
    if !liquidation && venue == "perp" && v["intent"] != "close" {
        crate::cooling::allow(c, &u.id, "futures").await?;
    }
    let symbol = base(v)?;
    let side = choice(v, "side", &["buy", "sell"])?;
    let requested_kind = choice(v, "type", &["limit", "limit_maker", "market"])?;
    let policy = Policy::read(venue, requested_kind, v)?;
    let deadline = deadlines::term(
        v,
        previous.is_some()
            || matches!(
                placement,
                Placement::ConditionalOpen | Placement::SpotReplacement { .. }
            ),
        now_ms(),
    )?;
    if venue == "spot" && deadline.is_some() {
        let allowed = match placement {
            Placement::New => v.get("followUp").is_none(),
            Placement::SpotReplacement { deadline: original } => Some(original) == deadline,
            _ => false,
        };
        ensure(
            allowed,
            "现货和逐仓 GTD 仅支持独立限价委托，不可附带组合条件",
        )?;
    }
    let protection = Mode::read(venue, v)?;
    let external_only = matches!(
        placement,
        Placement::Liquidation
            | Placement::ExternalOnly
            | Placement::IsolatedExit { .. }
            | Placement::Reverse
            | Placement::GroupClose
    );
    let active_mode = (!external_only && !matches!(policy, Policy::Full | Policy::Maker))
        .then(|| protection.name());
    let kind = if requested_kind == "market" {
        "market"
    } else {
        "limit"
    };
    let peg = spot_peg::resolve(
        c,
        v,
        venue,
        requested_kind,
        policy.name(),
        symbol,
        side,
        None,
    )
    .await?;
    let (price, pricing) = match &peg {
        Some(q) => (q.price, None),
        None => price_match::resolve(c, v, venue, requested_kind, symbol, side).await?,
    };
    let reduce = v["intent"] == "close";
    let w: String = if venue == "perp" {
        ensure(
            v["wallet"].is_null() || v["wallet"] == "futures",
            "合约委托须使用合约账户",
        )?;
        "futures".into()
    } else {
        let requested = if v["wallet"].is_null() {
            "spot"
        } else {
            text(v, "wallet", 32)?
        };
        crate::margin::Market::spot_wallet(symbol, requested)?.into()
    };
    if venue == "spot" {
        crate::native_deposits::asset_available(c, symbol).await?;
        ensure(!reduce, "现货不支持只减仓")?
    }
    let (effect, repay_cancel) = margin_orders::options(v, &w)?;
    let cap = margin_orders::borrow_cap(v, effect)?;
    let index = if venue == "perp" || w.starts_with("margin:") {
        Some(references::fresh_for_venue(c, venue, symbol).await?.0)
    } else {
        None
    };
    if let Some(m) = index
        && !liquidation
    {
        let (low, high) = order_price_band(m);
        ensure((low..=high).contains(&price), "委托价格超出标记价上下 10%")?;
    }
    if w.starts_with("margin:") && !liquidation {
        crate::margin::healthy(c, &u.id, symbol, index.unwrap(), 120).await?;
    }
    let quoted = match quote_market::target(
        v,
        venue,
        requested_kind,
        matches!(placement, Placement::New),
    )? {
        Some(target) => Some(
            quote_market::plan(c, &u.id, symbol, side, price, index, target, protection).await?,
        ),
        None => None,
    };
    let max_sell = quote_market::sell_cap(v, quoted.as_ref(), side, symbol)?;
    let qty = match &quoted {
        Some(plan) => {
            ensure(plan.quantity > 0, "保护价内的盘口不足一个可成交单位")?;
            plan.quantity
        }
        None => number(v, "quantity")?,
    };
    order_steps(venue, symbol, price, qty)?;
    let peak = iceberg::peak(v, policy, qty, price)?;
    if let Some(q) = &peg {
        q.validate_price(symbol, qty, index)?;
    }
    let already_filled = previous.map_or(0, |p| p.filled_before);
    let total = qty
        .checked_add(already_filled)
        .and_then(|q| q.checked_add(previous.map_or(0, |prior| prior.prevented_before)))
        .filter(|q| *q <= MAX_FIXED)
        .ok_or_else(|| bad("修改后总数量超出范围"))?;
    let cash = if let Some(plan) = &quoted {
        plan.target
    } else {
        notional(qty, price)?
    };
    ensure(
        reduce
            || liquidation
            || (if already_filled > 0 {
                notional(total, price)?
            } else {
                cash
            }) >= OPEN_MINIMUM,
        "最小委托金额为 5 USDT",
    )?;
    let lev = v["leverage"].as_i64().unwrap_or(1);
    ensure(PERP_LEVERAGES.contains(&lev), "不支持的杠杆倍数")?;
    let cid = if reduce { text(v, "contract", 64)? } else { "" };
    let fees = if liquidation {
        commissions::Rates::default()
    } else if let Some(approved) = pinned {
        approved
    } else {
        commissions::quoted(c, venue, symbol, v).await?
    };
    let reserve = balance_size::Reserve {
        venue,
        side,
        symbol,
        leverage: lev,
        price,
        fees,
    };
    let locked = if reduce {
        let r = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open' AND symbol=?")
            .bind(cid)
            .bind(symbol)
            .fetch_one(&mut *c)
            .await?;
        ensure(
            r.get::<String, _>(if side == "buy" { "seller" } else { "buyer" }) == u.id,
            "不可平此方向仓位",
        )?;
        ensure(
            !crate::position_risk::Terms::read(&r).triggered(index.unwrap()),
            "仓位已触及维持保证金线，等待风控结算",
        )?;
        ensure(
            qty <= closeable_except(
                c,
                cid,
                &u.id,
                r.get("quantity"),
                previous.map_or("", |p| p.id),
            )
            .await?,
            "超过可平数量",
        )?;
        0
    } else {
        reserve.amount(qty, cash)?
    };
    let oid = previous.map_or_else(id, |p| p.id.to_owned());
    let extra = locked - previous.map_or(0, |p| p.reserve);
    let outgoing = if venue == "perp" || side == "buy" {
        "USDT"
    } else {
        symbol
    };
    let sized = if v["kind"] == "balance_order" {
        ensure(
            matches!(placement, Placement::New),
            "资金比例只适用于本次新委托",
        )?;
        Some(
            balance_size::check(
                c,
                u,
                v,
                &w,
                outgoing,
                index,
                if reduce { qty } else { locked },
            )
            .await?,
        )
    } else {
        None
    };
    let borrowed = if let Placement::Condition { plan, borrowed } = placement {
        ensure(
            crate::margin::Market::wallet(&w).is_some() && (0..=locked).contains(&borrowed),
            "逐仓条件子单冻结不符",
        )?;
        crate::spot_conditions::credit::link(c, plan, &oid, borrowed).await?;
        borrowed
    } else if margin_orders::borrowing(effect) {
        margin_orders::reserve(c, &u.id, symbol, outgoing, extra, index.unwrap(), &oid, cap).await?
    } else {
        0
    };
    let hold_movement = change_recorded(
        c,
        &u.id,
        &w,
        if venue == "perp" || side == "buy" {
            "USDT"
        } else {
            symbol
        },
        (-extra, extra),
        &oid,
        if previous.is_some() {
            "改单调整冻结"
        } else {
            "委托冻结"
        },
    )
    .await?;
    if let Some(prior) = previous {
        let changed=sqlx::query("UPDATE orders SET price=?,quantity=?,remaining=?,reserve=?,queue_anchor=(SELECT MAX(seq) FROM orders),amend_seq=?,amend_count=amend_count+1,stp_mode=? WHERE id=? AND state='open'")
            .bind(price).bind(total).bind(qty).bind(locked).bind(prior.revision).bind(active_mode).bind(&oid).execute(&mut *c).await?.rows_affected();
        ensure(changed == 1, "委托已到期或结束，请刷新委托回报")?;
    } else {
        sqlx::query("INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,contract_id,state,created,time_in_force,margin_effect,repay_on_cancel,borrow_reserve,stp_mode,iceberg_qty) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'open',?,?,?,?,?,?,?)")
            .bind(&oid).bind(&u.id).bind(venue).bind(symbol).bind(&w).bind(side).bind(kind).bind(price).bind(qty).bind(qty)
            .bind(locked).bind(lev).bind(if reduce{"close"}else{"open"}).bind(cid).bind(now()).bind(policy.name()).bind(effect).bind(repay_cancel).bind(borrowed).bind(active_mode).bind(peak).execute(&mut *c).await?;
        if let Some(end) = deadline {
            sqlx::query("INSERT INTO order_deadlines(order_id,owner,good_till_ms) VALUES(?,?,?)")
                .bind(&oid)
                .bind(&u.id)
                .bind(end)
                .execute(&mut *c)
                .await?;
        }
    }
    commissions::bind_order(c, &oid, side, previous.is_some(), fees).await?;
    if v.get("entryExit").is_some() {
        ensure(
            venue == "perp" && !reduce && previous.is_none() && matches!(placement, Placement::New),
            "仅合约新开仓可附带止盈止损",
        )?;
        let reference = if kind == "limit" {
            price
        } else if v["entryExit"]["workingType"] == "contract" {
            position_exits::last_trade(c, symbol)
                .await?
                .ok_or_else(|| bad("暂无本站合约成交价"))?
                .0
        } else {
            index.ok_or_else(|| bad("暂无标记价"))?
        };
        position_exits::entry::attach(c, &oid, v, reference, qty, fees).await?;
    }
    if let Some(follow) = v.get("followUp") {
        ensure(
            venue == "spot" && !reduce && kind == "limit" && previous.is_none(),
            "成交后止盈止损仅适用于新建现货或逐仓限价主单",
        )?;
        crate::spot_conditions::lists::attach(c, &u.id, &oid, follow, fees).await?;
    }
    let mut taker = Order::read(
        sqlx::query("SELECT * FROM orders WHERE id=?")
            .bind(&oid)
            .fetch_one(&mut *c)
            .await?,
    );

    taker.quote = quoted
        .as_ref()
        .map(|plan| plan.budget(quantity_step(venue, symbol)));
    let mut book = OppositeBook::new(side, price, index);
    if let Placement::IsolatedExit { low, high } = placement {
        // Even a better-priced new maker must stay inside the signed review.
        ensure(
            venue == "spot"
                && kind == "market"
                && w.starts_with("margin:")
                && (low..=high).contains(&price),
            "逐仓结算价格与确认范围不符",
        )?;
        book.low = book.low.max(low);
        book.high = book.high.min(high);
    }
    let prevented_before = taker.prevented;
    let matches = if policy == Policy::Full {
        if sufficient_depth(c, venue, symbol, book.side, book.low, book.high, qty).await? {
            // An aggregated level may include our own order or a maker that just became
            // ineligible. Post tentative executions and every ledger/market projection
            // inside one savepoint before deciding whether the entire order can settle.
            let mut trial = c.begin().await?;
            let matches = match_available(
                &mut trial,
                &mut taker,
                &book,
                index,
                Collision::ExternalOnly,
                deadline,
            )
            .await?;
            if taker.left == 0 {
                trial.commit().await?;
                matches
            } else {
                trial.rollback().await?;
                taker.left = qty;
                taker.reserve = locked;
                taker.borrowed = borrowed;
                Matches::Book(Execution::default())
            }
        } else {
            Matches::Book(Execution::default())
        }
    } else {
        let collision = if policy == Policy::Maker {
            Collision::PostOnly
        } else if matches!(placement, Placement::Reverse) {
            Collision::Reverse
        } else if matches!(placement, Placement::GroupClose) {
            Collision::GroupClose
        } else if external_only {
            Collision::ExternalOnly
        } else {
            Collision::Prevent(protection)
        };
        match_available(c, &mut taker, &book, index, collision, deadline).await?
    };
    let prevented = taker.prevented - prevented_before;
    let mut executed = qty - taker.left - prevented;
    let mut quote_receipt = None;
    let (mut execution, terminal) = match matches {
        Matches::WouldTake if previous.is_some() => {
            release_remainder(c, &taker, "cancelled", "只挂单合约改单将立即成交，撤回余量").await?;
            (Execution::default(), "cancelled")
        }
        Matches::WouldTake => return Err(bad("只挂单会立即成交，请调整限价")),
        Matches::Book(result) => {
            let state = if let Some(plan) = &quoted {
                ensure(
                    executed > 0 || result.preventions > 0,
                    "保护价内没有可成交的对手单",
                )?;
                let (state, outcome) = quote_market::finish(plan, &taker, result.taker_expired);
                let returned =
                    release_remainder(c, &taker, state, "退回按金额市价委托余款").await?;
                quote_receipt = Some(
                    quote_market::store(
                        c,
                        plan,
                        &taker,
                        executed,
                        max_sell,
                        outcome,
                        hold_movement.ok_or_else(|| bad("缺少按金额委托冻结流水"))?,
                        returned,
                    )
                    .await?,
                );
                state
            } else if result.deadline_expired {
                "expired"
            } else if result.taker_expired {
                "expired_in_match"
            } else if taker.left == 0 {
                "filled"
            } else if kind == "market" {
                ensure(
                    executed > 0 || result.preventions > 0,
                    "保护价内没有可成交的对手单",
                )?;
                let state = if executed > 0 { "cancelled" } else { "expired" };
                release_remainder(c, &taker, state, "撤回保护市价委托余量").await?;
                state
            } else if matches!(policy, Policy::Immediate | Policy::Full) {
                release_remainder(c, &taker, "expired", "即时限价委托到期释放余量").await?;
                "expired"
            } else {
                "open"
            };
            (result, state)
        }
    };
    let mut state = terminal.to_owned();
    if venue == "perp" && executed > 0 {
        let m = index.unwrap();
        if crate::position_risk::index_pending(c, Some((symbol, m))).await? {
            let (_, observed) = fresh_stored_mark(c, symbol).await?;
            let forced = settle_at_mark(c, symbol, m, observed, None).await?;
            if state == "open" && (reduce || !forced.is_empty()) {
                let current = sqlx::query("SELECT state,remaining FROM orders WHERE id=?")
                    .bind(&oid)
                    .fetch_one(&mut *c)
                    .await?;
                let remaining = current.get::<i64, _>("remaining");
                executed += taker.left - remaining;
                taker.left = remaining;
                state = current.get("state");
            }
            execution.prints.extend(forced);
        }
    }
    let mut receipt = json!({"id":oid,"filled":fmt(executed),"remaining":fmt(taker.left),"state":state,
        "timeInForce":policy.name(),"selfTradePreventionMode":active_mode,"preventedQuantity":fmt(prevented),"preventedMatchCount":execution.preventions});
    if matches!(placement, Placement::Reverse) {
        receipt["paired"] = json!(execution.paired);
    }
    if let Some(authorization) = sized {
        receipt["balanceSizing"] = authorization
            .save(c, &oid, &reserve, qty, borrowed, hold_movement)
            .await?;
    }
    if let Some(q) = quote_receipt {
        receipt["quoteOrder"] = q;
    }
    if let Some(quote) = peg {
        quote.save(c, &oid, None).await?;
        receipt["spotPeg"] = quote.snapshot;
    }
    if let Some(quote) = pricing {
        quote
            .save(c, &oid, previous.map_or(0, |p| p.revision))
            .await?;
        receipt["pricing"] = quote.snapshot;
    }
    if let Some(end) = deadline {
        receipt["timeInForce"] = json!("GTD");
        receipt["goodTillDate"] = json!(end);
    }
    Ok((receipt, execution.prints))
}
struct OppositeBook {
    side: &'static str,
    low: i64,
    high: i64,
}
impl OppositeBook {
    fn new(side: &str, limit: i64, mark: Option<i64>) -> Self {
        let (low, high) = mark.map_or((1, i64::MAX), order_price_band);
        if side == "buy" {
            Self {
                side: "sell",
                low,
                high: high.min(limit),
            }
        } else {
            Self {
                side: "buy",
                low: low.max(limit),
                high,
            }
        }
    }
}
#[derive(Default)]
struct Execution {
    prints: Vec<PriceEvent>,
    paired: Vec<String>,
    preventions: usize,
    taker_expired: bool,
    deadline_expired: bool,
    visited_makers: usize,
    more_liquidity: bool,
}
enum Collision {
    Liquidation(Sample, usize),
    ExternalOnly,
    Reverse,
    GroupClose,
    PostOnly,
    Prevent(Mode),
}
enum Matches {
    Book(Execution),
    WouldTake,
}
async fn match_available(
    c: &mut SqliteConnection,
    taker: &mut Order,
    book: &OppositeBook,
    index: Option<i64>,
    collision: Collision,
    deadline: Option<i64>,
) -> Result<Matches> {
    let initial = taker.left;
    let sort = if book.side == "sell" { "ASC" } else { "DESC" };
    // A maker-only order must not lock an existing opposite quote, including the owner's.
    // Closing against a different contract whose passive leg is also this
    // taker's would re-pair that leg under a new ID. That changes the reviewed
    // inventory and can drop its resting orders. Match only compatible makers
    // in normal price/time order, including the other side of the SAME lot.
    let group_close = matches!(collision, Collision::GroupClose);
    let eligible = if group_close {
        " AND (o.intent<>'close' OR o.contract_id=? OR NOT EXISTS(
           SELECT 1 FROM contracts g WHERE g.id=o.contract_id AND (g.buyer=? OR g.seller=?)))"
    } else {
        ""
    };
    let filter = format!(" FROM orders o JOIN users u ON o.uid=u.id
        WHERE venue=? AND symbol=? AND side=? AND state='open' AND uid<>? AND u.banned=0 AND u.frozen=0
        AND price BETWEEN ? AND ?{eligible}
        AND NOT EXISTS(SELECT 1 FROM disconnect_orders d JOIN disconnect_guards g ON g.id=d.guard
           WHERE d.order_id=o.id AND g.state='armed' AND g.deadline_ms<=?)
        ORDER BY price {sort},COALESCE(queue_anchor,seq),iceberg_turn,amend_seq LIMIT ?");
    let cutoff = "(SELECT g.deadline_ms FROM disconnect_orders d JOIN disconnect_guards g ON g.id=d.guard WHERE d.order_id=o.id AND g.state='armed') disconnect_ms";
    let term = "(SELECT good_till_ms FROM order_deadlines WHERE order_id=o.id) good_till_ms";
    let head = format!("SELECT o.*,{term},{cutoff}{filter}");
    let block = format!(
        "SELECT o.*,{term}, {cutoff}, EXISTS(SELECT 1 FROM spot_plans WHERE maker_id=o.id OR child_id=o.id) linked_plan{filter}"
    );
    const BLOCK_SIZE: usize = 128;
    let mut look_ahead = false;
    let mut result = Execution::default();
    while taker.left > 0 {
        if matches!(collision, Collision::Reverse | Collision::GroupClose)
            && result.visited_makers >= 64
        {
            return Err(bad("单笔最多核对 64 笔对手委托，请先分批减仓"));
        }
        if let Collision::Liquidation(_, limit) = collision
            && result.visited_makers >= limit
        {
            result.more_liquidity = true;
            break;
        }
        let mut query = sqlx::query(if look_ahead { &block } else { &head })
            .bind(&taker.venue)
            .bind(&taker.symbol)
            .bind(book.side)
            .bind(
                if matches!(
                    collision,
                    Collision::ExternalOnly
                        | Collision::Reverse
                        | Collision::GroupClose
                        | Collision::Liquidation(_, _)
                ) {
                    taker.user.as_str()
                } else {
                    ""
                },
            )
            .bind(book.low)
            .bind(book.high);
        if group_close {
            query = query
                .bind(&taker.contract)
                .bind(&taker.user)
                .bind(&taker.user);
        }
        let rows = query
            .bind(now_ms())
            .bind(if look_ahead { BLOCK_SIZE as i64 } else { 1 })
            .fetch_all(&mut *c)
            .await?;
        if look_ahead {
            let count = rows
                .iter()
                .take_while(|row| prevention::plain_spot_maker(row, taker))
                .count();
            if count > 0 {
                prevention::expire_spot_makers(c, taker, &rows[..count]).await?;
                result.preventions += count;
                look_ahead = count == BLOCK_SIZE;
                continue;
            }
            look_ahead = false;
        }
        let at = now_ms();
        if deadline.is_some_and(|end| end <= at) {
            deadlines::expire(c, taker, at).await?;
            result.deadline_expired = true;
            break;
        }
        let Some(r) = rows.into_iter().next() else {
            break;
        };
        result.visited_makers += 1;
        let disconnect_ms = r.get::<Option<i64>, _>("disconnect_ms");
        if disconnect_ms.is_some_and(|t| t <= at) {
            continue;
        }
        let maker_deadline = r.get::<Option<i64>, _>("good_till_ms");
        let mut maker = Order::read(r);
        if maker_deadline.is_some_and(|end| end <= at) {
            deadlines::expire(c, &maker, at).await?;
            continue;
        }
        if maker.intent == "close"
            && let Some(mark_price) = index
        {
            let current = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open'")
                .bind(&maker.contract)
                .fetch_optional(&mut *c)
                .await?;
            if current
                .as_ref()
                .is_none_or(|lot| crate::position_risk::Terms::read(lot).triggered(mark_price))
            {
                cancel(c, &maker.user, &maker.id).await?;
                continue;
            }
        }
        if maker.wallet.starts_with("margin:")
            && !quote_market::margin_maker_ok(c, &maker.user, &taker.symbol, maker.price).await?
        {
            cancel(c, &maker.user, &maker.id).await?;
            continue;
        }
        if taker.intent == "close"
            && taker.left < initial
            && maker.user != taker.user
            && !matches!(collision, Collision::PostOnly)
        {
            let lot = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open'")
                .bind(&taker.contract)
                .fetch_one(&mut *c)
                .await?;
            let risk = crate::position_risk::Terms::read(&lot);
            if let Collision::Liquidation(sample, _) = collision {
                let value = risk.at(sample.mark);
                let equity = if sample.long {
                    value.long_equity
                } else {
                    value.short_equity
                };
                if equity > value.maintenance {
                    break;
                }
            } else {
                ensure(
                    !risk.triggered(index.unwrap()),
                    "仓位已触及维持保证金线，等待风控结算",
                )?;
            }
        }
        // The matching instant is also the timestamp published on the trade tape.
        let at = now_ms();
        if let Collision::Liquidation(sample, _) = collision
            && !(0..=90_000).contains(&at.saturating_sub(sample.at))
        {
            break;
        }
        if deadline.is_some_and(|end| end <= at) {
            deadlines::expire(c, taker, at).await?;
            result.deadline_expired = true;
            break;
        }
        if maker_deadline.is_some_and(|end| end <= at) {
            deadlines::expire(c, &maker, at).await?;
            continue;
        }
        if disconnect_ms.is_some_and(|t| t <= at) {
            continue;
        }
        if matches!(collision, Collision::PostOnly) {
            return Ok(Matches::WouldTake);
        }
        let mut quantity = taker.visible().min(maker.visible());
        if let Some(budget) = &mut taker.quote
            && !(maker.user == taker.user
                && matches!(collision, Collision::Prevent(Mode::Maker))
                && budget.available() > 0)
        {
            quantity = budget.fit(maker.price, quantity)?;
            if quantity == 0 {
                budget.stopped_at_step = budget.available() > 0;
                break;
            }
        }
        if maker.user == taker.user {
            let Collision::Prevent(mode) = collision else {
                return Err(bad("撮合参与方不一致"));
            };
            let before = taker.left;
            prevention::apply(c, taker, &mut maker, mode, at).await?;
            if matches!(mode, Mode::Decrement)
                && let Some(b) = &mut taker.quote
            {
                b.decrement(maker.price, before - taker.left)?;
            }
            result.preventions += 1;
            look_ahead =
                deadline.is_none() && matches!(mode, Mode::Maker) && maker.wallet == "spot";
            result.taker_expired = taker.left == 0;
            continue;
        }
        let risk = if let Collision::Liquidation(sample, _) = collision {
            Some(sample)
        } else {
            None
        };
        if let Some(sample) = risk {
            let lot = position_margin::open_lot(c, &taker.contract).await?;
            quantity = adl::funded_quantity(c, &lot, sample.long, quantity, maker.price).await?;
            if quantity == 0 {
                break;
            }
        }
        let (print, paired) = fill(c, taker, &mut maker, quantity, at, risk).await?;
        if matches!(collision, Collision::Reverse) && taker.intent == "open" {
            result
                .paired
                .push(paired.ok_or_else(|| bad("对手平仓将抵消本人的其他仓位，整笔反手已撤回"))?);
        }
        if let Some(b) = &mut taker.quote {
            b.traded(maker.price, quantity)?;
        }
        if taker.venue == "spot" {
            let triggered = crate::spot_conditions::observe_fill(
                c,
                &taker.symbol,
                &maker.id,
                &taker.id,
                &print,
            )
            .await?;
            if taker.left == 0 || maker.left == 0 {
                // The activating print observes existing conditions first. New brackets
                // are armed before the next fill in this very same aggressor order.
                Box::pin(crate::spot_conditions::lists::on_fill(
                    c, &taker.id, &maker.id, print,
                ))
                .await?;
            }
            if triggered {
                result.prints.push(print);
            }
        } else {
            result.prints.push(print);
        }
    }
    Ok(Matches::Book(result))
}
pub async fn risk(c: &mut SqliteConnection) -> Result<Vec<String>> {
    crate::position_risk::index_pending(c, None).await?;
    let mut changed = Vec::new();
    for symbol in BASES {
        if clearing::busy(c, symbol).await? {
            continue;
        }
        if let Some((mark, at)) = stored_mark(c, symbol)
            .await?
            .filter(|(p, t)| *p > 0 && fresh_mark(*t))
        {
            let prints = settle_at_mark(c, symbol, mark, at, None).await?;
            if !prints.is_empty() {
                position_exits::process_prices(c, symbol, prints).await?;
                changed.push(symbol.into());
            }
        }
    }
    Ok(changed)
}
async fn cancel_risk_orders(
    c: &mut SqliteConnection,
    owner: &str,
    symbol: &str,
    origin: &str,
    openings: bool,
    budget: &mut usize,
) -> Result<()> {
    // The clock is checked again for each order. An already due GTD keeps its expiry receipt.
    let predicate = if openings {
        "o.uid=?1 AND o.symbol=?2 AND o.venue='perp' AND o.intent='open'"
    } else {
        "o.contract_id=?1 AND o.intent='close' AND o.symbol=?2"
    };
    let select = format!(
        "SELECT o.*,(SELECT good_till_ms FROM order_deadlines d WHERE d.order_id=o.id) good_till_ms
        FROM orders o WHERE {predicate} AND o.state='open' ORDER BY o.seq LIMIT ?3"
    );
    while *budget > 0 {
        let limit = 64.min(*budget);
        let rows = sqlx::query(&select)
            .bind(if openings { owner } else { origin })
            .bind(symbol)
            .bind(limit as i64)
            .fetch_all(&mut *c)
            .await?;
        let count = rows.len();
        for row in rows {
            let at = now_ms();
            let due = row
                .get::<Option<i64>, _>("good_till_ms")
                .is_some_and(|end| end <= at);
            let order = Order::read(row);
            if due {
                deadlines::expire(c, &order, at).await?;
            } else if openings {
                release_remainder(c, &order, "cancelled", "强平前撤回开仓余量").await?;
                sqlx::query("INSERT INTO perp_liq_cancellations(order_id,origin,uid,quantity,released) VALUES(?,?,?,?,?)")
                    .bind(&order.id).bind(origin).bind(owner).bind(order.left).bind(order.reserve).execute(&mut *c).await?;
            } else {
                sqlx::query("UPDATE orders SET state='cancelled' WHERE id=? AND state='open'")
                    .bind(&order.id)
                    .execute(&mut *c)
                    .await?;
            }
        }
        *budget -= count;
        if count < limit {
            break;
        }
    }
    Ok(())
}
/// A forced sell can take a funded bid at or above the independent mark. A
/// forced buy can take an ask at or below it. Keep the venue's outer price band.
async fn liquidate_lot(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    sample: Sample,
    live_observation: bool,
    budget: &mut usize,
) -> Result<(Vec<PriceEvent>, bool)> {
    // This must run before risk cancellation releases collateral or changes the book.
    if live_observation && position_margin::guard::rescue(c, r, sample).await? {
        return Ok((Vec::new(), true));
    }
    let cid = r.get::<&str, _>("id");
    let symbol = r.get::<&str, _>("symbol");
    let owner = r.get::<&str, _>(if sample.long { "buyer" } else { "seller" });
    let side = if sample.long { "sell" } else { "buy" };
    let quantity: i64 = r.get("quantity");
    let book = OppositeBook::new(side, sample.mark, Some(sample.mark));
    if live_observation {
        cancel_risk_orders(c, owner, symbol, cid, true, budget).await?;
    }
    cancel_risk_orders(c, owner, symbol, cid, false, budget).await?;
    if *budget == 0 {
        return Ok((Vec::new(), false));
    }
    let mut prints = Vec::new();
    let available = live_observation && fresh_mark(sample.at) && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM orders o JOIN users u ON u.id=o.uid WHERE
        o.venue='perp' AND o.symbol=? AND o.side=? AND o.state='open' AND o.uid<>? AND o.price BETWEEN ? AND ? AND u.frozen=0 AND u.banned=0)")
        .bind(symbol).bind(book.side).bind(owner).bind(book.low).bind(book.high).fetch_one(&mut *c).await?;
    if available {
        let oid = id();
        let row=sqlx::query("INSERT INTO orders(id,uid,venue,symbol,wallet,side,kind,price,quantity,remaining,reserve,lev,intent,contract_id,state,created,time_in_force)
            VALUES(?,?,'perp',?,'futures',?,'market',?,?,?,0,1,'close',?,'open',?,'IOC') RETURNING *")
            .bind(&oid).bind(owner).bind(symbol).bind(side).bind(sample.mark).bind(quantity).bind(quantity).bind(cid).bind(now()).fetch_one(&mut *c).await?;
        let mut taker = Order::read(row);
        let mut yielded = false;
        if let Matches::Book(result) = match_available(
            c,
            &mut taker,
            &book,
            Some(sample.mark),
            Collision::Liquidation(sample, *budget),
            None,
        )
        .await?
        {
            *budget -= result.visited_makers;
            yielded = result.more_liquidity;
            prints = result.prints;
        }
        if taker.left > 0 {
            release_remainder(c, &taker, "cancelled", "撤回强平委托余量").await?;
        }
        if yielded {
            return Ok((prints, false));
        }
    }
    if let Some(remaining) = sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open'")
        .bind(cid)
        .fetch_optional(&mut *c)
        .await?
    {
        let terms = crate::position_risk::Terms::read(&remaining);
        if terms.triggered(sample.mark) {
            let valuation = terms.at(sample.mark);
            let sample = Sample {
                long: valuation.long_equity <= valuation.short_equity,
                ..sample
            };
            let force = Forced {
                sample,
                origin: cid,
                order: None,
            };
            let total = remaining.get("quantity");
            let funded = if live_observation {
                adl::funded_quantity(c, &remaining, sample.long, total, sample.mark).await?
            } else {
                total
            };
            if funded == 0 {
                let complete = adl::reduce(c, &remaining, sample, budget).await?;
                return Ok((prints, complete));
            }
            let reference = id();
            let legs = cut(c, cid, funded, sample.mark, &reference, Some(force), None).await?;
            unlock(c, &legs.long, &reference).await?;
            unlock(c, &legs.short, &reference).await?;
            if funded < total {
                *budget = budget.saturating_sub(1);
                return Ok((prints, false));
            }
        }
    }
    Ok((prints, true))
}
pub(super) async fn settle_at_mark(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    at: i64,
    funding_period: Option<i64>,
) -> Result<Vec<PriceEvent>> {
    let mut prints = Vec::new();
    loop {
        // A late funding window only altered collateral on these specific older lots.
        // Applying its historical price to positions opened since then would liquidate
        // contracts which did not exist at the sampled time.
        let candidates = if let Some(period) = funding_period {
            sqlx::query("SELECT c.* FROM perp_funding_payments p JOIN contracts c ON c.id=p.contract WHERE p.period=? AND p.from_margin>0 AND c.state='open' ORDER BY c.rowid")
                .bind(period).fetch_all(&mut *c).await?
        } else {
            crate::position_risk::candidates(c, symbol, mark).await?
        };
        for row in candidates {
            let cid = row.get::<&str, _>("id");
            let mut unlimited = usize::MAX;
            // A preceding execution can split or close another candidate in this list.
            while let Some(current) =
                sqlx::query("SELECT * FROM contracts WHERE id=? AND state='open'")
                    .bind(cid)
                    .fetch_optional(&mut *c)
                    .await?
            {
                let terms = crate::position_risk::Terms::read(&current);
                if !terms.triggered(mark) {
                    break;
                }
                let value = terms.at(mark);
                let sample = Sample {
                    mark,
                    at,
                    long: value.long_equity <= value.short_equity,
                };
                let (events, complete) = liquidate_lot(
                    c,
                    &current,
                    sample,
                    funding_period.is_none(),
                    &mut unlimited,
                )
                .await?;
                prints.extend(events);
                if complete {
                    break;
                }
            }
        }
        // A book fill or an ADL can re-pair surviving legs at a new cost basis.
        if funding_period.is_some()
            || !crate::position_risk::index_pending(c, Some((symbol, mark))).await?
        {
            break;
        }
    }
    position_exits::entry::prune(c).await?;
    Ok(prints)
}
