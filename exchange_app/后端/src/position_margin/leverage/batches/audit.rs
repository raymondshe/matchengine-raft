use super::*;
use rusqlite::Connection;
const TABLES: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN('leverage_batches','leverage_batch_items')";
const USED: &str = r#"SELECT EXISTS(SELECT 1 FROM audit WHERE action='leverage_batch') OR EXISTS(SELECT 1 FROM commands WHERE nonce GLOB 'lv-*' AND result LIKE '%"kind":"leverage_batch"%')"#;
const GUARDS: &str = "SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN('leverage_items_update','leverage_items_delete','leverage_batch_update','leverage_batch_delete','leverage_item_owner')";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    let guards: i64 = sqlx::query_scalar(GUARDS).fetch_one(&mut *c).await?;
    ensure(
        (n == 2 && guards == 5)
            || (n == 0
                && guards == 0
                && !sqlx::query_scalar::<_, bool>(USED)
                    .fetch_one(&mut *c)
                    .await?),
        "批量调杠杆记录或保护规则不完整",
    )?;
    sqlx::raw_sql(include_str!("../../../../leverage_batches.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn ledger(db: &Connection) -> Result<(i64, bool)> {
    let n = db.query_row(TABLES, [], |r| r.get::<_, i64>(0))?;
    if n == 0 {
        return Ok((0, !db.query_row(USED, [], |r| r.get::<_, bool>(0))?));
    }
    if n != 2 || db.query_row(GUARDS, [], |r| r.get::<_, i64>(0))? != 5 {
        return Ok((0, false));
    }
    let (count,ok):(i64,bool)=db.query_row(r#"SELECT COUNT(*),
       COUNT(*)=(SELECT count(*) FROM audit WHERE action='leverage_batch')
       AND COUNT(*)=(SELECT count(*) FROM commands WHERE nonce GLOB 'lv-*' AND result LIKE '%"kind":"leverage_batch"%')
       AND COALESCE(SUM(size),0)=(SELECT count(*) FROM leverage_batch_items)
       AND NOT EXISTS(SELECT 1 FROM leverage_batches b WHERE
        (SELECT count(*) FROM audit a WHERE a.target=b.id AND a.actor=b.uid AND a.action='leverage_batch' AND a.reason=CAST(b.size AS TEXT))<>1)
       FROM leverage_batches"#,[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if !ok {
        return Ok((count, false));
    }
    let mut batches=db.prepare("SELECT b.*,c.fingerprint,c.result FROM leverage_batches b LEFT JOIN commands c ON c.uid=b.uid AND c.nonce=b.nonce ORDER BY b.seq")?;
    let mut rows = batches.query([])?;
    while let Some(row) = rows.next()? {
        if !verify(db, row)? {
            return Ok((count, false));
        }
    }
    Ok((count, true))
}
fn verify(db: &Connection, b: &rusqlite::Row) -> Result<bool> {
    let key: String = b.get("id")?;
    let uid: String = b.get("uid")?;
    let nonce: String = b.get("nonce")?;
    let intent: String = b.get("intent")?;
    let Some(result) = b.get::<_, Option<String>>("result")? else {
        return Ok(false);
    };
    if digest(result.as_bytes()) != b.get::<_, String>("result_hash")?
        || Some(digest(intent.as_bytes())) != b.get::<_, Option<String>>("fingerprint")?
    {
        return Ok(false);
    }
    let Ok(cmd) = serde_json::from_str::<Value>(&intent) else {
        return Ok(false);
    };
    let Ok(value) = serde_json::from_str::<Value>(&result) else {
        return Ok(false);
    };
    let Ok(spec) = serde_json::from_value::<Spec>(value["request"].clone()) else {
        return Ok(false);
    };
    let Some(ts) = value["quotedMs"].as_i64() else {
        return Ok(false);
    };
    let at: i64 = b.get("created_ms")?;
    let Some(expires) = ts.checked_add(LIFETIME) else {
        return Ok(false);
    };
    let Some(lines) = value["lines"].as_array() else {
        return Ok(false);
    };
    let Some(skipped) = value["skipped"].as_array() else {
        return Ok(false);
    };
    let expected = json!({"kind":KIND,"id":key,"quotedMs":ts,"stamp":cmd["stamp"],"symbol":spec.symbol,"request":spec});
    if cmd != expected
        || !cmd["stamp"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || !history::valid_key(&key, &nonce)
        || !spec.valid()
        || value["id"] != key
        || value["owner"] != uid
        || value["kind"] != KIND
        || value["seq"] != b.get::<_, i64>("seq")?.to_string().as_str()
        || value["expiresMs"] != expires
        || value["createdMs"] != at
        || !(ts..expires).contains(&at)
        || lines.len() as i64 != b.get::<_, i64>("size")?
        || lines.is_empty()
        || lines.len() + skipped.len() > LIMIT
        || spec.symbol != b.get::<_, String>("symbol")?
        || spec.side != b.get::<_, String>("side")?
        || spec.target != b.get::<_, i64>("target")?
    {
        return Ok(false);
    }
    let mut selected = BTreeSet::new();
    for s in skipped {
        let Some(id) = s["contract"].as_str() else {
            return Ok(false);
        };
        if !selected.insert(id.to_owned())
            || s["previous"] != spec.target
            || (spec.side != "all" && s["side"] != spec.side)
        {
            return Ok(false);
        }
    }
    let mut stmt=db.prepare_cached("SELECT i.ordinal,i.contract,l.* FROM leverage_batch_items i JOIN position_leverage_changes l ON i.reference=l.ref WHERE i.batch=? ORDER BY i.ordinal")?;
    let mut rs = stmt.query([&key])?;
    let (mut add, mut remove) = (0i128, 0i128);
    let mut balance = value["freeBefore"].clone();
    for (i, line) in lines.iter().enumerate() {
        let Some(r) = rs.next()? else {
            return Ok(false);
        };
        let contract: String = r.get("contract_id")?;
        let side: String = r.get("side")?;
        let prior: i64 = r.get("margin_before")?;
        let after: i64 = r.get("margin_after")?;
        let free: i64 = r.get("free_before")?;
        let remaining: i64 = r.get("free_after")?;
        let time: i64 = r.get("created_ms")?;
        let release: bool = r.get("release")?;
        let dir = if prior > after {
            "remove"
        } else if prior < after {
            "add"
        } else {
            "keep"
        };
        if !selected.insert(contract.clone())
            || r.get::<_, i64>("ordinal")? != i as i64
            || contract != r.get::<_, String>("contract")?
            || r.get::<_, String>("uid")? != uid
            || r.get::<_, String>("symbol")? != spec.symbol
            || r.get::<_, i64>("target")? != spec.target
            || (spec.side != "all" && side != spec.side)
            || (release && (!spec.release || add > 0))
            || release != (prior > after)
            || time > at
            || time < ts
            || r.get::<_, i64>("expires_ms")? != expires
            || balance != fmt(free)
            || value["mark"] != fmt(r.get("mark")?)
            || value["markAt"] != r.get::<_, i64>("marked_ms")?
            || i128::from(free) + i128::from(prior) != i128::from(after) + i128::from(remaining)
        {
            return Ok(false);
        }
        let record = json!({"id":r.get::<_,String>("ref")?,"seq":r.get::<_,i64>("seq")?.to_string(),"owner":uid,"contract":contract,
           "symbol":spec.symbol,"side":side,"previous":r.get::<_,i64>("previous")?,"target":spec.target,"release":release,
           "direction":dir,"amount":fmt((after-prior).abs()),"asset":"USDT","state":"adjusted",
           "quantity":fmt(r.get("lot_quantity")?),"entry":fmt(r.get("entry")?),"mark":value["mark"],"markAt":value["markAt"],
           "marginBefore":fmt(prior),"marginAfter":fmt(after),"freeBefore":fmt(free),"freeAfter":fmt(remaining),
           "triggerBefore":r.get::<_,Option<i64>>("trigger_before")?.map(fmt),"triggerAfter":r.get::<_,Option<i64>>("trigger_after")?.map(fmt),
           "movement":r.get::<_,Option<i64>>("movement")?.map(|n|n.to_string()),"createdMs":time,"created":time/1000});
        if *line != record {
            return Ok(false);
        }
        balance = json!(fmt(remaining));
        if release {
            remove += i128::from(prior - after)
        } else {
            add += i128::from(after - prior)
        }
    }
    Ok(rs.next()?.is_none()
        && balance == value["freeAfter"]
        && value["missing"] == "0"
        && value["add"] == fmt_wide(add)
        && value["remove"] == fmt_wide(remove)
        && (spec.contracts.is_empty() || selected == spec.contracts.into_iter().collect()))
}
