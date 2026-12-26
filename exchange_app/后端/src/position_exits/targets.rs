//! Keep the original pricing evidence verifiable after the position is
//! resized, replaced, transferred or closed. Only immutable fields are sealed.
use super::*;
use futures_util::TryStreamExt;
use ring::hmac;

const PLAN: &str="json_array(p.id,p.uid,p.contract_id,p.symbol,p.strategy,p.working,p.is_long,p.quantity,
  p.high_trigger,p.low_trigger,p.high_limit,p.low_limit,p.high_tif,p.low_tif,p.high_match,p.low_match,
  p.stp_mode,p.tier,p.created_ms,COALESCE(f.revision,0))";

fn evidence(plan: &str, terms: &Value) -> Vec<u8> {
    format!("perp-exit-receipt/1/{plan}/{terms}").into_bytes()
}

pub(super) async fn seal(
    app: &App,
    c: &mut SqliteConnection,
    ack: &mut Value,
    terms: Value,
) -> Result<()> {
    let sql = format!(
        "SELECT {PLAN} FROM exit_plans p LEFT JOIN trade_exit_plan_fees f ON f.plan=p.id WHERE p.id=? AND p.uid=?"
    );
    let plan: String = sqlx::query_scalar(&sql)
        .bind(text(ack, "id", 64)?)
        .bind(text(ack, "owner", 64)?)
        .fetch_one(c)
        .await?;
    ack["triggerSeal"] = json!(hex::encode(
        hmac::sign(&app.market_cursor_key, &evidence(&plan, &terms)).as_ref()
    ));
    ack["triggerEstimates"] = terms;
    Ok(())
}

// A carried segment has a different contract and potentially a new entry.
// Authenticate the original fixed plan before using any quoted amount.
pub(crate) async fn read_verified(
    c: &mut SqliteConnection,
    root: &str,
    uid: &str,
    long: bool,
    symbol: &str,
) -> Result<Option<Value>> {
    let sql=format!("SELECT a.result,{PLAN} snapshot,p.symbol,p.is_long FROM commands a
        JOIN exit_plans p ON p.uid=a.uid AND p.id=json_extract(a.result,'$.id')
        LEFT JOIN trade_exit_plan_fees f ON f.plan=p.id
        WHERE a.uid=? AND json_extract(a.result,'$.id')=? AND json_type(a.result,'$.triggerEstimates')='object'");
    let Some(r) = sqlx::query(&sql)
        .bind(uid)
        .bind(root)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(None);
    };
    let key: Vec<u8> = sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
        .fetch_one(c)
        .await?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
    let invalid = || bad("设单试算回执待核对");
    let ack: Value = serde_json::from_str(r.get("result")).map_err(|_| invalid())?;
    ensure(
        r.get::<bool, _>("is_long") == long
            && r.get::<&str, _>("symbol") == symbol
            && verified(&key, r.get("snapshot"), &ack),
        "设单试算回执待核对",
    )?;
    Ok(Some(ack["triggerEstimates"].clone()))
}
fn verified(key: &hmac::Key, snapshot: &str, ack: &Value) -> bool {
    let seal = ack["triggerSeal"]
        .as_str()
        .and_then(|s| hex::decode(s).ok())
        .unwrap_or_default();
    hmac::verify(key, &evidence(snapshot, &ack["triggerEstimates"]), &seal).is_ok()
}
pub(super) async fn audit(c: &mut SqliteConnection, current: bool) -> Result<(i64, i64)> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM commands WHERE json_type(result,'$.triggerEstimates')='object'",
    )
    .fetch_one(&mut *c)
    .await?;
    let missing:i64=sqlx::query_scalar("SELECT COUNT(*) FROM commands WHERE json_type(result,'$.triggerSeal') IS NOT NULL AND json_type(result,'$.triggerEstimates') IS NOT 'object'").fetch_one(&mut *c).await?;
    if !current || count == 0 {
        return Ok((count, missing + count));
    }
    let key: Vec<u8> = sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
        .fetch_one(&mut *c)
        .await?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
    let guards:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('exit_estimate_keep','exit_estimate_retain')").fetch_one(&mut *c).await?;
    let mut errors = missing + 2 - guards;
    let sql = format!(
        "SELECT a.result,{PLAN} snapshot FROM commands a
        LEFT JOIN exit_plans p ON p.uid=a.uid AND p.id=json_extract(a.result,'$.id')
        LEFT JOIN trade_exit_plan_fees f ON f.plan=p.id
        WHERE json_type(a.result,'$.triggerEstimates')='object'"
    );
    let mut rows = sqlx::query(&sql).fetch(&mut *c);
    while let Some(row) = rows.try_next().await? {
        let ack: Value =
            serde_json::from_str(row.get("result")).map_err(|_| bad("条件试算回执损坏"))?;
        if !verified(&key, row.get("snapshot"), &ack) {
            errors += 1;
        }
    }
    Ok((count, errors))
}
