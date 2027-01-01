use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;

static AUDIT: Semaphore = Semaphore::const_new(1);

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let objects:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('spot_quote_orders','spot_quote_keep','spot_quote_fixed','spot_quote_command_receipt')").fetch_one(&mut *c).await?;
    let mut errors = 0i64;
    let mut issues = Vec::new();
    let mut checked = 0i64;
    let mut problem = |id: &str, label: &str| {
        errors += 1;
        if issues.len() < 100 {
            issues.push(json!({"id":id,"check":label}))
        }
    };
    if objects == 0 {
        let evidence: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM commands WHERE json_type(result,'$.quoteOrder')='object'",
        )
        .fetch_one(&mut *c)
        .await?;
        return Ok(json!({"available":false,"orders":0,"mismatches":evidence,"issues":[]}));
    }
    ensure(objects == 4, "按金额市价委托凭证结构不完整")?;
    let mut last = String::new();
    loop {
        let rows=sqlx::query("SELECT q.*,COALESCE(bt.native_offset,'0') native_offset,COALESCE(bt.bnb_paid,'0') bnb_paid,o.uid,o.side,o.symbol,o.wallet,o.state,o.quantity,o.remaining,o.reserve,o.stp_prevented,o.kind,o.venue,o.time_in_force,o.borrow_reserve,
            h.uid owner_held,h.wallet wallet_held,h.asset asset_held,h.reason reason_held,h.ref ref_held,h.free_delta frozen_free,h.held_delta frozen,
            r.uid owner_return,r.wallet wallet_return,r.asset asset_return,r.reason reason_return,r.ref ref_return,r.free_delta refunded,r.held_delta refund_held,
            (SELECT coalesce(sum(p.taker_released),0) FROM prevented_matches p WHERE p.taker=q.order_id) stp,
            (SELECT count(*) FROM commands x WHERE x.uid=o.uid AND json_extract(x.result,'$.id')=q.order_id AND json_type(x.result,'$.quoteOrder')='object') copies,
            (SELECT result FROM commands x WHERE x.uid=o.uid AND json_extract(x.result,'$.id')=q.order_id AND json_type(x.result,'$.quoteOrder')='object' LIMIT 1) confirmation
            FROM spot_quote_orders q LEFT JOIN orders o ON q.order_id=o.id LEFT JOIN bnb_fee_order_totals bt ON bt.order_id=q.order_id AND o.wallet='spot' LEFT JOIN movements h ON h.seq=q.hold_move LEFT JOIN movements r ON r.seq=q.return_move WHERE q.order_id>? ORDER BY q.order_id LIMIT 128")
            .bind(&last).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            let id = r.get::<&str, _>("order_id");
            last = id.to_owned();
            checked += 1;
            let Some(uid) = r.get::<Option<&str>, _>("uid") else {
                problem(id, "委托不存在");
                continue;
            };
            let buy = r.get::<&str, _>("side") == "buy";
            let symbol = r.get::<&str, _>("symbol");
            let wallet = r.get::<&str, _>("wallet");
            let outgoing = if buy { "USDT" } else { symbol };
            let incoming = if buy { symbol } else { "USDT" };
            let target: i64 = r.get("requested");
            let gross: i64 = r.get("gross");
            let base: i64 = r.get("executed");
            let sized: i64 = r.get("quantity");
            let paid: i64 = r.get("fee");
            let returned: i64 = r.get("returned");
            let locked = if buy { target } else { sized };
            let state = r.get::<&str, _>("state");
            let outcome = r.get::<&str, _>("outcome");
            if r.get::<&str, _>("venue") != "spot"
                || r.get::<&str, _>("kind") != "market"
                || r.get::<&str, _>("time_in_force") != "IOC"
                || !matches!(state, "filled" | "expired" | "expired_in_match")
                || r.get::<i64, _>("reserve") != 0
                || r.get::<i64, _>("borrow_reserve") != 0
                || sized - r.get::<i64, _>("remaining") - r.get::<i64, _>("stp_prevented") != base
                || sized != r.get::<i64, _>("sized_base")
                || target < 5 * SCALE
                || gross > target
                || (outcome == "target") != (gross == target)
                || r.get::<&str, _>("fee_asset") != incoming
                || r.get::<i64, _>("estimated_base") > sized
                || r.get::<Option<i64>, _>("max_base").is_some_and(|cap| {
                    buy || sized > cap || cap % crate::trade::quantity_step("spot", symbol) != 0
                })
            {
                problem(id, "金额授权与委托状态或卖出上限不符")
            }
            if r.get::<Option<&str>, _>("owner_held") != Some(uid)
                || r.get::<Option<&str>, _>("wallet_held") != Some(wallet)
                || r.get::<Option<&str>, _>("asset_held") != Some(outgoing)
                || r.get::<Option<&str>, _>("reason_held") != Some("委托冻结")
                || r.get::<Option<&str>, _>("ref_held") != Some(id)
                || r.get::<Option<i64>, _>("frozen") != Some(locked)
                || r.get::<Option<i64>, _>("frozen_free") != Some(-locked)
            {
                problem(id, "冻结流水与授权不符")
            }
            let release = r.get::<Option<i64>, _>("return_move");
            if (release.is_some() != (returned > 0))
                || (returned > 0
                    && (r.get::<Option<&str>, _>("owner_return") != Some(uid)
                        || r.get::<Option<&str>, _>("wallet_return") != Some(wallet)
                        || r.get::<Option<&str>, _>("asset_return") != Some(outgoing)
                        || r.get::<Option<&str>, _>("reason_return")
                            != Some("退回按金额市价委托余款")
                        || r.get::<Option<&str>, _>("ref_return") != Some(id)
                        || r.get::<Option<i64>, _>("refunded") != Some(returned)
                        || r.get::<Option<i64>, _>("refund_held") != Some(-returned)))
            {
                problem(id, "解冻流水与回执不符")
            }
            let fills=sqlx::query("SELECT coalesce(sum(f.quantity),0) base, coalesce(sum(sc.free_delta),0) gross,coalesce(sum(x.paid),0) fee,
                count(*) FILTER(WHERE f.venue<>'spot' OR f.symbol<>?2 OR f.taker_side IS NOT ?3 OR d.fill_seq IS NULL OR sc.seq IS NULL OR NOT EXISTS(SELECT 1 FROM spot_delivery_verified v WHERE v.fill_seq=f.seq)) invalid
                FROM fills f LEFT JOIN spot_deliveries d ON d.fill_seq=f.seq LEFT JOIN movements sc ON sc.seq=d.sell_cash LEFT JOIN trade_fill_fees x ON x.fill_seq=f.seq AND x.order_id=?1 WHERE (f.buy=?1 OR f.sell=?1)")
                .bind(id).bind(symbol).bind(if buy{"buy"}else{"sell"}).fetch_one(&mut *c).await?;
            if fills.get::<i64, _>("base") != base
                || fills.get::<i64, _>("gross") != gross
                || fills.get::<i64, _>("fee") != paid
                || fills.get::<i64, _>("invalid") != 0
                || i128::from(locked)
                    != i128::from(if buy { gross } else { base })
                        + i128::from(r.get::<i64, _>("stp"))
                        + i128::from(returned)
            {
                problem(id, "成交、费用与冻结资金不平")
            }
            let recorded = receipt(&r)?;
            let confirmation = r
                .get::<Option<&str>, _>("confirmation")
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            if r.get::<i64, _>("copies") != 1
                || !confirmation.is_some_and(|v| {
                    v["state"] == state && v["filled"] == fmt(base) && v["quoteOrder"] == recorded
                })
            {
                problem(id, "初始回报与已保存凭证不符")
            }
        }
    }
    let mut missing=sqlx::query_scalar::<_,String>("SELECT coalesce(json_extract(x.result,'$.id'),'') FROM commands x WHERE json_type(x.result,'$.quoteOrder')='object' AND NOT EXISTS(SELECT 1 FROM spot_quote_orders q JOIN orders o ON o.id=q.order_id WHERE q.order_id=json_extract(x.result,'$.id') AND o.uid=x.uid)").fetch(&mut *c);
    while let Some(id) = missing.try_next().await? {
        problem(&id, "初始回报缺少委托凭证")
    }
    Ok(json!({"available":true,"orders":checked,"mismatches":errors,"issues":issues}))
}

pub async fn audit(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let _permit = AUDIT.try_acquire().map_err(|_| {
        Error(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "按金额市价委托正在核对".into(),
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
    commissions::bnb::archive(&mut c).await?;
    let mut tx = c.begin().await?;
    let r = inspect(&mut tx).await?;
    tx.commit().await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "按金额市价委托与资金流水存在差异")
}
