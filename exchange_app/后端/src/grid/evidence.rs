use super::*;
use rusqlite::{Connection as Db, params};
const SCHEMA: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('spot_grids','spot_grid_legs','spot_grid_hits')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='spot_grid') OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind')='spot_grid')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 3
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "网格历史缺失，请核对原始账本",
    )?;
    sqlx::raw_sql(include_str!("../../grid.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn proof(db: &Db, uid: &str, nonce: &str, request: &str, result: Value) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=? AND nonce=? AND fingerprint=? AND result=?)",params![uid,nonce,digest(request.as_bytes()),result.to_string()],|r|r.get(0))?)
}
fn inspect(db: &Db, count: i64, legs: i64) -> Result<bool> {
    let marker: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let lab = crate::ledger::environment_name(marker)? == "c2c-sandbox";
    let mut plans = db.prepare("SELECT * FROM spot_grids ORDER BY seq")?;
    let mut rows = plans.query([])?;
    let mut checked = 0;
    let mut commands = count;
    let mut ends = 0i64;
    while let Some(r) = rows.next()? {
        let id = r.get::<_, String>("id")?;
        let uid = r.get::<_, String>("uid")?;
        let body = r.get::<_, String>("request")?;
        let v: Value = serde_json::from_str(&body).map_err(|_| bad("网格请求损坏"))?;
        let t = &v["terms"];
        let s = parse(&t["spec"])?;
        let rates = read_rates(&t["fees"])?;
        let mark = number(t, "mark")?;
        let guards = s.guards()?;
        let start = r.get::<_, i64>("created_ms")?;
        let end = r.get::<_, i64>("expires_ms")?;
        let ended = r.get::<_, Option<i64>>("ended_ms")?;
        let state = r.get::<_, String>("state")?;
        let why = r.get::<_, String>("reason")?;
        let stopped = r.get::<_, i64>("cancelled")?;
        let seen = t["observedMs"].as_i64().unwrap_or(0);
        let quoted = t["previewMs"].as_i64().unwrap_or(0);
        if v["kind"]!=KIND||t["id"]!=id||t["owner"]!=uid||t["layout"]!=s.layout(mark,rates,lab)?
 ||s.symbol!=r.get::<_,String>("symbol")?||fixed(&s.quantity)?!=r.get::<_,i64>("quantity")?
 ||s.grids!=r.get::<_,i64>("floors")?||s.rounds!=r.get::<_,i64>("rounds")?
 ||end-start!=s.seconds*1000||guards!=(r.get("down")?,r.get("up")?)
 ||!(0..60000).contains(&start.saturating_sub(quoted))||!(0..=90000).contains(&quoted.saturating_sub(seen))
 ||!db.query_row("SELECT EXISTS(SELECT 1 FROM spot_reference_samples WHERE symbol=? AND observed_ms=? AND price=?)",params![s.symbol,seen,mark],|r|r.get::<_,bool>(0))?
 ||!proof(db,&uid,&r.get::<_,String>("nonce")?,&body,receipt(&id,&uid,&s.symbol,"create",s.grids,start))?
 ||!db.query_row("SELECT EXISTS(SELECT 1 FROM audit WHERE actor=? AND action='spot_grid' AND target=? AND reason='create')",params![uid,id],|r|r.get::<_,bool>(0))?{return Ok(false)}
        if rates.revision==0{
 if rates.maker!=0||rates.taker!=0{return Ok(false)}
 }else if !db.query_row("SELECT EXISTS(SELECT 1 FROM trade_fee_schedules WHERE seq=? AND venue='spot' AND symbol=? AND maker_ppm=? AND taker_ppm=?)",params![rates.revision,s.symbol,rates.maker,rates.taker],|r|r.get::<_,bool>(0))?{return Ok(false)}
        if let Some(at) = ended {
            ends += 1;
            if !db.query_row("SELECT EXISTS(SELECT 1 FROM audit WHERE actor=? AND action='spot_grid_end' AND target=? AND reason=?)",params![uid,id,why],|r|r.get::<_,bool>(0))?||state=="active"||(state=="expired"&&at<end){return Ok(false)}
            if let Some(nonce) = r.get::<_, Option<String>>("stop_nonce")? {
                commands += 1;
                if state != "stopped"
                    || why != "用户停止"
                    || !proof(
                        db,
                        &uid,
                        &nonce,
                        &json!({"kind":"grid_stop","id":id}).to_string(),
                        receipt(&id, &uid, &s.symbol, "stop", stopped, at),
                    )?
                {
                    return Ok(false);
                }
            } else if why == "用户停止" {
                return Ok(false);
            }
        } else if state != "active" || !why.is_empty() || stopped != 0 {
            return Ok(false);
        }
        let mut stmt=db.prepare("SELECT l.cell,l.leg,l.at_ms,o.*,COALESCE(f.revision,0) fee_rev FROM spot_grid_legs l JOIN orders o ON o.id=l.child LEFT JOIN trade_order_fees f ON f.order_id=o.id WHERE l.plan=? ORDER BY l.cell,l.leg")?;
        let mut items = stmt.query([&id])?;
        let mut heads = vec![(0i64, false, start); s.grids as usize];
        let mut cancelled = 0;
        while let Some(o) = items.next()? {
            checked += 1;
            let cell = o.get::<_, i64>("cell")?;
            let turn = o.get::<_, i64>("leg")?;
            let ts = o.get::<_, i64>("at_ms")?;
            if !(1..=s.grids).contains(&cell) {
                return Ok(false);
            }
            let (prev, ok, time) = &mut heads[(cell - 1) as usize];
            let expected = engine::leg(t, cell, turn)?;
            let is_buy = expected["side"] == "buy";
            let status = o.get::<_, String>("state")?;
            let qty = number(&expected, "quantity")?;
            let price = number(&expected, "price")?;
            let remain = o.get::<_, i64>("remaining")?;
            let prevented = o.get::<_, i64>("stp_prevented")?;
            let filled = qty - remain - prevented;
            let oid = o.get::<_, String>("id")?;
            let locked = if status != "open" {
                0
            } else if is_buy {
                notional(remain, price)?
            } else {
                remain
            };
            if turn != *prev + 1
                || turn > 2 * s.rounds
                || ts < *time
                || ts >= end
                || ended.is_some_and(|x| ts > x)
                || (turn > 1 && !*ok)
                || (turn == 1 && ts != start)
                || o.get::<_, String>("uid")? != uid
                || o.get::<_, String>("symbol")? != s.symbol
                || o.get::<_, String>("wallet")? != "spot"
                || o.get::<_, String>("venue")? != "spot"
                || o.get::<_, String>("kind")? != "limit"
                || o.get::<_, String>("side")? != expected["side"]
                || o.get::<_, i64>("price")? != price
                || o.get::<_, i64>("quantity")? != qty
                || o.get::<_, i64>("amend_count")? != 0
                || o.get::<_, i64>("fee_rev")? != rates.revision
                || o.get::<_, String>("time_in_force")?
                    != if turn == 1 { "POST_ONLY" } else { "GTC" }
                || (turn > 1
                    && o.get::<_, Option<String>>("stp_mode")?.as_deref() != Some("EXPIRE_TAKER"))
                || locked != o.get::<_, i64>("reserve")?
                || filled < 0
                || (ended.is_some() && status == "open")
                || (status == "filled" && remain != 0)
                || db.query_row(
                    "SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=?1 OR sell=?1",
                    [&oid],
                    |r| r.get::<_, i64>(0),
                )? != filled
            {
                return Ok(false);
            }
            if status == "cancelled" {
                cancelled += 1
            }
            (*prev, *ok, *time) = (turn, status == "filled" && prevented == 0, ts);
        }
        if stopped > cancelled
            || heads.iter().any(|(leg, filled, _)| {
                *leg == 0 || (state == "completed" && (!filled || *leg != 2 * s.rounds))
            })
        {
            return Ok(false);
        }
    }
    let (n,a,b): (i64,i64,i64)=db.query_row("SELECT (SELECT COUNT(*) FROM commands WHERE json_extract(result,'$.kind')='spot_grid'), (SELECT COUNT(*) FROM audit WHERE action='spot_grid'), (SELECT COUNT(*) FROM audit WHERE action='spot_grid_end')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let invalid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM spot_grid_hits h LEFT JOIN spot_grids g ON g.id=h.plan
 WHERE g.id IS NULL OR h.observed_ms<g.created_ms OR NOT COALESCE((h.price<=g.down OR h.price>=g.up),0)
 OR NOT EXISTS(SELECT 1 FROM spot_reference_samples s WHERE s.symbol=g.symbol AND s.price=h.price AND s.observed_ms=h.observed_ms))
 OR EXISTS(SELECT 1 FROM spot_grids g WHERE reason IN('触及上界停止价','触及下界停止价') AND NOT EXISTS(SELECT 1 FROM spot_grid_hits WHERE plan=g.id))",[],|r|r.get(0))?;
    Ok(checked == legs && n == commands && a == count && b == ends && !invalid)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let tables: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if tables != 3 {
        return Ok((
            0,
            0,
            tables == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count = db.query_row("SELECT COUNT(*) FROM spot_grids", [], |r| r.get(0))?;
    let legs = db.query_row("SELECT COUNT(*) FROM spot_grid_legs", [], |r| r.get(0))?;
    if count == 0 {
        return Ok((
            0,
            legs,
            legs == 0
                && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?
                && !db.query_row("SELECT EXISTS(SELECT 1 FROM spot_grid_hits)", [], |r| {
                    r.get::<_, bool>(0)
                })?,
        ));
    }
    Ok((count, legs, inspect(db, count, legs)?))
}
