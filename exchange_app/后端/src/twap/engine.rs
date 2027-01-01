use super::*;
use futures_util::TryStreamExt;
use std::time::Duration;

// All paths (including account protection and liquidations) use the same
// transition log. Only contract-opening strategies stop on a futures break.
pub async fn stop(
    c: &mut SqliteConnection,
    owner: &str,
    wallet: Option<&str>,
    opening_only: bool,
    reason: &str,
) -> Result<()> {
    let rows=sqlx::query("SELECT * FROM twap_plans WHERE uid=?1 AND state IN('running','paused') AND (?2 IS NULL OR wallet=?2) AND (NOT ?3 OR intent='open') ORDER BY seq")
 .bind(owner).bind(wallet).bind(opening_only).fetch_all(&mut *c).await?;
    for r in rows {
        let plan = Plan::read(r)?;
        plan.post(
            c,
            Event::new(&plan.p, now_ms().max(plan.p.updated_ms), "stop", reason),
            None,
        )
        .await?;
    }
    Ok(())
}

async fn slice(a: &App, c: &mut SqliteConnection, u: &User, plan: &Plan, at: i64) -> Result<Event> {
    let s = &plan.s;
    let qty = plan.p.due(s, plan.q);
    let v = s.order(qty);
    let admission = Admission::prepare(c, u, &v, "order").await?;
    let mut out = Box::pin(trade::submit_with_fees(
        a,
        c,
        u,
        &v,
        trade::Placement::New,
        Some(plan.fees()?),
    ))
    .await?;
    if let Some(rule) = admission {
        rule.finish(c, &mut out).await?;
    }
    let id = text(&out, "id", 64)?;
    let mut e = Event::new(&plan.p, at, "slice", "");
    e.count = 1;
    e.quantity = qty;
    e.order = Some(id.into());
    let side = if s.side == "buy" { "buy" } else { "sell" };
    let sql = format!("SELECT price,quantity FROM fills WHERE {side}=?");
    let mut rows = sqlx::query_as::<_, (i64, i64)>(&sql)
        .bind(id)
        .fetch(&mut *c);
    let (mut weighted, mut cash) = (0i128, 0i128);
    while let Some((price, q)) = rows.try_next().await? {
        let w = i128::from(price) * i128::from(q);
        weighted += w;
        cash += w / i128::from(SCALE);
        e.filled += q;
    }
    ensure(
        out["filled"] == fmt(e.filled) && out["state"] != "open",
        "分时委托子单交割异常",
    )?;
    e.weighted = weighted.to_string();
    e.cash = cash.to_string();
    e.note = if out["state"] == "expired_in_match" {
        "自成交保护，保留原挂单"
    } else if e.filled == 0 {
        "限价内没有可成交对手单"
    } else if e.filled < qty {
        "限价内部分成交"
    } else {
        ""
    }
    .into();
    Ok(e)
}

async fn run(a: &App, seq: i64) -> Result<bool> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let Some(row) = sqlx::query(
        "SELECT * FROM twap_plans WHERE seq=? AND state IN('running','paused') AND next_ms<=?",
    )
    .bind(seq)
    .bind(now_ms())
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let plan = Plan::read(row)?;
    let (s, p) = (&plan.s, &plan.p);
    let u = auth::user_from_row(
        &sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
            .bind(&plan.owner)
            .fetch_one(&mut *tx)
            .await?,
    );
    let mut at = now_ms();
    let interval = s.interval * 1000;
    if p.state == "running"
        && s.market == "futures"
        && at < p.next_ms + interval
        && u.active().is_ok()
    {
        if trade::clearing::funding_barrier(&mut tx, at)
            .await?
            .is_some()
            || trade::clearing::busy(&mut tx, &s.symbol).await?
        {
            return Ok(false);
        }
        if trade::deadlines::settle_owner_batch(&mut tx, &u.id).await? {
            tx.commit().await?;
            return Ok(true);
        }
        crate::perp_funding::advance(&mut tx, now_ms()).await?;
        at = now_ms();
    }
    let e=if p.state=="paused"{
 Event::new(p,at,"stop","暂停满 7 天，计划结束")
 }else if u.active().is_err(){
 Event::new(p,at,"stop","账户受限，计划结束")
 }else if at>=p.next_ms+interval{
 let mut e=Event::new(p,at,"missed","已错过执行窗口，不补发该期数量");
 e.count=((at-p.next_ms)/interval).min(s.parts-p.done);
 e.quantity=s.target(plan.q,p.done+e.count)-s.target(plan.q,p.done);
 e
 }else if s.market=="futures"&&s.contract.is_none()&&crate::cooling::paused(&mut tx,&u.id,"futures").await?{
 Event::new(p,at,"stop","已开启合约开仓冷静期")
 }else if s.contract.is_some()&&!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM contracts WHERE id=? AND state='open' AND symbol=? AND (buyer=? OR seller=?))").bind(&s.contract).bind(&s.symbol).bind(&u.id).bind(&u.id).fetch_one(&mut *tx).await?{
 Event::new(p,at,"stop","指定仓位已结束")
 }else{
 if s.contract.is_none(){a.wal.admit_order()?;}
 let mut child=tx.begin().await?;
 match slice(a,&mut child,&u,&plan,at).await{
 Ok(e)=>{child.commit().await?;e}
 Err(err) if err.0.is_client_error()||err.1.contains("行情未更新")=>{
 child.rollback().await?;
 Event::new(p,at,"blocked",&err.1)
 }
 Err(err)=>return Err(err)
 }
 };
    let wake = e.filled > 0;
    plan.post(&mut tx, e, None).await?;
    tx.commit().await?;
    if wake {
        a.streams.wake(s.venue(), &s.symbol);
    }
    Ok(true)
}

// A blocked risk queue on one symbol must not starve another plan.
async fn batch(app: &App, cursor: &mut i64) -> Result<bool> {
    let ids:Vec<i64>=sqlx::query_scalar("SELECT seq FROM twap_plans WHERE state IN('running','paused') AND next_ms<=? AND seq>? ORDER BY seq LIMIT 32")
 .bind(now_ms()).bind(*cursor).fetch_all(&app.db).await?;
    let mut worked = false;
    for &seq in &ids {
        *cursor = seq;
        match run(app, seq).await {
            Ok(done) => worked |= done,
            Err(e) => eprintln!("分时委托 {seq} 等待重试 {}", e.1),
        }
        tokio::task::yield_now().await;
    }
    if ids.len() < 32 {
        *cursor = 0
    }
    Ok(worked && ids.len() == 32)
}
pub async fn worker(app: App) {
    let mut cursor = 0;
    loop {
        let wait = match batch(&app, &mut cursor).await {
            Ok(true) => 5,
            Ok(false) => 240,
            Err(e) => {
                eprintln!("分时委托调度等待重试 {}", e.1);
                600
            }
        };
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}
