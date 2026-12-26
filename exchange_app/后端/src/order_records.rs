use crate::{auth, core::*, order_fills};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub(crate) mod drawings;
mod history;
pub use history::{executions, history};

/// The customer's selected reference is retained for chart navigation. Only the
/// approved limit and the matching book determine execution.
pub struct ChartPrice<'a> {
    source: &'a str,
    interval: &'a str,
    open_ms: i64,
    field: &'a str,
    price: i64,
    execution: Option<(i64, i64, &'a str)>,
    drawing: Option<drawings::Anchor<'a>>,
}
impl<'a> ChartPrice<'a> {
    pub async fn read(c: &mut SqliteConnection, body: &Value, value: &'a Value) -> Result<Self> {
        let source = text(value, "source", 20)?;
        let interval = text(value, "interval", 4)?;
        crate::candles::period(interval)?;
        let field = choice(
            value,
            "field",
            &[
                "open",
                "high",
                "low",
                "close",
                "cursor",
                "execution",
                "drawing",
            ],
        )?;
        let open_ms = value["openTime"]
            .as_i64()
            .ok_or_else(|| bad("取价 K 线时间无效"))?;
        let symbol = text(body, "symbol", 8)?;
        let venue = text(body, "venue", 8)?;
        let supported = match source {
            "venue-spot" => venue == "spot",
            "venue-perp" => venue == "perp",
            "venue-mark" | "venue-index" => venue == "perp",
            "venue-margin-mark" => {
                venue == "spot"
                    && crate::margin::Market::get(symbol)
                        .is_ok_and(|m| body["wallet"] == "margin" || body["wallet"] == m.wallet)
            }
            "spot" => true,
            "mark" | "mark-archive" => venue == "perp" && interval != "1s",
            _ => false,
        };
        ensure(
            supported && text(value, "symbol", 24)? == format!("{symbol}USDT"),
            "取价与委托市场不一致",
        )?;
        ensure(
            (1230739200000..=now_ms()).contains(&open_ms) && open_ms % 1000 == 0,
            "取价 K 线时间无效",
        )?;
        let price = number(value, "price")?;
        ensure(
            (field == "drawing") == value.get("drawing").is_some(),
            "画线取价须附原始锚点",
        )?;
        let drawing = value
            .get("drawing")
            .map(|v| drawings::Anchor::read(v, open_ms, interval))
            .transpose()?;
        ensure(price == number(body, "price")?, "图上取价与确认价格不一致")?;
        ensure(
            (field == "execution") == value.get("execution").is_some(),
            "成交取价须附来源成交记录",
        )?;
        let execution = if let Some(e) = value.get("execution") {
            ensure(
                field == "execution" && (source == "venue-spot" || source == "venue-perp"),
                "成交取价须来自本站对应市场",
            )?;
            let id = text(e, "seq", 19)?;
            let seq = id
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == id)
                .ok_or_else(|| bad("来源成交编号无效"))?;
            let precision = choice(e, "precision", &["s", "ms"])?;
            let (time,part): (i64,Option<i64>)=sqlx::query_as("SELECT created,subsecond_ms FROM fills WHERE seq=? AND venue=? AND symbol=? AND price=?")
                .bind(seq).bind(venue).bind(symbol).bind(price).fetch_optional(&mut *c).await?
                .ok_or_else(||bad("来源成交与交易对或价格不符"))?;
            let at = time * 1000 + part.unwrap_or(0);
            let (begin, end) = crate::candle_trades::window(open_ms, interval)?;
            ensure(
                (begin..end).contains(&time)
                    && e["atMs"].as_i64() == Some(at)
                    && (precision == "ms") == part.is_some(),
                "来源成交时间、精度或 K 线周期不符",
            )?;
            Some((seq, at, precision))
        } else {
            None
        };
        Ok(Self {
            source,
            interval,
            open_ms,
            field,
            price,
            execution,
            drawing,
        })
    }

    pub fn receipt(&self, symbol: &str) -> Value {
        let mut origin = json!({
            "source": self.source, "interval": self.interval, "openTime": self.open_ms,
            "field": self.field, "price": fmt(self.price), "symbol": format!("{symbol}USDT")
        });
        if let Some(anchor) = &self.drawing {
            origin["drawing"] = anchor.json();
        }
        if let Some((seq, at, precision)) = self.execution {
            origin["execution"] =
                json!({"seq": seq.to_string(), "atMs": at, "precision": precision});
        }
        origin
    }
    pub async fn save(self, c: &mut SqliteConnection, order_id: &str) -> Result<()> {
        sqlx::query("INSERT INTO order_chart_origins(order_id,source,interval,open_ms,field,price) VALUES(?,?,?,?,?,?)")
            .bind(order_id).bind(self.source).bind(self.interval).bind(self.open_ms)
            .bind(if self.execution.is_some() || self.drawing.is_some() {"cursor"}else{self.field}).bind(self.price).execute(&mut *c).await?;
        if let Some(anchor) = self.drawing {
            anchor.save(c, order_id).await?;
        }
        if let Some((seq, at, precision)) = self.execution {
            sqlx::query("INSERT INTO order_chart_executions(order_id,fill_seq,at_ms,precision) VALUES(?,?,?,?)")
                .bind(order_id).bind(seq).bind(at).bind(precision).execute(c).await?;
        }
        Ok(())
    }
}

pub(crate) const REPORT:&str="SELECT o.*,m.mode price_match,g.snapshot spot_peg,COALESCE(g.amendment,0) peg_revision,COALESCE(x.revision,0) fee_revision,
    COALESCE(s.maker_ppm,0) fee_maker,COALESCE(s.taker_ppm,0) fee_taker,COALESCE(x.paid,'0') fee_paid,COALESCE(x.waived,'0') fee_waived,
    COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid,
    CASE WHEN o.expired_ms IS NOT NULL AND o.venue='spot' THEN
     (SELECT COALESCE(e.amount,0) FROM spot_deadline_releases r LEFT JOIN margin_loan_events e ON r.repayment=e.reference WHERE r.order_id=o.id) END expiry_repaid,
    (SELECT proof FROM order_limit_receipts p WHERE p.owner=o.uid AND p.id=o.id) order_capacity
    FROM deadline_orders o LEFT JOIN order_price_matches m ON m.order_id=o.id AND m.revision=o.amend_seq
    LEFT JOIN spot_peg_orders g ON g.order_id=o.id LEFT JOIN trade_order_fees x ON x.order_id=o.id LEFT JOIN trade_fee_schedules s ON s.seq=x.revision
    LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=o.id";
pub(crate) fn details(r: &SqliteRow) -> Result<Value> {
    let quantity: i64 = r.get("quantity");
    let remaining: i64 = r.get("remaining");
    let mut item = json!({
        "id": r.get::<&str,_>("id"), "seq": r.get::<i64,_>("seq").to_string(),
        "venue":r.get::<&str,_>("venue"), "wallet":r.get::<&str,_>("wallet"),
        "symbol":r.get::<&str,_>("symbol"), "side":r.get::<&str,_>("side"),
        "sideEffectType":r.get::<&str,_>("margin_effect"),"autoRepayAtCancel":r.get::<bool,_>("repay_on_cancel"),"borrowReserve":fmt(r.get("borrow_reserve")),
        "type":r.get::<&str,_>("kind"), "timeInForce":r.get::<&str,_>("time_in_force"),
        "intent":r.get::<&str,_>("intent"), "leverage":r.get::<i64,_>("lev"),
        "contract":r.get::<&str,_>("contract_id"), "state":r.get::<&str,_>("state"),
        "price":fmt(r.get("price")), "quantity":fmt(quantity), "filled":fmt(quantity-remaining-r.get::<i64,_>("stp_prevented")),"preventedQuantity":fmt(r.get("stp_prevented")),"selfTradePreventionMode":r.get::<Option<&str>,_>("stp_mode"),
        "remaining":fmt(remaining), "reserve":fmt(r.get("reserve")), "created":r.get::<i64,_>("created"),
        "revision":r.get::<i64,_>("amend_seq").to_string()
    });
    if let Some(end) = r.get::<Option<i64>, _>("good_till_ms") {
        item["timeInForce"] = json!("GTD");
        item["goodTillDate"] = json!(end);
        if let Some(at) = r.get::<Option<i64>, _>("expired_ms") {
            item["expiry"] = json!({"atMs":at,"quantity":fmt(r.get("expired_quantity")),"released":fmt(r.get("expiry_release"))});
            if item["venue"] == "spot" {
                item["expiry"]["asset"] = if item["side"] == "buy" {
                    json!("USDT")
                } else {
                    item["symbol"].clone()
                };
                item["expiry"]["repaid"] = json!(fmt(r
                    .get::<Option<i64>, _>("expiry_repaid")
                    .ok_or_else(|| bad("定时解冻凭证缺失"))?));
            }
        }
    }
    if let Some(mode) = r.try_get::<Option<&str>, _>("price_match").ok().flatten() {
        item["priceMatch"] = json!(mode);
    }
    if let Some(raw) = r.get::<Option<&str>, _>("spot_peg") {
        item["spotPeg"] = crate::trade::price_match::read_snapshot(raw)?;
        item["pegRevision"] = json!(r.get::<i64, _>("peg_revision").to_string());
    }
    if r.get::<i64, _>("iceberg_qty") > 0 {
        item["iceberg"] = crate::trade::iceberg::summary(r);
    }
    item["commission"] = crate::trade::commissions::order_summary(r)?;
    if let Some(proof) = r.get::<Option<&str>, _>("order_capacity") {
        item["orderCapacity"] = serde_json::from_str(proof).map_err(|_| bad("委托名额回执损坏"))?;
    }
    Ok(item)
}

pub fn format_deadlines(rows: &mut [Value]) {
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        row.remove("iceberg_turn");
        if row.get("iceberg_qty").is_none_or(|v| v == "0") {
            row.remove("iceberg_qty");
            row.remove("book_left");
        } else if row.get("state").is_none_or(|s| s != "open") {
            row.insert("book_left".into(), json!("0"));
        }
        if row.get("good_till_ms").is_some_and(Value::is_number) {
            row.insert("time_in_force".into(), json!("GTD"));
        }
        for key in [
            "good_till_ms",
            "expired_ms",
            "expired_quantity",
            "expiry_release",
            "expiry_repaid",
            "grid_id",
            "grid_cell",
            "scaled_id",
            "scaled_level",
            "price_match",
        ] {
            if row.get(key).is_some_and(Value::is_null) {
                row.remove(key);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    order: String,
    fill: Option<i64>,
    before: Option<i64>,
    limit: Option<usize>,
    #[serde(rename = "pricingRevision")]
    pricing_revision: Option<i64>,
}

pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Receipt>,
) -> Result<Json<Value>> {
    ensure(!q.order.is_empty() && q.order.len() <= 64, "委托编号无效")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let row = sqlx::query(&format!("{REPORT} WHERE o.id=? AND o.uid=?"))
        .bind(&q.order)
        .bind(&u.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| bad("没有可查询的委托"))?;
    let mut detail = details(&row)?;
    if detail["iceberg"].is_object() {
        detail["iceberg"]["refills"] = crate::trade::iceberg::refills(&mut tx, &q.order).await?;
    }
    if let Some((id, level, proof)) = sqlx::query_as::<_, (String, i64, String)>(
        "SELECT batch,level,capacity FROM scaled_legs WHERE child=?",
    )
    .bind(&q.order)
    .fetch_optional(&mut *tx)
    .await?
    {
        detail["scaled"] = json!({"id":id,"level":level});
        detail["orderCapacity"] =
            serde_json::from_str(&proof).map_err(|_| bad("分档名额记录损坏"))?;
    }
    if let Some((id, cell, leg)) = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT plan,cell,leg FROM spot_grid_legs WHERE child=?",
    )
    .bind(&q.order)
    .fetch_optional(&mut *tx)
    .await?
    {
        detail["grid"] = json!({"id":id,"cell":cell,"leg":leg});
    }
    if let Some((id, leg)) = sqlx::query_as::<_, (String, i64)>(
        "SELECT plan,json_extract(data,'$.first') FROM twap_events WHERE child=?",
    )
    .bind(&q.order)
    .fetch_optional(&mut *tx)
    .await?
    {
        detail["twap"] = json!({"id":id,"first":leg});
    }
    let conditional: Option<String> =
        sqlx::query_scalar("SELECT id FROM perp_conditional_orders WHERE uid=? AND child=?")
            .bind(&u.id)
            .bind(&q.order)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(parent) = conditional {
        detail["conditionalId"] = json!(parent);
    }
    if let Some(sizing) = crate::trade::balance_size::detail(&mut tx, &q.order).await? {
        detail["balanceSizing"] = sizing;
    }
    if row.get::<&str, _>("venue") == "perp"
        && let Some(terms) =
            crate::position_exits::entry::reports::detail(&mut tx, &q.order).await?
    {
        detail["entryExit"] = terms;
    }
    if crate::margin::Market::wallet(row.get("wallet")).is_some()
        && let Some(facts) =
            crate::spot_conditions::credit::order_receipt(&mut tx, &u.id, &q.order, true).await?
    {
        detail["marginCondition"] = facts;
    }
    if row.get::<&str, _>("venue") == "spot"
        && row.get::<&str, _>("kind") == "market"
        && let Some(q) = crate::trade::quote_market::detail(&mut tx, &q.order).await?
    {
        detail["quoteOrder"] = q;
    }
    let current: i64 = row.get("amend_seq");
    let selected = q.pricing_revision.unwrap_or(current);
    ensure(
        selected >= 0 && (q.pricing_revision.is_none() || q.fill.is_none()),
        "盘口取价版本无效",
    )?;
    let snapshots:Vec<(i64,String)>=sqlx::query_as("SELECT revision,snapshot FROM order_price_matches WHERE order_id=? AND revision IN (0,?,?)")
        .bind(&q.order).bind(current).bind(selected).fetch_all(&mut *tx).await?;
    let mut selected_pricing = None;
    for (revision, raw) in snapshots {
        let quote = crate::trade::price_match::read_snapshot(&raw)?;
        if revision == 0 && revision != current {
            detail["initialPricing"] = quote.clone();
        }
        if revision == current {
            detail["priceMatch"] = quote["priceMatch"].clone();
            detail["pricing"] = quote.clone();
        }
        if Some(revision) == q.pricing_revision {
            selected_pricing = Some(quote);
        }
    }
    if q.pricing_revision == Some(row.get::<i64, _>("peg_revision"))
        && detail["spotPeg"].is_object()
    {
        selected_pricing = Some(detail["spotPeg"].clone());
    }
    ensure(
        q.pricing_revision.is_none() || selected_pricing.is_some(),
        "没有相应版本的盘口取价",
    )?;
    let protected: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prevented_matches WHERE taker=?1 OR maker=?1)",
    )
    .bind(&q.order)
    .fetch_one(&mut *tx)
    .await?;
    detail["hasPrevention"] = json!(protected);
    if row.get::<&str, _>("venue") == "spot"
        && let Some(list) = crate::spot_conditions::lists::detail(&mut tx, &q.order).await?
    {
        detail["followUp"] = list;
    }
    if let Some(origin) = sqlx::query("SELECT p.*,e.fill_seq,e.at_ms,e.precision FROM order_chart_origins p LEFT JOIN order_chart_executions e USING(order_id) WHERE p.order_id=?")
        .bind(&q.order)
        .fetch_optional(&mut *tx)
        .await?
    {
        detail["chartPrice"] = json!({"source":origin.get::<&str,_>("source"),"interval":origin.get::<&str,_>("interval"),
            "openTime":origin.get::<i64,_>("open_ms"),"field":origin.get::<&str,_>("field"),"price":fmt(origin.get("price")),
            "symbol":format!("{}USDT",row.get::<&str,_>("symbol"))});
        if let Some(seq)=origin.get::<Option<i64>,_>("fill_seq"){
            detail["chartPrice"]["field"]=json!("execution");
            detail["chartPrice"]["execution"]=json!({"seq":seq.to_string(),"atMs":origin.get::<i64,_>("at_ms"),"precision":origin.get::<&str,_>("precision")});
        }
    }
    if detail["chartPrice"]["field"] == "cursor"
        && let Some(origin) = drawings::detail(&mut tx, &q.order).await?
    {
        detail["chartPrice"] = origin;
    }
    let (after, through) = if let Some(seq) = q.fill {
        ensure(seq > 0 && q.before.is_none(), "成交定位参数无效")?;
        (seq - 1, seq)
    } else {
        (0, i64::MAX)
    };
    let (mut items, next) = order_fills::page(
        &mut tx,
        &q.order,
        row.get("side"),
        after,
        through,
        q.before,
        q.limit.unwrap_or(20),
    )
    .await?;
    ensure(q.fill.is_none() || items.len() == 1, "没有可查询的本单成交")?;
    if crate::margin::Market::wallet(row.get("wallet")).is_some()
        && let Some(fill) = q.fill
    {
        let payments=sqlx::query("WITH linked AS (SELECT event FROM spot_margin_events WHERE fill_seq=?1
            UNION SELECT event FROM spot_margin_allocations WHERE fill_seq=?1)
            SELECT e.reference,e.asset,e.source,e.amount,e.principal_part,e.interest_part
            FROM linked JOIN margin_loan_events e ON e.seq=linked.event WHERE e.order_id=?2 AND e.uid=?3 ORDER BY e.seq")
            .bind(fill).bind(&q.order).bind(&u.id).fetch_all(&mut *tx).await?;
        if !payments.is_empty() {
            items[0]["marginRepayments"]=json!(payments.iter().map(|e| json!({
                "id":e.get::<&str,_>("reference"),"source":e.get::<&str,_>("source"),"asset":e.get::<&str,_>("asset"),
                "amount":fmt(e.get("amount")),"principal":fmt(e.get("principal_part")),"interest":fmt(e.get("interest_part"))
            })).collect::<Vec<_>>());
        }
    }
    let filled = row.get::<i64, _>("quantity")
        - row.get::<i64, _>("remaining")
        - row.get::<i64, _>("stp_prevented");
    if row.get::<&str, _>("venue") == "perp" && row.get::<&str, _>("intent") == "close" {
        detail["closeSettlement"] =
            crate::perp_close::summary(&mut tx, Some(&app), &q.order, filled).await?;
    }
    if row.get::<&str, _>("venue") == "perp"
        && row.get::<&str, _>("kind") == "market"
        && let Some(id) = sqlx::query_scalar::<_, String>(
            "SELECT id FROM position_reversals WHERE uid=?1 AND (close_order=?2 OR open_order=?2)",
        )
        .bind(&u.id)
        .bind(&q.order)
        .fetch_optional(&mut *tx)
        .await?
    {
        detail["reversal"] = json!(id);
    }
    if row.get::<&str, _>("venue") == "perp" && row.get::<&str, _>("kind") == "market"
        && let Some(id) = sqlx::query_scalar::<_,String>("SELECT reduction FROM position_reduce_orders o JOIN position_reductions r ON r.id=o.reduction WHERE r.uid=? AND o.order_id=?")
            .bind(&u.id).bind(&q.order).fetch_optional(&mut *tx).await?
    {
        detail["reduction"] = json!(id);
    }
    let summary = order_fills::summary(&app, &mut tx, &q.order, row.get("side"), filled).await?;
    tx.commit().await?;
    let mut report = json!({"owner":u.id,"order":q.order,"detail":detail,"executionSummary":summary,"items":items,"next":next,"serverTime":now_ms()});
    if let Some(quote) = selected_pricing {
        report["pricing"] = quote;
        report["pricingRevision"] = json!(selected.to_string());
    }
    Ok(Json(report))
}

fn submission(body: &Value) -> Result<String> {
    ensure(
        matches!(
            text(body, "kind", 40)?,
            "order"
                | "balance_order"
                | "iceberg_order"
                | "spot_peg_order"
                | "spot_trailing_list"
                | "spot_peg_list"
                | "spot_order_list"
                | "perp_entry_order"
                | "perp_conditional"
                | "cancel_perp_conditional"
                | "cancel_order"
        ),
        "此处只核对下单和撤单请求",
    )?;
    Ok(digest(body.to_string().as_bytes()))
}
fn submission_status(
    stored: Option<(String, String)>,
    signature: &str,
) -> Result<(&'static str, Option<Value>)> {
    match stored {
        None => Ok(("missing", None)),
        Some((old, _)) if old.strip_prefix("order-abandoned/") == Some(signature) => {
            Ok(("abandoned", None))
        }
        Some((old, result)) => Ok((
            "posted",
            Some(crate::api::stored_result(&old, &result, signature)?),
        )),
    }
}
pub async fn lookup(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>> {
    ensure(
        matches!(
            text(&body, "kind", 40)?,
            "order"
                | "balance_order"
                | "iceberg_order"
                | "spot_peg_order"
                | "spot_trailing_list"
                | "spot_peg_list"
                | "spot_order_list"
                | "perp_entry_order"
                | "perp_conditional"
        ),
        "此处只查询下单回报",
    )?;
    let (owner, stored) = auth::user_command(&app, &h, crate::api::command_nonce(&h)?).await?;
    let (_, item) = submission_status(stored, &digest(body.to_string().as_bytes()))?;
    Ok(Json(json!({"owner":owner,"item":item})))
}
pub async fn lookup_request(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>> {
    let signature = submission(&body)?;
    let nonce = crate::api::command_nonce(&h)?;
    let (owner, stored) = auth::user_command(&app, &h, nonce).await?;
    let (status, item) = submission_status(stored, &signature)?;
    Ok(Json(
        json!({"owner":owner,"operation":nonce,"status":status,"item":item}),
    ))
}
pub async fn abandon(
    State(app): State<App>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Result<axum::response::Response> {
    use axum::response::IntoResponse;
    let signature = submission(&body)?;
    let nonce = crate::api::command_nonce(&h)?;
    if body["kind"] == "cancel_order" || body["kind"] == "cancel_perp_conditional" {
        text(&body, "id", 64)?;
    } else {
        base(&body)?;
        choice(&body, "side", &["buy", "sell"])?;
        number(&body, "quantity")?;
    }
    // The write transaction orders the fence relative to the original request, even across processes.
    let (owner, previous) = auth::user_command(&app, &h, nonce).await?;
    if previous.is_some() {
        let (status, item) = submission_status(previous, &signature)?;
        return Ok(
            Json(json!({"owner":owner,"operation":nonce,"status":status,"item":item}))
                .into_response(),
        );
    }
    let ticket =
        match app
            .trading_queue
            .enter(owner, crate::trading_queue::Lane::Reduce, signature.clone())
        {
            Ok(t) => t,
            Err(r) => return Ok(r.into_response()),
        };
    let turn = ticket.turn().await;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    drop(turn);
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let (u, stored) = (session.user, session.record);
    let (mut status, item) = submission_status(stored, &signature)?;
    if status == "missing" {
        auth::rate(&app, format!("order-abandon:{}", u.id), 48)?;
        sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
            .bind(&u.id)
            .bind(nonce)
            .bind(format!("order-abandoned/{signature}"))
            .execute(&mut *tx)
            .await?;
        status = "abandoned";
    }
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"operation":nonce,"status":status,"item":item})).into_response())
}
