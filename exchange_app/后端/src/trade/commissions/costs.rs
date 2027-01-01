//! Read-only statement of the customer's trading fees. Costs stay in the
//! currency actually collected. Pending isolated BNB conversions are provisional.
use super::*;
use axum::extract::rejection::QueryRejection;
use chrono::{Days, NaiveDate, Utc};
use futures_util::TryStreamExt;
use ring::hmac;
use std::collections::BTreeMap;
use tokio::sync::Semaphore;

static READERS: Semaphore = Semaphore::const_new(3);
const INVALID: &str = "手续费凭证与原成交不符，请核对账本";
const REFRESH: &str = "账期、登录状态或待结算抵扣已变化，请刷新账单";
const PAGE: usize = 20;
const SHIFT: i64 = 28800;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    order: Option<String>,
    days: Option<u64>,
    end: Option<String>,
    market: Option<String>,
    symbol: Option<String>,
    asset: Option<String>,
    before: Option<String>,
}

#[derive(Default, Clone, Copy)]
struct Amounts {
    count: i64,
    pending: i64,
    provisional: i128,
    paid: i128,
    waived: i128,
    xlan: i128,
    vip: i128,
    friend: i128,
    maker: i128,
    taker: i128,
}
impl Amounts {
    fn record(&mut self, line: &Line) {
        self.count += 1;
        if line.pending {
            self.pending += 1;
            self.provisional += line.paid;
            return;
        }
        self.paid += line.paid;
        self.waived += line.waived;
        self.xlan += line.xlan;
        self.vip += line.vip;
        self.friend += line.friend;
        if line.maker {
            self.maker += line.net()
        } else {
            self.taker += line.net()
        }
    }
    fn json(self, asset: &str) -> Value {
        json!({"asset":asset,"count":self.count,"pending":self.pending,"provisional":fmt_wide(self.provisional),
        "paid":fmt_wide(self.paid),"waived":fmt_wide(self.waived),"xlanRefund":fmt_wide(self.xlan),
        "vipRefund":fmt_wide(self.vip),"friendRefund":fmt_wide(self.friend),
        "net":fmt_wide(self.maker+self.taker),"makerNet":fmt_wide(self.maker),"takerNet":fmt_wide(self.taker)})
    }
}

struct Line<'a> {
    asset: &'a str,
    standard: &'a str,
    due: i128,
    ppm: i64,
    maker: bool,
    pending: bool,
    paid: i128,
    waived: i128,
    xlan: i128,
    vip: i128,
    friend: i128,
    delta: i128,
}
impl<'a> Line<'a> {
    fn net(&self) -> i128 {
        self.paid - self.xlan - self.vip - self.friend
    }
    fn read(r: &'a SqliteRow) -> Result<Self> {
        let value = |k: &str| i128::from(r.get::<Option<i64>, _>(k).unwrap_or_default());
        let venue = r.get::<&str, _>("venue");
        let side = r.get::<&str, _>("side");
        let standard = asset_for(venue, side, r.get("symbol"));
        let maker = r
            .get::<Option<&str>, _>("taker_side")
            .ok_or_else(|| bad(INVALID))?
            != side;
        let ppm = r.get::<i64, _>(if maker { "maker_ppm" } else { "taker_ppm" });
        let basis = if venue == "spot" && side == "buy" {
            value("quantity")
        } else {
            value("price") * value("quantity") / i128::from(SCALE)
        };
        let exact = basis * i128::from(ppm) + value("carry_in");
        let due = exact / i128::from(DEN);
        let bnb = r.get::<Option<&str>, _>("bnb_state");
        let pending = bnb == Some("pending");
        let applied = bnb == Some("applied");
        let paid = if applied { value("bnb") } else { value("paid") };
        let asset = if applied { "BNB" } else { standard };
        let waived = value("waived");
        let xlan = value("xlan_refund");
        let vip = value("vip_refund");
        let friend = value("friend_refund");
        let delta = value("token_delta");
        ensure(
            due > 0
                && exact % i128::from(DEN) == value("carry_out")
                && (bnb.is_none() || value("normal") == due)
                && if applied {
                    waived == 0
                        && paid > 0
                        && xlan == 0
                        && delta == 0
                        && bnb::converted(
                            r.get("normal"),
                            r.get("asset_rate"),
                            r.get("bnb_rate"),
                            venue,
                        ) == Some(r.get("bnb"))
                } else {
                    paid + waived == due
                },
            INVALID,
        )?;
        ensure(
            (!pending
                || (r.get::<&str, _>("wallet").starts_with("margin:")
                    && waived == 0
                    && xlan == 0
                    && vip == 0
                    && friend == 0
                    && delta == 0))
                && (delta < 0) == (xlan > 0)
                && xlan <= paid
                && vip <= paid - xlan
                && friend <= paid - xlan - vip,
            INVALID,
        )?;
        if r.get::<Option<&str>, _>("xlan_id").is_some() {
            ensure(
                value("xlan_paid") == value("paid") && r.get::<&str, _>("xlan_asset") == standard,
                INVALID,
            )?;
        }
        if r.get::<Option<&str>, _>("vip_id").is_some() && !pending {
            ensure(
                r.get::<Option<&str>, _>("vip_asset") == Some(asset)
                    && value("vip_basis") == paid - xlan,
                INVALID,
            )?;
        }
        if let Some(a) = r.get::<Option<&str>, _>("friend_asset") {
            ensure(
                a == asset && value("friend_basis") == paid - xlan - vip,
                INVALID,
            )?;
        }
        Ok(Self {
            asset,
            standard,
            due,
            ppm,
            maker,
            pending,
            paid,
            waived,
            xlan,
            vip,
            friend,
            delta,
        })
    }
    fn item(&self, r: &SqliteRow) -> Value {
        json!({"fill":r.get::<i64,_>("seq").to_string(),"atMs":r.get::<i64,_>("at_ms"),
       "order":r.get::<&str,_>("id"),"market":r.get::<&str,_>("market"),"symbol":r.get::<&str,_>("symbol"),
       "side":r.get::<&str,_>("side"),"intent":r.get::<&str,_>("intent"),"role":if self.maker{"maker"}else{"taker"},
       "quantity":fmt(r.get("quantity")),"price":fmt(r.get("price")),
       "ratePpm":self.ppm,"revision":r.get::<i64,_>("revision").to_string(),"carryIn":r.get::<i64,_>("carry_in"),
       "standardAsset":self.standard,"standardFee":fmt_wide(self.due),
       "bnbState":r.get::<Option<&str>,_>("bnb_state"),"asset":self.asset,"pending":self.pending,
       "paid":fmt_wide(self.paid),"waived":fmt_wide(self.waived),
       "xlanRefund":fmt_wide(self.xlan),"vipRefund":fmt_wide(self.vip),"friendRefund":fmt_wide(self.friend),
       "xlanDelta":fmt_wide(self.delta),"xlanId":r.get::<Option<&str>,_>("xlan_id"),
       "vipId":r.get::<Option<&str>,_>("vip_id"),"inviteId":r.get::<Option<&str>,_>("invite_id"),
       "net":(!self.pending).then(||fmt_wide(self.net()))})
    }
}

// Date reads use the private account tick index. A specific order uses the
// fee journal's order index, so older orders do not require an account scan.
const COLUMNS:&str="SELECT f.seq,f.created,f.created*1000+COALESCE(f.subsecond_ms,0) at_ms,f.venue,f.symbol,f.taker_side,f.quantity,f.price,
  o.id,o.wallet,o.side,o.intent,CASE WHEN o.venue='perp' THEN 'perp' WHEN o.wallet='spot' THEN 'spot' ELSE 'margin' END market,
  x.revision,x.paid,x.waived,x.carry_in,x.carry_out,s.maker_ppm,s.taker_ppm,
  b.state bnb_state,b.normal,b.bnb,b.bnb_rate,b.asset_rate,
  l.id xlan_id,l.delta token_delta,l.refund xlan_refund,l.asset xlan_asset,l.paid xlan_paid,
  v.id vip_id,w.asset vip_asset,w.basis vip_basis,w.refund vip_refund,
  i.id invite_id,i.asset friend_asset,i.basis friend_basis,i.friend friend_refund ";
const BY_DAY: &str = "FROM account_ticks t INDEXED BY account_ticks_owner_date
  CROSS JOIN fills f ON f.seq=t.seq
  CROSS JOIN orders o ON o.id=CASE t.side WHEN 'buy' THEN f.buy ELSE f.sell END AND o.uid=t.uid
  CROSS JOIN trade_fill_fees x ON x.fill_seq=t.seq AND x.order_id=o.id ";
const BY_ORDER: &str = "FROM trade_fill_fees x INDEXED BY trade_fees_by_order
  CROSS JOIN orders o ON o.id=x.order_id
  CROSS JOIN fills f ON f.seq=x.fill_seq ";
const LINKS: &str = "JOIN trade_fee_schedules s ON s.seq=x.revision
  LEFT JOIN bnb_fee_fills b ON b.fill_seq=x.fill_seq AND b.order_id=x.order_id AND b.uid=o.uid
  LEFT JOIN xlan_settlements l ON l.fill_seq=x.fill_seq AND l.order_id=x.order_id AND l.uid=o.uid
  LEFT JOIN vip_entries v ON v.fill_seq=x.fill_seq AND v.order_id=x.order_id AND v.uid=o.uid
  LEFT JOIN vip_rebates w ON w.id=v.id
  LEFT JOIN invite_awards i ON i.fill_seq=x.fill_seq AND i.order_id=x.order_id AND i.guest=o.uid ";
const FILTER:&str=" AND (x.paid>0 OR x.waived>0 OR b.state='applied')
  AND (?5='all' OR ?5=CASE WHEN o.venue='perp' THEN 'perp' WHEN o.wallet='spot' THEN 'spot' ELSE 'margin' END) AND (?6='all' OR o.symbol=?6)
  AND (?7='all' OR ?7=CASE WHEN b.state='applied' THEN 'BNB' WHEN o.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END) ";

fn statement(order: bool) -> String {
    let source = if order { BY_ORDER } else { BY_DAY };
    let predicate = if order {
        "WHERE o.uid=?1 AND x.order_id=?2 AND ?3=0 AND x.fill_seq<=?4"
    } else {
        "WHERE t.uid=?1 AND t.created>=?2 AND t.created<?3 AND t.seq<=?4"
    };
    let suffix = if order {
        "AND (f.created,f.seq,o.side)<(?8,?9,?10) ORDER BY f.created DESC,f.seq DESC,o.side DESC"
    } else {
        "AND (t.created,t.seq,t.side)<(?8,?9,?10) ORDER BY t.created DESC,t.seq DESC,t.side DESC"
    };
    format!("{COLUMNS}{source}{LINKS}{predicate}{FILTER}{suffix}")
}

#[derive(Default)]
struct Summary {
    totals: BTreeMap<String, Amounts>,
    earned: i128,
    spent: i128,
}
impl Summary {
    fn record(&mut self, line: &Line) {
        if let Some(amounts) = self.totals.get_mut(line.asset) {
            amounts.record(line)
        } else {
            let mut amounts = Amounts::default();
            amounts.record(line);
            self.totals.insert(line.asset.to_owned(), amounts);
        }
        self.earned += line.delta.max(0);
        self.spent += (-line.delta).max(0);
    }
    fn json(self) -> Value {
        json!({"earned":fmt_wide(self.earned),"spent":fmt_wide(self.spent),
        "currencies":self.totals.into_iter().map(|(asset,t)|t.json(&asset)).collect::<Vec<_>>()})
    }
}

// Service case receipts are scoped to one owned order. They never convey
// account-wide totals or other trades, counterparties or referral identities.
pub(crate) async fn order_receipt(
    c: &mut SqliteConnection,
    owner: &str,
    order: &str,
) -> Result<Option<Value>> {
    let sql = format!(
        "{COLUMNS}{BY_ORDER}{LINKS}WHERE o.uid=?1 AND x.order_id=?2 AND (x.paid>0 OR x.waived>0 OR b.state='applied')"
    );
    let mut rows = sqlx::query(&sql).bind(owner).bind(order).fetch(c);
    let mut totals = Summary::default();
    while let Some(r) = rows.try_next().await? {
        totals.record(&Line::read(&r)?);
    }
    Ok((!totals.totals.is_empty()).then(|| totals.json()))
}

type Edge = (i64, i64, String);

pub async fn report(
    State(a): State<App>,
    h: HeaderMap,
    query: std::result::Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let Query(q) = query.map_err(|_| bad("请核对手续费账单查询条件"))?;
    let who: &str = match (q.scope.as_deref().unwrap_or("mine"), q.uid.as_deref()) {
        ("mine", None) if u.role == "customer" => &u.id,
        ("platform", Some(id)) => {
            u.admin()?;
            ensure(
                !id.is_empty()
                    && id.len() <= 96
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND role='customer')",
                    )
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?,
                "请填写有效的顾客 UID",
            )?;
            id
        }
        _ => return Err(denied("仅本人或指定顾客的管理员可查询交易费用")),
    };
    auth::rate(&a, format!("fee-costs:{}", u.id), 90)?;
    let _slot = READERS
        .try_acquire()
        .map_err(|_| unavailable("账单查询繁忙，请稍后重试"))?;
    let order = q.order.as_deref();
    let market = q.market.as_deref().unwrap_or("all");
    let symbol = q.symbol.as_deref().unwrap_or("all");
    let asset = q.asset.as_deref().unwrap_or("all");
    ensure(
        matches!(market, "all" | "spot" | "margin" | "perp")
            && (symbol == "all" || BASES.contains(&symbol))
            && (matches!(asset, "all" | "USDT") || BASES.contains(&asset)),
        "请核对市场、交易对和扣费币种",
    )?;
    let days = q.days.unwrap_or(30);
    let today = chrono::DateTime::<Utc>::from_timestamp(now() + SHIFT, 0)
        .ok_or_else(|| bad("账期日期无效"))?
        .date_naive();
    let end = if let Some(raw) = q.end.as_deref() {
        let d = NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| bad("账期日期无效"))?;
        ensure(
            d.to_string() == raw && d <= today && raw.len() == 10 && raw >= "2009-01-03",
            "账期截止日期无效",
        )?;
        d
    } else {
        today
    };
    ensure((1..=90).contains(&days), "账期最多 90 天")?;
    let start = end
        .checked_sub_days(Days::new(days - 1))
        .ok_or_else(|| bad("账期日期无效"))?;
    let lower = start.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() - SHIFT;
    let upper = lower + days as i64 * 86400;
    if let Some(id) = order {
        ensure(
            q.days.is_none()
                && q.end.is_none()
                && !id.is_empty()
                && id.len() <= 64
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM orders WHERE uid=? AND id=?)",
                )
                .bind(who)
                .bind(id)
                .fetch_one(&mut *tx)
                .await?,
            "请使用本账户的委托编号独立查询",
        )?;
    }
    let period = order
        .is_none()
        .then(|| json!({"start":start.to_string(),"end":end.to_string(),"days":days}));
    let filters = json!({"owner":who,"order":order,"market":market,"symbol":symbol,"asset":asset,"period":period});
    let (high, edge, tag) = if let Some(cursor) = q.before.as_deref() {
        let parts: Vec<&str> = cursor.split('.').collect();
        ensure(
            cursor.len() <= 160 && parts.len() == 5 && matches!(parts[3], "buy" | "sell"),
            REFRESH,
        )?;
        let n = |s: &str| {
            s.parse::<i64>()
                .ok()
                .filter(|v| *v > 0 && v.to_string() == s)
                .ok_or_else(|| bad(REFRESH))
        };
        (
            n(parts[0])?,
            (n(parts[1])?, n(parts[2])?, parts[3].to_string()),
            Some(parts[4]),
        )
    } else {
        let high: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM account_ticks WHERE uid=?")
                .bind(who)
                .fetch_one(&mut *tx)
                .await?;
        (high, (i64::MAX, i64::MAX, "sell".to_owned()), None)
    };
    // At a pinned fill boundary the only mutable charge is a pending margin
    // conversion. It can leave that state once, but no new one can enter it.
    let waiting:i64=sqlx::query_scalar("SELECT COUNT(*) FROM bnb_fee_fills INDEXED BY bnb_fee_pending WHERE state='pending' AND uid=? AND fill_seq<=?").bind(who).bind(high).fetch_one(&mut *tx).await?;
    let secret = auth::secret(&h)?;
    let seal = |e: &Edge| {
        serde_json::to_vec(&(
            "fee-costs/1",
            a.environment(),
            &secret,
            &u.id,
            &filters,
            high,
            waiting,
            e,
        ))
        .map_err(|_| bad(REFRESH))
    };
    if let Some(mac) = tag {
        ensure(
            hmac::verify(
                &a.market_cursor_key,
                &seal(&edge)?,
                &hex::decode(mac).unwrap_or_default(),
            )
            .is_ok(),
            REFRESH,
        )?;
    }
    let sql = statement(order.is_some());
    let request = sqlx::query(&sql).bind(who);
    let request = if let Some(id) = order {
        request.bind(id).bind(0i64)
    } else {
        request.bind(lower).bind(upper)
    };
    let mut rows = request
        .bind(high)
        .bind(market)
        .bind(symbol)
        .bind(asset)
        .bind(edge.0)
        .bind(edge.1)
        .bind(&edge.2)
        .fetch(&mut *tx);
    let mut items = Vec::new();
    let mut last = None;
    let mut more = false;
    let mut totals = Summary::default();
    while let Some(r) = rows.try_next().await? {
        if items.len() == PAGE {
            more = true;
            if tag.is_some() {
                break;
            }
        }
        let line = Line::read(&r)?;
        if tag.is_none() {
            totals.record(&line);
        }
        if items.len() < PAGE {
            last = Some((r.get("created"), r.get("seq"), r.get("side")));
            items.push(line.item(&r));
        }
    }
    drop(rows);
    tx.commit().await?;
    let next = if more {
        let e = last.ok_or_else(|| bad(REFRESH))?;
        let mac = hex::encode(hmac::sign(&a.market_cursor_key, &seal(&e)?).as_ref());
        Some(format!("{}.{}.{}.{}.{}", high, e.0, e.1, e.2, mac))
    } else {
        None
    };
    let summary = tag.is_none().then(|| totals.json());
    Ok(Json(
        json!({"filters":filters,"summary":summary,"items":items,"next":next}),
    ))
}
