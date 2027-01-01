use super::*;
use crate::auth;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde::Deserialize;

const DISPLAY: &str = "SELECT f.*,s.kind pair_kind,s.source_review,s.source_revision,p.original first_amount,p.supplement second_amount,b.received_ref,b.received_at,b.evidence buyer_evidence,
    q.reason contest_reason,w.reason withdraw_reason,d.reason dismiss_reason,a.settlement_event
    FROM c2c_fiat_refunds f LEFT JOIN c2c_shortfall_refund_sources s ON s.review=f.review AND s.revision=f.revision LEFT JOIN c2c_shortfall_pairs p ON p.review=s.source_review AND p.revision=s.source_revision LEFT JOIN c2c_fiat_refund_events b ON b.refund=f.seq AND b.action='confirm'
    LEFT JOIN c2c_fiat_refund_events q ON q.refund=f.seq AND q.action='contest'
    LEFT JOIN c2c_fiat_refund_events w ON w.refund=f.seq AND w.action='withdraw'
    LEFT JOIN c2c_fiat_refund_events d ON d.refund=f.seq AND d.action='dismiss'
    LEFT JOIN c2c_fiat_refund_events a ON a.refund=f.seq AND a.action='apply'";

fn masked(key: &str, full: bool) -> String {
    if full {
        return key.to_owned();
    }
    let tail = key.len().saturating_sub(4).max(1);
    let suffix = key.get(tail..).unwrap_or("");
    format!("••••{suffix}")
}
fn entry(r: &SqliteRow, u: &User, inspect: bool) -> Value {
    let seller = u.id == r.get::<&str, _>("seller");
    let buyer = u.id == r.get::<&str, _>("buyer");
    let mut item = json!({"review":r.get::<i64,_>("review").to_string(),"revision":r.get::<i64,_>("revision"),"state":r.get::<&str,_>("state"),
        "purpose":r.get::<&str,_>("purpose"),"amount":fmt(r.get("amount")),"paidAmount":fmt(r.get("paid_amount")),"channel":r.get::<&str,_>("channel"),
        "sentAt":r.get::<i64,_>("sent_at"),"receivedAt":r.get::<Option<i64>,_>("received_at"),"settlementEvent":r.get::<Option<i64>,_>("settlement_event").map(|n|n.to_string())});
    if let Some(k) = r.get::<Option<&str>, _>("pair_kind") {
        item["purpose"] = json!(k);
        item["shortfallSource"] = json!({"review":r.get::<i64,_>("source_review").to_string(),"revision":r.get::<i64,_>("source_revision"),"original":fmt(r.get("first_amount")),"supplement":fmt(r.get("second_amount"))});
    }
    if buyer || seller || inspect {
        item["paidReference"] = json!(masked(r.get("paid_ref"), seller || inspect));
        item["sentReference"] = json!(masked(r.get("sent_ref"), seller || inspect));
        item["receivedReference"] = json!(
            r.get::<Option<&str>, _>("received_ref")
                .map(|s| masked(s, buyer || inspect))
        );
    }
    if seller || inspect {
        item["sellerEvidence"] = json!(r.get::<i64, _>("evidence").to_string());
        item["withdrawReason"] = json!(r.get::<Option<&str>, _>("withdraw_reason"));
    }
    if buyer || inspect {
        item["buyerEvidence"] = json!(
            r.get::<Option<i64>, _>("buyer_evidence")
                .map(|n| n.to_string())
        );
        item["contestReason"] = json!(r.get::<Option<&str>, _>("contest_reason"));
    }
    if buyer || seller || inspect {
        item["dismissReason"] = json!(r.get::<Option<&str>, _>("dismiss_reason"))
    }
    item
}
pub async fn summary(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    u: &User,
    inspect: bool,
) -> Result<Value> {
    let Some(purpose) = mode(r) else {
        return Ok(Value::Null);
    };
    let review = r.get::<i64, _>("seq");
    let order = r.get::<&str, _>("order_id");
    let sql = format!("{DISPLAY} WHERE f.review=? ORDER BY f.revision DESC LIMIT 1");
    let row = sqlx::query(&sql)
        .bind(review)
        .fetch_optional(&mut *c)
        .await?;
    let check = row.as_ref().map(check_row);
    let active = row.as_ref().is_some_and(|x| {
        matches!(
            x.get::<&str, _>("state"),
            "reported" | "contested" | "confirmed"
        )
    });
    let incoming = original(c, order).await?;
    let excess: Option<i64> =
        sqlx::query_scalar("SELECT excess FROM c2c_overpayments WHERE review=?")
            .bind(review)
            .fetch_optional(&mut *c)
            .await?;
    let bond = if excess.is_some() {
        crate::c2c_excess_bonds::summary(c, review).await?
    } else {
        None
    };
    let paired = crate::c2c_shortfalls::pair(c, order).await?.map(|p| {
        let mut x = crate::c2c_shortfalls::pair_check(&p);
        x["refundBasis"] = json!(if r.get::<&str, _>("phase") == "after_sale" {
            "additional"
        } else {
            "combined"
        });
        x["received"] = json!(p.get::<i64, _>("received"));
        if inspect || u.id == r.get::<&str, _>("seller") {
            x["firstReference"] = json!(p.get::<&str, _>("original_ref"));
            x["secondReference"] = json!(p.get::<&str, _>("supplement_ref"));
        }
        x
    });
    let prior=incoming.map(|x|{
        let mut data=json!({"amount":fmt(x.get("amount")),"received":x.get::<i64,_>("received"),"revision":x.get::<i64,_>("revision")});
        if inspect||u.id==r.get::<&str,_>("seller"){data["reference"]=json!(x.get::<&str,_>("reference"))}
        data
    });
    Ok(
        json!({"review":review.to_string(),"order":order,"purpose":purpose,"channel":c2c_incoming::channel(r.get("method")),
        "orderFiat":fmt(r.get("fiat")),"earliest":r.get::<i64,_>("order_created"),"open":r.get::<&str,_>("state")=="open",
        "active":active,"paired":paired,"original":prior,"excessDue":excess.map(fmt),"excessBond":bond,"expected":check.clone().unwrap_or_else(||json!({"revision":0,"state":"none"})),
        "check":check,"latest":row.as_ref().map(|x|entry(x,u,inspect))}),
    )
}
pub async fn latest_summary(c: &mut SqliteConnection, order: &str, u: &User) -> Result<Value> {
    let sql = format!("{DISPLAY} WHERE f.order_id=? ORDER BY f.seq DESC LIMIT 1");
    let Some(r) = sqlx::query(&sql)
        .bind(order)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(Value::Null);
    };
    let inspect = c2c_reviews::can_inspect(c, u, r.get("review")).await?;
    Ok(entry(&r, u, inspect))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Path(seq): Path<i64>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let r = c2c_reviews::accessible(&mut c, &u, seq).await?;
    let inspect = c2c_reviews::can_inspect(&mut c, &u, seq).await?;
    ensure(
        inspect || u.id == r.get::<&str, _>("buyer") || u.id == r.get::<&str, _>("seller"),
        "请在接待本案后查看退款历史",
    )?;
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|n| n > 0),
        "退款历史分页参数无效",
    )?;
    let sql =
        format!("{DISPLAY} WHERE f.review=? AND f.revision<? ORDER BY f.revision DESC LIMIT ?");
    let mut history = sqlx::query(&sql)
        .bind(seq)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind((limit + 1) as i64)
        .fetch_all(&mut *c)
        .await?;
    let next = (history.len() > limit).then(|| history[limit - 1].get::<i64, _>("revision"));
    history.truncate(limit);
    Ok(Json(
        json!({"owner":u.id,"order":r.get::<&str,_>("order_id"),"review":seq.to_string(),"items":history.iter().map(|x|entry(x,&u,inspect)).collect::<Vec<_>>(),"next":next}),
    ))
}
