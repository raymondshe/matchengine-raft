use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, Row, sqlite::SqliteConnectOptions};
use tokio::sync::Semaphore;

static INSPECT: Semaphore = Semaphore::const_new(1);
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let structures:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('spot_peg_orders','spot_peg_orders_no_update','spot_peg_orders_no_delete','spot_peg_orders_no_replace','commands_spot_peg')").fetch_one(&mut *c).await?;
    if structures == 0 {
        let missing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM commands WHERE json_type(result,'$.spotPeg')='object'",
        )
        .fetch_one(c)
        .await?;
        return Ok(json!({"available":false,"orders":0,"mismatches":missing}));
    }
    ensure(structures == 5, "现货盘口凭证结构不完整")?;
    let mut errors:i64=sqlx::query_scalar("SELECT count(*) FROM commands x WHERE json_type(result,'$.spotPeg')='object' AND NOT EXISTS(
        SELECT 1 FROM spot_peg_orders g JOIN orders o ON o.id=g.order_id WHERE g.order_id=json_extract(x.result,'$.id') AND o.uid=x.uid AND g.snapshot=json_extract(x.result,'$.spotPeg')
        AND coalesce(g.amendment,0)=CAST(coalesce(json_extract(x.result,'$.revision'),'0') AS INTEGER))").fetch_one(&mut *c).await?;
    let mut count = 0;
    let conditional: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_condition_peg_samples')",
    )
    .fetch_one(&mut *c)
    .await?;
    let child = if conditional {
        "+ (SELECT count(*) FROM spot_plans p JOIN spot_condition_peg_samples s ON s.plan=p.id AND s.snapshot=g.snapshot WHERE (p.maker_id=g.order_id AND s.leg='takeProfit') OR (p.child_id=g.order_id AND s.leg=p.winner))"
    } else {
        ""
    };
    let reduced = if conditional {
        "(SELECT old_total FROM spot_condition_reductions WHERE order_id=o.id ORDER BY seq LIMIT 1),"
    } else {
        ""
    };
    let select=format!("SELECT g.*,o.venue,o.kind,o.side,o.symbol,o.price,o.time_in_force,o.created,
        coalesce((SELECT old_total FROM order_amendments WHERE uid=o.uid AND original=o.id ORDER BY seq LIMIT 1),{reduced}o.quantity) original_quantity,
        b.revision book_revision,a.new_price,a.result_order,a.method,a.uid amendment_owner,o.uid,
        (SELECT count(*) FROM commands x WHERE json_type(x.result,'$.spotPeg')='object' AND json_extract(x.result,'$.id')=g.order_id AND x.uid=o.uid AND json_extract(x.result,'$.spotPeg')=g.snapshot) {child} copies
        FROM spot_peg_orders g LEFT JOIN orders o ON o.id=g.order_id LEFT JOIN depth_books b ON b.venue=o.venue AND b.symbol=o.symbol LEFT JOIN order_amendments a ON a.seq=g.amendment");
    let mut rows = sqlx::query(&select).fetch(c);
    while let Some(r) = rows.try_next().await? {
        count += 1;
        let q: Value = super::super::price_match::read_snapshot(r.get("snapshot"))?;
        let side = r.get::<Option<&str>, _>("side");
        let symbol = r.get::<Option<&str>, _>("symbol");
        let price = r.get::<Option<i64>, _>("price");
        let policy = r.get::<Option<&str>, _>("time_in_force");
        let valid = Instruction::read(&q).ok().is_some_and(|instruction| {
            let book = instruction.book_side(side.unwrap_or(""));
            let level = usize::from(instruction.offset) + 1;
            let prices = q["levels"].as_array().and_then(|xs| {
                xs.iter()
                    .map(|p| fixed(p.as_str()?).ok())
                    .collect::<Option<Vec<_>>>()
            });
            q["bookSide"] == book
                && q["pegOffsetType"] == "PRICE_LEVEL"
                && q["level"].as_u64() == Some(level as u64)
                && (if instruction.primary {
                    matches!(policy, Some("GTC" | "POST_ONLY"))
                } else {
                    matches!(policy, Some("GTC" | "IOC" | "FOK"))
                })
                && prices.is_some_and(|xs| {
                    xs.len() == level
                        && xs.iter().all(|p| p % 1_000_000 == 0)
                        && xs.last().copied() == price
                        && xs.windows(2).all(|pp| {
                            if book == "buy" {
                                pp[0] > pp[1]
                            } else {
                                pp[0] < pp[1]
                            }
                        })
                })
        });
        let address = r.get::<Option<i64>, _>("amendment");
        let nominal = q.get("submittedPrice").is_none_or(|v| {
            v.as_str().and_then(|s| fixed(s).ok()).is_some_and(|p| {
                p % 1_000_000 == 0
                    && r.get::<Option<i64>, _>("original_quantity")
                        .and_then(|qty| notional(qty, p).ok())
                        .is_some_and(|v| v >= 5 * SCALE)
            })
        });
        let at = q["atMs"].as_i64().unwrap_or(0);
        if !valid
            || !nominal
            || q["source"] != "venue-spot"
            || r.get::<Option<&str>, _>("venue") != Some("spot")
            || r.get::<Option<&str>, _>("kind") != Some("limit")
            || q["side"].as_str() != side
            || !matches!(side, Some("buy" | "sell"))
            || q["symbol"].as_str() != symbol
            || !symbol.is_some_and(|s| BASES.contains(&s))
            || !price.is_some_and(|p| q["peggedPrice"] == fmt(p))
            || at <= 0
            || at / 1000 > r.get::<Option<i64>, _>("created").unwrap_or(0)
            || q["bookRevision"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .is_none_or(|n| n < 1 || n > r.get::<Option<i64>, _>("book_revision").unwrap_or(0))
            || r.get::<i64, _>("copies") != 1
            || (address.is_some()
                && (r.get::<Option<i64>, _>("new_price") != price
                    || r.get::<Option<&str>, _>("result_order") != Some(r.get("order_id"))
                    || r.get::<Option<&str>, _>("method") != Some("replace")
                    || r.get::<Option<&str>, _>("amendment_owner")
                        != r.get::<Option<&str>, _>("uid")))
        {
            errors += 1;
        }
    }
    Ok(json!({"available":true,"orders":count,"mismatches":errors}))
}
pub async fn audit(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = INSPECT.try_acquire().map_err(|_| {
        Error(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "正在核对现货盘口凭证".into(),
        )
    })?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let result = inspect(&mut tx).await?;
    tx.commit().await?;
    println!("{result}");
    ensure(result["mismatches"] == 0, "现货盘口价格、委托与回执不一致")
}
