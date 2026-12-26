use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;
static AUDIT: Semaphore = Semaphore::const_new(1);

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let (installed,objects):(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE type='table' AND name IN ('spot_deliveries','spot_delivery_epoch','spot_delivery_repayments','spot_delivery_pending')),COUNT(*) FROM sqlite_schema WHERE name='spot_deliveries' OR name GLOB 'spot_delivery_*'").fetch_one(&mut *c).await?;
    if objects == 0 {
        return Ok(
            json!({"available":false,"receipts":0,"repayments":0,"historicalVerified":null,"historicalUnlinked":null,"afterFill":null,"asOfFill":null,"mismatches":0,"issues":[]}),
        );
    }
    ensure(installed == 4, "现货交割凭证结构不完整")?;
    let row=sqlx::query("SELECT after_fill,after_movement,after_loan,(SELECT count(*) FROM spot_deliveries) receipts,
        (SELECT count(*) FROM spot_delivery_repayments) repayments,(SELECT coalesce(max(seq),0) FROM fills) latest,
        (SELECT count(*) FROM fills f WHERE f.venue='spot' AND f.seq<=e.after_fill AND NOT EXISTS(SELECT 1 FROM trade_fill_fees x WHERE x.fill_seq=f.seq)) unlinked,
        CASE WHEN e.after_fill=0 THEN 0 ELSE (SELECT count(*) FROM spot_delivery_verified_legacy) END historical FROM spot_delivery_epoch e WHERE singleton=1").fetch_optional(&mut *c).await?.ok_or_else(||bad("缺少现货交割启用边界"))?;
    let checks = [
        (
            "成交缺少交割凭证",
            "SELECT f.seq FROM fills f WHERE f.seq>(SELECT after_fill FROM spot_delivery_epoch) AND f.venue='spot' AND NOT EXISTS(SELECT 1 FROM spot_deliveries d WHERE d.fill_seq=f.seq)",
        ),
        (
            "双边交割资产、金额或归属异常",
            "SELECT d.fill_seq FROM spot_deliveries d WHERE d.fill_seq<=(SELECT after_fill FROM spot_delivery_epoch) OR NOT EXISTS(SELECT 1 FROM spot_delivery_verified v WHERE v.fill_seq=d.fill_seq)",
        ),
        (
            "资金流水未关联交割",
            "SELECT m.seq FROM movements m WHERE m.seq>(SELECT after_movement FROM spot_delivery_epoch) AND m.reason IN ('买入成交扣款','买入成交交割','卖出成交交割','卖出成交到账') AND NOT EXISTS(SELECT 1 FROM spot_deliveries d WHERE d.journal=m.ref AND m.seq IN(d.buy_cash,d.buy_coin,d.sell_coin,d.sell_cash))",
        ),
        (
            "逐仓还款缺少交割关联",
            "SELECT e.seq FROM margin_loan_events e WHERE e.seq>(SELECT after_loan FROM spot_delivery_epoch) AND e.action='repay' AND e.source IN('fill','price_improvement') AND NOT EXISTS(SELECT 1 FROM spot_delivery_repayments d WHERE d.event=e.seq)",
        ),
        (
            "逐仓还款与入账不符",
            "SELECT d.event FROM spot_delivery_repayments d WHERE NOT EXISTS(SELECT 1 FROM spot_delivery_valid_repayments v WHERE v.event=d.event)",
        ),
        (
            "手续费与交割业务编号不符",
            "SELECT x.fill_seq FROM trade_fill_fees x JOIN spot_deliveries d ON d.fill_seq=x.fill_seq JOIN fills f ON f.seq=x.fill_seq WHERE x.venue IS NOT 'spot' OR x.symbol IS NOT f.symbol OR x.journal IS NOT CASE x.order_id WHEN f.buy THEN d.journal||'/buy' WHEN f.sell THEN d.journal||'/sell' END",
        ),
        (
            "历史费用凭证无法核实交割",
            "SELECT x.fill_seq FROM trade_fill_fees x CROSS JOIN fills f ON f.seq=x.fill_seq WHERE f.venue='spot' AND x.fill_seq<=(SELECT after_fill FROM spot_delivery_epoch) EXCEPT SELECT fill_seq FROM spot_delivery_verified_legacy",
        ),
        ("本笔成交费用与收付流水不符", include_str!("check_fees.sql")),
        ("未完成交割", "SELECT first_move FROM spot_delivery_pending"),
    ];
    let mut mismatches = 0i64;
    let mut issues = Vec::new();
    for (name, sql) in checks {
        let mut rows = sqlx::query_scalar::<_, i64>(sql).fetch(&mut *c);
        while let Some(id) = rows.try_next().await? {
            mismatches += 1;
            if issues.len() < 100 {
                issues.push(json!({"check":name,"id":id.to_string()}))
            }
        }
    }
    Ok(
        json!({"available":true,"receipts":row.get::<i64,_>("receipts"),"repayments":row.get::<i64,_>("repayments"),"historicalVerified":row.get::<i64,_>("historical"),
        "historicalUnlinked":row.get::<i64,_>("unlinked"),"afterFill":row.get::<i64,_>("after_fill").to_string(),"asOfFill":row.get::<i64,_>("latest").to_string(),"mismatches":mismatches,"issues":issues}),
    )
}
pub async fn audit(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let _permit = AUDIT.try_acquire().map_err(|_| {
        Error(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "现货交割正在对账".into(),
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
    ensure(report["mismatches"] == 0, "现货成交与资金流水存在差异")
}
