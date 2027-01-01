use super::*;
use std::time::Duration;

pub(super) fn leg(t: &Value, cell: i64, turn: i64) -> Result<Value> {
    let row = &t["layout"]["cells"][(cell - 1) as usize];
    ensure(
        row["cell"] == cell && matches!(row["first"].as_str(), Some("buy" | "sell")),
        "网格档位缺失",
    )?;
    let buy = (row["first"] == "buy") == (turn % 2 == 1);
    Ok(
        json!({"kind":"order","venue":"spot","wallet":"spot","symbol":t["spec"]["symbol"],
 "type":if turn==1{"limit_maker"}else{"limit"},"side":if buy{"buy"}else{"sell"},
 "price":row[if buy{"bid"}else{"ask"}],"quantity":t["layout"][if buy{"buyQty"}else{"sellQty"}],
 "selfTradePreventionMode":"EXPIRE_TAKER"}),
    )
}
pub(super) async fn place(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    t: &Value,
    cell: i64,
    turn: i64,
    at: i64,
) -> Result<()> {
    let body = leg(t, cell, turn)?;
    let rule = Admission::prepare(c, u, &body, "order").await?;
    let mut result = Box::pin(trade::submit_with_fees(
        a,
        c,
        u,
        &body,
        trade::Placement::New,
        Some(read_rates(&t["fees"])?),
    ))
    .await?;
    if let Some(rule) = rule {
        rule.finish(c, &mut result).await?;
    }
    ensure(turn > 1 || result["state"] == "open", "首批网格仅允许挂单")?;
    sqlx::query("INSERT INTO spot_grid_legs(plan,cell,leg,child,at_ms) VALUES(?,?,?,?,?)")
        .bind(text(t, "id", 36)?)
        .bind(cell)
        .bind(turn)
        .bind(text(&result, "id", 36)?)
        .bind(at)
        .execute(c)
        .await?;
    Ok(())
}
pub(super) fn terms(r: &SqliteRow) -> Result<Value> {
    let mut body: Value =
        serde_json::from_str(r.get("request")).map_err(|_| bad("网格确认记录损坏"))?;
    Ok(body["terms"].take())
}
async fn close(
    c: &mut SqliteConnection,
    r: &SqliteRow,
    state: &str,
    reason: &str,
    nonce: Option<&str>,
) -> Result<Value> {
    let uid: &str = r.get("uid");
    let plan: &str = r.get("id");
    let orders: Vec<String> = sqlx::query_scalar(
        "SELECT child FROM spot_grid_heads WHERE plan=? AND state='open' ORDER BY cell",
    )
    .bind(plan)
    .fetch_all(&mut *c)
    .await?;
    for order in &orders {
        trade::cancel_only(c, uid, order).await?;
    }
    let at = now_ms().max(r.get("created_ms"));
    let n = orders.len() as i64;
    ensure(sqlx::query("UPDATE spot_grids SET state=?,ended_ms=?,reason=?,stop_nonce=?,cancelled=? WHERE id=? AND state='active'")
 .bind(state).bind(at).bind(reason).bind(nonce).bind(n).bind(plan).execute(&mut *c).await?.rows_affected()==1,"网格已结束")?;
    audit(c, uid, "spot_grid_end", plan, reason).await?;
    Ok(receipt(plan, uid, r.get("symbol"), "stop", n, at))
}
pub async fn stop(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    customer(u)?;
    let plan = text(v, "id", 36)?;
    ensure(
        *v == json!({"kind":"grid_stop","id":plan}),
        "请核对停止的网格计划",
    )?;
    let r = sqlx::query("SELECT * FROM spot_grids WHERE id=? AND uid=? AND state='active'")
        .bind(plan)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("没有可停止的本人网格"))?;
    close(c, &r, "stopped", "用户停止", Some(nonce)).await
}
pub async fn restrict(c: &mut SqliteConnection, uid: &str) -> Result<()> {
    let rows = sqlx::query("SELECT * FROM spot_grids WHERE uid=? AND state='active'")
        .bind(uid)
        .fetch_all(&mut *c)
        .await?;
    for r in rows {
        close(c, &r, "protected", "账户受限", None).await?;
    }
    Ok(())
}
async fn drive(a: &App, c: &mut SqliteConnection, r: &SqliteRow) -> Result<bool> {
    let plan: &str = r.get("id");
    let now = now_ms();
    let u = auth::user_from_row(
        &sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
            .bind(r.get::<&str, _>("uid"))
            .fetch_one(&mut *c)
            .await?,
    );
    let hit: Option<i64> = sqlx::query_scalar("SELECT price FROM spot_grid_hits WHERE plan=?")
        .bind(plan)
        .fetch_optional(&mut *c)
        .await?;
    let end = if customer(&u).is_err() {
        Some(("protected", "账户受限"))
    } else if let Some(p) = hit {
        Some((
            "protected",
            if r.get::<Option<i64>, _>("down").is_some_and(|v| p <= v) {
                "触及下界停止价"
            } else {
                "触及上界停止价"
            },
        ))
    } else if now >= r.get("expires_ms") {
        Some(("expired", "到达计划期限"))
    } else if !trade::references::spot(c, r.get("symbol"))
        .await?
        .is_some_and(|(_, t)| trade::fresh_mark(t))
    {
        Some(("protected", "现货参考行情过期"))
    } else {
        None
    };
    if let Some((code, note)) = end {
        close(c, r, code, note, None).await?;
        return Ok(true);
    }
    // Re-read every head under the write lock. Neither a competing scheduler
    // nor a cancel request can insert a successor to the same completed leg.
    let heads = sqlx::query("SELECT * FROM spot_grid_heads WHERE plan=? ORDER BY cell")
        .bind(plan)
        .fetch_all(&mut *c)
        .await?;
    ensure(
        heads.len() as i64 == r.get::<i64, _>("floors"),
        "网格首批委托记录不完整",
    )?;
    if let Some(h) = heads.iter().find(|h| h.get::<bool, _>("renew")) {
        let t = terms(r)?;
        let mut save = c.begin().await?;
        match place(
            a,
            &mut save,
            &u,
            &t,
            h.get("cell"),
            h.get::<i64, _>("leg") + 1,
            now,
        )
        .await
        {
            Ok(()) => save.commit().await?,
            Err(e) if e.0.is_client_error() => {
                save.rollback().await?;
                close(
                    c,
                    r,
                    "failed",
                    &format!("补单未获准，已停止 · {}", e.1),
                    None,
                )
                .await?;
            }
            Err(e) => return Err(e),
        }
        return Ok(true);
    }
    if !heads.iter().any(|h| h.get::<&str, _>("state") == "open") {
        let complete = heads.iter().all(|h| {
            h.get::<&str, _>("state") == "filled"
                && h.get::<i64, _>("stp_prevented") == 0
                && h.get::<i64, _>("leg") == r.get::<i64, _>("rounds") * 2
        });
        if complete {
            close(c, r, "completed", "所有格均已达到轮数", None).await?;
        } else {
            close(c, r, "stopped", "各格已结束或撤销", None).await?;
        }
        return Ok(true);
    }
    Ok(false)
}
async fn run(a: &App, seq: i64) -> Result<()> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(r) = sqlx::query("SELECT * FROM spot_grids WHERE seq=? AND state='active'")
        .bind(seq)
        .fetch_optional(&mut *tx)
        .await?
    {
        let wake = drive(a, &mut tx, &r).await?;
        tx.commit().await?;
        if wake {
            a.streams.wake("spot", r.get("symbol"));
        }
    }
    Ok(())
}
async fn batch(a: &App, cursor: &mut i64) -> Result<bool> {
    let now = now_ms();
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT g.seq FROM spot_grids g WHERE g.state='active' AND g.seq>? AND (
 g.expires_ms<=? OR EXISTS(SELECT 1 FROM spot_grid_hits WHERE plan=g.id)
 OR NOT EXISTS(SELECT 1 FROM spot_reference_samples WHERE symbol=g.symbol AND observed_ms>=?)
 OR EXISTS(SELECT 1 FROM spot_grid_heads h WHERE h.plan=g.id AND h.renew)
 OR NOT EXISTS(SELECT 1 FROM spot_grid_heads h WHERE h.plan=g.id AND h.state='open'))
 ORDER BY g.seq LIMIT 32",
    )
    .bind(*cursor)
    .bind(now)
    .bind(now - 90000)
    .fetch_all(&a.db)
    .await?;
    for &seq in &ids {
        *cursor = seq;
        if let Err(e) = run(a, seq).await {
            eprintln!("网格 {seq} 等待重试 {}", e.1);
        }
        tokio::task::yield_now().await;
    }
    if ids.len() < 32 {
        *cursor = 0;
    }
    Ok(!ids.is_empty())
}
pub async fn worker(app: App) {
    let mut cursor = 0;
    loop {
        let delay = match batch(&app, &mut cursor).await {
            Ok(true) => 55,
            Ok(false) => 300,
            Err(e) => {
                eprintln!("网格调度重试 {}", e.1);
                800
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}
