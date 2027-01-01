use super::{Order, quantity_step};
use crate::{auth, core::*};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;
pub mod bnb;
pub mod bnb_receipt;
pub mod costs;
pub mod vip;
pub mod xlan;
pub const DEN: i64 = 1_000_000;
pub const DEBIT: &str = "成交手续费";
pub const CREDIT: &str = "平台成交手续费";
pub const TREASURY: &str = "commissions";

#[derive(Default, Clone, Copy)]
pub struct Rates {
    pub revision: i64,
    pub maker: i64,
    pub taker: i64,
}
impl Rates {
    fn row(r: &SqliteRow) -> Self {
        Self {
            revision: r.get("revision"),
            maker: r.get("maker_ppm"),
            taker: r.get("taker_ppm"),
        }
    }
    fn read(r: Option<SqliteRow>) -> Self {
        r.as_ref().map(Self::row).unwrap_or_default()
    }
    pub fn json(self) -> Value {
        json!({"revision":self.revision.to_string(),"makerPpm":self.maker,"takerPpm":self.taker})
    }
    fn rate(self, maker: bool) -> i64 {
        if maker { self.maker } else { self.taker }
    }
    // One order lot reserves enough quote atoms at either rate, including a
    // carried fraction from earlier executions. Ordinary size reductions keep
    // this per-lot component exactly proportional inside the existing reserve.
    pub fn buffer(self, symbol: &str, q: i64, price: i64) -> Result<i64> {
        let maximum = self.maker.max(self.taker);
        if maximum == 0 || q == 0 {
            return Ok(0);
        }
        let step = quantity_step("perp", symbol);
        let unit = (i128::from(notional(step, price)?) * i128::from(maximum) + i128::from(DEN - 1))
            / i128::from(DEN);
        i64::try_from((unit * i128::from(q) + i128::from(step - 1)) / i128::from(step))
            .map_err(|_| bad("合约手续费预留超过账本上限"))
    }
}
pub(crate) async fn revision(c: &mut SqliteConnection, symbol: &str, rev: i64) -> Result<Rates> {
    if rev == 0 {
        return Ok(Rates::default());
    }
    let row=sqlx::query("SELECT seq revision,maker_ppm,taker_ppm FROM trade_fee_schedules WHERE seq=? AND venue='perp' AND symbol=?").bind(rev).bind(symbol).fetch_one(c).await?;
    Ok(Rates::row(&row))
}
pub async fn current(c: &mut SqliteConnection, venue: &str, symbol: &str) -> Result<Rates> {
    Ok(Rates::read(sqlx::query("SELECT seq revision,maker_ppm,taker_ppm FROM trade_fee_schedules WHERE venue=? AND symbol=? ORDER BY seq DESC LIMIT 1")
        .bind(venue).bind(symbol).fetch_optional(c).await?))
}
pub async fn quoted(
    c: &mut SqliteConnection,
    venue: &str,
    symbol: &str,
    v: &Value,
) -> Result<Rates> {
    let live = current(c, venue, symbol).await?;
    if let Some(version) = v.get("feeRevision") {
        ensure(
            version.as_str() == Some(live.revision.to_string().as_str()),
            "交易费率已更新，请重新核对委托",
        )?;
    }
    Ok(live)
}
pub async fn publish(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.admin()?;
    let venue = choice(v, "venue", &["spot", "perp"])?;
    let symbol = base(v)?;
    let ppm = |name: &str| {
        v[name]
            .as_i64()
            .filter(|n| (0..=DEN).contains(n))
            .ok_or_else(|| bad("交易费率须在 0% 至 100% 之间"))
    };
    let (maker, taker) = (ppm("makerPpm")?, ppm("takerPpm")?);
    let old = current(c, venue, symbol).await?;
    ensure(
        v["expected"].as_str() == Some(old.revision.to_string().as_str()),
        "费率版本已更新，请重新核对",
    )?;
    ensure(
        (maker, taker) != (old.maker, old.taker),
        "所填费率与当前相同",
    )?;
    let revision=sqlx::query("INSERT INTO trade_fee_schedules(venue,symbol,maker_ppm,taker_ppm,previous,actor,at_ms) VALUES(?,?,?,?,?,?,?)")
        .bind(venue).bind(symbol).bind(maker).bind(taker).bind((old.revision!=0).then_some(old.revision)).bind(&u.id).bind(now_ms()).execute(&mut *c).await?.last_insert_rowid();
    audit(
        c,
        &u.id,
        "set_trade_fees",
        &revision.to_string(),
        &format!("{venue} {symbol} maker {maker} ppm, taker {taker} ppm"),
    )
    .await?;
    Ok(Rates {
        revision,
        maker,
        taker,
    }
    .json())
}

pub enum Binding<'a> {
    Spot(&'a str),
    Exit(&'a str),
    Batch(i64, &'a str),
}
impl Binding<'_> {
    pub async fn save(self, c: &mut SqliteConnection, rates: Rates) -> Result<()> {
        if rates.revision == 0 {
            return Ok(());
        }
        let q=match self{
            Self::Spot(id)=>sqlx::query("INSERT INTO trade_spot_plan_fees(plan,revision) VALUES(?,?)").bind(id),
            Self::Exit(id)=>sqlx::query("INSERT INTO trade_exit_plan_fees(plan,revision) VALUES(?,?)").bind(id),
            Self::Batch(seq,symbol)=>sqlx::query("INSERT INTO trade_batch_fees(batch,symbol,revision) VALUES(?,?,?) ON CONFLICT(batch,symbol) DO NOTHING").bind(seq).bind(symbol)
        };
        q.bind(rates.revision).execute(c).await?;
        Ok(())
    }
    pub async fn read(self, c: &mut SqliteConnection) -> Result<Rates> {
        let q=match self{
            Self::Spot(id)=>sqlx::query("SELECT f.revision,s.maker_ppm,s.taker_ppm FROM trade_spot_plan_fees f JOIN trade_fee_schedules s ON s.seq=f.revision WHERE f.plan=?").bind(id),
            Self::Exit(id)=>sqlx::query("SELECT f.revision,s.maker_ppm,s.taker_ppm FROM trade_exit_plan_fees f JOIN trade_fee_schedules s ON s.seq=f.revision WHERE f.plan=?").bind(id),
            Self::Batch(seq,symbol)=>sqlx::query("SELECT f.revision,s.maker_ppm,s.taker_ppm FROM trade_batch_fees f JOIN trade_fee_schedules s ON s.seq=f.revision WHERE f.batch=? AND f.symbol=?").bind(seq).bind(symbol)
        };
        Ok(Rates::read(q.fetch_optional(c).await?))
    }
}
pub async fn bind_order(
    c: &mut SqliteConnection,
    order: &str,
    side: &str,
    requeue: bool,
    rates: Rates,
) -> Result<()> {
    if rates.revision != 0 {
        let after = if requeue {
            let col = if side == "buy" { "buy" } else { "sell" };
            sqlx::query_scalar::<_, i64>(&format!(
                "SELECT COALESCE(MAX(seq),0) FROM fills WHERE {col}=?"
            ))
            .bind(order)
            .fetch_one(&mut *c)
            .await?
        } else {
            0
        };
        sqlx::query("INSERT INTO trade_order_fee_editions VALUES(?,?,?) ON CONFLICT(order_id,after_fill) DO UPDATE SET revision=excluded.revision")
            .bind(order).bind(after).bind(rates.revision).execute(&mut *c).await?;
        sqlx::query("INSERT INTO trade_order_fees(order_id,revision) VALUES(?,?) ON CONFLICT(order_id) DO UPDATE SET revision=excluded.revision")
            .bind(order).bind(rates.revision).execute(c).await?;
    }
    Ok(())
}
#[derive(Default)]
pub(super) struct StateAtFill {
    bnb_preference: Option<i64>,
    rates: Rates,
    carry: i64,
    paid: i128,
    waived: i128,
}
fn wide(r: &SqliteRow, key: &str) -> Result<i128> {
    r.get::<&str, _>(key)
        .parse::<i128>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(|| bad("交易费用累计记录异常"))
}
pub(super) async fn participants(
    c: &mut SqliteConnection,
    buy: &str,
    sell: &str,
) -> Result<(StateAtFill, StateAtFill)> {
    let rows=sqlx::query("SELECT f.*,s.maker_ppm,s.taker_ppm,CASE WHEN s.venue='spot' THEN
        (SELECT CASE WHEN p.enabled=1 THEN p.seq END FROM bnb_fee_preferences p WHERE p.uid=o.uid ORDER BY p.seq DESC LIMIT 1)
        ELSE (SELECT CASE WHEN p.futures_enabled=1 THEN p.seq END FROM bnb_fee_preferences p WHERE p.uid=o.uid AND p.futures_enabled IS NOT NULL ORDER BY p.seq DESC LIMIT 1) END bnb_preference
        FROM trade_order_fees f JOIN trade_fee_schedules s ON s.seq=f.revision JOIN orders o ON o.id=f.order_id WHERE f.order_id IN (?,?)")
        .bind(buy).bind(sell).fetch_all(c).await?;
    let mut buyer = StateAtFill::default();
    let mut seller = StateAtFill::default();
    for r in rows {
        let t = StateAtFill {
            bnb_preference: r.get("bnb_preference"),
            rates: Rates::row(&r),
            carry: r.get("remainder"),
            paid: wide(&r, "paid")?,
            waived: wide(&r, "waived")?,
        };
        if r.get::<&str, _>("order_id") == buy {
            buyer = t;
        } else {
            seller = t;
        }
    }
    Ok((buyer, seller))
}
#[derive(Default)]
pub(super) struct Charge {
    discount: Option<bnb::Attempt>,
    pub paid: i64,
    waived: i64,
    remainder: i64,
    available: Option<i64>,
    balance_seq: Option<i64>,
}
impl StateAtFill {
    pub(super) fn reserved_slice(&self, o: &Order, q: i64) -> Result<(i64, i64)> {
        if o.venue != "perp" || o.intent == "close" || self.rates.maker.max(self.rates.taker) == 0 {
            return Ok((mul(o.reserve, q, o.left)?, 0));
        }
        let before = self.rates.buffer(&o.symbol, o.left, o.price)?;
        let after = self.rates.buffer(&o.symbol, o.left - q, o.price)?;
        ensure(o.reserve >= before, "合约委托手续费预留与冻结额不符")?;
        Ok((mul(o.reserve - before, q, o.left)?, before - after))
    }
    pub(super) async fn post(
        &self,
        c: &mut SqliteConnection,
        o: &Order,
        maker: bool,
        basis: i64,
        held: i64,
        journal: &str,
        at_ms: i64,
    ) -> Result<Charge> {
        if self.rates.revision == 0 {
            return Ok(Charge::default());
        }
        let exact = i128::from(basis) * i128::from(self.rates.rate(maker)) + i128::from(self.carry);
        let due =
            i64::try_from(exact / i128::from(DEN)).map_err(|_| bad("成交手续费超过账本上限"))?;
        let remainder = (exact % i128::from(DEN)) as i64;
        let asset = asset_for(&o.venue, &o.side, &o.symbol);
        if held != 0 {
            change(
                c,
                &o.user,
                &o.wallet,
                "USDT",
                (held, -held),
                journal,
                "成交释放预留手续费",
            )
            .await?;
        }
        let available = if o.venue == "perp" && o.intent == "close" && due > 0 {
            Some(balance(c, &o.user, &o.wallet, "USDT").await?.0)
        } else {
            None
        };
        let balance_seq = if available.is_some() {
            sqlx::query_scalar("SELECT seq FROM movements WHERE uid=? AND wallet='futures' AND asset='USDT' ORDER BY seq DESC LIMIT 1")
                .bind(&o.user).fetch_optional(&mut *c).await?
        } else {
            None
        };
        let original = available.map_or(due, |cash| cash.min(due));
        let mut discount = match self.bnb_preference {
            Some(version) if due > 0 => Some(bnb::assess(c, o, asset, due, version, at_ms).await?),
            _ => None,
        };
        let mut paid = original;
        if let Some(d) = &mut discount
            && d.immediate()
        {
            if asset == "BNB" {
                paid = d.amount;
            } else {
                paid = 0;
                d.payment =
                    bnb::pay(c, &o.user, &o.wallet, d.amount, &format!("{journal}/bnb")).await?;
            }
        }
        if paid > 0 {
            let movement =
                change_recorded(c, &o.user, &o.wallet, asset, (-paid, 0), journal, DEBIT).await?;
            change(c, POOL, TREASURY, asset, (paid, 0), journal, CREDIT).await?;
            if let Some(d) = &mut discount
                && d.immediate()
            {
                d.payment = movement;
            }
        }
        let waived = if discount.as_ref().is_some_and(bnb::Attempt::immediate) {
            0
        } else {
            due - original
        };
        Ok(Charge {
            discount,
            paid,
            waived,
            remainder,
            available,
            balance_seq,
        })
    }
    pub(super) async fn record(
        &self,
        c: &mut SqliteConnection,
        o: &Order,
        fill: i64,
        journal: &str,
        charge: &Charge,
    ) -> Result<()> {
        if self.rates.revision == 0 {
            return Ok(());
        }
        let order = &o.id;
        let eligible = charge.paid > 0
            || charge
                .discount
                .as_ref()
                .is_some_and(bnb::Attempt::immediate);
        let counted = eligible && vip::open(c, o, fill).await?;
        if charge.paid > 0 {
            xlan::settle(c, o, fill, charge.paid, charge.discount.is_some()).await?;
        }
        sqlx::query("INSERT INTO trade_fill_fees(fill_seq,order_id,revision,journal,carry_in,carry_out,paid,waived,available,balance_seq,venue,symbol) SELECT ?,?,?,?,?,?,?,?,?,?,venue,symbol FROM orders WHERE id=?")
            .bind(fill).bind(order).bind(self.rates.revision).bind(journal).bind(self.carry).bind(charge.remainder)
            .bind(charge.paid).bind(charge.waived).bind(charge.available).bind(charge.balance_seq).bind(order).execute(&mut *c).await?;
        sqlx::query("UPDATE trade_order_fees SET remainder=?,paid=?,waived=? WHERE order_id=?")
            .bind(charge.remainder)
            .bind((self.paid + i128::from(charge.paid)).to_string())
            .bind((self.waived + i128::from(charge.waived)).to_string())
            .bind(order)
            .execute(&mut *c)
            .await?;
        if let Some(d) = &charge.discount {
            d.record(c, o, fill, charge.paid).await?;
        }
        if counted {
            vip::finish(c, fill, order, None).await?;
        }
        if eligible {
            crate::invite::settle(c, fill, order).await?;
        }
        Ok(())
    }
}
pub fn asset_for<'a>(venue: &str, side: &str, symbol: &'a str) -> &'a str {
    if venue == "spot" && side == "buy" {
        symbol
    } else {
        "USDT"
    }
}
pub(crate) fn paid_amounts(r: &SqliteRow, asset: &str, charged: i128) -> Result<Vec<Value>> {
    let native = charged - wide(r, "native_offset")?;
    let bnb = wide(r, "bnb_paid")?;
    ensure(native >= 0, "手续费累计返还超过入账额")?;
    if asset == "BNB" || (native == 0 && bnb > 0) {
        return Ok(vec![json!({"asset":"BNB","amount":fmt_wide(native+bnb)})]);
    }
    let mut amounts = vec![json!({"asset":asset,"amount":fmt_wide(native)})];
    if bnb > 0 {
        amounts.push(json!({"asset":"BNB","amount":fmt_wide(bnb)}));
    }
    Ok(amounts)
}
pub(crate) fn order_summary(r: &SqliteRow) -> Result<Value> {
    let mut info = Rates {
        revision: r.get("fee_revision"),
        maker: r.get("fee_maker"),
        taker: r.get("fee_taker"),
    }
    .json();
    let asset = asset_for(r.get("venue"), r.get("side"), r.get("symbol"));
    let paid = paid_amounts(r, asset, wide(r, "fee_paid")?)?;
    info["asset"] = paid[0]["asset"].clone();
    info["paid"] = paid[0]["amount"].clone();
    if wide(r, "bnb_paid")? > 0 {
        info["paidByAsset"] = json!(paid);
    }
    info["waived"] = json!(fmt_wide(wide(r, "fee_waived")?));
    if r.get::<&str, _>("venue") == "perp" && info["asset"] != asset && wide(r, "fee_waived")? > 0 {
        info["waivedAsset"] = json!(asset);
    }
    Ok(info)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeskQuery {
    venue: String,
    symbol: String,
    before: Option<i64>,
}
pub async fn desk(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<DeskQuery>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    ensure(
        ["spot", "perp"].contains(&q.venue.as_str()) && BASES.contains(&q.symbol.as_str()),
        "未知交易市场",
    )?;
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "费率分页位置无效")?;
    let rows=sqlx::query("SELECT seq revision,* FROM trade_fee_schedules WHERE venue=? AND symbol=? AND seq<? ORDER BY seq DESC LIMIT 21")
        .bind(&q.venue).bind(&q.symbol).bind(before).fetch_all(&mut *c).await?;
    let history: Vec<_> = rows
        .iter()
        .take(20)
        .map(|r| {
            let mut v = Rates::row(r).json();
            v["atMs"] = json!(r.get::<i64, _>("at_ms"));
            v["actor"] = json!(r.get::<&str, _>("actor"));
            v
        })
        .collect();
    let next = (rows.len() > 20).then(|| history[19]["revision"].clone());
    let cash =
        sqlx::query("SELECT asset,free FROM wallets WHERE uid=? AND wallet=? ORDER BY asset")
            .bind(POOL)
            .bind(TREASURY)
            .fetch_all(&mut *c)
            .await?;
    let balances: Vec<_> = cash
        .iter()
        .map(|r| json!({"asset":r.get::<&str,_>("asset"),"amount":fmt(r.get("free"))}))
        .collect();
    Ok(Json(
        json!({"venue":q.venue,"symbol":q.symbol,"current":current(&mut c,&q.venue,&q.symbol).await?.json(),"history":history,"next":next,"balances":balances}),
    ))
}

pub async fn entries(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<DeskQuery>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    ensure(
        ["spot", "perp"].contains(&q.venue.as_str()) && BASES.contains(&q.symbol.as_str()),
        "未知交易市场",
    )?;
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "手续费成交分页位置无效")?;
    let seqs:Vec<i64>=sqlx::query_scalar("SELECT fill_seq FROM trade_fill_fees WHERE venue=? AND symbol=? AND fill_seq<? GROUP BY fill_seq ORDER BY fill_seq DESC LIMIT 21")
        .bind(&q.venue).bind(&q.symbol).bind(before).fetch_all(&mut *c).await?;
    let through = seqs
        .get(19)
        .copied()
        .or_else(|| seqs.last().copied())
        .unwrap_or(before);
    let rows=sqlx::query("SELECT x.*,bp.*,xl.id xlan_id,xl.status xlan_status,xl.delta xlan_delta,xl.refund xlan_refund,ve.id vip_id,ve.tier vip_level,vr.asset vip_asset,vr.refund vip_refund,ia.id invite_id,ia.asset invite_asset,ia.reason invite_reason,ia.friend invite_amount,ia.share invite_pct,f.taker_side,f.price,f.quantity,f.created*1000+COALESCE(f.subsecond_ms,0) at_ms,
        o.uid,o.wallet,o.side,s.maker_ppm,s.taker_ppm FROM trade_fill_fees x JOIN fills f ON f.seq=x.fill_seq
        JOIN orders o ON o.id=x.order_id JOIN trade_fee_schedules s ON s.seq=x.revision
        LEFT JOIN bnb_fee_proofs bp ON bp.bnb_fill=x.fill_seq AND bp.bnb_order=x.order_id
        LEFT JOIN xlan_settlements xl ON xl.fill_seq=x.fill_seq AND xl.order_id=x.order_id AND xl.uid=o.uid
        LEFT JOIN vip_entries ve ON ve.fill_seq=x.fill_seq AND ve.order_id=x.order_id AND ve.uid=o.uid
        LEFT JOIN vip_rebates vr ON vr.id=ve.id
    LEFT JOIN invite_awards ia ON ia.fill_seq=f.seq AND ia.order_id=o.id AND ia.guest=o.uid
        WHERE x.venue=? AND x.symbol=? AND x.fill_seq<? AND x.fill_seq>=? ORDER BY x.fill_seq DESC,o.side")
        .bind(&q.venue).bind(&q.symbol).bind(before).bind(through).fetch_all(&mut *c).await?;
    let items:Vec<_>=rows.iter().map(|r|{
        let side=r.get::<&str,_>("side");
        let maker=side!=r.get::<&str,_>("taker_side");
        let mut item=json!({"fill":r.get::<i64,_>("fill_seq").to_string(),"order":r.get::<&str,_>("order_id"),"uid":r.get::<&str,_>("uid"),"atMs":r.get::<i64,_>("at_ms"),
          "role":if maker{"maker"}else{"taker"},"side":side,"wallet":r.get::<&str,_>("wallet"),"price":fmt(r.get("price")),"quantity":fmt(r.get("quantity")),
          "asset":asset_for(&q.venue,side,&q.symbol),"ppm":r.get::<i64,_>(if maker{"maker_ppm"}else{"taker_ppm"}),
          "paid":fmt(r.get("paid")),"waived":fmt(r.get("waived")),"revision":r.get::<i64,_>("revision").to_string(),"journal":r.get::<&str,_>("journal")});
        vip::attach(r,&mut item);
        crate::invite::attach(r,&mut item);
        xlan::attach(r,&mut item);
        bnb::attach(r,&mut item,asset_for(&q.venue,side,&q.symbol),&q.venue);
        item
    }).collect();
    Ok(Json(
        json!({"venue":q.venue,"symbol":q.symbol,"items":items,"next":(seqs.len()>20).then(||through.to_string())}),
    ))
}
