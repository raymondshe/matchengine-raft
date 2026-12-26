use super::*;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;
static AUDIT: Semaphore = Semaphore::const_new(1);
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let installed:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('perp_close_receipts','perp_close_epoch')").fetch_one(&mut *c).await?;
    if installed == 0 {
        return Ok(json!({"receipts":0,"mismatches":0,"issues":[],"historical":true}));
    }
    ensure(installed == 2, "平仓凭证表或历史边界缺失")?;
    let cutoff: i64 =
        sqlx::query_scalar("SELECT after_fill FROM perp_close_epoch WHERE singleton=1")
            .fetch_one(&mut *c)
            .await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM perp_close_receipts")
        .fetch_one(&mut *c)
        .await?;
    let mut issues = vec![];
    let mut differences = 0i64;
    let mut flag = |fill: i64, order: &str, check: &str| {
        differences += 1;
        if issues.len() < 100 {
            issues.push(json!({"fill":fill.to_string(),"order":order,"check":check}))
        }
    };
    let mut rows=sqlx::query("SELECT r.fill_seq,r.order_id FROM perp_close_receipts r
        LEFT JOIN fills f ON f.seq=r.fill_seq LEFT JOIN orders o ON o.id=r.order_id
        LEFT JOIN contracts k ON k.id=r.settled LEFT JOIN contracts origin ON origin.id=r.origin
        LEFT JOIN movements p ON p.seq=r.pnl_move LEFT JOIN movements m ON m.seq=r.return_move
        LEFT JOIN trade_fill_fees x ON x.order_id=r.order_id AND x.fill_seq=r.fill_seq LEFT JOIN perp_liquidations l ON l.contract=k.id
        WHERE r.fill_seq<=? OR f.venue IS NOT 'perp' OR f.symbol IS NOT r.symbol OR o.symbol IS NOT r.symbol
         OR o.intent IS NOT 'close' OR o.uid IS NOT r.uid OR o.contract_id IS NOT r.origin OR o.venue IS NOT 'perp'
         OR r.order_id IS NOT CASE o.side WHEN 'sell' THEN f.sell ELSE f.buy END
         OR k.state NOT IN('settled','liquidated') OR k.quantity IS NOT f.quantity OR k.exit IS NOT f.price
         OR k.symbol IS NOT r.symbol OR k.buyer IS NOT origin.buyer OR k.seller IS NOT origin.seller OR k.entry IS NOT origin.entry
         OR (k.state='liquidated' AND (l.fill_seq IS NOT f.seq OR l.journal IS NOT r.journal OR l.route IS NOT 'book'))
         OR r.uid IS NOT CASE o.side WHEN 'sell' THEN k.buyer ELSE k.seller END
         OR (k.pnl=0)<>(r.pnl_move IS NULL) OR (r.pnl_move IS NOT NULL AND (p.uid IS NOT r.uid OR p.ref IS NOT r.journal OR p.reason IS NOT '逐仓合约盈亏结算' OR p.wallet IS NOT 'futures' OR p.asset IS NOT 'USDT' OR p.free_delta IS NOT 0 OR p.held_delta IS NOT CASE o.side WHEN 'sell' THEN k.pnl ELSE -k.pnl END))
         OR ((CASE o.side WHEN 'sell' THEN k.long_margin+k.pnl ELSE k.short_margin-k.pnl END)=0)<>(r.return_move IS NULL)
         OR (r.return_move IS NOT NULL AND (m.uid IS NOT r.uid OR m.ref IS NOT r.journal OR m.reason IS NOT '平仓返还保证金' OR m.wallet IS NOT 'futures' OR m.asset IS NOT 'USDT' OR m.free_delta IS NOT CASE o.side WHEN 'sell' THEN k.long_margin+k.pnl ELSE k.short_margin-k.pnl END OR m.held_delta IS NOT -m.free_delta))
         OR (x.journal IS NOT NULL AND x.journal IS NOT (r.journal||'/'||o.side))")
        .bind(cutoff).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        flag(r.get("fill_seq"), r.get("order_id"), "settlement_journal")
    }
    drop(rows);
    let mut recompute=sqlx::query("SELECT r.fill_seq,r.order_id,k.quantity,k.entry,k.exit,k.pnl,k.long_margin,k.short_margin FROM perp_close_receipts r JOIN contracts k ON k.id=r.settled").fetch(&mut *c);
    while let Some(r) = recompute.try_next().await? {
        let expected = crate::trade::collateralized_pnl(
            r.get("quantity"),
            r.get::<i64, _>("exit") - r.get::<i64, _>("entry"),
            r.get("long_margin"),
            r.get("short_margin"),
        );
        if expected != r.get::<i64, _>("pnl") {
            flag(r.get("fill_seq"), r.get("order_id"), "settlement_pnl")
        }
    }
    drop(recompute);
    for side in ["buy", "sell"] {
        let sql = format!(
            "SELECT f.seq,o.id FROM orders o JOIN fills f ON f.{side}=o.id WHERE o.venue='perp' AND o.intent='close' AND o.side=? AND f.seq>? AND NOT EXISTS(SELECT 1 FROM perp_close_receipts r WHERE r.fill_seq=f.seq AND r.order_id=o.id)"
        );
        let mut missing = sqlx::query(&sql).bind(side).bind(cutoff).fetch(&mut *c);
        while let Some(r) = missing.try_next().await? {
            flag(r.get("seq"), r.get("id"), "receipt_missing")
        }
    }
    Ok(
        json!({"receipts":count,"mismatches":differences,"issues":issues,"afterFill":cutoff.to_string()}),
    )
}
pub async fn audit(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let _permit = AUDIT.try_acquire().map_err(|_| {
        Error(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "平仓凭证正在对账".into(),
        )
    })?;
    Ok(Json(inspect(&mut c).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut tx = c.begin().await?;
    let report = inspect(&mut tx).await?;
    tx.commit().await?;
    println!("{report}");
    ensure(report["mismatches"] == 0, "平仓成交与账本存在差异")
}
