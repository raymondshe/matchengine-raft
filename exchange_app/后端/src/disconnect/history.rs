use super::*;
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    owner: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    view: Option<String>,
    wallet: Option<String>,
    symbol: Option<String>,
    side: Option<String>,
}
fn header(g: &SqliteRow) -> Value {
    json!({"id":g.get::<&str,_>("id"),"owner":g.get::<&str,_>("uid"),"state":g.get::<&str,_>("state"),
     "startMs":g.get::<i64,_>("start_ms"),"lastMs":g.get::<i64,_>("seen_ms"),"deadlineMs":g.get::<i64,_>("deadline_ms"),
     "seconds":g.get::<i64,_>("seconds"),"beat":g.get::<i64,_>("beat"),"size":g.get::<i64,_>("size"),
     "cancelled":g.get::<i64,_>("cancelled"),"endMs":g.get::<Option<i64>,_>("end_ms")})
}
async fn detail(c: &mut SqliteConnection, g: &SqliteRow, h: Option<&HeaderMap>) -> Result<Value> {
    let mut v = header(g);
    v["renewable"] = json!(
        h.is_some_and(|h| session(h).is_ok_and(|s| s == g.get::<&str, _>("binding")))
            && v["state"] == "armed"
    );
    let terms: Value = serde_json::from_str(g.get("terms")).map_err(|_| bad("断线保护记录损坏"))?;
    let rows=sqlx::query("SELECT m.pos,m.order_id,coalesce(z.status,o.state) status,coalesce(z.remaining,o.remaining) rest,
       coalesce(z.filled,o.quantity-o.remaining-o.stp_prevented) executed,coalesce(z.applied,0) applied,coalesce(z.released,0) released,
       coalesce(z.repaid,0) repaid,z.repay,z.movement FROM disconnect_orders m JOIN orders o ON m.order_id=o.id AND o.uid=?
       LEFT JOIN disconnect_results z ON z.guard=m.guard AND z.order_id=m.order_id WHERE m.guard=? ORDER BY m.pos")
       .bind(g.get::<&str,_>("uid")).bind(g.get::<&str,_>("id")).fetch_all(c).await?;
    ensure(
        rows.len() as i64 == g.get::<i64, _>("size"),
        "断线保护范围不完整",
    )?;
    let mut orders = Vec::new();
    for r in rows {
        let mut o = terms["orders"][r.get::<i64, _>("pos") as usize].clone();
        ensure(
            o["id"] == r.get::<&str, _>("order_id"),
            "保护委托与记录不一致",
        )?;
        o["result"] = json!({"state":r.get::<&str,_>("status"),"applied":r.get::<bool,_>("applied"),
          "remaining":fmt(r.get("rest")),"filled":fmt(r.get("executed")),"released":fmt(r.get("released")),
          "repaid":fmt(r.get("repaid")),"repayment":r.get::<Option<&str>,_>("repay"),
          "movement":r.get::<Option<i64>,_>("movement").map(|n|n.to_string())});
        orders.push(o);
    }
    v["orders"] = json!(orders);
    Ok(v)
}

pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let staff = q.scope.as_deref() == Some("platform");
    if staff {
        u.admin()?
    } else {
        ensure(
            q.scope.is_none() && q.owner.is_none() && u.role == "customer",
            "仅可查看本人保护记录",
        )?
    }
    let owner = if staff {
        q.owner.as_deref()
    } else {
        Some(u.id.as_str())
    };
    let view = q.view.as_deref().unwrap_or("history");
    let before = q.before.unwrap_or(i64::MAX);
    ensure(
        before > 0 && owner.is_none_or(|x| !x.is_empty() && x.len() <= 128),
        "账户或分页无效",
    )?;
    ensure(
        ["current", "history", "candidates"].contains(&view) && (!staff || view == "history"),
        "查询方式不支持",
    )?;
    let mut out = json!({"owner":u.id,"scope":if staff{"platform"}else{"mine"}});
    if !staff {
        let current = sqlx::query("SELECT * FROM disconnect_guards WHERE uid=? AND state='armed'")
            .bind(&u.id)
            .fetch_optional(&mut *c)
            .await?;
        out["active"] = if let Some(g) = current {
            detail(&mut c, &g, Some(&h)).await?
        } else {
            Value::Null
        };
    }
    if let Some(id) = q.reference {
        ensure(id.len() == 36 && view == "history", "保护编号无效")?;
        let row =
            sqlx::query("SELECT * FROM disconnect_guards WHERE id=? AND (? IS NULL OR uid=?)")
                .bind(id)
                .bind(owner)
                .bind(owner)
                .fetch_optional(&mut *c)
                .await?
                .ok_or_else(|| bad("没有可查询的保护记录"))?;
        out["item"] = detail(&mut c, &row, (!staff).then_some(&h)).await?;
    } else if view == "candidates" {
        let wallet = q.wallet.as_deref().unwrap_or("all");
        let symbol = q.symbol.as_deref().unwrap_or("all");
        let side = q.side.as_deref().unwrap_or("all");
        ensure(
            (matches!(wallet, "all" | "spot" | "futures" | "margin")
                || crate::margin::Market::wallet(wallet).is_some())
                && (symbol == "all" || BASES.contains(&symbol))
                && matches!(side, "all" | "buy" | "sell"),
            "请检查委托筛选",
        )?;
        let rows=sqlx::query(&format!("{ELIGIBLE} AND o.seq<?3 AND (?4='all' OR o.wallet=?4 OR (?4='margin' AND o.wallet LIKE 'margin:%'))
          AND (?5='all' OR o.symbol=?5) AND (?6='all' OR o.side=?6) ORDER BY o.seq DESC LIMIT 33"))
          .bind(&u.id).bind(now_ms()).bind(before).bind(wallet).bind(symbol).bind(side).fetch_all(&mut *c).await?;
        out["items"] = json!(rows.iter().take(32).map(member).collect::<Vec<_>>());
        out["next"] = json!((rows.len() > 32).then(|| rows[31].get::<i64, _>("seq").to_string()));
    } else if view == "history" {
        let rows=sqlx::query("SELECT * FROM disconnect_guards WHERE seq<?1 AND (?2 IS NULL OR uid=?2) ORDER BY seq DESC LIMIT 21")
          .bind(before).bind(owner).fetch_all(&mut *c).await?;
        out["items"] = json!(rows.iter().take(20).map(header).collect::<Vec<_>>());
        out["next"] = json!((rows.len() > 20).then(|| rows[19].get::<i64, _>("seq").to_string()));
    }
    out["serverMs"] = json!(now_ms());
    Ok(Json(out))
}

pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let Some(row) = sqlx::query("SELECT * FROM disconnect_guards WHERE uid=? AND id=?")
        .bind(owner)
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(None);
    };
    let x = detail(c, &row, None).await?;
    Ok(Some(
        json!({"id":id,"asset":"MULTI","wallet":"trading","amount":row.get::<i64,_>("size").to_string(),
      "created":row.get::<i64,_>("start_ms")/1000,"state":x["state"],"seconds":x["seconds"],"deadlineMs":x["deadlineMs"],
      "cancelled":x["cancelled"],"endMs":x["endMs"],"orders":x["orders"].as_array().unwrap().iter().map(|v|
        json!({"id":v["id"],"asset":v["asset"],"symbol":v["symbol"],"wallet":v["wallet"],"side":v["side"],"result":v["result"]})).collect::<Vec<_>>()}),
    ))
}

pub async fn audit(State(a): State<App>, h: HeaderMap) -> Reply {
    let mut c = a.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    Ok(Json(inspect(&mut c).await?))
}
pub async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 3 {
        let bad = n != 0
            || sqlx::query_scalar::<_, bool>(TRACES)
                .fetch_one(&mut *c)
                .await?;
        return Ok(json!({"guards":0,"mismatches":i64::from(bad)}));
    }
    let mut mismatches: i64 = sqlx::query_scalar(include_str!("audit.sql"))
        .fetch_one(&mut *c)
        .await?;
    let mut last = 0;
    let mut count = 0;
    loop {
        let rows=sqlx::query("SELECT g.*,c.result saved,s.result stopped FROM disconnect_guards g
           LEFT JOIN commands c ON c.uid=g.uid AND c.nonce=g.nonce LEFT JOIN commands s ON s.uid=g.uid AND s.nonce=g.stop_nonce
           WHERE g.seq>? ORDER BY g.seq LIMIT 64").bind(last).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for g in rows {
            last = g.get::<i64, _>("seq");
            count += 1;
            let v = header(&g);
            let gid = g.get::<&str, _>("id");
            let uid = g.get::<&str, _>("uid");
            let raw = g.get::<&str, _>("terms");
            let terms: Value = serde_json::from_str(raw).unwrap_or_default();
            let command = |k: &str| {
                g.get::<Option<&str>, _>(k)
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_default()
            };
            let at = g.get::<i64, _>("start_ms");
            let seconds = g.get::<i64, _>("seconds");
            let action = if v["state"] == "stopped" {
                STOP.to_string()
            } else {
                format!("disconnect_{}", g.get::<&str, _>("state"))
            };
            let saved = json!({"id":gid,"kind":KIND,"owner":uid,"atMs":at,"size":v["size"],"seconds":seconds,"deadlineMs":at+seconds*1000,"state":"armed"});
            let mut ok = command("saved") == saved
                && terms["owner"] == uid
                && terms["seconds"] == seconds
                && terms["id"] == gid
                && terms["atMs"].as_i64().is_some_and(|t| t <= at)
                && terms["expiresMs"].as_i64().is_some_and(|t| t > at)
                && terms["orders"]
                    .as_array()
                    .is_some_and(|a| a.len() == g.get::<i64, _>("size") as usize);
            ok &= sqlx::query_scalar::<_,bool>("SELECT COUNT(*)=1 FROM audit WHERE target=? AND actor=? AND action='disconnect_arm' AND reason=?")
              .bind(gid).bind(uid).bind(digest(raw.as_bytes())).fetch_one(&mut *c).await?;
            if v["state"] == "stopped" {
                ok &= command("stopped")
                    == json!({"kind":STOP,"owner":uid,"id":gid,"atMs":v["endMs"],"state":"stopped"});
            }
            if v["state"] != "armed" {
                let marker = format!(
                    "{}|{}|{}|{}|{}",
                    v["beat"], v["lastMs"], v["deadlineMs"], v["endMs"], v["cancelled"]
                );
                ok &= sqlx::query_scalar::<_,bool>("SELECT COUNT(*)=1 FROM audit WHERE target=? AND actor=? AND action=? AND reason=?")
                   .bind(gid).bind(uid).bind(action).bind(marker).fetch_one(&mut *c).await?;
            }
            if !ok {
                mismatches += 1;
            }
        }
    }
    let (protected, cancelled): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(size),0),COALESCE(SUM(cancelled),0) FROM disconnect_guards",
    )
    .fetch_one(c)
    .await?;
    Ok(json!({"guards":count,"protected":protected,"cancelled":cancelled,"mismatches":mismatches}))
}
