// A customer receipt exposes one side of a fill. The evidence is checked against
// both sides in the same database snapshot before any private movements are returned.
use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod audit;
pub use audit::{audit, cli};

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let installed:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('spot_delivery_epoch','spot_deliveries','spot_delivery_pending','spot_delivery_repayments')").fetch_one(&mut *c).await?;
    ensure(matches!(installed, 0 | 4), "现货交割凭证结构不完整")?;
    sqlx::raw_sql(include_str!("../spot_deliveries.sql"))
        .execute(&mut *c)
        .await?;
    for (view, source) in [
        ("spot_delivery_verified", "spot_deliveries"),
        ("spot_delivery_verified_legacy", "spot_delivery_legacy"),
    ] {
        let definition = include_str!("spot_deliveries/verification.sql")
            .replace("{view}", view)
            .replace("{source}", source);
        sqlx::query(&definition).execute(&mut *c).await?;
    }
    if installed == 0 {
        sqlx::query("INSERT INTO spot_delivery_epoch SELECT 1,(SELECT coalesce(max(seq),0) FROM fills),(SELECT coalesce(max(seq),0) FROM movements),(SELECT coalesce(max(seq),0) FROM margin_loan_events)").execute(c).await?;
    } else {
        let intact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM spot_delivery_epoch WHERE singleton=1)",
        )
        .fetch_one(c)
        .await?;
        ensure(intact, "现货交割凭证缺少原始启用边界")?;
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    order: Option<String>,
    fill: Option<String>,
    movement: Option<String>,
    scope: Option<String>,
    ticket: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillPage {
    order: String,
    ticket: String,
    before: Option<String>,
}
fn number(s: &str) -> Result<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|v| *v > 0 && v.to_string() == s)
        .ok_or_else(|| bad("流水或成交序号无效"))
}
const ABSENT: &str = "没有与本笔记录关联的现货交割凭证";
pub(crate) async fn receipt_owner(
    c: &mut SqliteConnection,
    u: &User,
    order: &str,
    scope: Option<&str>,
    ticket: Option<&str>,
    venue: &str,
) -> Result<String> {
    ensure(!order.is_empty() && order.len() <= 80, "委托编号无效")?;
    match (scope, ticket) {
        (None, None) => Ok(u.id.clone()),
        (Some("platform"), None) => {
            u.admin()?;
            sqlx::query_scalar("SELECT uid FROM orders WHERE id=? AND venue=?")
                .bind(order)
                .bind(venue)
                .fetch_optional(c)
                .await?
                .ok_or_else(|| bad(ABSENT))
        }
        (None, Some(t)) => {
            if !u.staff() {
                return Err(denied("需要此工单的接待权限"));
            }
            sqlx::query_scalar("SELECT k.owner FROM support_cases k JOIN tickets t ON t.id=k.ticket AND t.uid=k.owner WHERE k.ticket=? AND k.kind='order' AND k.reference=? AND (t.agent=? OR ?='admin')").bind(t).bind(order).bind(&u.id).bind(&u.role).fetch_optional(c).await?.ok_or_else(||denied("需要此委托的关联工单及接待权限"))
        }
        _ => Err(bad("交割凭证查询范围无效")),
    }
}
pub async fn fills(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<FillPage>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let uid = receipt_owner(&mut c, &u, &q.order, None, Some(&q.ticket), "spot").await?;
    let side: String =
        sqlx::query_scalar("SELECT side FROM orders WHERE id=? AND uid=? AND venue='spot'")
            .bind(&q.order)
            .bind(&uid)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad(ABSENT))?;
    let col = if side == "buy" { "buy" } else { "sell" };
    let last = q
        .before
        .as_deref()
        .map(number)
        .transpose()?
        .unwrap_or(i64::MAX);
    let mut ids: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT seq FROM fills WHERE {col}=? AND seq<=? ORDER BY seq DESC LIMIT 21"
    ))
    .bind(&q.order)
    .bind(last)
    .fetch_all(&mut *c)
    .await?;
    let next = if ids.len() == 21 {
        ids.pop().map(|v| v.to_string())
    } else {
        None
    };
    Ok(Json(
        json!({"order":q.order,"ticket":q.ticket,"items":ids.into_iter().map(|v|v.to_string()).collect::<Vec<_>>(),"next":next}),
    ))
}

async fn from_movement(c: &mut SqliteConnection, uid: &str, seq: i64) -> Result<(String, i64)> {
    let m = sqlx::query("SELECT ref,reason,wallet FROM movements WHERE seq=? AND uid=?")
        .bind(seq)
        .bind(uid)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad(ABSENT))?;
    let journal: &str = m.get("ref");
    let wallet: &str = m.get("wallet");
    ensure(wallet == "spot" || wallet.starts_with("margin:"), ABSENT)?;
    if matches!(
        m.get::<&str, _>("reason"),
        "BNB抵扣成交手续费" | "逐仓返还成交手续费"
    ) {
        return sqlx::query_as("SELECT o.id,b.fill_seq FROM bnb_fee_fills b JOIN orders o ON o.id=b.order_id AND o.uid=b.uid WHERE (b.payment_move=?1 OR b.refund_move=?1) AND o.uid=?2 AND b.state='applied'")
            .bind(seq).bind(uid).fetch_optional(c).await?.ok_or_else(||bad(ABSENT));
    }
    let found:Vec<i64>=match m.get::<&str,_>("reason") {
        "买入成交扣款"|"买入成交交割"|"卖出成交交割"|"卖出成交到账" =>
            sqlx::query_scalar("SELECT fill_seq FROM spot_deliveries WHERE journal=?1 UNION SELECT fill_seq FROM trade_fill_fees WHERE (journal=?1||'/buy' OR journal=?1||'/sell') AND venue='spot' AND fill_seq<=(SELECT after_fill FROM spot_delivery_epoch)").bind(journal).fetch_all(&mut *c).await?,
        "成交手续费"=>sqlx::query_scalar("SELECT fill_seq FROM trade_fill_fees WHERE journal=? AND venue='spot'").bind(journal).fetch_all(&mut *c).await?,
        "组合委托锁定成交所得"=>sqlx::query_scalar("SELECT fill FROM spot_proceeds_fills WHERE movement=?").bind(seq).fetch_all(&mut *c).await?,
        "逐仓还款"=>sqlx::query_scalar("SELECT fill_seq FROM spot_delivery_repayments WHERE movement=?1 UNION SELECT s.fill_seq FROM margin_loan_events e JOIN spot_margin_events s ON s.event=e.seq WHERE e.reference=?2 AND s.fill_seq IS NOT NULL UNION SELECT s.fill_seq FROM margin_loan_events e JOIN spot_margin_allocations s ON s.event=e.seq WHERE e.reference=?2 AND s.fill_seq IS NOT NULL").bind(seq).bind(journal).fetch_all(&mut *c).await?,
        _=>Vec::new(),
    };
    ensure(found.len() == 1, ABSENT)?;
    let fill = found[0];
    let order:String=sqlx::query_scalar("SELECT o.id FROM fills f JOIN orders o ON o.id IN(f.buy,f.sell) WHERE f.seq=? AND f.venue='spot' AND o.uid=? AND o.wallet=?").bind(fill).bind(uid).bind(wallet).fetch_optional(c).await?.ok_or_else(||bad(ABSENT))?;
    Ok((order, fill))
}
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Lookup>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let (order, fill, uid, reverse) =
        match (q.order.as_deref(), q.fill.as_deref(), q.movement.as_deref()) {
            (Some(o), Some(f), None) => (
                o.to_owned(),
                number(f)?,
                receipt_owner(
                    &mut c,
                    &u,
                    o,
                    q.scope.as_deref(),
                    q.ticket.as_deref(),
                    "spot",
                )
                .await?,
                None,
            ),
            (None, None, Some(m)) if q.scope.is_none() && q.ticket.is_none() => {
                let seq = number(m)?;
                let (o, f) = from_movement(&mut c, &u.id, seq).await?;
                (o, f, u.id, Some(m))
            }
            _ => return Err(bad("请选择委托和成交，或本账户的一条资金流水")),
        };
    let r = describe(&mut c, &uid, &order, fill, q.ticket.is_none()).await?;
    if let Some(m) = reverse {
        ensure(
            ["movements", "bnbMovements"].iter().any(|field| {
                r[*field]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| x["seq"] == m))
            }),
            ABSENT,
        )?;
    }
    Ok(Json(r))
}

pub(crate) fn movement(row: &SqliteRow, balances: bool) -> Result<Value> {
    let free: i64 = row.get("free_delta");
    let held: i64 = row.get("held_delta");
    let a: i64 = row.get("free_after");
    let b: i64 = row.get("held_after");
    let before_a = i128::from(a) - i128::from(free);
    let before_b = i128::from(b) - i128::from(held);
    ensure(
        a >= 0
            && b >= 0
            && (0..=i128::from(i64::MAX)).contains(&before_a)
            && (0..=i128::from(i64::MAX)).contains(&before_b),
        "交割流水前后余额异常",
    )?;
    let mut item = json!({"seq":row.get::<i64,_>("seq").to_string(),"kind":row.get::<&str,_>("reason"),"asset":row.get::<&str,_>("asset"),"freeDelta":fmt(free),"heldDelta":fmt(held)});
    if balances {
        item["balance"] = json!({"freeBefore":fmt_wide(before_a),"heldBefore":fmt_wide(before_b),"freeAfter":fmt(a),"heldAfter":fmt(b)});
    }
    Ok(item)
}
async fn fees(
    c: &mut SqliteConnection,
    fill: i64,
    order: &str,
    side: &str,
    journal: Option<&str>,
    wallet: &str,
    uid: &str,
    asset: &str,
    gross: i64,
    balances: bool,
) -> Result<(i64, Option<Value>)> {
    let expected:Option<i64>=sqlx::query_scalar("SELECT revision FROM trade_order_fee_editions WHERE order_id=? AND after_fill<? ORDER BY after_fill DESC LIMIT 1").bind(order).bind(fill).fetch_optional(&mut *c).await?;
    let fee=sqlx::query("SELECT x.venue,x.symbol,x.revision,x.journal,x.paid,x.waived,s.venue fee_venue,s.symbol fee_symbol,f.symbol fill_symbol FROM trade_fill_fees x JOIN fills f ON f.seq=x.fill_seq JOIN trade_fee_schedules s ON s.seq=x.revision WHERE x.fill_seq=? AND x.order_id=?").bind(fill).bind(order).fetch_optional(&mut *c).await?;
    let Some(x) = fee else {
        ensure(expected.is_none(), "成交缺少对应版本的手续费凭证")?;
        if let Some(j) = journal {
            let orphan:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM movements WHERE ref=? AND reason IN ('成交手续费','平台成交手续费'))").bind(format!("{j}/{side}")).fetch_one(&mut *c).await?;
            ensure(!orphan, "无费用凭证却出现成交扣收流水")?;
        }
        return Ok((0, None));
    };
    let paid: i64 = x.get("paid");
    let s: &str = x.get("journal");
    ensure(
        expected == Some(x.get("revision"))
            && x.get::<&str, _>("venue") == "spot"
            && x.get::<&str, _>("fee_venue") == "spot"
            && x.get::<&str, _>("symbol") == x.get::<&str, _>("fill_symbol")
            && x.get::<&str, _>("fee_symbol") == x.get::<&str, _>("fill_symbol")
            && journal.is_some_and(|j| s.strip_suffix(&format!("/{side}")) == Some(j))
            && (0..=gross).contains(&paid)
            && x.get::<i64, _>("waived") == 0,
        "现货成交手续费归属或金额异常",
    )?;
    let legs = sqlx::query(
        "SELECT * FROM movements WHERE ref=? AND reason IN ('成交手续费','平台成交手续费') LIMIT 3",
    )
    .bind(s)
    .fetch_all(c)
    .await?;
    if paid == 0 {
        ensure(legs.is_empty(), "零手续费出现扣款流水")?;
        return Ok((0, None));
    }
    ensure(legs.len() == 2, "成交手续费双边流水数量异常")?;
    let d = legs.iter().find(|m| {
        m.get::<&str, _>("reason") == "成交手续费"
            && m.get::<&str, _>("uid") == uid
            && m.get::<&str, _>("wallet") == wallet
            && m.get::<i64, _>("free_delta") == -paid
    });
    let credit = legs.iter().any(|m| {
        m.get::<&str, _>("reason") == "平台成交手续费"
            && m.get::<&str, _>("uid") == "@reserve"
            && m.get::<&str, _>("wallet") == "commissions"
            && m.get::<i64, _>("free_delta") == paid
    });
    ensure(
        credit
            && legs
                .iter()
                .all(|m| m.get::<&str, _>("asset") == asset && m.get::<i64, _>("held_delta") == 0),
        "成交手续费扣收金额不符",
    )?;
    Ok((
        paid,
        Some(movement(
            d.ok_or_else(|| bad("手续费扣款凭证不符"))?,
            balances,
        )?),
    ))
}
async fn describe(
    c: &mut SqliteConnection,
    uid: &str,
    order: &str,
    fill: i64,
    balances: bool,
) -> Result<Value> {
    let r=sqlx::query("SELECT o.side,o.wallet,o.kind,o.margin_effect,f.symbol,f.quantity,f.price,f.taker_side,f.created,f.subsecond_ms,
        (SELECT after_fill FROM spot_delivery_epoch WHERE singleton=1) cutoff,
        EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.fill_seq=f.seq) has_fee
        FROM fills f JOIN orders o ON o.id IN(f.buy,f.sell) WHERE f.seq=? AND o.id=? AND o.uid=? AND f.venue='spot' AND o.venue=f.venue AND o.symbol=f.symbol")
        .bind(fill).bind(order).bind(uid).fetch_optional(&mut *c).await?.ok_or_else(||bad(ABSENT))?;
    let side: &str = r.get("side");
    let wallet: &str = r.get("wallet");
    let symbol: &str = r.get("symbol");
    let buying = side == "buy";
    let price: i64 = r.get("price");
    let qty: i64 = r.get("quantity");
    ensure(price > 0 && qty > 0, "成交金额异常")?;
    let value = notional(qty, price)?;
    let (incoming, outgoing, gross, spent) = if buying {
        (symbol, "USDT", qty, value)
    } else {
        ("USDT", symbol, value, qty)
    };
    let current = fill > r.get::<i64, _>("cutoff");
    let sub: Option<i64> = r.get("subsecond_ms");
    let taker: Option<&str> = r.get("taker_side");
    let mut receipt = json!({"owner":uid,"order":order,"fill":fill.to_string(),"wallet":wallet,"symbol":symbol,"side":side,"price":fmt(price),"quantity":fmt(qty),"quoteAmount":fmt(value),
        "atMs":r.get::<i64,_>("created")*1000+sub.unwrap_or(0),"precision":if sub.is_some(){"ms"}else{"s"},"role":taker.map(|s|if s==side{"taker"}else{"maker"}),"movements":[],"repayments":[]});
    if !current && !r.get::<bool, _>("has_fee") {
        // There is no stable key on pre-upgrade zero-fee trades. Identical fills
        // can share an owner, quantity, price and timestamp.
        fees(
            c, fill, order, side, None, wallet, uid, incoming, gross, balances,
        )
        .await?;
        receipt["evidence"] = json!("legacyUnlinked");
        return Ok(receipt);
    }
    let (source, verified) = if current {
        ("spot_deliveries", "spot_delivery_verified")
    } else {
        ("spot_delivery_legacy", "spot_delivery_verified_legacy")
    };
    let posting=sqlx::query(&format!("SELECT d.* FROM {source} d WHERE d.fill_seq=?1 AND EXISTS(SELECT 1 FROM {verified} WHERE fill_seq=?1)")).bind(fill).fetch_optional(&mut *c).await?.ok_or_else(||bad("本笔交割账实不符，需要平台核对"))?;
    let (debit, credit) = if buying {
        ("buy_cash", "buy_coin")
    } else {
        ("sell_coin", "sell_cash")
    };
    let rows = sqlx::query(
        "SELECT * FROM movements WHERE seq IN(?1,?2) ORDER BY CASE WHEN seq=?1 THEN 0 ELSE 1 END",
    )
    .bind(posting.get::<i64, _>(debit))
    .bind(posting.get::<i64, _>(credit))
    .fetch_all(&mut *c)
    .await?;
    ensure(rows.len() == 2, "交割流水数量异常")?;
    let mut moves = rows
        .iter()
        .map(|m| movement(m, balances))
        .collect::<Result<Vec<_>>>()?;
    let released = rows[0].get::<i64, _>("free_delta");
    let (fee, fee_move) = fees(
        c,
        fill,
        order,
        side,
        Some(posting.get("journal")),
        wallet,
        uid,
        incoming,
        gross,
        balances,
    )
    .await?;
    if let Some(m) = fee_move {
        moves.push(m)
    }
    let repaid_complete = current
        || wallet == "spot"
        || r.get::<&str, _>("margin_effect") == crate::margin_orders::NONE;
    let mut repayments = Vec::new();
    let (mut repaid, mut refund_repaid) = (0i64, 0i64);
    if wallet != "spot" {
        let links = if current {
            "SELECT event,movement FROM spot_delivery_repayments WHERE fill_seq=?1 AND EXISTS(SELECT 1 FROM spot_delivery_valid_repayments v WHERE v.event=spot_delivery_repayments.event)"
        } else {
            "SELECT k.event,m.seq movement FROM (SELECT event FROM spot_margin_events WHERE fill_seq=?1 UNION SELECT event FROM spot_margin_allocations WHERE fill_seq=?1) k JOIN margin_loan_events e ON e.seq=k.event JOIN movements m ON m.ref=e.reference AND m.reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息') AND m.reason='逐仓还款'"
        };
        let sql = format!(
            "SELECT e.seq event,e.source,e.amount,e.principal_part,e.interest_part,e.asset debt_asset,m.* FROM ({links}) d JOIN margin_loan_events e ON e.seq=d.event JOIN movements m ON m.seq=d.movement WHERE e.order_id=?2 AND e.action='repay' AND e.source IN('fill','price_improvement') AND e.uid=?3 AND e.symbol=?4 ORDER BY event"
        );
        for l in sqlx::query(&sql)
            .bind(fill)
            .bind(order)
            .bind(uid)
            .bind(symbol)
            .fetch_all(&mut *c)
            .await?
        {
            let source: &str = l.get("source");
            let cash: i64 = l.get("amount");
            let principal: i64 = l.get("principal_part");
            let interest: i64 = l.get("interest_part");
            let asset = if source == "fill" { incoming } else { outgoing };
            ensure(
                l.get::<&str, _>("debt_asset") == asset
                    && l.get::<&str, _>("asset") == asset
                    && l.get::<&str, _>("uid") == uid
                    && l.get::<&str, _>("wallet") == wallet
                    && cash > 0
                    && principal >= 0
                    && interest >= 0
                    && i128::from(principal) + i128::from(interest) == i128::from(cash)
                    && l.get::<i64, _>("free_delta") == -cash
                    && l.get::<i64, _>("held_delta") == 0,
                "逐仓还款流水归属或金额异常",
            )?;
            let total = if source == "fill" {
                &mut repaid
            } else {
                &mut refund_repaid
            };
            *total = total.checked_add(cash).ok_or_else(|| bad("还款金额异常"))?;
            repayments.push(json!({"event":l.get::<i64,_>("event").to_string(),"movement":l.get::<i64,_>("seq").to_string(),"source":source,"asset":asset,"amount":fmt(cash),"principal":fmt(principal),"interest":fmt(interest)}));
            moves.push(movement(&l, balances)?);
        }
        if current {
            let expected:i64=sqlx::query_scalar("SELECT count(*) FROM spot_delivery_repayments d JOIN margin_loan_events e ON e.seq=d.event WHERE d.fill_seq=? AND e.order_id=?").bind(fill).bind(order).fetch_one(&mut *c).await?;
            ensure(
                expected as usize == repayments.len(),
                "逐仓成交还款凭证不完整",
            )?;
        }
    }
    ensure(
        repaid <= gross - fee && refund_repaid <= released,
        "还款超过当笔可用资金",
    )?;
    receipt["evidence"] = json!(if current { "posted" } else { "feeJournal" });
    receipt["incoming"] = json!({"asset":incoming,"gross":fmt(gross),"fee":fmt(fee),"net":fmt(gross-fee),"repaid":fmt(repaid),"available":repaid_complete.then(||fmt(gross-fee-repaid))});
    receipt["outgoing"] = json!({"asset":outgoing,"spent":fmt(spent),"fromHeld":fmt(-rows[0].get::<i64,_>("held_delta")),"released":fmt(released),"repaid":fmt(refund_repaid),"available":repaid_complete.then(||fmt(released-refund_repaid))});
    if buying
        && wallet == "spot"
        && let Some(allocation) = sqlx::query(
            "SELECT e.quantity,e.income_fee expected,a.locked,a.income_fee,a.movement
         FROM spot_proceeds_entitlements e LEFT JOIN spot_proceeds_fills a USING(working_id,fill)
         WHERE e.working_id=? AND e.fill=?",
        )
        .bind(order)
        .bind(fill)
        .fetch_optional(&mut *c)
        .await?
    {
        let locked = allocation
            .get::<Option<i64>, _>("locked")
            .ok_or_else(|| bad("本笔组合委托缺少所得凭证"))?;
        let from_income: i64 = allocation.get("income_fee");
        let seq: Option<i64> = allocation.get("movement");
        ensure(
            locked + from_income == gross
                && from_income == allocation.get::<i64, _>("expected")
                && from_income <= fee
                && (locked > 0) == seq.is_some(),
            "本笔成交所得与组合锁定额不符",
        )?;
        if let Some(seq) = seq {
            let row = sqlx::query("SELECT * FROM movements WHERE seq=? AND uid=? AND wallet='spot' AND asset=? AND ref=?
                AND reason='组合委托锁定成交所得' AND free_delta=? AND held_delta=?")
                .bind(seq).bind(uid).bind(symbol).bind(posting.get::<&str,_>("journal")).bind(-locked).bind(locked)
                .fetch_optional(&mut *c).await?.ok_or_else(||bad("本笔组合委托锁定流水不符"))?;
            moves.push(movement(&row, balances)?);
        }
        receipt["proceeds"] = json!({"locked":fmt(locked),"feeFromProceeds":fmt(from_income),
            "feeFromBalance":fmt(fee-from_income),"movement":seq.map(|n|n.to_string())});
        receipt["incoming"]["available"] = json!("0");
    }
    if r.get::<&str, _>("kind") == "market"
        && let Some(q) = crate::trade::quote_market::detail(c, order).await?
    {
        receipt["quoteOrder"] = q;
    }
    if let Some(size) = crate::trade::balance_size::detail(c, order).await? {
        receipt["balanceSizing"] = size;
    }
    receipt["repaymentComplete"] = json!(repaid_complete);
    receipt["repayments"] = json!(repayments);
    receipt["movements"] = json!(moves);
    if let Some(b)=sqlx::query("SELECT bp.*,x.journal FROM bnb_fee_proofs bp JOIN trade_fill_fees x ON x.fill_seq=bp.bnb_fill AND x.order_id=bp.bnb_order WHERE bp.bnb_fill=? AND bp.bnb_order=?")
        .bind(fill).bind(order).fetch_optional(&mut *c).await? {
        let info=crate::trade::commissions::bnb::proof(&b,incoming,"spot").ok_or_else(||bad("BNB 抵扣凭证无效"))?;
        let direct=wallet=="spot" && incoming=="BNB";
        let applied=info["state"]=="applied";
        let original=b.get::<&str,_>("journal");
        let journal=if direct {original.to_owned()} else {format!("{original}/bnb")};
        let mut extra=Vec::new();
        for (column,required,pocket,coin,delta,kind) in [
            ("bnb_payment",applied,"spot","BNB",-b.get::<i64,_>("bnb_amount"),if direct {"成交手续费"} else {crate::trade::commissions::bnb::PAYMENT}),
            ("bnb_refund",applied && wallet!="spot",wallet,incoming,b.get::<i64,_>("bnb_normal"),crate::trade::commissions::bnb::REFUND)
        ] {
            let seq=b.get::<Option<i64>,_>(column);
            ensure(required==seq.is_some(),"BNB 抵扣流水状态不一致")?;
            if let Some(seq)=seq {
                let m=sqlx::query("SELECT * FROM movements WHERE seq=? AND uid=? AND wallet=? AND asset=? AND free_delta=? AND held_delta=0 AND ref=? AND reason=?")
                    .bind(seq).bind(uid).bind(pocket).bind(coin).bind(delta).bind(&journal).bind(kind).fetch_optional(&mut *c).await?.ok_or_else(||bad("BNB 抵扣流水归属或金额异常"))?;
                let mut leg=movement(&m,balances)?;
                leg["wallet"]=json!(pocket);
                extra.push(leg);
            }
        }
        if applied && wallet!="spot" {
            ensure(b.get::<i64,_>("bnb_normal")==fee,"逐仓返还与交割手续费不符")?;
            if repaid_complete {
                receipt["incoming"]["afterRefundAvailable"]=json!(fmt(gross-repaid));
            }
        }
        receipt["bnbDiscount"]=info;
        receipt["bnbMovements"]=json!(extra);
    }
    Ok(receipt)
}
