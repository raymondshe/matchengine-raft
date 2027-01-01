use super::*;
use axum::{Json, extract::State, http::HeaderMap};
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;
static ACTIVE: Semaphore = Semaphore::const_new(1);

pub async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let tables: i64 = sqlx::query_scalar(super::TABLES).fetch_one(&mut *c).await?;
    if tables == 0 {
        let evidence = super::historical_evidence(c).await?;
        return Ok(
            json!({"historical":true,"plans":0,"legs":0,"events":0,"allocations":0,"followUps":0,"mismatches":i64::from(evidence),"issues":if evidence {vec!["margin_schema"]}else{vec![]}}),
        );
    }
    ensure(tables == 6, "逐仓条件借还记录不完整")?;
    let mut issues = Vec::new();
    let mut count = 0i64;
    let mut difference = |issue: &str, id: &str| {
        count += 1;
        if issues.len() < 60 {
            issues.push(json!({"check":issue,"id":id}));
        }
    };
    let mut rows = sqlx::query(include_str!("checks.sql")).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        difference(r.get("issue"), r.get("ref"))
    }
    drop(rows);
    let mut rows=sqlx::query("WITH links AS (SELECT event,fill_seq FROM spot_margin_events WHERE fill_seq IS NOT NULL
        UNION SELECT event,fill_seq FROM spot_margin_allocations WHERE fill_seq IS NOT NULL)
        SELECT e.reference,o.side,o.uid owner,e.uid,e.order_id,e.asset,e.source,e.amount,f.buy,f.sell,f.quantity,f.price,COALESCE(fee.paid,0) fee
        FROM links v JOIN margin_loan_events e ON e.seq=v.event LEFT JOIN orders o ON o.id=e.order_id
        LEFT JOIN fills f ON f.seq=v.fill_seq LEFT JOIN trade_fill_fees fee ON fee.fill_seq=f.seq AND fee.order_id=e.order_id").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let buy = r.get::<Option<&str>, _>("side") == Some("buy");
        let q = r.get::<Option<i64>, _>("quantity").unwrap_or(0);
        let price = r.get::<Option<i64>, _>("price").unwrap_or(0);
        let gross = if buy { q } else { notional(q, price)? };
        if q == 0
            || r.get::<Option<&str>, _>("owner") != Some(r.get("uid"))
            || r.get::<Option<&str>, _>(if buy { "buy" } else { "sell" })
                != r.get::<Option<&str>, _>("order_id")
            || (r.get::<&str, _>("source") == "fill"
                && r.get::<i64, _>("amount") > gross - r.get::<i64, _>("fee"))
        {
            difference("repayment_fill", r.get("reference"))
        }
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT k.result,k.uid,g.effect credit_effect,g.repay_cancel credit_cancel,g.borrow_cap credit_cap,g.initial_hold,g.borrowed,g.loan,p.uid owner,p.side,p.symbol
        FROM commands k LEFT JOIN spot_margin_plans g ON g.plan=json_extract(k.result,'$.marginCredit.plan') LEFT JOIN spot_plans p ON p.id=g.plan
        WHERE json_type(k.result,'$.marginCredit.plan')='text'").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let ack: Value =
            serde_json::from_str(r.get("result")).map_err(|_| bad("逐仓条件回执无效"))?;
        let v = &ack["marginCredit"];
        let id = v["plan"].as_str().unwrap_or("");
        let (Some(t), Some(side)) = (Terms::from_row(&r), r.get::<Option<&str>, _>("side")) else {
            difference("missing_terms", id);
            continue;
        };
        let mut initial = t.json();
        let borrowed = r.get::<i64, _>("borrowed");
        for (key, value) in [
            ("plan", json!(id)),
            (
                "asset",
                json!(super::super::collateral(side, r.get("symbol"))),
            ),
            ("initialReserve", json!(fmt(r.get("initial_hold")))),
            ("borrowed", json!(fmt(borrowed))),
            ("openPrincipal", json!(fmt(borrowed))),
            ("borrowReserve", json!(fmt(borrowed))),
            ("borrowReference", json!(r.get::<Option<&str>, _>("loan"))),
        ] {
            initial[key] = value;
        }
        if &initial != v
            || ack["id"] != id
            || ack["owner"] != r.get::<&str, _>("uid")
            || r.get::<Option<&str>, _>("owner") != Some(r.get("uid"))
        {
            difference("placement_receipt", id)
        }
    }
    drop(rows);
    let mut adjustments=sqlx::query("SELECT a.reference,a.credit,a.repaid,a.repayment,s.book_before-s.book_after+s.extra_before-s.extra_after released,k.result
        FROM spot_margin_adjustments a JOIN spot_condition_reductions s ON s.reference=a.reference JOIN spot_plans p ON p.id=a.plan
        LEFT JOIN commands k ON k.uid=p.uid AND k.nonce=s.nonce WHERE a.kind='reduce'").fetch(&mut *c);
    while let Some(r) = adjustments.try_next().await? {
        let paid = r.get::<i64, _>("repaid");
        let expected = json!({"creditReleased":fmt(r.get("credit")),"repaid":fmt(paid),"available":fmt(r.get::<i64,_>("released")-paid),"receipt":r.get::<Option<&str>,_>("repayment")});
        let actual = r
            .get::<Option<&str>, _>("result")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if actual.as_ref().and_then(|v| v.get("marginReturn")) != Some(&expected) {
            difference("reduction_receipt", r.get("reference"));
        }
    }
    drop(adjustments);
    let mut rows=sqlx::query("SELECT l.working_id,l.symbol,l.wallet,l.state,t.effect credit_effect,t.repay_cancel credit_cancel,t.borrow_cap credit_cap,
        g.effect active_effect,g.repay_cancel active_cancel,g.borrow_cap active_cap,k.result
        FROM spot_order_lists l LEFT JOIN spot_list_margin_terms t ON t.working_id=l.working_id
        LEFT JOIN spot_margin_plans g ON g.plan=l.plan LEFT JOIN spot_list_requests rq ON rq.working_id=l.working_id
        LEFT JOIN commands k ON k.uid=rq.owner AND k.nonce=rq.nonce WHERE t.working_id IS NOT NULL OR g.plan IS NOT NULL OR json_type(k.result,'$.followUp.pendingMargin')='object'").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        let id = r.get::<&str, _>("working_id");
        let Some(t) = Terms::from_row(&r) else {
            difference("missing_followup_terms", id);
            continue;
        };
        let ack = r
            .get::<Option<&str>, _>("result")
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        if margin::Market::wallet(r.get("wallet"))
            .is_none_or(|m| m.symbol != r.get::<&str, _>("symbol"))
            || ack["followUp"]["pendingMargin"] != t.json()
            || (r.get::<&str, _>("state") == "activated"
                && (r.get::<Option<&str>, _>("active_effect") != Some(t.effect.as_str())
                    || r.get::<Option<bool>, _>("active_cancel") != Some(t.repay_cancel)
                    || r.get::<Option<i64>, _>("active_cap") != t.cap))
        {
            difference("followup_terms", id)
        }
    }
    drop(rows);
    let (plans,legs,events,allocations,follow):(i64,i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM spot_margin_plans),(SELECT count(*) FROM spot_margin_legs),(SELECT count(*) FROM spot_margin_events),(SELECT count(*) FROM spot_margin_allocations),(SELECT count(*) FROM spot_list_margin_terms)").fetch_one(c).await?;
    Ok(
        json!({"plans":plans,"legs":legs,"events":events,"allocations":allocations,"followUps":follow,"mismatches":count,"issues":issues}),
    )
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "逐仓条件借还对账存在差异")
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    crate::auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("逐仓条件借还对账正在运行"))?;
    Ok(Json(inspect(&mut tx).await?))
}
