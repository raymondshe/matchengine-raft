use super::*;
use rusqlite::{Connection as Db, params};
const SCHEMA: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('scaled_orders','scaled_legs','scaled_cancellations')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action IN ('scaled_order','scaled_cancel')) OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind') IN ('scaled_order','scaled_cancel'))";
const GUARDS: &str = "SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('scaled_order_fixed','scaled_order_keep','scaled_leg_fixed','scaled_leg_keep','scaled_cancel_fixed','scaled_cancel_keep','scaled_bind','scaled_no_amend','scaled_cancel_bind')";
const WARN: &str = "分批委托记录不完整，请核对原始账本";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        (n == 0
            && !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?)
            || (n == 3
                && sqlx::query_scalar::<_, i64>(GUARDS)
                    .fetch_one(&mut *c)
                    .await?
                    == 9),
        WARN,
    )?;
    sqlx::raw_sql(include_str!("../../scaled.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn proof(db: &Db, uid: &str, nonce: &str, request: &str, result: Value) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=? AND nonce=? AND fingerprint=? AND result=?) AND EXISTS(SELECT 1 FROM audit WHERE actor=?1 AND action=? AND target=?)",
 params![uid,nonce,digest(request.as_bytes()),result.to_string(),result["kind"].as_str(),result["id"].as_str()],|r|r.get(0))?)
}
fn number0(v: &Value, key: &str) -> Result<i64> {
    nonnegative_fixed(text(v, key, 32)?)
}
fn inspect(db: &Db, count: i64, legs: i64) -> Result<bool> {
    let (stops,records,audits):(i64,i64,i64)=db.query_row("SELECT (SELECT COUNT(*) FROM scaled_cancellations),
 (SELECT COUNT(*) FROM commands WHERE json_extract(result,'$.kind') IN ('scaled_order','scaled_cancel')),
 (SELECT COUNT(*) FROM audit WHERE action IN ('scaled_order','scaled_cancel'))",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if records != count + stops
        || audits != records
        || db.query_row(GUARDS, [], |r| r.get::<_, i64>(0))? != 9
    {
        return Ok(false);
    }
    let mut found = 0;
    let mut cancellations = 0;
    let mut batches = db.prepare("SELECT * FROM scaled_orders ORDER BY seq")?;
    let mut rows = batches.query([])?;
    while let Some(row) = rows.next()? {
        let (uid, key, raw, at): (String, String, String, i64) = (
            row.get("uid")?,
            row.get("id")?,
            row.get("request")?,
            row.get("created_ms")?,
        );
        let v: Value = serde_json::from_str(&raw).map_err(|_| bad(WARN))?;
        let t = &v["terms"];
        let s = spec(&t["spec"])?;
        let snap = &t["snapshot"];
        let f = &snap["fees"];
        let fees = Rates {
            revision: text(f, "revision", 24)?.parse().map_err(|_| bad(WARN))?,
            maker: f["makerPpm"].as_i64().ok_or_else(|| bad(WARN))?,
            taker: f["takerPpm"].as_i64().ok_or_else(|| bad(WARN))?,
        };
        if fees.revision < 0
            || !(0..=1_000_000).contains(&fees.maker)
            || !(0..=1_000_000).contains(&fees.taker)
            || fees.json() != *f
        {
            return Ok(false);
        }
        if fees.revision==0{
   if fees.maker!=0||fees.taker!=0{return Ok(false)}
  }else if !db.query_row("SELECT EXISTS(SELECT 1 FROM trade_fee_schedules WHERE seq=? AND venue=? AND symbol=? AND maker_ppm=? AND taker_ppm=?)",params![fees.revision,s.venue(),s.symbol,fees.maker,fees.taker],|r|r.get::<_,bool>(0))?{return Ok(false)}
        let layout = s.layout(&key, fees)?;
        let total = fixed(&s.quantity)?;
        let quoted = t["previewMs"].as_i64().unwrap_or(0);
        let cap = number0(snap, "borrow")?;
        let required = number(&layout, "required")?;
        let free = decimal_atoms(text(snap, "available", 32)?)?;
        if s.market != "spot" {
            let mark = number(snap, "mark")?;
            let (lo, hi) = trade::order_price_band(mark);
            if fixed(&s.lower)? < lo
                || fixed(&s.upper)? > hi
                || !(0..=90000)
                    .contains(&quoted.saturating_sub(snap["observedMs"].as_i64().unwrap_or(0)))
            {
                return Ok(false);
            }
        }
        if v["kind"] != KIND
            || t["id"] != key
            || t["owner"] != uid
            || t["spec"] != json!(s)
            || snap["layout"] != layout
            || (required - free).max(0) != cap
            || (cap > 0 && !margin_orders::borrowing(&s.effect))
            || cap > number0(snap, "credit")?
            || s.symbol != row.get::<_, String>("symbol")?
            || s.wallet() != row.get::<_, String>("wallet")?
            || s.side != row.get::<_, String>("side")?
            || s.parts != row.get::<_, i64>("parts")?
            || total != row.get::<_, i64>("quantity")?
            || !(0..60000).contains(&at.saturating_sub(quoted))
            || t["expiresMs"] != quoted.saturating_add(60000)
            || !proof(
                db,
                &uid,
                &row.get::<_, String>("nonce")?,
                &raw,
                ack(&key, &uid, &s.market, &s.symbol, KIND, s.parts, total, at),
            )?
        {
            return Ok(false);
        }
        let mut list=db.prepare("SELECT l.level,l.capacity,l.borrowed,o.*,COALESCE(f.revision,0) fee_rev,COALESCE((SELECT SUM(amount) FROM margin_loan_events m WHERE m.order_id=l.child AND action='borrow'),0) drawn
   FROM scaled_legs l JOIN orders o ON o.id=l.child LEFT JOIN trade_order_fees f ON f.order_id=o.id WHERE l.batch=? ORDER BY l.level")?;
        let mut data = list.query([&key])?;
        let (mut size, mut debt, mut active) = (0, 0, 0);
        while let Some(r) = data.next()? {
            size += 1;
            found += 1;
            let leg = &layout["rows"][(size - 1) as usize];
            let price = number(leg, "price")?;
            let qty = number(leg, "quantity")?;
            let child: String = r.get("id")?;
            let state: String = r.get("state")?;
            let remaining: i64 = r.get("remaining")?;
            let prevented: i64 = r.get("stp_prevented")?;
            let grant: i64 = r.get("borrowed")?;
            let capacity: Value =
                serde_json::from_str(&r.get::<_, String>("capacity")?).map_err(|_| bad(WARN))?;
            let rule = &snap["capacity"]["rule"];
            if state == "open" {
                active += 1
            }
            debt += i128::from(grant);
            let fill: i64 = db.query_row(
                "SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=?1 OR sell=?1",
                [&child],
                |f| f.get(0),
            )?;
            if size != r.get::<_, i64>("level")?
                || uid != r.get::<_, String>("uid")?
                || s.wallet() != r.get::<_, String>("wallet")?
                || s.symbol != r.get::<_, String>("symbol")?
                || s.side != r.get::<_, String>("side")?
                || s.venue() != r.get::<_, String>("venue")?
                || s.leverage != r.get::<_, i64>("lev")?
                || s.intent() != r.get::<_, String>("intent")?
                || s.contract.as_deref().unwrap_or("") != r.get::<_, String>("contract_id")?
                || s.effect != r.get::<_, String>("margin_effect")?
                || r.get::<_, String>("kind")? != "limit"
                || r.get::<_, i64>("amend_count")? != 0
                || qty != r.get::<_, i64>("quantity")?
                || price != r.get::<_, i64>("price")?
                || fees.revision != r.get::<_, i64>("fee_rev")?
                || r.get::<_, String>("time_in_force")?
                    != if s.post_only { "POST_ONLY" } else { "GTC" }
                || !s.post_only
                    && r.get::<_, Option<String>>("stp_mode")?.as_deref() != Some("EXPIRE_TAKER")
                || grant != r.get::<_, i64>("drawn")?
                || grant > number(leg, "required")?
                || capacity["revision"] != rule["revision"]
                || capacity["maximum"] != rule["maximum"]
                || capacity["scope"] != s.market
                || capacity["symbol"] != s.symbol
                || capacity["wallet"] != s.wallet()
                || capacity["additional"]["orders"] != 1
                || capacity["kind"] != "order"
                || remaining < 0
                || prevented < 0
                || i128::from(remaining) + i128::from(prevented) + i128::from(fill)
                    != i128::from(qty)
                || state == "open" && remaining == 0
                || state == "filled" && remaining != 0
                || state != "open" && r.get::<_, i64>("reserve")? != 0
            {
                return Ok(false);
            }
        }
        if size != s.parts || debt > i128::from(cap) {
            return Ok(false);
        }
        let mut query = db.prepare("SELECT * FROM scaled_cancellations WHERE batch=?")?;
        let mut query = query.query([&key])?;
        if let Some(x) = query.next()? {
            cancellations += 1;
            let n = x.get::<_, i64>("count")?;
            let total = x.get::<_, i64>("quantity")?;
            let created = x.get::<_, i64>("created_ms")?;
            let children: Vec<Value> =
                serde_json::from_str(&x.get::<_, String>("children")?).map_err(|_| bad(WARN))?;
            if n as usize != children.len()
                || created < at
                || active != 0
                || x.get::<_, String>("uid")? != uid
                || !proof(
                    db,
                    &uid,
                    &x.get::<_, String>("nonce")?,
                    &json!({"kind":CANCEL,"id":key}).to_string(),
                    ack(&key, &uid, &s.market, &s.symbol, CANCEL, n, total, created),
                )?
            {
                return Ok(false);
            }
            let mut sum = 0i128;
            let mut seen = std::collections::HashSet::new();
            for order in &children {
                let id = text(order, "id", 36)?;
                let amount = number(order, "remaining")?;
                if !seen.insert(id)||!db.query_row("SELECT EXISTS(SELECT 1 FROM scaled_legs l JOIN orders o ON o.id=l.child WHERE l.batch=? AND l.child=? AND o.state='cancelled' AND o.remaining=?)",params![key,id,amount],|r|r.get::<_,bool>(0))?{return Ok(false)}
                sum += i128::from(amount);
            }
            if sum != i128::from(total) {
                return Ok(false);
            }
        }
    }
    Ok(found == legs && cancellations == stops)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let n: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if n != 3 {
        return Ok((
            0,
            0,
            n == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count = db.query_row("SELECT count(*) FROM scaled_orders", [], |r| r.get(0))?;
    let legs = db.query_row("SELECT count(*) FROM scaled_legs", [], |r| r.get(0))?;
    let ok = inspect(db, count, legs)?;
    Ok((count, legs, ok))
}
