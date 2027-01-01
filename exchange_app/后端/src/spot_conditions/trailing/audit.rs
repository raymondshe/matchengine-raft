use super::*;
use futures_util::TryStreamExt;
use sqlx::sqlite::SqliteConnectOptions;
use std::collections::HashMap;
use tokio::sync::Semaphore;

static ACTIVE: Semaphore = Semaphore::const_new(1);

pub(super) async fn evidence(c: &mut SqliteConnection) -> Result<bool> {
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.trailingLegs')='object' OR json_type(result,'$.followUp.stopLoss.trailingDelta')='integer' OR json_type(result,'$.followUp.takeProfit.trailingDelta')='integer')").fetch_one(&mut *c).await? {return Ok(true);}
    let has: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_order_lists')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !has {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_order_lists WHERE json_type(stop_leg,'$.trailingDelta')='integer' OR json_type(take_leg,'$.trailingDelta')='integer')").fetch_one(c).await?)
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Window {
    symbol: String,
    sell: bool,
    upper: bool,
    gate: Option<i64>,
    delta: i64,
    after: i64,
    end: i64,
}
#[derive(Clone, Copy, Default)]
struct Outcome {
    start: Option<i64>,
    best: Option<i64>,
    hit: Option<i64>,
}
async fn replay(c: &mut SqliteConnection, w: &Window) -> Result<Outcome> {
    let mut tape=sqlx::query_as::<_,(i64,i64)>("SELECT seq,price FROM fills WHERE venue='spot' AND symbol=? AND seq>? AND seq<=? ORDER BY seq")
        .bind(&w.symbol).bind(w.after).bind(w.end).fetch(c);
    let mut result = Outcome::default();
    let mut extreme = 0;
    while let Some((seq, price)) = tape.try_next().await? {
        if result.start.is_none() {
            if w.gate
                .is_some_and(|gate| if w.upper { price < gate } else { price > gate })
            {
                continue;
            }
            result.start = Some(seq);
            result.best = Some(seq);
            extreme = price;
        } else if (w.sell && price > extreme) || (!w.sell && price < extreme) {
            extreme = price;
            result.best = Some(seq);
        } else {
            let line = crate::trailing_stops::stop_price(extreme, w.sell, w.delta);
            if (w.sell && price <= line) || (!w.sell && price >= line) {
                result.hit = Some(seq);
                break;
            }
        }
    }
    Ok(result)
}

async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let names: Vec<&str> = SCHEMA
        .lines()
        .filter(|l| l.starts_with("CREATE "))
        .filter_map(|l| l.split_whitespace().nth(5))
        .map(|s| s.split('(').next().unwrap_or(s))
        .collect();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN(SELECT value FROM json_each(?))",
    )
    .bind(json!(names).to_string())
    .fetch_one(&mut *c)
    .await?;
    let mut report = json!({"available":n>0,"legs":0,"tracking":0,"crossings":0,"bands":0,"listActivations":0,"mismatches":0});
    if n == 0 {
        report["mismatches"] = json!(i64::from(evidence(c).await?));
        return Ok(report);
    }
    ensure(n as usize == names.len(), "现货跟踪账本结构不完整")?;
    let mut errors: i64 = sqlx::query_scalar(include_str!("checks.sql"))
        .fetch_one(&mut *c)
        .await?;
    let mut cache = HashMap::new();
    let (mut legs, mut tracking, mut hits) = (0, 0, 0);
    let (mut plan, mut key) = (String::new(), String::new());
    loop {
        let rows=sqlx::query("SELECT l.*,p.state,p.symbol market,p.side direction,p.reference_seq,p.winner,p.observed_seq,p.maker_id,p.child_id,
          CASE l.leg WHEN 'takeProfit' THEN p.take_kind ELSE p.stop_kind END execution,
          CASE l.leg WHEN 'takeProfit' THEN p.take_trigger ELSE p.stop_trigger END fixed_trigger,
          (SELECT max(seq) FROM fills WHERE venue='spot' AND symbol=p.symbol) tip,
          fin.symbol end_symbol,fin.venue end_venue,b.extreme_fill,b.symbol band_symbol,b.side band_side,b.delta band_delta,
          h.fill hit,r.winner resolved FROM spot_trail_legs l JOIN spot_plans p ON p.id=l.plan
          LEFT JOIN spot_trail_bands b ON b.id=l.band LEFT JOIN fills fin ON fin.seq=l.end_fill
          LEFT JOIN spot_trail_hits h ON h.plan=l.plan AND h.leg=l.leg LEFT JOIN spot_trail_resolutions r ON r.plan=l.plan AND r.fill=h.fill
          WHERE (l.plan,l.leg)>(?,?) ORDER BY l.plan,l.leg LIMIT 256")
          .bind(&plan).bind(&key).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            legs += 1;
            plan = r.get("plan");
            key = r.get("leg");
            let gate = r.get::<Option<i64>, _>("activation");
            let side = r.get::<&str, _>("side");
            let symbol = r.get::<&str, _>("symbol");
            let end = r.get::<Option<i64>, _>("end_fill");
            let w = Window {
                symbol: symbol.to_owned(),
                sell: side == "sell",
                upper: (side == "sell") == (key == "takeProfit"),
                gate,
                delta: r.get("delta"),
                after: r.get("reference_seq"),
                end: end.unwrap_or_else(|| r.get("tip")),
            };
            let expected = if let Some(x) = cache.get(&w) {
                *x
            } else {
                let x = replay(c, &w).await?;
                if cache.len() >= 4096 {
                    cache.clear();
                }
                cache.insert(w.clone(), x);
                x
            };
            let best = r.get::<Option<i64>, _>("extreme_fill");
            let final_best = r.get::<Option<i64>, _>("final_extreme");
            let hit = r.get::<Option<i64>, _>("hit");
            let winner = r.get::<Option<&str>, _>("winner");
            let maker_won = winner == Some("takeProfit")
                && r.get::<Option<&str>, _>("maker_id").is_some()
                && r.get::<Option<&str>, _>("maker_id") == r.get::<Option<&str>, _>("child_id");
            if best.is_some() {
                tracking += 1;
            }
            if hit.is_some() {
                hits += 1;
            }
            let valid = side == r.get::<&str, _>("direction")
                && symbol == r.get::<&str, _>("market")
                && (MIN_DELTA..=MAX_DELTA).contains(&w.delta)
                && matches!(
                    r.get::<Option<&str>, _>("execution"),
                    Some("limit" | "market")
                )
                && r.get::<Option<i64>, _>("fixed_trigger").is_none()
                && (end.is_none() == (r.get::<&str, _>("state") == "armed"))
                && w.end >= w.after
                && (end.is_none()
                    || (r.get::<Option<&str>, _>("end_venue") == Some("spot")
                        && r.get::<Option<&str>, _>("end_symbol") == Some(symbol)))
                && (best.is_none()
                    || (end.is_none()
                        && r.get::<Option<&str>, _>("band_symbol") == Some(symbol)
                        && r.get::<Option<&str>, _>("band_side") == Some(side)
                        && r.get::<Option<i64>, _>("band_delta") == Some(w.delta)))
                && (final_best.is_none() || end.is_some())
                && expected.start == r.get::<Option<i64>, _>("start_fill")
                && expected.best == best.or(final_best)
                && expected.hit == hit
                && (winner != Some(key.as_str()) || hit.is_some())
                && (hit.is_none()
                    || (end == hit
                        && hit == r.get::<Option<i64>, _>("observed_seq")
                        && r.get::<Option<&str>, _>("resolved") == winner
                        && (winner == Some(key.as_str())
                            || winner == Some("stopLoss")
                            || maker_won)));
            if !valid {
                errors += 1;
            }
        }
    }
    let (bands,lists):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM spot_trail_bands),(SELECT count(*) FROM spot_trail_list_activations)").fetch_one(c).await?;
    Ok(
        json!({"available":true,"legs":legs,"tracking":tracking,"crossings":hits,"bands":bands,"listActivations":lists,"mismatches":errors}),
    )
}
pub async fn report(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = ACTIVE
        .try_acquire()
        .map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS, "现货跟踪正在核对".into()))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let result = inspect(&mut tx).await?;
    println!("{result}");
    ensure(result["mismatches"] == 0, "现货跟踪凭证存在差异")
}
