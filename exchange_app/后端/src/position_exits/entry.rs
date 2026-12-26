use super::{PriceEvent, protected_market_price};
use crate::{auth, core::*, trade};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteRow};

pub mod reports;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('perp_entry_exits','perp_entry_attempts','perp_entry_lots','perp_entry_rechecks')")
        .fetch_one(&mut *c).await?;
    if tables != 4 {
        let evidence: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='entry_exit_activate') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.entryExit')='object')")
            .fetch_one(&mut *c).await?;
        ensure(tables == 0 && !evidence, "开仓保护记录不完整，请核对备份")?;
    }
    sqlx::raw_sql(include_str!("../../perp_entry_exits.sql"))
        .execute(c)
        .await?;
    Ok(())
}

pub async fn attach(
    c: &mut SqliteConnection,
    order: &str,
    body: &Value,
    reference: i64,
    quantity: i64,
    rates: trade::commissions::Rates,
) -> Result<()> {
    let terms = &body["entryExit"];
    let object = terms.as_object().ok_or_else(|| bad("请核对开仓止盈止损"))?;
    ensure(
        object.keys().all(|x| {
            matches!(
                x.as_str(),
                "workingType" | "takeProfit" | "stopLoss" | "priceProtect" | "ruleRevision"
            )
        }),
        "开仓保护参数无效",
    )?;
    let protection = super::spread::requested(c, base(body)?, terms).await?;
    let working = choice(terms, "workingType", &["mark", "contract"])?;
    let price = |key: &str| -> Result<Option<i64>> {
        if terms.get(key).is_none() {
            return Ok(None);
        }
        let px = number(terms, key)?;
        ensure(px % super::TICK == 0, "触发价最小变动为 0.01 USDT")?;
        Ok(Some(px))
    };
    let (take, stop) = (price("takeProfit")?, price("stopLoss")?);
    let long = body["side"] == "buy";
    ensure(take.is_some() || stop.is_some(), "请填写止盈或止损触发价")?;
    ensure(
        take.is_none_or(|t| if long { t > reference } else { t < reference })
            && stop.is_none_or(|t| if long { t < reference } else { t > reference }),
        "止盈止损方向与开仓参考价不符",
    )?;
    let inserted=sqlx::query("INSERT INTO perp_entry_exits(order_id,uid,symbol,is_long,quantity,working,reference,take_price,stop_price,take_live,stop_live,fee_revision,stp,created_ms)
        SELECT id,uid,symbol,?,?,?,?,?,?,?,?,?,?,? FROM orders WHERE id=?")
        .bind(long).bind(quantity).bind(working).bind(reference).bind(take).bind(stop)
        .bind(take.is_some()).bind(stop.is_some()).bind(rates.revision)
        .bind(trade::prevention::Mode::read("perp",body)?.name()).bind(now_ms()).bind(order).execute(&mut *c).await?;
    if let Some(rule) = protection {
        super::spread::enroll(c, order, None, Some(inserted.last_insert_rowid()), rule).await?;
    }
    Ok(())
}

// A bilateral close may recreate the passive side in a successor lot within the same match.
pub async fn prune(c: &mut SqliteConnection) -> Result<()> {
    sqlx::query("UPDATE perp_entry_exits SET state='expired',reason='同方向持仓已全部平仓',take_live=0,stop_live=0 WHERE seq IN (
        SELECT p.seq FROM perp_entry_rechecks r CROSS JOIN perp_entry_exits p
        WHERE p.state='armed' AND p.uid=r.uid AND p.symbol=r.symbol AND p.is_long=r.is_long
        AND NOT EXISTS(SELECT 1 FROM perp_entry_attempts a WHERE a.parent=p.seq AND a.state='executing')
        AND NOT EXISTS(SELECT 1 FROM contracts WHERE state='open' AND symbol=r.symbol AND buyer=r.uid AND r.is_long=1)
        AND NOT EXISTS(SELECT 1 FROM contracts WHERE state='open' AND symbol=r.symbol AND seller=r.uid AND r.is_long=0))")
        .execute(&mut *c).await?;
    sqlx::query("DELETE FROM perp_entry_rechecks")
        .execute(c)
        .await?;
    Ok(())
}

pub async fn on_fill(c: &mut SqliteConnection, symbol: &str, event: PriceEvent) -> Result<()> {
    let (active,dirty):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM perp_entry_exits WHERE symbol=? AND state='armed'),EXISTS(SELECT 1 FROM perp_entry_rechecks)")
        .bind(symbol).fetch_one(&mut *c).await?;
    if dirty {
        prune(c).await?;
    }
    if !active {
        return Ok(());
    }
    let spread_event = super::spread::event_id(c, symbol, event).await?;
    observe(c, symbol, "contract", event, None, -1, spread_event).await?;
    let new_mark:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM perp_entry_exits WHERE first_fill=? AND working='mark' AND state='armed')")
        .bind(event.seq).fetch_one(&mut *c).await?;
    if new_mark
        && let Some((price, at)) = trade::stored_mark(c, symbol).await?
        && trade::fresh_mark(at)
    {
        observe(
            c,
            symbol,
            "mark",
            PriceEvent {
                price,
                at,
                seq: None,
            },
            event.seq,
            -1,
            None,
        )
        .await?;
    }
    Ok(())
}

// Capture only lots already held and available on this exact sample. Later entries cannot expand it.
pub async fn observe(
    c: &mut SqliteConnection,
    symbol: &str,
    source: &str,
    event: PriceEvent,
    activated: Option<i64>,
    limit: i64,
    spread_event: Option<i64>,
) -> Result<()> {
    let candidates=sqlx::query("SELECT seq,uid,is_long,quantity,leg,?7 px,?8 at_ms,?9 observed_seq FROM (
        SELECT seq,uid,is_long,quantity,first_fill,'takeProfit' leg FROM perp_entry_exits WHERE symbol=?1 AND working=?2 AND state='armed' AND take_live=1 AND is_long=1 AND take_price<=?3
        UNION ALL SELECT seq,uid,is_long,quantity,first_fill,'takeProfit' FROM perp_entry_exits WHERE symbol=?1 AND working=?2 AND state='armed' AND take_live=1 AND is_long=0 AND take_price>=?3
        UNION ALL SELECT seq,uid,is_long,quantity,first_fill,'stopLoss' FROM perp_entry_exits WHERE symbol=?1 AND working=?2 AND state='armed' AND stop_live=1 AND is_long=1 AND stop_price>=?3
        UNION ALL SELECT seq,uid,is_long,quantity,first_fill,'stopLoss' FROM perp_entry_exits WHERE symbol=?1 AND working=?2 AND state='armed' AND stop_live=1 AND is_long=0 AND stop_price<=?3) plain
        WHERE (?4 IS NULL OR first_fill=?4) AND NOT EXISTS(SELECT 1 FROM exit_spread_terms WHERE entry=plain.seq)
        UNION ALL SELECT e.seq,e.uid,e.is_long,e.quantity,m.leg,m.price,m.at_ms,m.observed_seq FROM exit_spread_matches m JOIN perp_entry_exits e ON e.order_id=m.terms
        WHERE m.sample=?6 AND e.state='armed' AND CASE m.leg WHEN 'takeProfit' THEN e.take_live ELSE e.stop_live END ORDER BY 1 LIMIT ?5")
        .bind(symbol).bind(source).bind(event.price).bind(activated).bind(limit).bind(spread_event).bind(event.price).bind(event.at).bind(event.seq).fetch_all(&mut *c).await?;
    for p in candidates {
        let parent: i64 = p.get("seq");
        let leg: &str = p.get("leg");
        let attempt=sqlx::query("INSERT INTO perp_entry_attempts(parent,leg,price,observed_ms,fill_seq,state) VALUES(?,?,?,?,?,'queued')")
            .bind(parent).bind(leg).bind(p.get::<i64,_>("px")).bind(p.get::<i64,_>("at_ms")).bind(p.get::<Option<i64>,_>("observed_seq")).execute(&mut *c).await?.last_insert_rowid();
        sqlx::query("UPDATE perp_entry_exits SET take_live=CASE WHEN ?1='takeProfit' THEN 0 ELSE take_live END,stop_live=CASE WHEN ?1='stopLoss' THEN 0 ELSE stop_live END WHERE seq=?2")
            .bind(leg).bind(parent).execute(&mut *c).await?;
        let holder = if p.get::<bool, _>("is_long") {
            "buyer"
        } else {
            "seller"
        };
        let sql=format!("SELECT c.rowid AS n,c.id,c.quantity-COALESCE((SELECT SUM(o.remaining) FROM orders o WHERE o.contract_id=c.id AND o.uid=?1 AND o.intent='close' AND o.state='open'),0)
            -COALESCE((SELECT SUM(reserved) FROM (SELECT MAX(l.quantity) reserved FROM perp_entry_lots l JOIN perp_entry_attempts a ON a.seq=l.attempt
              JOIN perp_entry_exits e ON e.seq=a.parent WHERE l.contract=c.id AND l.child IS NULL AND l.quantity>0 AND l.reason=''
              AND a.state IN ('queued','executing') AND e.uid=?1 AND e.seq<>?4 GROUP BY a.parent)),0) AS available
            FROM contracts c WHERE c.{holder}=?1 AND c.symbol=?2 AND c.state='open' AND c.rowid>?3 ORDER BY c.rowid LIMIT 64");
        let mut left: i64 = p.get("quantity");
        let mut cursor = 0;
        while left > 0 {
            let page = sqlx::query(&sql)
                .bind(p.get::<&str, _>("uid"))
                .bind(symbol)
                .bind(cursor)
                .bind(parent)
                .fetch_all(&mut *c)
                .await?;
            let last = page.len() < 64;
            let mut sizes = Vec::with_capacity(page.len());
            for lot in &page {
                cursor = lot.get("n");
                let q = left.min(lot.get("available"));
                if q > 0 {
                    sizes.push((lot.get::<&str, _>("id"), q));
                    left -= q;
                    if left == 0 {
                        break;
                    }
                }
            }
            if !sizes.is_empty() {
                let mut insert = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                    "INSERT INTO perp_entry_lots(attempt,contract,quantity) ",
                );
                insert.push_values(sizes, |mut row, (id, size)| {
                    row.push_bind(attempt).push_bind(id).push_bind(size);
                });
                insert.build().execute(&mut *c).await?;
            }
            if last {
                break;
            }
        }
    }
    Ok(())
}

pub async fn carry(
    c: &mut SqliteConnection,
    from: &str,
    to: &str,
    long: bool,
    transferred: i64,
) -> Result<()> {
    // Allocate the authorized size to the surviving original lot first.
    let parts:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT l.seq,l.attempt,MIN(?3,l.quantity-CASE c.state WHEN 'open' THEN c.quantity ELSE 0 END) AS moved
        FROM perp_entry_lots l JOIN contracts c ON c.id=l.contract JOIN perp_entry_attempts a ON a.seq=l.attempt JOIN perp_entry_exits p ON p.seq=a.parent
        WHERE l.contract=? AND l.child IS NULL AND l.quantity>0 AND l.reason='' AND a.state IN ('queued','executing') AND p.is_long=? AND moved>0")
        .bind(from).bind(long).bind(transferred).fetch_all(&mut *c).await?;
    for (seq, attempt, moved) in parts {
        sqlx::query("UPDATE perp_entry_lots SET quantity=quantity-? WHERE seq=?")
            .bind(moved)
            .bind(seq)
            .execute(&mut *c)
            .await?;
        sqlx::query("INSERT INTO perp_entry_lots(attempt,contract,quantity) VALUES(?,?,?)")
            .bind(attempt)
            .bind(to)
            .bind(moved)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}

pub async fn drain(
    c: &mut SqliteConnection,
    symbol: &str,
    limit: i64,
) -> Result<(Vec<PriceEvent>, usize)> {
    let mut events = Vec::new();
    let mut visited = 0;
    while limit < 0 || visited < limit as usize {
        let Some(row)=sqlx::query("SELECT a.seq AS attempt,p.* FROM perp_entry_attempts a CROSS JOIN perp_entry_exits p ON p.seq=a.parent WHERE a.state='queued' AND p.state='armed' AND p.symbol=? ORDER BY a.seq LIMIT 1")
            .bind(symbol).fetch_optional(&mut *c).await? else {break};
        let attempt: i64 = row.get("attempt");
        sqlx::query("UPDATE perp_entry_attempts SET state='executing' WHERE seq=?")
            .bind(attempt)
            .execute(&mut *c)
            .await?;
        let mut trial = c.begin().await?;
        let (filled, prints, reason) = match execute(&mut trial, &row).await {
            Ok(result) => {
                trial.commit().await?;
                result
            }
            Err(e) if e.0.is_client_error() || e.0 == StatusCode::SERVICE_UNAVAILABLE => {
                trial.rollback().await?;
                (0, Vec::new(), e.1)
            }
            Err(e) => {
                trial.rollback().await?;
                return Err(e);
            }
        };
        let state = if filled == 0 {
            "expired"
        } else if filled == row.get::<i64, _>("quantity") {
            "filled"
        } else {
            "partial"
        };
        sqlx::query("UPDATE perp_entry_attempts SET state=?,filled=?,reason=? WHERE seq=?")
            .bind(state)
            .bind(filled)
            .bind(&reason)
            .bind(attempt)
            .execute(&mut *c)
            .await?;
        if filled > 0 {
            sqlx::query(
                "UPDATE perp_entry_exits SET state='triggered',take_live=0,stop_live=0 WHERE seq=?",
            )
            .bind(row.get::<i64, _>("seq"))
            .execute(&mut *c)
            .await?;
        } else {
            sqlx::query("UPDATE perp_entry_exits SET state='expired',reason=? WHERE seq=? AND take_live=0 AND stop_live=0 AND NOT EXISTS(SELECT 1 FROM perp_entry_attempts WHERE parent=? AND state='queued')")
                .bind(&reason).bind(row.get::<i64,_>("seq")).bind(row.get::<i64,_>("seq")).execute(&mut *c).await?;
        }
        events.extend(prints);
        visited += 1;
    }
    Ok((events, visited))
}

async fn execute(
    c: &mut SqliteConnection,
    p: &SqliteRow,
) -> Result<(i64, Vec<PriceEvent>, String)> {
    let uid: &str = p.get("uid");
    let symbol: &str = p.get("symbol");
    let long: bool = p.get("is_long");
    let attempt: i64 = p.get("attempt");
    let u = auth::user_from_row(
        &sqlx::query("SELECT id,role,frozen,banned,merchant FROM users WHERE id=?")
            .bind(uid)
            .fetch_one(&mut *c)
            .await?,
    );
    u.active()?;
    let mark = trade::fresh_stored_mark(c, symbol).await?.0;
    let bound = protected_market_price(mark, long)?;
    sqlx::query("UPDATE perp_entry_attempts SET bound=? WHERE seq=?")
        .bind(bound)
        .bind(attempt)
        .execute(&mut *c)
        .await?;
    let (low, high) = trade::order_price_band(mark);
    let (targets,liquidity):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM perp_entry_lots WHERE attempt=? AND quantity>0),
        EXISTS(SELECT 1 FROM orders WHERE venue='perp' AND symbol=? AND side=? AND state='open' AND price BETWEEN ? AND ?)")
        .bind(attempt).bind(symbol).bind(if long{"buy"}else{"sell"}).bind(if long{bound}else{low}).bind(if long{high}else{bound}).fetch_one(&mut *c).await?;
    if !targets {
        return Ok((0, Vec::new(), "触发时无同方向可平数量".into()));
    }
    if !liquidity {
        let reason = "保护价内没有可成交的对手单";
        sqlx::query("UPDATE perp_entry_lots SET reason=? WHERE attempt=? AND quantity>0")
            .bind(reason)
            .bind(attempt)
            .execute(c)
            .await?;
        return Ok((0, Vec::new(), reason.into()));
    }
    let fees = trade::commissions::revision(c, symbol, p.get("fee_revision")).await?;
    let mut events = Vec::new();
    let mut filled = 0;
    let mut cursor = 0;
    let mut reason = String::from("触发时无同方向可平数量");
    while let Some(lot)=sqlx::query("SELECT l.seq,l.contract,l.quantity,c.state,c.quantity size FROM perp_entry_lots l JOIN contracts c ON c.id=l.contract WHERE l.attempt=? AND l.seq>? AND l.quantity>0 ORDER BY l.seq LIMIT 1")
        .bind(attempt).bind(cursor).fetch_optional(&mut *c).await? {
        cursor=lot.get("seq"); let cid:&str=lot.get("contract");
        let q=if lot.get::<&str,_>("state")=="open" {trade::closeable(c,cid,uid,lot.get("size")).await?.min(lot.get("quantity"))} else {0};
        if q==0 {
            sqlx::query("UPDATE perp_entry_lots SET reason='该仓位已无可平余量' WHERE seq=?").bind(cursor).execute(&mut *c).await?;
            continue;
        }
        let order=json!({"venue":"perp","symbol":symbol,"intent":"close","contract":cid,"side":if long{"sell"}else{"buy"},
            "quantity":fmt(q),"type":"market","price":fmt(bound),"selfTradePreventionMode":p.get::<&str,_>("stp")});
        let mut child=c.begin().await?;
        match trade::match_with_fees(&mut child,&u,&order,trade::Placement::New,Some(fees)).await {
            Ok((out,prints))=>{
                sqlx::query("UPDATE perp_entry_lots SET child=? WHERE seq=?").bind(text(&out,"id",64)?).bind(cursor).execute(&mut *child).await?;
                let executed=nonnegative_fixed(text(&out,"filled",32)?)?;
                child.commit().await?;filled+=executed;events.extend(prints);
                if executed<q {reason="保护市价余量已结束".into();}
            }
            Err(e) if e.0.is_client_error() || e.0==StatusCode::SERVICE_UNAVAILABLE=>{
                child.rollback().await?;reason=e.1;
                sqlx::query("UPDATE perp_entry_lots SET reason=? WHERE seq=?").bind(&reason).bind(cursor).execute(&mut *c).await?;
            }
            Err(e)=>{child.rollback().await?;return Err(e);}
        }
    }
    if filled == p.get::<i64, _>("quantity") {
        reason.clear();
    } else if filled > 0 {
        reason = "仅平掉触发时可成交的同方向持仓".into();
    }
    Ok((filled, events, reason))
}
