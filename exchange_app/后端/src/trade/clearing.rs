use super::*;
use std::time::{Duration, Instant};

pub(crate) const WORK: usize = 24;
const SLICE: Duration = Duration::from_millis(12);

pub async fn busy(c: &mut SqliteConnection, symbol: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_admission_markets WHERE symbol=?)")
            .bind(symbol)
            .fetch_one(c)
            .await?,
    )
}

/// Shared futures wallets must finish pre-cutoff risk work before funding or a
/// later operation spends the same free collateral. An observation received after
/// the boundary cannot itself hold up that boundary.
pub async fn funding_barrier(c: &mut SqliteConnection, at: i64) -> Result<Option<(String, i64)>> {
    Ok(sqlx::query_as("WITH due AS (SELECT ends_ms FROM perp_funding_windows WHERE ends_ms<=?1 ORDER BY ends_ms LIMIT 1)
        SELECT r.symbol,d.ends_ms FROM due d CROSS JOIN perp_risk_runs r WHERE r.stage!='done' AND r.received_ms<d.ends_ms
        UNION ALL SELECT w.symbol,d.ends_ms FROM due d CROSS JOIN perp_risk_waiting_marks w WHERE w.received_ms<d.ends_ms
        UNION ALL SELECT p.symbol,d.ends_ms FROM due d CROSS JOIN perp_conditional_dispatch p WHERE p.received_ms<d.ends_ms LIMIT 1")
        .bind(at).fetch_optional(c).await?)
}

/// A request names the symbol on a new order. Existing records must be resolved by
/// their actual owner and contract/order ID, independent of any client-supplied hint.
pub async fn command_barrier(
    c: &mut SqliteConnection,
    uid: &str,
    kind: &str,
    v: &Value,
) -> Result<Option<String>> {
    // A protective freeze or ban can immediately stop a maker and its orders.
    if kind == "user_control" && v["value"] == true {
        return Ok(None);
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_admission_markets)")
        .fetch_one(&mut *c)
        .await?;
    if !active {
        return Ok(None);
    }
    if let Some((symbol, _)) = funding_barrier(c, now_ms()).await? {
        return Ok(Some(symbol));
    }
    let symbol=match kind {
        "order" | "perp_entry_order" | "perp_conditional" | "amend_order" if v["venue"].as_str().map(str::trim)==Some("perp") => Some(base(v)?.to_owned()),
        "twap" | "scaled_order" => Some(base(&v["terms"]["spec"])?.to_owned()),
        "scaled_cancel" => sqlx::query_scalar("SELECT symbol FROM scaled_orders WHERE id=? AND uid=? AND wallet='futures'")
            .bind(text(v,"id",36)?).bind(uid).fetch_optional(&mut *c).await?,
        "position_reduce" | "position_exit" | "leverage_batch" => Some(base(v)?.to_owned()),
        "position_margin" | "position_leverage" | "position_guard" | "position_reverse" => sqlx::query_scalar("SELECT symbol FROM contracts WHERE id=?1 AND (buyer=?2 OR seller=?2)")
            .bind(text(v,"contract",64)?).bind(uid).fetch_optional(&mut *c).await?,
        "cancel_perp_conditional" => sqlx::query_scalar("SELECT symbol FROM perp_conditional_orders WHERE id=? AND uid=?")
            .bind(text(v,"id",64)?).bind(uid).fetch_optional(&mut *c).await?,
        "cancel_position_exit" => sqlx::query_scalar("SELECT symbol FROM exit_plans WHERE id=? AND uid=?")
            .bind(text(v,"id",64)?).bind(uid).fetch_optional(&mut *c).await?,
        "cancel_order" | "cancel_entry_exit" => sqlx::query_scalar("SELECT symbol FROM orders WHERE id=? AND uid=? AND venue='perp'")
            .bind(text(v,"id",64)?).bind(uid).fetch_optional(&mut *c).await?,
        "trade_cooling" | "pnl_target" | "position_close_all" => sqlx::query_scalar("SELECT b.symbol FROM perp_admission_markets b WHERE
            EXISTS(SELECT 1 FROM contracts WHERE buyer=?1 AND symbol=b.symbol AND state='open') OR
            EXISTS(SELECT 1 FROM contracts WHERE seller=?1 AND symbol=b.symbol AND state='open') OR
            EXISTS(SELECT 1 FROM orders WHERE uid=?1 AND venue='perp' AND symbol=b.symbol AND state='open') OR
            EXISTS(SELECT 1 FROM exit_plans WHERE uid=?1 AND symbol=b.symbol AND state='armed') OR
            EXISTS(SELECT 1 FROM perp_entry_exits WHERE uid=?1 AND symbol=b.symbol AND state IN ('waiting','armed')) OR EXISTS(SELECT 1 FROM perp_conditional_orders WHERE uid=?1 AND symbol=b.symbol AND state IN ('armed','queued')) LIMIT 1")
            .bind(uid).fetch_optional(&mut *c).await?,
        "cancel_all_orders" if v["authorization"]["terms"]["scope"]["wallet"]=="futures" => {
            let filter=v["authorization"]["terms"]["scope"]["symbol"].as_str().unwrap_or("");
            sqlx::query_scalar("SELECT b.symbol FROM perp_admission_markets b WHERE (?1='all' OR b.symbol=?1)
                AND (EXISTS(SELECT 1 FROM orders o WHERE o.uid=?2 AND o.venue='perp' AND o.symbol=b.symbol AND o.state='open')
                OR EXISTS(SELECT 1 FROM exit_plans e WHERE e.uid=?2 AND e.symbol=b.symbol AND e.state='armed')
                OR EXISTS(SELECT 1 FROM perp_entry_exits e WHERE e.uid=?2 AND e.symbol=b.symbol AND e.state IN ('waiting','armed')) OR EXISTS(SELECT 1 FROM perp_conditional_orders p WHERE p.uid=?2 AND p.symbol=b.symbol AND p.state IN ('armed','queued'))) LIMIT 1")
                .bind(filter).bind(uid).fetch_optional(&mut *c).await?
        }
        _ => None,
    };
    if let Some(s) = symbol
        && busy(c, &s).await?
    {
        return Ok(Some(s));
    }
    Ok(None)
}

pub async fn wait_market(app: &App, symbol: &str, until: Instant) -> Result<()> {
    let mut signal = app.streams.market("risk", symbol);
    loop {
        if !busy(&mut *app.db.acquire().await?, symbol).await? {
            return Ok(());
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(unavailable(&format!(
                "{symbol}/USDT 正在风控结算，请稍后使用原操作重试"
            )));
        }
        // Subscribe before reading so that a commit between the read and await is visible.
        // The bounded recheck also observes commits made by a different service process.
        let _ =
            tokio::time::timeout(remaining.min(Duration::from_millis(500)), signal.changed()).await;
    }
}

pub async fn status(
    c: &mut SqliteConnection,
    symbol: &str,
    id: Option<i64>,
) -> Result<Option<Value>> {
    let predicate = if id.is_some() { " AND r.seq=?2" } else { "" };
    let sql=format!("SELECT r.*,(SELECT index_price FROM perp_reference_quotes q WHERE q.symbol=r.symbol AND q.observed_ms=r.observed_ms AND q.mark_price=r.mark) reference_index,EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sandbox_bitget_quotes') bitget_source,EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dual_policy') dual_source,CASE WHEN NOT EXISTS(SELECT 1 FROM perp_risk_runs newer WHERE newer.symbol=r.symbol AND newer.seq>r.seq)
        THEN (SELECT COUNT(*) FROM perp_risk_waiting_marks w WHERE w.symbol=r.symbol) ELSE 0 END waiting
        FROM perp_risk_runs r WHERE r.symbol=?1{predicate} ORDER BY r.seq DESC LIMIT 1");
    let mut query = sqlx::query(&sql).bind(symbol);
    if let Some(key) = id {
        query = query.bind(key);
    }
    let row = query.fetch_optional(c).await?;
    Ok(row.map(|r|json!({"id":r.get::<i64,_>("seq").to_string(),"symbol":symbol,"stage":r.get::<&str,_>("stage"),
        "mark":fmt(r.get("mark")),"indexPrice":r.get::<Option<i64>,_>("reference_index").map(fmt),"markSource":if r.get::<Option<i64>,_>("reference_index").is_none(){"legacy-spot"}else if r.get::<bool,_>("dual_source"){crate::trade::dual::SOURCE}else if r.get::<bool,_>("bitget_source"){crate::trade::sandbox_perp::SOURCE}else{"usd-m-premium-index"},"sampleMs":r.get::<i64,_>("observed_ms"),"startedMs":r.get::<i64,_>("started_ms"),
        "finishedMs":r.get::<Option<i64>,_>("finished_ms"),"slices":r.get::<i64,_>("slices"),
        "checkedLots":r.get::<i64,_>("checked_lots"),"bookFills":r.get::<i64,_>("book_fills"),
        "waitingSamples":r.get::<i64,_>("waiting")})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    symbol: String,
    id: i64,
}

pub async fn detail(
    axum::extract::State(app): axum::extract::State<App>,
    axum::extract::Query(q): axum::extract::Query<Lookup>,
) -> Result<axum::Json<Value>> {
    ensure(
        BASES.contains(&q.symbol.as_str()) && q.id > 0,
        "合约或结算批次无效",
    )?;
    let row = status(&mut *app.db.acquire().await?, &q.symbol, Some(q.id))
        .await?
        .ok_or_else(|| {
            Error(
                axum::http::StatusCode::NOT_FOUND,
                "此合约没有该结算批次".into(),
            )
        })?;
    Ok(axum::Json(row))
}

async fn append_events(c: &mut SqliteConnection, run: i64, events: &[PriceEvent]) -> Result<()> {
    for chunk in events.chunks(128) {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "INSERT INTO perp_risk_events(run,price,observed_ms,fill_seq) ",
        );
        query.push_values(chunk, |mut v, e| {
            v.push_bind(run)
                .push_bind(e.price)
                .push_bind(e.at)
                .push_bind(e.seq);
        });
        query.build().execute(&mut *c).await?;
    }
    Ok(())
}

async fn start_run(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    at: i64,
    stage: &str,
    received: i64,
) -> Result<i64> {
    Ok(sqlx::query_scalar("INSERT INTO perp_risk_runs(symbol,observed_ms,mark,stage,started_ms,received_ms,track_trades)
        VALUES(?1,?2,?3,?4,?5,?6,EXISTS(SELECT 1 FROM exit_plans WHERE symbol=?1 AND working='contract' AND state='armed') OR EXISTS(SELECT 1 FROM exit_spread_levels WHERE symbol=?1 AND active=1) OR EXISTS(SELECT 1 FROM perp_entry_exits WHERE symbol=?1 AND state IN ('waiting','armed')) OR EXISTS(SELECT 1 FROM perp_conditional_orders WHERE symbol=?1 AND state IN ('armed','queued'))) RETURNING seq")
        .bind(symbol).bind(at).bind(mark).bind(stage).bind(now_ms()).bind(received).fetch_one(c).await?)
}

/// Record a freshly accepted sample. Ordinary samples and small clearings retain
/// one atomic commit. An unfinished FIFO and every booked payment commit together.
async fn accept(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    at: i64,
    received: i64,
) -> Result<bool> {
    let permitted =
        position_exits::spread::permit(c, symbol, "mark", &at.to_string(), mark).await?;
    let added = sqlx::query(
        "INSERT INTO mark_samples(symbol,observed_ms,price) SELECT ?1,?2,?3
        WHERE ?2>COALESCE((SELECT MAX(observed_ms) FROM mark_samples WHERE symbol=?1),0)",
    )
    .bind(symbol)
    .bind(at)
    .bind(mark)
    .execute(&mut *c)
    .await?
    .rows_affected();
    if added == 0 {
        if permitted {
            sqlx::query("DELETE FROM exit_spread_intake WHERE slot=1")
                .execute(&mut *c)
                .await?;
        }
        return Ok(false);
    }
    position_exits::spread::observe(
        c,
        symbol,
        PriceEvent {
            price: mark,
            at,
            seq: None,
        },
    )
    .await?;
    crate::perp_conditions::observe(
        c,
        symbol,
        PriceEvent {
            price: mark,
            at,
            seq: None,
        },
    )
    .await?;
    let hit:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM position_risk_bounds WHERE symbol=?1 AND ready=1 AND long_price>=?2)
        OR EXISTS(SELECT 1 FROM position_risk_bounds WHERE symbol=?1 AND ready=1 AND short_price<=?2)")
        .bind(symbol).bind(mark).fetch_one(&mut *c).await?;
    let event = PriceEvent {
        price: mark,
        at,
        seq: None,
    };
    let guard_due = position_margin::guard::prepare(c, symbol, mark).await?;
    if !hit && !guard_due {
        let (next, visited) =
            position_exits::process_price_slice(c, symbol, event, WORK as i64, true).await?;
        let traded = !next.is_empty();
        if visited == WORK || traded {
            let run = start_run(c, symbol, mark, at, "conditions", received).await?;
            if visited == WORK {
                sqlx::query(
                    "INSERT INTO perp_risk_events(run,price,observed_ms,advanced) VALUES(?,?,?,1)",
                )
                .bind(run)
                .bind(mark)
                .bind(at)
                .execute(&mut *c)
                .await?;
            }
            append_events(c, run, &next).await?;
            if visited < WORK {
                return Ok(step(c, run).await? || traded);
            }
            position_exits::spread::permit_slice(c, run).await?;
            sqlx::query("UPDATE perp_risk_runs SET slices=1,turn_ms=? WHERE seq=?")
                .bind(now_ms())
                .bind(run)
                .execute(c)
                .await?;
        }
        return Ok(traded);
    }
    let run = start_run(c, symbol, mark, at, "positions", received).await?;
    sqlx::query(&format!(
        "INSERT INTO perp_risk_lots(run,contract) SELECT ?3,c.id FROM (
        SELECT id FROM position_risk_bounds WHERE symbol=?1 AND ready=1 AND long_price>=?2
        UNION SELECT id FROM position_risk_bounds WHERE symbol=?1 AND ready=1 AND short_price<=?2
        UNION {}
        ) h CROSS JOIN contracts c ON c.id=h.id WHERE c.state='open' ORDER BY c.rowid",
        position_margin::guard::DUE
    ))
    .bind(symbol)
    .bind(mark)
    .bind(run)
    .execute(&mut *c)
    .await?;
    append_events(c, run, &[event]).await?;
    step(c, run).await
}

pub(super) async fn ingest(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    at: i64,
    received: i64,
) -> Result<bool> {
    if !busy(c, symbol).await? && funding_barrier(c, received).await?.is_none() {
        return accept(c, symbol, mark, at, received).await;
    }
    queue_observation(c, symbol, mark, at, received, 0).await?;
    Ok(false)
}

pub(super) async fn queue_observation(
    c: &mut SqliteConnection,
    symbol: &str,
    mark: i64,
    at: i64,
    received: i64,
    retry: i64,
) -> Result<()> {
    // Preserve the order of transient moves without presenting a pending price as traded or accepted.
    sqlx::query("INSERT INTO perp_risk_waiting_marks(symbol,observed_ms,price,received_ms,retry_ms) SELECT ?1,?2,?3,?4,?5
        WHERE ?2>COALESCE((SELECT MAX(observed_ms) FROM mark_samples WHERE symbol=?1),0)
        AND ?2>COALESCE((SELECT MAX(observed_ms) FROM perp_risk_waiting_marks WHERE symbol=?1),0)")
        .bind(symbol).bind(at).bind(mark).bind(received).bind(retry).execute(c).await?;
    Ok(())
}

pub async fn admission(c: &mut SqliteConnection, symbol: &str) -> Result<Option<Value>> {
    if let Some((market, cutoff)) = funding_barrier(c, now_ms()).await? {
        return Ok(Some(
            json!({"reason":"funding","market":market,"cutoffMs":cutoff}),
        ));
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM perp_conditional_dispatch WHERE symbol=?)",
    )
    .bind(symbol)
    .fetch_one(&mut *c)
    .await?
    {
        return Ok(Some(json!({"reason":"conditions","market":symbol})));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM perp_risk_waiting_marks WHERE symbol=?")
            .bind(symbol)
            .fetch_one(c)
            .await?;
    Ok((count > 0).then(|| json!({"reason":"samples","market":symbol,"pending":count})))
}

async fn step(c: &mut SqliteConnection, run: i64) -> Result<bool> {
    let r=sqlx::query("SELECT symbol,mark,observed_ms,stage,track_trades FROM perp_risk_runs WHERE seq=? AND stage!='done'")
        .bind(run).fetch_one(&mut *c).await?;
    let symbol = r.get::<&str, _>("symbol");
    let mark = r.get("mark");
    let at = r.get("observed_ms");
    let mut stage = r.get::<&str, _>("stage");
    let mut budget = WORK;
    let start = Instant::now();
    if stage == "positions" {
        adl::drain(c, symbol, &mut budget).await?;
    }
    let mut checked = 0i64;
    let mut fills = 0i64;
    let mut traded = false;
    while budget > 0 && (budget == WORK || start.elapsed() < SLICE) {
        if stage == "positions" {
            let row=sqlx::query("SELECT q.seq queue_seq,c.* FROM perp_risk_lots q CROSS JOIN contracts c ON c.id=q.contract
                WHERE q.run=? ORDER BY q.seq LIMIT 1")
                .bind(run).fetch_optional(&mut *c).await?;
            let Some(lot) = row else {
                crate::position_risk::index_pending(c, None).await?;
                // Suppress the change trigger before exit orders are allowed to trade.
                position_exits::spread::permit_slice(c, run).await?;
                sqlx::query("UPDATE perp_risk_runs SET stage='conditions' WHERE seq=?")
                    .bind(run)
                    .execute(&mut *c)
                    .await?;
                stage = "conditions";
                continue;
            };
            let terms = crate::position_risk::Terms::read(&lot);
            let complete = if lot.get::<&str, _>("state") == "open" && terms.triggered(mark) {
                let v = terms.at(mark);
                let sample = Sample {
                    mark,
                    at,
                    long: v.long_equity <= v.short_equity,
                };
                let (prints, finished) = liquidate_lot(c, &lot, sample, true, &mut budget).await?;
                position_exits::entry::prune(c).await?;
                fills += prints.len() as i64;
                if r.get::<bool, _>("track_trades") {
                    append_events(c, run, &prints).await?;
                }
                finished
            } else {
                if lot.get::<&str, _>("state") == "open" {
                    position_margin::guard::warn(c, &lot, mark, at).await?;
                }
                true
            };
            if complete {
                sqlx::query("DELETE FROM perp_risk_lots WHERE seq=?")
                    .bind(lot.get::<i64, _>("queue_seq"))
                    .execute(&mut *c)
                    .await?;
                checked += 1;
                budget = budget.saturating_sub(1);
            }
        } else {
            let row =
                sqlx::query("SELECT * FROM perp_risk_events WHERE run=? ORDER BY seq LIMIT 1")
                    .bind(run)
                    .fetch_optional(&mut *c)
                    .await?;
            let Some(e) = row else {
                stage = "done";
                break;
            };
            let event = PriceEvent {
                price: e.get("price"),
                at: e.get("observed_ms"),
                seq: e.get("fill_seq"),
            };
            let limit = budget;
            let (next, visited) = position_exits::process_price_slice(
                c,
                symbol,
                event,
                limit as i64,
                !e.get::<bool, _>("advanced"),
            )
            .await?;
            traded |= !next.is_empty();
            append_events(c, run, &next).await?;
            let key = e.get::<i64, _>("seq");
            if visited == limit {
                sqlx::query("UPDATE perp_risk_events SET advanced=1 WHERE seq=?")
                    .bind(key)
                    .execute(&mut *c)
                    .await?;
            } else {
                sqlx::query("DELETE FROM perp_risk_events WHERE seq=?")
                    .bind(key)
                    .execute(&mut *c)
                    .await?;
            }
            budget -= visited.max(1);
        }
    }
    position_exits::spread::permit_slice(c, run).await?;
    sqlx::query("UPDATE perp_risk_runs SET stage=?1,slices=slices+1,checked_lots=checked_lots+?2,book_fills=book_fills+?3,
        turn_ms=?4,finished_ms=CASE WHEN ?1='done' THEN ?4 END WHERE seq=?5")
        .bind(stage).bind(checked).bind(fills).bind(now_ms()).bind(run).execute(c).await?;
    Ok(traded || fills > 0)
}

async fn tick(app: &App) -> Result<bool> {
    let mut reader = app.db.acquire().await?;
    let cutoff = funding_barrier(&mut reader, now_ms())
        .await?
        .map(|(_, cutoff)| cutoff);
    let work:Option<(String,Option<i64>,bool)>=sqlx::query_as("SELECT symbol,run,dispatch FROM (
        SELECT symbol,seq run,turn_ms turn,0 dispatch FROM perp_risk_runs WHERE stage!='done' AND turn_ms<=?1
        UNION ALL SELECT p.symbol,NULL,p.turn_ms,1 FROM perp_conditional_dispatch p WHERE p.turn_ms<=?1 AND (?2 IS NULL OR p.received_ms<?2)
        AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=p.symbol AND r.stage!='done')
        UNION ALL SELECT w.symbol,NULL,w.received_ms,0 FROM perp_funding_windows m CROSS JOIN perp_risk_waiting_marks w
        WHERE w.symbol=m.symbol AND w.observed_ms=(SELECT MIN(head.observed_ms) FROM perp_risk_waiting_marks head WHERE head.symbol=m.symbol)
        AND w.retry_ms<=?1 AND (?2 IS NULL OR w.received_ms<?2) AND NOT EXISTS(SELECT 1 FROM perp_conditional_dispatch p WHERE p.symbol=w.symbol)
        AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=m.symbol AND r.stage!='done')
        ) ORDER BY turn,symbol LIMIT 1").bind(now_ms()).bind(cutoff).fetch_optional(&mut *reader).await?;
    drop(reader);
    let Some((symbol, run, dispatch)) = work else {
        return Ok(false);
    };
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let (traded, updated) = if dispatch {
        let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_conditional_dispatch p WHERE p.symbol=? AND p.turn_ms<=? AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=p.symbol AND r.stage!='done'))")
            .bind(&symbol).bind(now_ms()).fetch_one(&mut *tx).await?;
        if !ready {
            return Ok(true);
        }
        match crate::perp_conditions::dispatch(&mut tx, &symbol).await {
            Ok(filled) => (filled, None),
            Err(e) => {
                tx.rollback().await?;
                sqlx::query("UPDATE perp_conditional_dispatch SET turn_ms=? WHERE symbol=?")
                    .bind(now_ms() + 350)
                    .bind(&symbol)
                    .execute(&app.writer)
                    .await?;
                return Err(e);
            }
        }
    } else if let Some(run) = run {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_risk_runs WHERE seq=? AND stage!='done' AND turn_ms<=?)")
            .bind(run).bind(now_ms()).fetch_one(&mut *tx).await?;
        if !valid {
            return Ok(true);
        }
        match step(&mut tx, run).await {
            Ok(traded) => (traded, None),
            Err(e) => {
                tx.rollback().await?;
                sqlx::query("UPDATE perp_risk_runs SET turn_ms=? WHERE seq=? AND stage!='done'")
                    .bind(now_ms() + 350)
                    .bind(run)
                    .execute(&app.writer)
                    .await?;
                return Err(e);
            }
        }
    } else {
        let entry:Option<(i64,i64,i64)>=sqlx::query_as("SELECT observed_ms,price,received_ms FROM perp_risk_waiting_marks w
            WHERE symbol=? AND NOT EXISTS(SELECT 1 FROM perp_conditional_dispatch p WHERE p.symbol=w.symbol) AND NOT EXISTS(SELECT 1 FROM perp_risk_runs r WHERE r.symbol=w.symbol AND r.stage!='done')
            ORDER BY observed_ms LIMIT 1").bind(&symbol).fetch_optional(&mut *tx).await?;
        let Some((at, price, received)) = entry else {
            return Ok(true);
        };
        if funding_barrier(&mut tx, received).await?.is_some() {
            return Ok(false);
        }
        let work: Result<bool> = async {
            crate::perp_funding::advance(&mut tx, received).await?;
            crate::position_risk::index_pending(&mut tx, None).await?;
            let traded = accept(&mut tx, &symbol, price, at, received).await?;
            sqlx::query("DELETE FROM perp_risk_waiting_marks WHERE symbol=? AND observed_ms=?")
                .bind(&symbol)
                .bind(at)
                .execute(&mut *tx)
                .await?;
            Ok(traded)
        }
        .await;
        let traded = match work {
            Ok(changed) => changed,
            Err(e) => {
                tx.rollback().await?;
                sqlx::query("UPDATE perp_risk_waiting_marks SET retry_ms=? WHERE symbol=? AND observed_ms=?")
                    .bind(now_ms()+350).bind(&symbol).bind(at).execute(&app.writer).await?;
                return Err(e);
            }
        };
        (traded, Some((price, at)))
    };
    let released = !busy(&mut tx, &symbol).await?;
    tx.commit().await?;
    if released {
        app.streams.wake("risk", &symbol);
    }
    if traded {
        app.streams.wake("perp", &symbol);
    }
    if updated.is_some() {
        publish_mark(app, &symbol);
    }
    Ok(true)
}

pub async fn worker(app: App) {
    loop {
        let wait = match tick(&app).await {
            Ok(true) => 1,
            Ok(false) => 40,
            Err(e) => {
                eprintln!("合约风控结算将重试 {}", e.1);
                80
            }
        };
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}
