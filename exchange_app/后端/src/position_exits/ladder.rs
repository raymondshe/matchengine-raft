//! Atomic, independently triggered TP/SL levels. The first plan identifies a
//! batch. Tier zero is reserved for the original fixed and trailing strategies.
use super::*;

pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let columns:i64=sqlx::query_scalar("SELECT count(*) FROM pragma_table_info('exit_plans') WHERE name IN('ladder','tier','tier_offset')").fetch_one(&mut *c).await?;
    if columns == 0 {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.exitLevels')='array')",
        )
        .fetch_one(&mut *c)
        .await?;
        ensure(!present, "分档合约保护记录缺失，请核对备份")?;
        sqlx::raw_sql("DROP INDEX IF EXISTS exit_active;
         ALTER TABLE exit_plans ADD COLUMN ladder TEXT;
         ALTER TABLE exit_plans ADD COLUMN tier INTEGER NOT NULL DEFAULT 0 CHECK(tier BETWEEN 0 AND 5);
         ALTER TABLE exit_plans ADD COLUMN tier_offset INTEGER NOT NULL DEFAULT 0 CHECK(tier_offset>=0 AND tier_offset%10000=0);").execute(&mut *c).await?;
    } else {
        ensure(columns == 3, "分档合约保护结构不完整")?;
    }
    Ok(())
}

pub async fn snapshot(
    c: &mut SqliteConnection,
    uid: &str,
    cid: &str,
    size: &Value,
    free: &Value,
) -> Result<Value> {
    let high: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq),0) FROM exit_plans WHERE uid=? AND contract_id=? AND tier>0",
    )
    .bind(uid)
    .bind(cid)
    .fetch_one(&mut *c)
    .await?;
    let mut levels = Vec::new();
    if high > 0 {
        let sql = format!(
            "{READ} WHERE p.uid=? AND p.contract_id=? AND p.state='armed' AND p.tier>0 ORDER BY p.tier"
        );
        for row in sqlx::query(&sql)
            .bind(uid)
            .bind(cid)
            .fetch_all(&mut *c)
            .await?
        {
            levels.push(describe(c, &row).await?);
        }
    }
    // Include the last serial even after every order has been cancelled (ABA).
    let ids: Vec<_> = levels
        .iter()
        .map(|l| {
            json!([
                l["id"],
                l["coverage"]["delegated"],
                l["exitProtection"]["revision"]
            ])
        })
        .collect();
    let version = digest(
        json!([uid, cid, size, free, high, ids])
            .to_string()
            .as_bytes(),
    );
    Ok(json!({"version":version,"levels":levels}))
}

fn only(v: &Value, fields: &[&str]) -> Result<()> {
    ensure(
        v.as_object()
            .is_some_and(|m| m.keys().all(|k| fields.contains(&k.as_str()))),
        "分档参数不完整或包含多余字段",
    )
}

fn checked_levels(v: &Value, long: bool, available: i64) -> Result<(&Vec<Value>, i64)> {
    let levels = v["levels"]
        .as_array()
        .ok_or_else(|| bad("请设置分档数量"))?;
    ensure((2..=5).contains(&levels.len()), "请选择二至五档")?;
    let mut sum = 0;
    let mut prev: Option<(Option<i64>, Option<i64>)> = None;
    for level in levels {
        only(level, &["quantity", "takeProfit", "stopLoss"])?;
        let n = number(level, "quantity")?;
        ensure(
            n % 10_000 == 0 && n <= available - sum,
            "各档数量须满足 0.0001 步长，合计不能超过当前可平数量",
        )?;
        sum += n;
        for k in ["takeProfit", "stopLoss"] {
            if !level[k].is_null() {
                only(
                    &level[k],
                    &["trigger", "execution", "price", "priceMatch", "timeInForce"],
                )?;
            }
        }
        let take = leg(&level["takeProfit"])?.map(|l| l.trigger);
        let stop = leg(&level["stopLoss"])?.map(|l| l.trigger);
        ensure(take.is_some() || stop.is_some(), "每档至少设置一种触发价")?;
        let (upper, lower) = if long { (take, stop) } else { (stop, take) };
        if let Some((hi, lo)) = prev {
            // Equal stops or targets are useful, identical pairs are not.
            ensure(
                upper.map(|_| true) == hi.map(|_| true)
                    && lower.map(|_| true) == lo.map(|_| true)
                    && upper >= hi
                    && lower <= lo
                    && (upper, lower) != (hi, lo),
                "各档须选用相同的止盈止损类型，触发价从近到远排列，不能整档重复",
            )?;
        }
        prev = Some((upper, lower));
    }
    Ok((levels, sum))
}

pub(super) async fn place(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    only(
        v,
        &[
            "kind",
            "symbol",
            "contract",
            "strategy",
            "workingType",
            "levels",
            "followPosition",
            "priceProtect",
            "ruleRevision",
            "selfTradePreventionMode",
            "feeRevision",
            "orderLimitRevision",
            "expectedLadder",
            "replaceLevels",
        ],
    )?;
    let symbol = base(v)?;
    let cid = text(v, "contract", 64)?;
    let (size,long):(i64,bool)=sqlx::query_as("SELECT quantity,buyer=? FROM contracts WHERE id=? AND symbol=? AND state='open' AND (buyer=? OR seller=?)")
      .bind(&u.id).bind(cid).bind(symbol).bind(&u.id).bind(&u.id).fetch_one(&mut *c).await?;
    let free = trade::closeable(c, cid, &u.id, size).await?;
    let prior = snapshot(c, &u.id, cid, &json!(fmt(size)), &json!(fmt(free))).await?;
    let active = prior["levels"]
        .as_array()
        .ok_or_else(|| bad("分档状态异常"))?;
    let ids: Vec<_> = active.iter().map(|p| &p["id"]).collect();
    ensure(
        v["expectedLadder"] == prior["version"] && v["replaceLevels"] == json!(ids),
        "仓位、挂单或分档已变化，请重新核对",
    )?;
    ensure(
        v["followPosition"].is_boolean()
            && v["priceProtect"].is_boolean()
            && v["feeRevision"].is_string(),
        "请核对换手范围、价差保护及费率",
    )?;
    let (levels, total) = checked_levels(v, long, free)?;
    for p in active {
        let mut consent = json!({"expectedDelegated":p["coverage"]["delegated"]});
        if !p["exitProtection"].is_null() {
            consent["previousProtectionRevision"] = p["exitProtection"]["revision"].clone();
        }
        let id = text(p, "id", 64)?;
        spread::confirm_edit(c, id, &consent).await?;
        coverage::check_edit(c, id, &consent).await?;
        let n=sqlx::query("UPDATE exit_plans SET state='replaced',updated_ms=? WHERE id=? AND uid=? AND state='armed' AND tier>0")
            .bind(now_ms()).bind(id).bind(&u.id).execute(&mut *c).await?;
        ensure(n.rows_affected() == 1, "分档已更新")?;
    }
    let batch = id();
    let mut approvals = Vec::new();
    for (index, level) in levels.iter().enumerate() {
        let tier = index as i64 + 1;
        let mut order = json!({"symbol":symbol,"contract":cid,"strategy":if v["priceProtect"]==true{"protectedFixed"}else{"fixed"},
            "sizeMode":"fixed","quantity":level["quantity"],"takeProfit":level["takeProfit"],"stopLoss":level["stopLoss"]});
        for k in [
            "workingType",
            "followPosition",
            "priceProtect",
            "ruleRevision",
            "selfTradePreventionMode",
            "feeRevision",
        ] {
            if let Some(value) = v.get(k) {
                order[k] = value.clone();
            }
        }
        let mut ack = place_one(c, u, &order, Some((&batch, tier))).await?;
        ack["tier"] = json!(tier);
        ack["quantity"] = json!(fmt(number(level, "quantity")?));
        ack["termsDigest"] = json!(proof(c, text(&ack, "id", 64)?).await?);
        approvals.push(ack);
    }
    Ok(
        json!({"id":batch,"owner":u.id,"contract":cid,"symbol":symbol,"strategy":"ladder","state":"armed","exitLevels":approvals,
     "quantity":fmt(total),"closeable":fmt(free),"workingType":v["workingType"],"replaced":ids}),
    )
}

pub(super) async fn cancel(c: &mut SqliteConnection, uid: &str, id: &str) -> Result<Value> {
    let n = sqlx::query(
        "UPDATE exit_plans SET state='cancelled',reason='用户撤销整组分档保护',updated_ms=?
      WHERE uid=? AND ladder=? AND state='armed'",
    )
    .bind(now_ms())
    .bind(uid)
    .bind(id)
    .execute(c)
    .await?;
    ensure(n.rows_affected() > 0, "本组分档已结束或不存在")?;
    Ok(
        json!({"id":id,"owner":uid,"scope":"ladder","state":"cancelled","cancelled":n.rows_affected()}),
    )
}

const RECORDS:&str="SELECT p.id,p.uid,p.ladder,p.tier,p.symbol,p.contract_id,p.quantity,p.working,g.parent,json_array(p.id,p.uid,p.symbol,p.contract_id,p.ladder,p.tier,p.quantity,p.is_long,p.working,p.high_trigger,p.low_trigger,
 p.high_limit,p.low_limit,p.high_tif,p.low_tif,p.high_match,p.low_match,p.stp_mode,f.revision,g.granted,s.bps,s.revision,p.created_ms) terms
 FROM exit_plans p LEFT JOIN trade_exit_plan_fees f ON f.plan=p.id LEFT JOIN exit_coverage g ON g.plan=p.id LEFT JOIN exit_spread_terms s ON s.plan=p.seq";
async fn proof(c: &mut SqliteConnection, plan: &str) -> Result<String> {
    let terms: String = sqlx::query_scalar(&format!("SELECT terms FROM ({RECORDS}) WHERE id=?"))
        .bind(plan)
        .fetch_one(c)
        .await?;
    Ok(digest(terms.as_bytes()))
}
pub(super) async fn audit(c: &mut SqliteConnection, current: bool) -> Result<(i64, i64, i64)> {
    use futures_util::TryStreamExt;
    let batches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM commands WHERE json_type(result,'$.exitLevels')='array'",
    )
    .fetch_one(&mut *c)
    .await?;
    if !current {
        return Ok((batches, 0, batches));
    }
    let mut bad:i64=sqlx::query_scalar("WITH levels AS (
        SELECT a.uid,json_extract(a.result,'$.id') batch,l.key+1 tier,json_extract(l.value,'$.id') id
        FROM commands a,json_each(a.result,'$.exitLevels') l WHERE json_type(a.result,'$.exitLevels')='array'),
        carried AS (
        SELECT c.journal,p.ladder,p.contract_id,p.uid,c.origin_size,c.moved,c.granted,x.tier_offset,
          LAG(MAX(x.tier_offset,c.origin_size-c.moved)+c.granted) OVER(PARTITION BY c.journal,p.uid,p.contract_id,p.ladder ORDER BY p.tier) prior
        FROM exit_coverage c JOIN exit_plans x ON c.plan=x.id JOIN exit_plans p ON p.id=c.parent WHERE p.tier>0)
        SELECT (SELECT COUNT(*) FROM exit_plans p LEFT JOIN exit_coverage g ON g.plan=p.id WHERE
           (p.tier=0)<>(p.ladder IS NULL) OR (p.tier=0 AND p.tier_offset<>0)
           OR (p.tier>0 AND (p.strategy<>'fixed' OR p.quantity IS NULL OR (p.state='armed' AND g.granted=g.delegated)
           OR (g.parent IS NULL AND (p.tier_offset<>0 OR NOT EXISTS(SELECT 1 FROM levels l WHERE l.id=p.id AND l.uid=p.uid AND l.batch=p.ladder AND l.tier=p.tier))))))
         +(SELECT COUNT(*) FROM carried WHERE prior IS NOT NULL AND prior<>tier_offset)
         +(SELECT COUNT(*) FROM (SELECT journal,uid,contract_id,ladder FROM carried GROUP BY journal,uid,contract_id,ladder HAVING SUM(granted)>MIN(moved)))
         +(SELECT COUNT(*) FROM commands WHERE json_type(result,'$.exitLevels')='array'
         AND (json_array_length(result,'$.exitLevels') NOT BETWEEN 2 AND 5 OR json_extract(result,'$.id') IS NOT json_extract(result,'$.exitLevels[0].id')
         OR json_extract(result,'$.strategy') IS NOT 'ladder' OR json_extract(result,'$.orderCapacity.kind') IS NOT 'position_exit'))").fetch_one(&mut *c).await?;
    let sql=format!("WITH items AS (
      SELECT a.uid,a.result receipt,l.value ack,l.key+1 tier FROM commands a,json_each(a.result,'$.exitLevels') l
      WHERE json_type(a.result,'$.exitLevels')='array'), records AS ({RECORDS})
      SELECT i.ack,i.tier expected,r.quantity,r.terms FROM items i LEFT JOIN records r ON
       r.id=json_extract(i.ack,'$.id') AND r.ladder=json_extract(i.receipt,'$.id') AND r.uid=i.uid AND r.tier=i.tier AND r.parent IS NULL
       AND r.contract_id=json_extract(i.receipt,'$.contract') AND r.symbol=json_extract(i.receipt,'$.symbol') AND r.working=json_extract(i.receipt,'$.workingType')");
    let mut rows = sqlx::query(&sql).fetch(&mut *c);
    let mut levels = 0;
    while let Some(row) = rows.try_next().await? {
        levels += 1;
        let ack: Value = serde_json::from_str(row.get("ack")).unwrap_or_default();
        if !row
            .get::<Option<&str>, _>("terms")
            .is_some_and(|t| ack["termsDigest"] == digest(t.as_bytes()))
            || ack["tier"] != row.get::<i64, _>("expected")
            || !row
                .get::<Option<i64>, _>("quantity")
                .is_some_and(|q| ack["quantity"] == fmt(q))
        {
            bad += 1;
        }
    }
    Ok((batches, levels, bad))
}
pub async fn resolve(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    ensure(
        (v["kind"] == "position_exit" && v["strategy"] == "ladder")
            || (v["kind"] == "cancel_position_exit" && v["scope"] == "ladder"),
        "仅可核对分档保护申请",
    )?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(u.role == "customer", "仅可核对本人申请")?;
    let abandoned = format!("exit-ladder-abandoned/{hash}");
    let item = match session.record {
        Some((k, _)) if k == abandoned => None,
        Some((k, b)) => Some(crate::api::stored_result(&k, &b, &hash)?),
        None => {
            auth::rate(&app, format!("exit-ladder-resolution:{}", u.id), 60)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(abandoned)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
// A support case includes the approved sizes and the execution totals across
// carried lots, without revealing any other position, margin or account data.
pub async fn support_card(c: &mut SqliteConnection, uid: &str, id: &str) -> Result<Option<Value>> {
    let rows=sqlx::query("WITH activity AS (
       SELECT p.tier,COUNT(*) FILTER(WHERE p.state='armed') pending,
       SUM(COALESCE(o.quantity-o.remaining-o.stp_prevented,0)) filled,
       SUM(CASE WHEN o.state='open' THEN o.remaining ELSE 0 END) resting
       FROM exit_plans p LEFT JOIN orders o ON o.id=p.order_id AND o.uid=p.uid
       WHERE p.uid=?1 AND p.ladder=?2 GROUP BY p.tier)
       SELECT p.tier,p.quantity,p.symbol,p.is_long,p.working,p.created_ms,p.high_trigger,p.low_trigger,a.pending,a.resting,a.filled
       FROM exit_plans p JOIN activity a ON a.tier=p.tier JOIN exit_plans root ON root.id=p.ladder AND root.contract_id=p.contract_id
       WHERE p.uid=?1 AND p.ladder=?2 ORDER BY p.tier").bind(uid).bind(id).fetch_all(c).await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let long = first.get::<bool, _>("is_long");
    let mut levels = Vec::new();
    let mut activity = Vec::new();
    let mut amount = 0;
    let mut armed = false;
    for row in &rows {
        let tier: i64 = row.get("tier");
        let q: i64 = row.get("quantity");
        amount += q;
        let hi = row.get::<Option<i64>, _>("high_trigger").map(fmt);
        let lo = row.get::<Option<i64>, _>("low_trigger").map(fmt);
        let (tp, sl) = if long { (hi, lo) } else { (lo, hi) };
        let n: i64 = row.get("pending");
        armed |= n > 0;
        levels.push(json!({"tier":tier,"quantity":fmt(q),"takeProfit":tp,"stopLoss":sl}));
        activity.push(json!({"tier":tier,"pending":n,"resting":fmt(row.get("resting")),"filled":fmt(row.get("filled"))}));
    }
    Ok(Some(
        json!({"id":id,"asset":first.get::<&str,_>("symbol"),"amount":fmt(amount),"created":first.get::<i64,_>("created_ms")/1000,
        "side":if long{"long"}else{"short"},"workingType":first.get::<&str,_>("working"),"state":if armed{"armed"}else{"ended"},
        "levels":levels,"activity":activity}),
    ))
}
