// Fund movements for the exact side of a USD-M futures fill, using the same
// customer, administrator and assigned-ticket scopes as spot delivery receipts.
use super::*;
use crate::spot_deliveries::{movement, receipt_owner};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    order: String,
    fill: i64,
    scope: Option<String>,
    ticket: Option<String>,
}

pub async fn read(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Lookup>,
) -> Result<Json<Value>> {
    ensure(q.fill > 0, "成交编号无效")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let owner = receipt_owner(
        &mut tx,
        &u,
        &q.order,
        q.scope.as_deref(),
        q.ticket.as_deref(),
        "perp",
    )
    .await?;
    let row = sqlx::query("SELECT bp.*,x.journal,x.paid,x.waived,o.symbol,o.side,o.intent,f.price,f.quantity
        FROM bnb_fee_proofs bp JOIN trade_fill_fees x ON x.fill_seq=bp.bnb_fill AND x.order_id=bp.bnb_order
        JOIN orders o ON o.id=x.order_id JOIN fills f ON f.seq=x.fill_seq
        WHERE x.fill_seq=? AND x.order_id=? AND o.uid=? AND o.venue='perp' AND o.wallet='futures'")
        .bind(q.fill).bind(&q.order).bind(&owner).fetch_optional(&mut *tx).await?
        .ok_or_else(||bad("未找到这笔合约 BNB 手续费凭证"))?;
    let journal: &str = row.get("journal");
    let rows = sqlx::query("SELECT * FROM movements WHERE uid=?1 AND wallet='futures' AND asset='USDT'
        AND ref=?2 AND reason IN ('成交手续费','平台成交手续费','成交释放预留手续费')
        UNION ALL SELECT * FROM movements WHERE seq=?3 AND uid=?1 AND wallet='futures' AND asset='BNB'
        AND ref=?4 AND reason='BNB抵扣成交手续费' ORDER BY seq")
        .bind(&owner).bind(journal).bind(row.get::<Option<i64>,_>("bnb_payment")).bind(format!("{journal}/bnb"))
        .fetch_all(&mut *tx).await?;
    let movements = rows
        .iter()
        .map(|r| movement(r, q.ticket.is_none()))
        .collect::<Result<Vec<_>>>()?;
    let proof = bnb::proof(&row, "USDT", "perp").ok_or_else(|| bad("缺少合约手续费抵扣凭证"))?;
    Ok(Json(
        json!({"order":q.order,"fill":q.fill.to_string(),"symbol":row.get::<&str,_>("symbol"),
        "side":row.get::<&str,_>("side"),"intent":row.get::<&str,_>("intent"),"price":fmt(row.get("price")),
        "quantity":fmt(row.get("quantity")),"discount":proof,"movements":movements}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseFills {
    order: String,
    ticket: String,
    before: Option<i64>,
}
pub async fn case_fills(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<CaseFills>,
) -> Result<Json<Value>> {
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "成交分页位置无效")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let owner = receipt_owner(&mut tx, &u, &q.order, None, Some(&q.ticket), "perp").await?;
    let fills: Vec<i64> = sqlx::query_scalar("SELECT b.fill_seq FROM bnb_fee_fills b JOIN orders o ON o.id=b.order_id
        WHERE b.order_id=? AND o.venue='perp' AND b.uid=? AND o.uid=b.uid AND b.fill_seq<? ORDER BY b.fill_seq DESC LIMIT 21")
        .bind(&q.order).bind(owner).bind(before).fetch_all(&mut *tx).await?;
    Ok(Json(
        json!({"order":q.order,"ticket":q.ticket,"items":fills.iter().take(20).map(i64::to_string).collect::<Vec<_>>(),
        "next":(fills.len()>20).then(||fills[19].to_string())}),
    ))
}
