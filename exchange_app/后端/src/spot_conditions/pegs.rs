use super::*;
use trade::spot_peg::{self, Quote};
pub mod audit;

pub const COLUMNS: &str =
    "(SELECT terms FROM spot_condition_peg_legs WHERE plan=p.id AND leg='takeProfit') take_peg,
 (SELECT terms FROM spot_condition_peg_legs WHERE plan=p.id AND leg='stopLoss') stop_peg";

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('spot_condition_peg_legs','spot_condition_peg_samples','spot_list_peg_activations')").fetch_one(&mut *c).await?;
    ensure(n == 0 || n == 3, "条件盘口记录结构不完整")?;
    if n == 0 {
        ensure(!audit::evidence(c).await?, "条件盘口授权存在，历史凭证缺失")?;
    }
    sqlx::raw_sql(include_str!("../../spot_condition_pegs.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub(super) fn authorization(take: Option<&Leg<'_>>, stop: Option<&Leg<'_>>) -> Value {
    let mut terms = json!({});
    for (key, leg) in [("takeProfit", take), ("stopLoss", stop)] {
        if let Some(v) = leg.and_then(|l| l.peg.as_ref()) {
            terms[key] = v.clone()
        }
    }
    terms
}
pub(super) async fn enroll(
    c: &mut SqliteConnection,
    id: &str,
    take: Option<&Leg<'_>>,
    stop: Option<&Leg<'_>>,
) -> Result<()> {
    for (key, leg) in [("takeProfit", take), ("stopLoss", stop)] {
        if let Some(l) = leg
            && let Some(terms) = &l.peg
        {
            sqlx::query(
                "INSERT INTO spot_condition_peg_legs(plan,leg,terms,reserve_price) VALUES(?,?,?,?)",
            )
            .bind(id)
            .bind(key)
            .bind(terms.to_string())
            .bind(l.price)
            .execute(&mut *c)
            .await?;
        }
    }
    Ok(())
}
pub(super) async fn sample(
    c: &mut SqliteConnection,
    id: &str,
    key: &str,
    seq: i64,
    quote: Option<&Quote>,
    reason: &str,
) -> Result<()> {
    let at = quote
        .and_then(|q| q.snapshot["atMs"].as_i64())
        .unwrap_or_else(now_ms);
    sqlx::query("INSERT INTO spot_condition_peg_samples(plan,leg,fill,at_ms,snapshot,reason) VALUES(?,?,?,?,?,?)")
        .bind(id).bind(key).bind(seq).bind(at).bind(quote.map(|q|q.snapshot.to_string())).bind(reason).execute(c).await?;
    Ok(())
}
// Capture before another print from the same aggressor can consume the next price level.
pub(super) struct TriggerBook<'a> {
    symbol: &'a str,
    inflight: &'a str,
    fill: i64,
    quotes: std::collections::HashMap<(String, String), std::result::Result<Quote, String>>,
}
impl<'a> TriggerBook<'a> {
    pub(super) fn new(symbol: &'a str, inflight: &'a str, fill: i64) -> Self {
        Self {
            symbol,
            inflight,
            fill,
            quotes: Default::default(),
        }
    }
    pub(super) async fn capture(
        &mut self,
        c: &mut SqliteConnection,
        id: &str,
        key: &str,
        side: &str,
        terms: Option<&str>,
    ) -> Result<()> {
        let Some(raw) = terms else { return Ok(()) };
        let value = match self.quotes.entry((side.to_owned(), raw.to_owned())) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let instruction = trade::price_match::read_snapshot(raw)?;
                let sampled = match spot_peg::condition_quote(
                    c,
                    &instruction,
                    self.symbol,
                    side,
                    Some(self.inflight),
                )
                .await
                {
                    Ok(q) => Ok(q),
                    Err(e) if e.0 == StatusCode::UNPROCESSABLE_ENTITY => Err(e.1),
                    Err(e) => return Err(e),
                };
                entry.insert(sampled)
            }
        };
        match value {
            Ok(q) => sample(c, id, key, self.fill, Some(q), "").await,
            Err(reason) => sample(c, id, key, self.fill, None, reason).await,
        }
    }
}
pub(super) fn captured(row: &SqliteRow) -> Result<Option<Quote>> {
    if let Some(reason) = row.get::<Option<&str>, _>("peg_failure") {
        ensure(reason.is_empty(), reason)?;
        let raw = row
            .get::<Option<&str>, _>("peg_snapshot")
            .ok_or_else(|| unavailable("触发盘口凭证缺失"))?;
        return Ok(Some(Quote::captured(trade::price_match::read_snapshot(
            raw,
        )?)?));
    }
    Ok(None)
}
pub(super) fn enrich_leg(row: &SqliteRow, take: bool, leg: &mut Value) {
    if let Some(raw) = row
        .try_get::<Option<&str>, _>(if take { "take_peg" } else { "stop_peg" })
        .ok()
        .flatten()
        && let Ok(terms) = serde_json::from_str::<Value>(raw)
    {
        leg["reservePrice"] = leg["price"].clone();
        leg["price"] = terms["price"].clone();
        for k in ["pegPriceType", "pegOffsetType", "pegOffsetValue"] {
            leg[k] = terms[k].clone();
        }
    }
}
