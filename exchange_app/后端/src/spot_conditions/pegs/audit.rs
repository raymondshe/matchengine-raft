use super::*;
use futures_util::TryStreamExt;
use sqlx::sqlite::SqliteConnectOptions;
use tokio::sync::Semaphore;

static ACTIVE: Semaphore = Semaphore::const_new(1);
pub(crate) async fn evidence(c: &mut SqliteConnection) -> Result<bool> {
    let ack:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.pegLegs')='object' OR json_type(result,'$.followUp.takeProfit.pegPriceType')='text' OR json_type(result,'$.followUp.stopLoss.pegPriceType')='text')").fetch_one(&mut *c).await?;
    if ack {
        return Ok(true);
    }
    let lists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_order_lists')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !lists {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_order_lists WHERE json_type(take_leg,'$.pegPriceType')='text' OR json_type(stop_leg,'$.pegPriceType')='text')").fetch_one(c).await?)
}
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('spot_condition_peg_legs','spot_condition_peg_samples','spot_list_peg_activations','command_condition_peg_owner','spot_peg_trigger_sample','spot_peg_trigger_child','spot_peg_list_activation','spot_condition_peg_legs_insert','spot_condition_peg_legs_update','spot_condition_peg_legs_delete','spot_condition_peg_samples_insert','spot_condition_peg_samples_update','spot_condition_peg_samples_delete','spot_list_peg_activations_insert','spot_list_peg_activations_update','spot_list_peg_activations_delete')").fetch_one(&mut *c).await?;
    if n == 0 {
        return Ok(
            json!({"available":false,"legs":0,"samples":0,"orders":0,"listActivations":0,"mismatches":i64::from(evidence(c).await?)}),
        );
    }
    ensure(n == 16, "条件盘口档案结构不完整")?;
    let mut mismatches: i64 = sqlx::query_scalar(include_str!("checks.sql"))
        .fetch_one(&mut *c)
        .await?;
    let activations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spot_list_peg_activations")
        .fetch_one(&mut *c)
        .await?;
    let (mut legs, mut samples, mut orders) = (0, 0, 0);
    let mut rows=sqlx::query("SELECT a.*,p.uid,p.side,p.symbol,p.state,p.winner,p.reason plan_reason,p.reference_seq,p.observed_seq,p.maker_id,p.child_id,
        CASE a.leg WHEN 'takeProfit' THEN p.take_kind ELSE p.stop_kind END execution,
        CASE a.leg WHEN 'takeProfit' THEN p.take_tif ELSE p.stop_tif END tif,
        CASE a.leg WHEN 'takeProfit' THEN p.take_price ELSE p.stop_price END reserved,
        s.fill,s.snapshot,s.reason,s.at_ms,f.venue fill_venue,f.symbol fill_symbol,f.created*1000+coalesce(f.subsecond_ms,0) fill_ms,
        b.revision book_head,g.snapshot accepted,o.uid child_owner,o.symbol child_symbol,o.side child_side,o.wallet child_wallet,p.wallet,
        o.price child_price FROM spot_condition_peg_legs a JOIN spot_plans p ON p.id=a.plan
        LEFT JOIN spot_condition_peg_samples s ON s.plan=a.plan AND s.leg=a.leg LEFT JOIN fills f ON f.seq=s.fill
        LEFT JOIN depth_books b ON b.venue='spot' AND b.symbol=p.symbol
        LEFT JOIN orders o ON o.id=CASE WHEN a.leg='takeProfit' AND p.take_kind='maker' THEN p.maker_id WHEN a.leg=p.winner THEN p.child_id END
        LEFT JOIN spot_peg_orders g ON g.order_id=o.id").fetch(c);
    while let Some(r) = rows.try_next().await? {
        legs += 1;
        let t = trade::price_match::read_snapshot(r.get("terms"))?;
        let mode = spot_peg::Instruction::read(&t)?;
        let kind = r.get::<&str, _>("execution");
        let key = r.get::<&str, _>("leg");
        let maker = kind == "maker";
        let active = maker || r.get::<Option<&str>, _>("winner") == Some(key);
        let fill = r.get::<Option<i64>, _>("fill");
        let accepted = r.get::<Option<&str>, _>("accepted");
        if !matches!(kind, "maker" | "limit")
            || maker && key != "takeProfit"
            || mode.policy(r.get("tif")).is_err()
            || r.get::<i64, _>("reserve_price") != r.get::<i64, _>("reserved")
            || active != fill.is_some()
        {
            mismatches += 1;
        }
        if !active {
            continue;
        }
        samples += 1;
        let symbol = r.get::<&str, _>("symbol");
        let side = r.get::<&str, _>("side");
        let seq = if maker {
            Some(r.get::<i64, _>("reference_seq"))
        } else {
            r.get("observed_seq")
        };
        let time = r.get::<Option<i64>, _>("at_ms").unwrap_or(0);
        if fill != seq
            || r.get::<Option<&str>, _>("fill_venue") != Some("spot")
            || r.get::<Option<&str>, _>("fill_symbol") != Some(symbol)
            || time < r.get::<Option<i64>, _>("fill_ms").unwrap_or(0)
        {
            mismatches += 1;
        }
        let oid = if maker {
            r.get::<Option<&str>, _>("maker_id")
        } else {
            r.get("child_id")
        };
        if oid.is_some() {
            orders += 1;
        }
        let raw = r.get::<Option<&str>, _>("snapshot");
        if let Some(s) = raw {
            let q = trade::price_match::read_snapshot(s)?;
            let book = if (side == "buy") == (t["pegPriceType"] == "PRIMARY_PEG") {
                "buy"
            } else {
                "sell"
            };
            let prices = q["levels"].as_array().and_then(|xs| {
                xs.iter()
                    .map(|p| fixed(p.as_str()?).ok())
                    .collect::<Option<Vec<_>>>()
            });
            let valid = prices.is_some_and(|p| {
                p.len() == t["pegOffsetValue"].as_u64().unwrap_or(101) as usize + 1
                    && p.iter().all(|x| x % 1_000_000 == 0)
                    && p.windows(2).all(|w| {
                        if book == "buy" {
                            w[0] > w[1]
                        } else {
                            w[0] < w[1]
                        }
                    })
                    && p.last().is_some_and(|v| {
                        q["peggedPrice"] == fmt(*v)
                            && (oid.is_none() || Some(*v) == r.get::<Option<i64>, _>("child_price"))
                    })
            });
            if !valid
                || q["source"] != "venue-spot"
                || q["symbol"] != symbol
                || q["side"] != side
                || q["bookSide"] != book
                || q["atMs"] != time
                || q["level"].as_u64() != t["pegOffsetValue"].as_u64().map(|x| x + 1)
                || ["pegPriceType", "pegOffsetType", "pegOffsetValue"]
                    .iter()
                    .any(|k| q[k] != t[k])
                || q.get("submittedPrice") != t.get("price")
                || q["bookRevision"]
                    .as_str()
                    .and_then(|v| v.parse::<i64>().ok())
                    .is_none_or(|v| v <= 0 || v > r.get::<Option<i64>, _>("book_head").unwrap_or(0))
                || r.get::<Option<&str>, _>("reason") != Some("")
            {
                mismatches += 1;
            }
        } else if maker
            || oid.is_some()
            || r.get::<Option<&str>, _>("reason").unwrap_or("").is_empty()
        {
            mismatches += 1;
        }
        if oid.is_some()
            && (accepted.is_none()
                || raw != accepted
                || r.get::<Option<&str>, _>("child_owner") != Some(r.get("uid"))
                || r.get::<Option<&str>, _>("child_symbol") != Some(symbol)
                || r.get::<Option<&str>, _>("child_side") != Some(side)
                || r.get::<Option<&str>, _>("child_wallet") != Some(r.get("wallet")))
        {
            mismatches += 1;
        }
        if !maker
            && oid.is_none()
            && (r.get::<&str, _>("state") != "expired"
                || r.get::<&str, _>("plan_reason").is_empty())
        {
            mismatches += 1;
        }
    }
    Ok(
        json!({"available":true,"legs":legs,"samples":samples,"orders":orders,"listActivations":activations,"mismatches":mismatches}),
    )
}
pub async fn audit(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS, "条件盘口正在核对".into()))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let r = inspect(&mut tx).await?;
    tx.commit().await?;
    println!("{r}");
    ensure(
        r["mismatches"] == 0,
        "条件盘口授权、触发成交和子单回执不一致",
    )
}
