use super::*;
use rusqlite::{Connection as Db, params};

const SCHEMA: &str =
    "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('twap_plans','twap_events')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='twap') OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.kind')='twap')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    ensure(
        n == 2
            || (n == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "分时委托历史不完整，请核对原始账本",
    )?;
    sqlx::raw_sql(include_str!("../../twap.sql"))
        .execute(c)
        .await?;
    Ok(())
}

fn proof(db: &Db, uid: &str, nonce: &str, body: &str, out: Value) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=? AND nonce=? AND fingerprint=? AND result=?)",params![uid,nonce,digest(body.as_bytes()),out.to_string()],|r|r.get(0))?)
}
fn fills(db: &Db, uid: &str, s: &Spec, e: &Event, revision: i64) -> Result<bool> {
    let Some(id) = e.order.as_deref() else {
        return Ok(false);
    };
    let price = fixed(&s.price)?;
    let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orders o LEFT JOIN trade_order_fees f ON f.order_id=o.id
 WHERE o.id=? AND o.uid=? AND o.symbol=? AND o.wallet=? AND o.venue=? AND o.side=? AND o.intent=? AND o.contract_id=? AND o.lev=? AND o.margin_effect=?
 AND o.price=? AND o.quantity=? AND o.quantity-o.remaining-o.stp_prevented=? AND o.state IN('expired','filled','expired_in_match')
 AND o.kind='limit' AND o.time_in_force='IOC' AND o.stp_mode='EXPIRE_TAKER' AND o.reserve=0 AND COALESCE(f.revision,0)=?)",
 params![id,uid,s.symbol,s.wallet(),s.venue(),s.side,s.intent(),s.contract.as_deref().unwrap_or(""),s.leverage,if s.auto_repay{"AUTO_REPAY"}else{"NO_SIDE_EFFECT"},price,e.quantity,e.filled,revision],|r|r.get(0))?;
    if !valid {
        return Ok(false);
    }
    let mut stmt =
        db.prepare("SELECT quantity,price,taker_side FROM fills WHERE buy=?1 OR sell=?1")?;
    let mut rows = stmt.query([id])?;
    let (mut qty, mut weighted, mut cash) = (0i128, 0i128, 0i128);
    while let Some(r) = rows.next()? {
        let q = r.get::<_, i64>(0)?;
        let px = r.get::<_, i64>(1)?;
        if q <= 0
            || px <= 0
            || r.get::<_, Option<String>>(2)?.as_deref() != Some(&s.side)
            || (s.side == "buy" && px > price)
            || (s.side == "sell" && px < price)
        {
            return Ok(false);
        }
        qty += i128::from(q);
        if qty > i128::from(e.filled) {
            return Ok(false);
        }
        let w = i128::from(q) * i128::from(px);
        weighted += w;
        cash += w / i128::from(SCALE);
    }
    Ok(qty == i128::from(e.filled)
        && e.weighted == weighted.to_string()
        && e.cash == cash.to_string())
}

fn inspect(db: &Db, count: i64, children: i64) -> Result<bool> {
    let checks:i64=db.query_row("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN('twap_fixed','twap_final','twap_keep','twap_bound','twap_evidence_keep','twap_evidence_fixed')",[],|r|r.get(0))?;
    if checks != 6 {
        return Ok(false);
    }
    let bad_refs:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM twap_events e LEFT JOIN twap_plans p ON p.id=e.plan WHERE p.id IS NULL)
 OR EXISTS(SELECT 1 FROM twap_plans p LEFT JOIN users u ON p.uid=u.id WHERE u.role IS NOT 'customer'
 OR (p.state IN ('paused','running') AND p.wallet='futures' AND p.intent='open' AND EXISTS(SELECT 1 FROM trade_cooling WHERE uid=p.uid AND market='futures' AND until_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))))
 OR EXISTS(SELECT 1 FROM audit a LEFT JOIN twap_plans p ON p.id=a.target WHERE a.action='twap' AND p.uid IS NOT a.actor)",[],|r|r.get(0))?;
    if bad_refs {
        return Ok(false);
    }
    let mut parents=db.prepare("SELECT id,uid,created_ms,nonce,request,progress,wallet,symbol,side,intent,quantity FROM twap_plans")?;
    let mut log = db.prepare(
        "SELECT revision,child,data,nonce,request FROM twap_events WHERE plan=? ORDER BY revision",
    )?;
    let mut rows = parents.query([])?;
    let (mut commands, mut slices) = (count, 0);
    while let Some(r) = rows.next()? {
        let (id, owner, at, nonce, request): (String, String, i64, String, String) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let Ok(v) = serde_json::from_str::<Value>(&request) else {
            return Ok(false);
        };
        let t = &v["terms"];
        let Ok(s) = spec(&t["spec"]) else {
            return Ok(false);
        };
        let Ok((q, price)) = s.validate(true) else {
            return Ok(false);
        };
        let Some(rev) = t["fees"]["revision"]
            .as_str()
            .and_then(|v| v.parse::<i64>().ok())
        else {
            return Ok(false);
        };
        if v["kind"] != KIND
            || t["owner"] != owner
            || t["id"] != id
            || r.get::<_, String>(6)? != s.wallet()
            || r.get::<_, String>(7)? != s.symbol
            || r.get::<_, String>(8)? != s.side
            || r.get::<_, String>(9)? != s.intent()
            || r.get::<_, i64>(10)? != q
            || !t["previewMs"].as_i64().is_some_and(|n| {
                n > 0
                    && n <= at
                    && at < n.saturating_add(60000)
                    && t["expiresMs"] == n.saturating_add(60000)
            })
            || at > 253400000000000
            || t["notional"] != fmt(notional(q, price)?)
        {
            return Ok(false);
        }
        let fees = &t["fees"];
        let ok: bool = if rev == 0 {
            fees == &Rates::default().json()
        } else {
            db.query_row("SELECT EXISTS(SELECT 1 FROM trade_fee_schedules WHERE seq=? AND venue=? AND symbol=? AND maker_ppm=? AND taker_ppm=?)",params![rev,s.venue(),s.symbol,fees["makerPpm"].as_i64(),fees["takerPpm"].as_i64()],|r|r.get(0))?
        };
        let mut p = Progress::initial(&s, at);
        if !ok
            || !proof(
                db,
                &owner,
                &nonce,
                &request,
                receipt(&id, &owner, &p, "create"),
            )?
        {
            return Ok(false);
        }
        let mut ev = log.query([&id])?;
        let mut controls = vec!["create".to_string()];
        while let Some(line) = ev.next()? {
            let Ok(e) = serde_json::from_str::<Event>(&line.get::<_, String>(2)?) else {
                return Ok(false);
            };
            let prev = p.revision;
            let Ok(n) = p.transition(&s, q, &e) else {
                return Ok(false);
            };
            if line.get::<_, i64>(0)? != n.revision || line.get::<_, Option<String>>(1)? != e.order
            {
                return Ok(false);
            }
            let op = e.action.as_str();
            if matches!(op, "pause" | "resume" | "cancel") {
                let (Some(nonce), Some(raw)) = (
                    line.get::<_, Option<String>>(3)?,
                    line.get::<_, Option<String>>(4)?,
                ) else {
                    return Ok(false);
                };
                let Ok(body) = serde_json::from_str::<Value>(&raw) else {
                    return Ok(false);
                };
                if body["kind"] != "twap_control"
                    || body["action"] != op
                    || body["id"] != id
                    || (op == "resume" && body["revision"] != prev)
                    || !proof(db, &owner, &nonce, &raw, receipt(&id, &owner, &n, op))?
                {
                    return Ok(false);
                }
                commands += 1;
                controls.push(op.to_owned());
            } else if line.get::<_, Option<String>>(3)?.is_some() {
                return Ok(false);
            }
            if op == "slice" {
                slices += 1;
                if !fills(db, &owner, &s, &e, rev)? {
                    return Ok(false);
                }
            }
            p = n;
        }
        let mut stmt =
            db.prepare("SELECT reason FROM audit WHERE action='twap' AND target=? ORDER BY seq")?;
        let actions = stmt
            .query_map([&id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if actions != controls || p.encode()? != r.get::<_, String>(5)? {
            return Ok(false);
        }
    }
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM commands WHERE json_extract(result,'$.kind')='twap'",
        [],
        |r| r.get(0),
    )?;
    Ok(commands == n && slices == children)
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let tables: i64 = db.query_row(SCHEMA, [], |r| r.get(0))?;
    if tables != 2 {
        return Ok((
            0,
            0,
            tables == 0 && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let count = db.query_row("SELECT count(*) FROM twap_plans", [], |r| r.get(0))?;
    let children = db.query_row(
        "SELECT count(*) FROM twap_events WHERE child IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    Ok((count, children, inspect(db, count, children)?))
}
