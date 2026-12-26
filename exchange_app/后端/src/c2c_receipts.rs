use crate::{api, auth, core::*};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

const ACTIONS: &[&str] = &[
    "create",
    "short_report",
    "short_accept",
    "short_sent",
    "short_confirm",
    "short_contest",
    "short_withdraw",
    "short_dismiss",
    "refund_report",
    "refund_confirm",
    "refund_contest",
    "refund_withdraw",
    "refund_dismiss",
    "record_incoming",
    "fast_release",
    "fast_cancel",
    "release_remind",
    "void_incoming",
    "testpay",
    "paid",
    "cancel",
    "cancel_accept",
    "cancel_withdraw",
    "release",
    "dispute",
    "appeal_reply",
    "appeal_escalate",
    "appeal_withdraw",
];

pub struct Operation<'a> {
    pub action: &'a str,
    pub target: &'a str,
}
impl<'a> Operation<'a> {
    pub fn parse(v: &'a Value) -> Result<Option<Self>> {
        let spec = match v["kind"].as_str() {
            Some(
                kind @ ("c2c_refund_report"
                | "c2c_refund_confirm"
                | "c2c_refund_contest"
                | "c2c_refund_withdraw"
                | "c2c_refund_dismiss"),
            ) => (&kind[4..], "id"),
            Some(
                kind @ ("c2c_short_report" | "c2c_short_accept" | "c2c_short_sent"
                | "c2c_short_confirm" | "c2c_short_contest" | "c2c_short_withdraw"
                | "c2c_short_dismiss"),
            ) => (&kind[4..], "id"),
            Some("c2c_fast_settle") => (
                choice(&v["terms"], "action", &["fast_release", "fast_cancel"])?,
                "id",
            ),
            Some("c2c_release_remind") => ("release_remind", "id"),
            Some("p2p_order" | "c2c_take_offer") => ("create", "ad"),
            Some("c2c_record_incoming") => ("record_incoming", "id"),
            Some("c2c_void_incoming") => ("void_incoming", "id"),
            Some("sandbox_pay") => ("testpay", "id"),
            Some("c2c_appeal_reply") => ("appeal_reply", "id"),
            Some("c2c_appeal_escalate") => ("appeal_escalate", "id"),
            Some("c2c_appeal_withdraw") => ("appeal_withdraw", "id"),
            Some("p2p_step")
                if v["step"].as_str().is_some_and(|s| {
                    [
                        "paid",
                        "cancel",
                        "cancel_accept",
                        "cancel_withdraw",
                        "release",
                        "dispute",
                    ]
                    .contains(&s)
                }) =>
            {
                (v["step"].as_str().unwrap(), "id")
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            action: spec.0,
            target: text(v, spec.1, 64)?,
        }))
    }
    fn order_id<'b>(&'b self, out: &'b Value) -> Result<&'b str> {
        if self.action == "create" {
            text(out, "id", 64)
        } else {
            Ok(self.target)
        }
    }
    pub async fn recorded(
        &self,
        c: &mut SqliteConnection,
        uid: &str,
        nonce: &str,
        out: &Value,
    ) -> Result<bool> {
        let matches: Option<bool> = sqlx::query_scalar(
            "SELECT status='posted' AND action=? AND target=? AND order_id IS ?
             FROM c2c_operations WHERE uid=? AND nonce=?",
        )
        .bind(self.action)
        .bind(self.target)
        .bind(self.order_id(out)?)
        .bind(uid)
        .bind(nonce)
        .fetch_optional(c)
        .await?;
        ensure(matches != Some(false), "C2C 回执与原始操作不一致")?;
        Ok(matches.is_some())
    }
    pub async fn record(
        &self,
        c: &mut SqliteConnection,
        uid: &str,
        nonce: &str,
        out: &Value,
        historical: bool,
    ) -> Result<()> {
        let order = self.order_id(out)?;
        let inserted = sqlx::query("INSERT INTO c2c_operations(uid,nonce,action,target,order_id,status,at_ms) VALUES(?,?,?,?,?,'posted',?) ON CONFLICT(uid,nonce) DO NOTHING")
            .bind(uid).bind(nonce).bind(self.action).bind(self.target).bind(order).bind(if historical {0} else {now_ms()}).execute(&mut *c).await?;
        if inserted.rows_affected() == 0 {
            ensure(
                self.recorded(c, uid, nonce, out).await?,
                "未找到原始 C2C 回执",
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    action: String,
    target: String,
    intent: Option<Value>,
}
impl Request {
    fn check(&self) -> Result<()> {
        ensure(
            ACTIONS.contains(&self.action.as_str()) && uuid::Uuid::parse_str(&self.target).is_ok(),
            "C2C 操作或目标编号无效",
        )
    }
}
async fn receipt(c: &mut SqliteConnection, uid: &str, nonce: &str, q: &Request) -> Result<Value> {
    q.check()?;
    let stored = sqlx::query(
        "SELECT a.action,a.target,a.order_id,a.status,a.at_ms,a.at_ms=0 AS historical,c.result FROM c2c_operations a
        JOIN commands c ON c.uid=a.uid AND c.nonce=a.nonce WHERE a.uid=? AND a.nonce=?",
    )
    .bind(uid)
    .bind(nonce)
    .fetch_optional(&mut *c)
    .await?;
    let mut item = json!({"owner":uid,"operation":nonce,"action":q.action,"target":q.target,"status":"missing","order":null,"item":null,"historical":false});
    if let Some(r) = stored {
        ensure(
            r.get::<&str, _>("action") == q.action && r.get::<&str, _>("target") == q.target,
            "此操作编号与所选订单或动作不符",
        )?;
        item["status"] = json!(r.get::<&str, _>("status"));
        item["order"] = json!(r.get::<Option<&str>, _>("order_id"));
        let historical = r.get::<bool, _>("historical");
        item["historical"] = json!(historical);
        if !historical {
            item["at"] = json!(r.get::<i64, _>("at_ms"));
        }
        if item["status"] == "posted" {
            item["item"] =
                serde_json::from_str(r.get("result")).map_err(|_| bad("回执读取失败"))?;
        }
    } else {
        let old = sqlx::query("SELECT fingerprint,result FROM commands WHERE uid=? AND nonce=?")
            .bind(uid)
            .bind(nonce)
            .fetch_optional(c)
            .await?;
        if let Some(old) = old {
            let Some(intent) = &q.intent else {
                item["status"] = json!("needs_terms");
                return Ok(item);
            };
            let same = Operation::parse(intent)?
                .is_some_and(|op| op.action == q.action && op.target == q.target);
            ensure(
                same && intent.get("verification").is_none()
                    && digest(intent.to_string().as_bytes()) == old.get::<&str, _>("fingerprint"),
                "与原操作内容不一致，请核对订单历史",
            )?;
            let ack: Value =
                serde_json::from_str(old.get("result")).map_err(|_| bad("旧版回执读取失败"))?;
            item["order"] = if q.action == "create" {
                json!(text(&ack, "id", 64)?)
            } else {
                json!(q.target)
            };
            item["status"] = json!("posted");
            item["item"] = ack;
            item["historical"] = json!(true);
        }
    }
    Ok(item)
}
pub async fn lookup(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Request>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let result = receipt(&mut tx, &u.id, api::command_nonce(&h)?, &q).await?;
    tx.commit().await?;
    Ok(Json(result))
}
pub async fn abandon(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Request>,
) -> Result<Json<Value>> {
    let nonce = api::command_nonce(&h)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let mut item = receipt(&mut tx, &u.id, nonce, &q).await?;
    if item["status"] == "missing" {
        // A delayed original command and its abandonment serialize on the same key.
        // The tombstone also prevents accidental reuse by other command types.
        let allowed: bool = if q.action == "create" {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ads WHERE id=? AND owner<>?)")
                .bind(&q.target)
                .bind(&u.id)
                .fetch_one(&mut *tx)
                .await?
        } else {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM p2p_orders WHERE id=?1 AND
              ((?3 IN ('paid','cancel','testpay','dispute','refund_confirm','refund_contest','release_remind','short_accept','short_sent','short_contest') AND buyer=?2) OR (?3 IN ('release','dispute','refund_report','refund_withdraw','short_report','short_confirm','short_contest','short_withdraw') AND seller=?2)
               OR (EXISTS(SELECT 1 FROM ads WHERE id=p2p_orders.ad AND owner=?2) AND ((?3='fast_release' AND buyer=?2) OR (?3='fast_cancel' AND seller=?2)))
               OR (?3 IN ('appeal_reply','appeal_escalate','appeal_withdraw') AND ?2 IN (buyer,seller))))")
              .bind(&q.target).bind(&u.id).bind(&q.action).fetch_one(&mut *tx).await?
        };
        ensure(allowed && u.role == "customer", "没有此 C2C 操作权限")?;
        let t = now_ms();
        let recent: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM c2c_operations WHERE uid=? AND status='abandoned' AND at_ms>?",
        )
        .bind(&u.id)
        .bind(t - 60_000)
        .fetch_one(&mut *tx)
        .await?;
        if recent >= 30 {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "撤销未提交操作过于频繁".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,'c2c-abandoned','null')",
        )
        .bind(&u.id)
        .bind(nonce)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO c2c_operations(uid,nonce,action,target,status,at_ms) VALUES(?,?,?,?,'abandoned',?)")
            .bind(&u.id).bind(nonce).bind(&q.action).bind(&q.target).bind(t).execute(&mut *tx).await?;
        item["status"] = json!("abandoned");
        item["at"] = json!(t);
    }
    tx.commit().await?;
    Ok(Json(item))
}

pub async fn note(
    c: &mut SqliteConnection,
    order: &str,
    actor: &str,
    action: &str,
    payer_ref: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE c2c_order_events SET action=?,actor=?,payer_reference=?
        WHERE seq=(SELECT MAX(seq) FROM c2c_order_events WHERE order_id=?)",
    )
    .bind(action)
    .bind(actor)
    .bind(payer_ref)
    .bind(order)
    .execute(c)
    .await?;
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    #[serde(rename = "releaseBefore")]
    release_before: Option<i64>,
    #[serde(rename = "incomingBefore")]
    incoming_before: Option<i64>,
    #[serde(rename = "cancelBefore")]
    cancel_before: Option<i64>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn detail(
    State(app): State<App>,
    h: HeaderMap,
    Path(order): Path<String>,
    Query(q): Query<Timeline>,
) -> Result<Json<Value>> {
    ensure(uuid::Uuid::parse_str(&order).is_ok(), "订单编号无效")?;
    let limit = q.limit.unwrap_or(40);
    ensure((1..=100).contains(&limit), "每页 1 至 100 条订单进度")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let server_time = now_ms();
    let admin = u.admin().is_ok();
    let r=sqlx::query(
        "SELECT o.*,b.nick buyer_name,s.nick seller_name,a.price ad_price,a.side ad_side,i.channel,
         p.reference payment_reference,p.paid payment_time,p.refund_ref,p.refunded refund_time,
         EXISTS(SELECT 1 FROM c2c_receivable_orders x WHERE x.id=o.id) can_receive,
         (SELECT due_ms FROM c2c_cancellations z WHERE z.order_id=o.id AND z.state='waiting') cancel_due,
         EXISTS(SELECT 1 FROM c2c_order_events WHERE order_id=o.id AND (state='paid' OR previous='paid')) paid_history,
         (SELECT payer_reference FROM c2c_order_events WHERE order_id=o.id AND action='paid' AND payer_reference IS NOT NULL ORDER BY seq DESC LIMIT 1) buyer_ref,
         e.listing,e.edition,e.minutes,v.action origin,v.price order_price,m.seq review_id,m.restricted_at,x.quote_id,x.requested,x.unit,x.issued_ms,x.accepted_ms,x.bond express_bond,
         (SELECT settled_to FROM c2c_order_events WHERE order_id=o.id ORDER BY seq DESC LIMIT 1) latest_destination,
         EXISTS(SELECT 1 FROM c2c_reviews rv JOIN c2c_review_rooms rm ON rm.review_seq=rv.seq JOIN tickets t ON t.id=rm.ticket
                WHERE rv.order_id=o.id AND t.state='open' AND t.agent=?2) assigned
         FROM p2p_orders o JOIN users b ON b.id=o.buyer JOIN users s ON s.id=o.seller JOIN ads a ON a.id=o.ad
         LEFT JOIN sandbox_intents i ON i.order_id=o.id LEFT JOIN sandbox_receipts p ON p.order_id=o.id
         JOIN c2c_ad_editions e ON e.ad=o.ad
         LEFT JOIN c2c_express_orders x ON x.order_id=o.id
         LEFT JOIN c2c_order_events v ON v.seq=(SELECT seq FROM c2c_order_events WHERE order_id=o.id ORDER BY seq LIMIT 1) AND v.previous IS NULL
         LEFT JOIN c2c_reviews m ON m.seq=(SELECT seq FROM c2c_reviews WHERE order_id=o.id ORDER BY seq DESC LIMIT 1)
         WHERE o.id=?1 AND (o.buyer=?2 OR o.seller=?2 OR ?3 OR (?4 AND assigned))"
    ).bind(&order).bind(&u.id).bind(admin).bind(u.staff()).fetch_optional(&mut *tx).await?
        .ok_or_else(||Error(StatusCode::NOT_FOUND,"没有可查询的 C2C 订单".into()))?;
    let buyer: &str = r.get("buyer");
    let seller: &str = r.get("seller");
    let party = u.id == buyer || u.id == seller;
    let state: &str = r.get("state");
    let open = r.get::<bool, _>("can_receive");
    if let Some(before) = q.before {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_order_events WHERE seq=? AND order_id=?)",
        )
        .bind(before)
        .bind(&order)
        .fetch_one(&mut *tx)
        .await?;
        ensure(valid, "订单进度分页位置无效")?;
    }
    let mut events=sqlx::query("SELECT seq,previous,state,at_ms,action,actor,payer_reference,appeal_review FROM c2c_order_events WHERE order_id=? AND seq<? ORDER BY seq DESC LIMIT ?")
        .bind(&order).bind(q.before.unwrap_or(i64::MAX)).bind((limit+1) as i64).fetch_all(&mut *tx).await?;
    let older = (events.len() > limit).then(|| events[limit - 1].get::<i64, _>("seq").to_string());
    events.truncate(limit);
    events.reverse();
    let mut destination = match state {
        "filled" => Some("buyer"),
        "pending" | "paid" | "disputed" => Some("escrow"),
        _ => None,
    };
    if let Some(last) = r.get::<Option<&str>, _>("latest_destination") {
        destination = Some(last);
    }
    let show_ref = party
        || (u.staff()
            && (r.get::<bool, _>("assigned")
                || (admin && r.get::<Option<i64>, _>("review_id").is_some())));
    let timeline=events.iter().map(|e|{
        let actor=e.get::<Option<&str>,_>("actor");
        json!({"seq":e.get::<i64,_>("seq").to_string(),"at":e.get::<i64,_>("at_ms"),"from":e.get::<Option<&str>,_>("previous"),
            "state":e.get::<&str,_>("state"),"action":e.get::<Option<&str>,_>("action"),
            "review":e.get::<Option<i64>,_>("appeal_review").map(|n|n.to_string()),
            "actor":actor.map(|id|if id==buyer{"buyer"}else if id==seller{"seller"}else{"staff"}),
            "reference":if show_ref{e.get::<Option<&str>,_>("payer_reference")}else{None}})
    }).collect::<Vec<_>>();
    // Only the principal changes for this order. Neither party's unrelated account
    // balances nor merchant compensation are part of its counterparty receipt.
    let movements=sqlx::query("SELECT seq,uid,free_delta,held_delta,reason,created FROM movements
        WHERE ref=? AND wallet='funding' AND asset='USDT' AND uid IN (?,?) ORDER BY seq")
        .bind(&order).bind(buyer).bind(seller).fetch_all(&mut *tx).await?
        .into_iter().map(|m|json!({"seq":m.get::<i64,_>("seq").to_string(),"role":if m.get::<&str,_>("uid")==buyer{"buyer"}else{"seller"},
            "free":fmt(m.get("free_delta")),"held":fmt(m.get("held_delta")),"reason":m.get::<&str,_>("reason"),"at":m.get::<i64,_>("created")})).collect::<Vec<_>>();
    let (cancellations, next_cancel) = crate::c2c_cancellations::history(
        &mut tx,
        &order,
        q.cancel_before,
        limit,
        &u.id,
        !party && u.staff(),
    )
    .await?;
    let activity = crate::c2c_activity::revision(&mut tx, &u.id).await?;
    let mut result = json!({"serverTime":server_time,"activityRevision":activity.to_string(),"cancel_due":r.get::<Option<i64>,_>("cancel_due"),"cancellations":cancellations,"nextCancellation":next_cancel,"owner":u.id,"id":order,"role":if u.id==buyer{"buyer"}else if u.id==seller{"seller"}else{"staff"},
        "buyer":r.get::<&str,_>("buyer_name"),"seller":r.get::<&str,_>("seller_name"),"state":state,"ad":r.get::<&str,_>("ad"),
        "listing":r.get::<&str,_>("listing"),"adEdition":r.get::<i64,_>("edition"),"paymentMinutes":r.get::<i64,_>("minutes"),"adSide":r.get::<&str,_>("ad_side"),"price":fmt(r.get::<Option<i64>,_>("order_price").unwrap_or_else(||r.get("ad_price"))),
        "quantity":fmt(r.get("quantity")),"fiat":fmt(r.get("fiat")),"method":crate::c2c_market::order_method(r.get("method")),
        "express":r.get::<Option<&str>,_>("quote_id").map(|id|json!({"id":id,"amount":fmt(r.get("requested")),"unit":r.get::<&str,_>("unit"),
            "issued":r.get::<i64,_>("issued_ms"),"accepted":r.get::<i64,_>("accepted_ms"),"bond":fmt(r.get("express_bond"))})),
        "payinfo":if party&&open {r.get::<&str,_>("payinfo")}else{""},"created":r.get::<i64,_>("created"),
        "deadline":r.get::<i64,_>("deadline"),"destination":destination,"legacy":r.get::<Option<&str>,_>("origin").is_none(),
        "sandbox":r.get::<Option<&str>,_>("channel").is_some(),"payment":r.get::<Option<&str>,_>("payment_reference").map(|id|json!({"reference":id,
            "at":r.get::<i64,_>("payment_time"),"refund":r.get::<Option<&str>,_>("refund_ref"),"refunded":r.get::<Option<i64>,_>("refund_time")})),
        "review":r.get::<Option<i64>,_>("review_id").map(|id|id.to_string()),"restricted":r.get::<Option<i64>,_>("restricted_at").is_some(),
        "events":timeline,"nextEvent":older,"movements":movements});
    if let Some(remarks) = sqlx::query_scalar::<_,String>("SELECT n.remarks FROM c2c_remarks_approvals p JOIN c2c_ad_notes n ON n.ad=p.ad WHERE p.order_id=?").bind(&order).fetch_optional(&mut *tx).await? {result["remarks"]=json!(remarks);}
    if let Some(slots) = crate::c2c_taker_slots::receipt(&mut tx, &order, &u).await? {
        result["takerAdmission"] = slots;
    }
    if let Some((rev, at)) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT event,accepted_ms FROM c2c_shop_bookings WHERE order_id=?",
    )
    .bind(&order)
    .fetch_optional(&mut *tx)
    .await?
    {
        result["businessBooking"] = json!({"revision":rev.to_string(),"acceptedMs":at});
    }
    if let Some(short) = crate::c2c_shortfalls::receipt(&mut tx, &order, &u).await? {
        result["shortfall"] = short;
    }
    if let Some(proof) = crate::c2c_experience::receipt(&mut tx, &order, &u).await? {
        result["experienceAtOrder"] = proof;
    }
    if party {
        let (peer, nick) = if u.id == buyer {
            (seller, r.get::<&str, _>("seller_name"))
        } else {
            (buyer, r.get::<&str, _>("buyer_name"))
        };
        result["counterparty"] = json!({"id":peer,"nick":nick});
    }
    if let Some(quote) = r.get::<Option<&str>, _>("quote_id")
        && let Some(approval) =
            crate::c2c_express::receiving::receipt(&mut tx, &app, &order, quote).await?
    {
        result["express"]["receiving"] = approval;
    }
    if let Some(terms) = crate::c2c_offers::audit::receipt(&mut tx, &app, &order).await? {
        result["offerQuote"] = terms;
    }
    if let Some(fast) = crate::c2c_fast::reports::by_order(&mut tx, &order).await? {
        result["fastGuarantee"] = fast;
    }
    if let Some(wait) = crate::c2c_release_wait::receipt(
        &mut tx,
        &order,
        u.id == seller || (!party && u.staff()),
        q.release_before,
        limit,
    )
    .await?
    {
        result["releaseWait"] = wait;
    }
    if !app.sandbox && r.get::<Option<&str>, _>("channel").is_none() {
        result["fiatRefund"] = crate::c2c_refunds::latest_summary(&mut tx, &order, &u).await?;
        result["incoming"] = crate::c2c_incoming::report(
            &mut tx,
            &order,
            r.get("method"),
            u.id == seller || (!party && show_ref),
            q.incoming_before,
            limit,
        )
        .await?;
    }
    if let Some(incoming) = result.get_mut("incoming") {
        incoming["writable"] = json!(
            u.id == seller
                && !u.frozen
                && !u.banned
                && !crate::c2c_refunds::in_progress(&mut tx, &order).await?
                && !incoming["channel"].is_null()
                && crate::c2c_incoming::writable(state, r.get("paid_history"))
        );
        if show_ref {
            incoming["buyerReference"] = json!(r.get::<Option<&str>, _>("buyer_ref"));
        }
    }
    if let Some(route) =
        crate::c2c_payees::settlement::report(&mut tx, &order, party && open, show_ref).await?
    {
        result["receivingMethod"] = route;
    }
    if let Some(price) = crate::c2c_floating::receipt(&mut tx, &order).await? {
        price.attach(&mut result);
    }
    tx.commit().await?;
    Ok(Json(result))
}
