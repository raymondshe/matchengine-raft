use super::*;
pub mod audit;

pub const MIN_DELTA: i64 = 10;
pub const MAX_DELTA: i64 = 2000;
pub const FILTER: &str = "TRAILING_DELTA";
const SCHEMA: &str = include_str!("../../spot_trailing.sql");
pub const COLUMNS: &str = "(SELECT json_group_object(l.leg,json_object(
 'delta',l.delta,'gate',l.activation,'end',l.end_fill,
 'startSeq',s.seq,'startPrice',s.price,'startMs',s.created*1000+coalesce(s.subsecond_ms,0),
 'bestSeq',e.seq,'bestPrice',e.price,'bestMs',e.created*1000+coalesce(e.subsecond_ms,0),
 'hitSeq',h.seq,'hitPrice',h.price,'hitMs',h.created*1000+coalesce(h.subsecond_ms,0)))
 FROM spot_trail_legs l LEFT JOIN spot_trail_bands b ON b.id=l.band
 LEFT JOIN fills s ON s.seq=l.start_fill LEFT JOIN fills e ON e.seq=coalesce(l.final_extreme,b.extreme_fill)
 LEFT JOIN spot_trail_hits t ON t.plan=l.plan AND t.leg=l.leg LEFT JOIN fills h ON h.seq=t.fill WHERE l.plan=p.id) trail_state";

pub fn filter() -> Value {
    json!({"filterType":FILTER,"minTrailingAboveDelta":MIN_DELTA,"maxTrailingAboveDelta":MAX_DELTA,
        "minTrailingBelowDelta":MIN_DELTA,"maxTrailingBelowDelta":MAX_DELTA})
}
pub fn requested(v: &Value) -> bool {
    ["takeProfit", "stopLoss"]
        .iter()
        .any(|key| v[key].get("trailingDelta").is_some())
}
pub(super) fn delta(v: &Value, kind: &str) -> Result<Option<i64>> {
    v.get("trailingDelta")
        .map(|raw| {
            ensure(kind != "maker", "只挂单不接受跟踪条件")?;
            raw.as_i64()
                .filter(|n| (MIN_DELTA..=MAX_DELTA).contains(n))
                .ok_or_else(|| bad("跟踪幅度须为 10 至 2000 个整数基点"))
        })
        .transpose()
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('spot_trail_bands','spot_trail_legs','spot_trail_hits','spot_trail_resolutions','spot_trail_list_activations')").fetch_one(&mut *c).await?;
    ensure(
        n == 5 || n == 0 && !audit::evidence(c).await?,
        "现货跟踪凭证结构不完整，请核对备份",
    )?;
    sqlx::raw_sql(SCHEMA).execute(c).await?;
    Ok(())
}

pub(super) async fn enroll(
    c: &mut SqliteConnection,
    plan: &str,
    symbol: &str,
    side: &str,
    take: Option<&Leg<'_>>,
    stop: Option<&Leg<'_>>,
) -> Result<Option<Value>> {
    let mut terms = json!({});
    for (key, leg) in [("takeProfit", take), ("stopLoss", stop)] {
        if let Some(leg) = leg
            && let Some(delta) = leg.trailing
        {
            sqlx::query("INSERT INTO spot_trail_legs(plan,leg,symbol,side,delta,activation) VALUES(?,?,?,?,?,?)")
                .bind(plan).bind(key).bind(symbol).bind(side).bind(delta).bind(leg.trigger).execute(&mut *c).await?;
            terms[key] = json!({"trailingDelta":delta,"activationPrice":leg.trigger.map(fmt)});
        }
    }
    Ok((terms != json!({})).then_some(terms))
}
fn state(r: &SqliteRow) -> Option<Value> {
    serde_json::from_str(r.try_get::<&str, _>("trail_state").ok()?).ok()
}
pub(super) fn enrich_leg(r: &SqliteRow, key: &str, leg: &mut Value) {
    if let Some(t) = state(r).and_then(|s| s.get(key).cloned()) {
        leg["trailingDelta"] = t["delta"].clone();
        leg["trigger"] = json!(t["gate"].as_i64().map(fmt));
    }
}
fn point(seq: &Value, price: &Value, ms: &Value) -> Option<Value> {
    Some(json!({"seq":seq.as_i64()?.to_string(),"price":fmt(price.as_i64()?),"atMs":ms.as_i64()?}))
}
pub(super) fn history(r: &SqliteRow) -> Option<Value> {
    let raw = state(r)?;
    let mut rows = json!({});
    for (key, t) in raw.as_object()? {
        let sell = r.get::<&str, _>("side") == "sell";
        let delta = t["delta"].as_i64()?;
        let line = t["bestPrice"]
            .as_i64()
            .map(|p| fmt(crate::trailing_stops::stop_price(p, sell, delta)));
        rows[key] = json!({"trailingDelta":delta,"activationPrice":t["gate"].as_i64().map(fmt),
            "status":if !t["hitSeq"].is_null() && r.get::<Option<&str>,_>("winner")==Some(key.as_str()){"triggered"}else if !t["end"].is_null(){"ended"}else if line.is_some(){"tracking"}else{"waiting"},
            "start":point(&t["startSeq"],&t["startPrice"],&t["startMs"]),
            "extreme":point(&t["bestSeq"],&t["bestPrice"],&t["bestMs"]),
            "stopPrice":line,"crossing":point(&t["hitSeq"],&t["hitPrice"],&t["hitMs"])});
    }
    (rows != json!({})).then_some(rows)
}
