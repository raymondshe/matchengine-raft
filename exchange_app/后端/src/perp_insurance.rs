use crate::{auth, core::*, position_risk::Terms, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;

pub const CAPITAL_OUT: &str = "合约保险基金注资扣款";
pub const CAPITAL_IN: &str = "合约保险基金注资";
pub const COVER_OUT: &str = "合约保险基金赔付";
pub const COVER_IN: &str = "强平保险基金到账";
pub fn bucket(symbol: &str) -> Result<&'static str> {
    match symbol {
        "BTC" | "ETH" | "BNB" => Ok("major"),
        "SOL" => Ok("sol"),
        _ => Err(bad("不支持的合约保险基金")),
    }
}
pub(crate) fn wallet_name(pool: &str) -> &'static str {
    if pool == "major" {
        "insurance:major"
    } else {
        "insurance:sol"
    }
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='perp_liquidations')",
    )
    .fetch_one(&mut *c)
    .await?;
    sqlx::raw_sql(include_str!("../perp_insurance.sql"))
        .execute(&mut *c)
        .await?;
    if !exists {
        // Old paired settlements stored the actual exit and closed time, but no tick timestamp.
        let mut cursor = 0i64;
        loop {
            let lots=sqlx::query("SELECT rowid rid,* FROM contracts NOT INDEXED WHERE rowid>? AND state='liquidated' ORDER BY rowid LIMIT 128")
                .bind(cursor).fetch_all(&mut *c).await?;
            if lots.is_empty() {
                break;
            }
            let mut records = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "INSERT INTO perp_liquidations(contract,origin,symbol,buyer,seller,side,route,mark,closed_ms,journal,trigger_quantity,trigger_long,trigger_short,paid) ",
            );
            records.push_values(&lots, |mut v, r| {
                let mark = r.get::<i64, _>("exit");
                let t = Terms::read(r);
                let equity = t.at(mark);
                let id = r.get::<&str, _>("id");
                v.push_bind(id)
                    .push_bind(id)
                    .push_bind(r.get::<&str, _>("symbol"))
                    .push_bind(r.get::<&str, _>("buyer"))
                    .push_bind(r.get::<&str, _>("seller"))
                    .push_bind(if equity.long_equity <= equity.short_equity {
                        "long"
                    } else {
                        "short"
                    })
                    .push_bind("legacy")
                    .push_bind(mark)
                    .push_bind(r.get::<i64, _>("closed") * 1000)
                    .push_bind(id)
                    .push_bind(t.quantity)
                    .push_bind(t.long_margin)
                    .push_bind(t.short_margin)
                    .push_bind(0i64);
            });
            records.build().execute(&mut *c).await?;
            cursor = lots.last().unwrap().get("rid");
        }
    }
    Ok(())
}
pub async fn capitalize(c: &mut SqliteConnection, user: &User, v: &Value) -> Result<Value> {
    user.admin()?;
    let symbol = base(v)?;
    let pool = bucket(symbol)?;
    ensure(
        v.get("asset").is_none_or(|a| a == "USDT"),
        "合约保险基金只接收 USDT",
    )?;
    let amount = number(v, "quantity")?;
    let reference = id();
    change(
        c,
        &user.id,
        "funding",
        "USDT",
        (-amount, 0),
        &reference,
        CAPITAL_OUT,
    )
    .await?;
    change(
        c,
        POOL,
        wallet_name(pool),
        "USDT",
        (amount, 0),
        &reference,
        CAPITAL_IN,
    )
    .await?;
    let after = balance(c, POOL, wallet_name(pool), "USDT").await?.0;
    sqlx::query("INSERT INTO perp_insurance_entries(ref,bucket,kind,uid,delta,balance_after,at_ms) VALUES(?,?,'capital',?,?,?,?)")
        .bind(&reference).bind(pool).bind(&user.id).bind(amount).bind(after).bind(now_ms()).execute(&mut *c).await?;
    audit(
        c,
        &user.id,
        "fund_insurance",
        &reference,
        &format!("{pool} {} USDT", fmt(amount)),
    )
    .await?;
    Ok(json!({"id":reference,"pool":pool,"amount":fmt(amount),"balance":fmt(after)}))
}
#[derive(Clone, Copy)]
pub struct Sample {
    pub mark: i64,
    pub at: i64,
    pub long: bool,
}
#[derive(Clone, Copy)]
pub struct Forced<'a> {
    pub sample: Sample,
    pub origin: &'a str,
    pub order: Option<&'a str>,
}
/// Returns the gap left after applying both posted margins. Work in wide atoms
/// so a severe price gap is still reportable even if it exceeds a wallet's width.
fn difference(q: i64, entry: i64, exit: i64, base: i64) -> (i128, i128) {
    let raw = trade::pnl_atoms(q, exit - entry);
    (raw, (raw - i128::from(base)).abs())
}
pub async fn settle(
    c: &mut SqliteConnection,
    lot: &SqliteRow,
    closed: &str,
    forced: Forced<'_>,
    q: i64,
    price: i64,
    paired: i64,
    journal: &str,
) -> Result<()> {
    let buyer = lot.get::<&str, _>("buyer");
    let seller = lot.get::<&str, _>("seller");
    let symbol = lot.get::<&str, _>("symbol");
    let (raw, gap) = difference(q, lot.get("entry"), price, paired);
    let winner = if raw > 0 { buyer } else { seller };
    let pool = bucket(symbol)?;
    let mut paid = 0;
    let mut basis = None;
    if gap > 0 && (raw < 0) == forced.sample.long {
        basis = Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE(MAX(seq),0) FROM perp_insurance_entries WHERE bucket=?",
            )
            .bind(pool)
            .fetch_one(&mut *c)
            .await?,
        );
        let wallet = wallet_name(pool);
        let cash = balance(c, POOL, wallet, "USDT").await?.0;
        paid = gap.min(i128::from(cash)) as i64;
        if paid > 0 {
            change(c, POOL, wallet, "USDT", (-paid, 0), journal, COVER_OUT).await?;
            change(c, winner, "futures", "USDT", (paid, 0), journal, COVER_IN).await?;
            sqlx::query("INSERT INTO perp_insurance_entries(ref,bucket,kind,uid,contract,delta,balance_after,at_ms) VALUES(?,?,'cover',?,?,?,?,?)")
                .bind(journal).bind(pool).bind(winner).bind(closed).bind(-paid).bind(cash-paid).bind(now_ms()).execute(&mut *c).await?;
        }
    }
    sqlx::query("INSERT INTO perp_liquidations(contract,origin,symbol,buyer,seller,side,route,mark,sample_ms,closed_ms,journal,risk_order,trigger_quantity,trigger_long,trigger_short,basis_seq,paid)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(closed).bind(forced.origin).bind(symbol).bind(buyer).bind(seller)
        .bind(if forced.sample.long{"long"}else{"short"}).bind(if forced.order.is_some(){"book"}else{"paired"})
        .bind(forced.sample.mark).bind(forced.sample.at).bind(now_ms()).bind(journal).bind(forced.order).bind(lot.get::<i64,_>("quantity")).bind(lot.get::<i64,_>("long_margin")).bind(lot.get::<i64,_>("short_margin")).bind(basis).bind(paid).execute(c).await?;
    Ok(())
}
pub const FIELDS: &str = "l.*,(SELECT q.index_price FROM perp_reference_quotes q WHERE q.symbol=l.symbol AND q.observed_ms=l.sample_ms AND q.mark_price=l.mark) reference_index,EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sandbox_bitget_quotes') bitget_source,EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dual_policy') dual_source,(SELECT run FROM perp_risk_receipts WHERE contract=l.contract) clearing_seq,c.quantity,c.entry,c.exit,c.pnl,c.long_margin,c.short_margin,(SELECT f.created*1000+COALESCE(f.subsecond_ms,0) FROM fills f WHERE f.seq=l.fill_seq) fill_ms,(SELECT COUNT(*) FROM perp_liq_cancellations x WHERE x.origin=l.origin) cancelled_orders,(SELECT COALESCE(SUM(released),0) FROM perp_liq_cancellations x WHERE x.origin=l.origin) released_orders";
const ADL_FIELDS: &str = "d.peer_origin,d.carried,d.extra_buyer,d.extra_seller,d.available,d.rank_quantity,d.rank_margin,
 (SELECT COUNT(*) FROM perp_adl_order_returns z WHERE z.execution=d.seq) adl_orders,
 (SELECT COALESCE(SUM(released),0) FROM perp_adl_order_returns z WHERE z.execution=d.seq) adl_released,
 (SELECT COUNT(*) FROM perp_adl_plan_returns z WHERE z.execution=d.seq) adl_plans,
 EXISTS(SELECT 1 FROM perp_adl_sweeps z WHERE z.seq=d.seq) adl_pending,
 peer.entry peer_entry,peer.pnl peer_pnl,peer.long_margin peer_long_margin,peer.short_margin peer_short_margin";
const READ_FROM: &str = "perp_liquidations l JOIN contracts c ON c.id=l.contract
 LEFT JOIN perp_adl_executions d ON d.seq=l.seq LEFT JOIN contracts peer ON peer.id=d.peer_closed";
const VISIBLE: &str = "(l.buyer=?2 OR l.seller=?2 OR d.extra_buyer=?2 OR d.extra_seller=?2)";

fn describe(r: &SqliteRow, uid: &str, staff: bool) -> Value {
    let q = r.get("quantity");
    let exit = r.get("exit");
    let mark = r.get("mark");
    let affected_long = r.get::<&str, _>("side") == "long";
    let adl = r.get::<Option<&str>, _>("peer_origin").is_some();
    let carried = r.get::<Option<&str>, _>("carried");
    let extra_long = r.get::<Option<&str>, _>("extra_buyer") == Some(uid);
    let extra = extra_long || r.get::<Option<&str>, _>("extra_seller") == Some(uid);
    let long = if extra {
        extra_long
    } else {
        r.get::<&str, _>("buyer") == uid
    };
    let origin_entry = r.get::<i64, _>("entry");
    let (raw, booked_gap) = difference(q, origin_entry, exit, r.get("pnl"));
    let mark_pnl = trade::pnl_atoms(q, mark - origin_entry);
    let mark_cap = trade::settlement_pnl(mark_pnl, r.get("long_margin"), r.get("short_margin"));
    let absorbed = if adl {
        (mark_pnl - i128::from(mark_cap)).abs()
    } else {
        0
    };
    let paid = r.get::<i64, _>("paid");
    let entry = if extra {
        r.get("peer_entry")
    } else {
        origin_entry
    };
    let sign = if long { 1i128 } else { -1 };
    let own_pnl = i128::from(r.get::<i64, _>(if extra { "peer_pnl" } else { "pnl" })) * sign;
    let mut v = json!({"id":r.get::<&str,_>("contract"),"origin":r.get::<&str,_>(if extra{"peer_origin"}else{"origin"}),
        "seq":r.get::<i64,_>("seq").to_string(),"symbol":r.get::<&str,_>("symbol"),
        "route":if adl{"adl"}else{r.get::<&str,_>("route")},"affectedSide":r.get::<&str,_>("side"),
        "quantity":fmt(q),"entry":fmt(entry),"exit":fmt(exit),"mark":fmt(mark),
        "markMs":r.get::<Option<i64>,_>("sample_ms"),"indexPrice":r.get::<Option<i64>,_>("reference_index").map(fmt),
        "markSource":r.get::<Option<i64>,_>("sample_ms").map(|_| if r.get::<Option<i64>,_>("reference_index").is_none(){"legacy-spot"}else if r.get::<bool,_>("dual_source"){crate::trade::dual::SOURCE}else if r.get::<bool,_>("bitget_source"){crate::trade::sandbox_perp::SOURCE}else{"usd-m-premium-index"}),"atMs":r.get::<i64,_>("closed_ms"),"fillMs":r.get::<Option<i64>,_>("fill_ms"),"fillSeq":r.get::<Option<i64>,_>("fill_seq").map(|s|s.to_string()),
        "gap":fmt_wide(booked_gap+absorbed),"covered":fmt(paid),"uncovered":fmt_wide(booked_gap-i128::from(paid))});
    if adl {
        let peer_entry = r.get::<i64, _>("peer_entry");
        let direction = if affected_long { -1i128 } else { 1 };
        v["adlAbsorbed"] = json!(fmt_wide(absorbed));
        v["profitDifference"] = json!(fmt_wide(
            (trade::pnl_atoms(q, mark - peer_entry) - trade::pnl_atoms(q, exit - peer_entry))
                * direction
        ));
        if staff {
            v["reducedAccount"] = json!(
                r.get::<Option<&str>, _>(if affected_long {
                    "extra_seller"
                } else {
                    "extra_buyer"
                })
                .unwrap_or_else(|| r.get(if affected_long { "seller" } else { "buyer" }))
            );
            v["peerOrigin"] = json!(r.get::<&str, _>("peer_origin"));
            v["availableFund"] = json!(fmt(r.get("available")));
            v["carriedContract"] = json!(carried);
        } else {
            let role = if !extra && long == affected_long {
                "liquidated"
            } else if (extra || carried.is_none()) && long != affected_long {
                "reduced"
            } else {
                "carried"
            };
            v["adlRole"] = json!(role);
            if role == "carried" {
                v["carriedContract"] = json!(carried);
            }
        }
    }
    if adl && (staff || v["adlRole"] == "reduced") {
        v["adlCancelledOrders"] = json!(r.get::<i64, _>("adl_orders"));
        v["adlReleased"] = json!(fmt(r.get("adl_released")));
        v["adlCancelledPlans"] = json!(r.get::<i64, _>("adl_plans"));
        v["adlOrdersPending"] = json!(r.get::<bool, _>("adl_pending"));
    }
    if let Some(run) = r.get::<Option<i64>, _>("clearing_seq") {
        v["clearingId"] = json!(run.to_string());
    }
    if staff || (!extra && long == affected_long) {
        v["cancelledOpenOrders"] = json!(r.get::<i64, _>("cancelled_orders"));
        v["releasedOrderMargin"] = json!(fmt(r.get("released_orders")));
    }
    if staff {
        v["buyer"] = json!(r.get::<&str, _>("buyer"));
        v["seller"] = json!(r.get::<&str, _>("seller"));
        v["journal"] = json!(r.get::<&str, _>("journal"));
        v["order"] = json!(r.get::<Option<&str>, _>("risk_order"));
    } else {
        let credit = if raw * sign > 0 { paid } else { 0 };
        let field = match (extra, long) {
            (true, true) => "peer_long_margin",
            (true, false) => "peer_short_margin",
            (false, true) => "long_margin",
            (false, false) => "short_margin",
        };
        v["side"] = json!(if long { "long" } else { "short" });
        v["margin"] = json!(fmt(r.get(field)));
        v["marginPnl"] = json!(fmt_wide(own_pnl));
        v["myCredit"] = json!(fmt(credit));
        v["realized"] = json!(fmt_wide(own_pnl + i128::from(credit)));
    }
    v
}
pub async fn support_card(
    c: &mut SqliteConnection,
    id: &str,
    owner: &str,
) -> Result<Option<Value>> {
    let sql =
        format!("SELECT {FIELDS},{ADL_FIELDS} FROM {READ_FROM} WHERE l.contract=?1 AND {VISIBLE}");
    Ok(sqlx::query(&sql).bind(id).bind(owner).fetch_optional(c).await?.map(|r|{
        let v=describe(&r,owner,false);
        json!({"state":"liquidated","asset":v["symbol"],"amount":v["quantity"],"created":r.get::<i64,_>("closed_ms")/1000,
            "route":v["route"],"entry":v["entry"],"exit":v["exit"],"mark":v["mark"],"realized":v["realized"],
            "myCredit":v["myCredit"],"adlRole":v["adlRole"],"adlAbsorbed":v["adlAbsorbed"],"uncovered":v["uncovered"],"fillSeq":v["fillSeq"]})
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FundQuery {
    symbol: String,
    before: Option<i64>,
    limit: Option<usize>,
}
fn page(limit: Option<usize>, before: Option<i64>) -> Result<(i64, usize)> {
    let n = limit.unwrap_or(20);
    let start = before.unwrap_or(i64::MAX);
    ensure((1..=100).contains(&n) && start > 0, "分页参数无效")?;
    Ok((start, n))
}
pub async fn fund(State(app): State<App>, Query(q): Query<FundQuery>) -> Result<Json<Value>> {
    let pool = bucket(&q.symbol)?;
    let (before, n) = page(q.limit, q.before)?;
    let mut tx = app.db.begin().await?;
    let cash = balance(&mut tx, POOL, wallet_name(pool), "USDT").await?.0;
    let settlement = trade::clearing::status(&mut tx, &q.symbol, None).await?;
    let rows=sqlx::query("SELECT seq,kind,delta,balance_after,at_ms FROM perp_insurance_entries WHERE bucket=? AND seq<? ORDER BY seq DESC LIMIT ?")
        .bind(pool).bind(before).bind((n+1) as i64).fetch_all(&mut *tx).await?;
    let items:Vec<_>=rows.iter().take(n).map(|r|json!({"seq":r.get::<i64,_>("seq").to_string(),"kind":r.get::<&str,_>("kind"),
        "amount":fmt(r.get("delta")),"balance":fmt(r.get("balance_after")),"atMs":r.get::<i64,_>("at_ms")})).collect();
    let next = (rows.len() > n).then(|| items[n - 1]["seq"].clone());
    Ok(Json(
        json!({"symbol":q.symbol,"pool":pool,"symbols":if pool=="major"{vec!["BTC","ETH","BNB"]}else{vec!["SOL"]},
        "asset":"USDT","balance":fmt(cash),"riskSettlement":settlement,"items":items,"next":next}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    scope: Option<String>,
    id: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let (before, n) = page(q.limit, q.before)?;
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let staff = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => false,
        "platform" if u.role == "admin" => {
            u.admin()?;
            true
        }
        "platform" => return Err(denied("需要管理员权限")),
        _ => return Err(bad("范围无效")),
    };
    let results = if let Some(id) = q.id {
        sqlx::query(&format!("SELECT {FIELDS},{ADL_FIELDS} FROM {READ_FROM} WHERE l.contract=?1 AND (?3 OR {VISIBLE})"))
            .bind(id).bind(&u.id).bind(staff).fetch_all(&mut *c).await?
    } else if staff {
        sqlx::query(&format!("SELECT {FIELDS},{ADL_FIELDS} FROM {READ_FROM} WHERE l.seq<? ORDER BY l.seq DESC LIMIT ?"))
            .bind(before).bind((n+1) as i64).fetch_all(&mut *c).await?
    } else {
        sqlx::query(&format!("WITH owned AS (SELECT seq FROM perp_liquidation_owners WHERE uid=?1 AND seq<?2 ORDER BY seq DESC LIMIT ?3)
            SELECT {FIELDS},{ADL_FIELDS} FROM {READ_FROM} WHERE l.seq IN (SELECT seq FROM owned) ORDER BY l.seq DESC"))
            .bind(&u.id).bind(before).bind((n+1)as i64).fetch_all(&mut *c).await?
    };
    let items: Vec<_> = results
        .iter()
        .take(n)
        .map(|r| describe(r, &u.id, staff))
        .collect();
    let next = (results.len() > n).then(|| items[n - 1]["seq"].clone());
    Ok(Json(
        json!({"owner":u.id,"scope":if staff{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}
