use super::*;
const NEXT:&str="SELECT plan FROM pnl_watch WHERE turn_ms<=?1 AND (dirty OR cursor<(SELECT COALESCE(MAX(seq),0) FROM pnl_ticks)
 OR plan IN(SELECT id FROM pnl_targets WHERE state='armed' AND expires_ms<=?1)) ORDER BY turn_ms,plan LIMIT 1";
pub(super) async fn latest(c: &mut SqliteConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM pnl_ticks")
            .fetch_one(c)
            .await?,
    )
}
pub(super) fn samples(key: &hmac::Key, id: &str, tape: &Tape, cursor: i64) -> (i64, String) {
    (
        cursor,
        pack(key, id, "cursor", json!({"tape":tape,"cursor":cursor})).to_string(),
    )
}
pub(super) fn resume(key: &hmac::Key, id: &str, s: &str, cursor: i64) -> Result<Tape> {
    let x = unpack(
        key,
        id,
        "cursor",
        serde_json::from_str(s).map_err(|_| bad(CHANGED))?,
    )?;
    ensure(x["cursor"] == cursor, CHANGED)?;
    serde_json::from_value(x["tape"].clone()).map_err(|_| bad(CHANGED))
}
async fn postpone(c: &mut SqliteConnection, id: &str, ms: i64) -> Result<()> {
    sqlx::query("UPDATE pnl_watch SET turn_ms=? WHERE plan=?")
        .bind(now_ms() + ms)
        .bind(id)
        .execute(c)
        .await?;
    Ok(())
}
async fn prune(c: &mut SqliteConnection) -> Result<()> {
    sqlx::query("DELETE FROM pnl_ticks WHERE seq IN(SELECT seq FROM pnl_ticks WHERE seq<=COALESCE((SELECT MIN(cursor) FROM pnl_watch),9223372036854775807) ORDER BY seq LIMIT 512)").execute(c).await?;
    Ok(())
}
async fn expire(c: &mut SqliteConnection, id: &str, at: i64) -> Result<()> {
    sqlx::query("UPDATE pnl_targets SET state='expired',reason='到达有效期限',finished_ms=? WHERE id=? AND state='armed' AND expires_ms<=?").bind(at).bind(id).bind(at).execute(c).await?;
    Ok(())
}
fn crossed(
    s: &Spec,
    book: &[Lot],
    tape: &Tape,
    observed: i64,
    time: i64,
) -> Result<Option<(&'static str, Value)>> {
    if observed > time || !valid(tape, &s.source, observed) || !valid(tape, &s.source, time) {
        return Ok(None);
    }
    let (total, frame) = measure(book, tape, &s.source, observed)?;
    Ok(s.hit(total)?.map(|state| (state, frame)))
}
async fn evaluate(a: &App, c: &mut SqliteConnection, id: &str) -> Result<()> {
    let at = now_ms();
    let Some(r)=sqlx::query("SELECT p.*,w.turn_ms,w.samples,w.cursor,w.dirty,u.role,u.banned,u.frozen,u.merchant
  FROM pnl_targets p JOIN pnl_watch w ON w.plan=p.id AND w.uid=p.uid AND w.source=p.source JOIN users u ON u.id=p.uid
  WHERE p.id=? AND p.state='armed' AND w.turn_ms<=?")
 .bind(id).bind(at).fetch_optional(&mut *c).await? else{return Ok(())};
    let expiry: i64 = r.get("expires_ms");
    if at >= expiry {
        return expire(c, id, at).await;
    }
    let u = User {
        id: r.get("uid"),
        role: r.get("role"),
        banned: r.get("banned"),
        frozen: r.get("frozen"),
        merchant: r.get("merchant"),
    };
    u.active()?;
    ensure(u.role == "customer", CHANGED)?;
    if trade::clearing::command_barrier(c, &u.id, CREATE, &Value::Null)
        .await?
        .is_some()
    {
        return postpone(c, id, 80).await;
    }
    if trade::deadlines::settle_owner_batch(c, &u.id).await? {
        return postpone(c, id, 0).await;
    }
    perp_funding::advance(c, now_ms()).await?;
    // Funding can change collateral or close this exact authorization. Re-read
    // the cursor after funding, inside the same immediate transaction.
    let Some(dirty) = sqlx::query_scalar::<_, bool>("SELECT dirty FROM pnl_watch WHERE plan=?")
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(());
    };
    let raw = r.get::<&str, _>("request");
    let request: Value = serde_json::from_str(raw).map_err(|_| bad(CHANGED))?;
    let s = parse(&request["terms"]["spec"])?;
    let initial = unpack(
        &a.market_cursor_key,
        id,
        "start",
        serde_json::from_str(r.get("initial")).map_err(|_| bad(CHANGED))?,
    )?;
    ensure(
        initial["request"] == digest(raw.as_bytes())
            && initial["nonce"] == r.get::<&str, _>("nonce")
            && request["terms"]["owner"] == u.id
            && request["terms"]["id"] == id
            && s.profit == r.get::<Option<i64>, _>("profit").map(fmt)
            && s.loss == r.get::<Option<i64>, _>("loss").map(fmt)
            && s.previous == r.get::<Option<String>, _>("previous")
            && initial["created"] == r.get::<i64, _>("created_ms")
            && expiry == r.get::<i64, _>("created_ms") + s.days * 86_400_000
            && r.get::<&str, _>("source") == s.source,
        CHANGED,
    )?;
    let book = lots(c, &u.id).await?;
    let context = &request["terms"]["snapshot"];
    ensure(
        !book.is_empty() && context["positions"] == fingerprint(&book)?,
        CHANGED,
    )?;
    let mut cursor = r.get::<i64, _>("cursor");
    let mut tape = resume(&a.market_cursor_key, id, r.get("samples"), cursor)?;
    let mut hit = None;
    if dirty {
        tape = prices(c, &book, &s.source).await?;
        cursor = latest(c).await?;
        let now = now_ms();
        hit = crossed(&s, &book, &tape, now, now)?;
    } else {
        let rows = sqlx::query("SELECT t.*,CASE WHEN t.fill IS NULL THEN EXISTS(SELECT 1 FROM mark_samples m JOIN perp_reference_quotes q ON q.symbol=m.symbol AND q.observed_ms=m.observed_ms AND q.mark_price=m.price WHERE m.symbol=t.symbol AND m.observed_ms=t.observed AND m.price=t.price) ELSE EXISTS(SELECT 1 FROM fills f WHERE f.venue='perp' AND f.symbol=t.symbol AND f.seq=t.fill AND f.price=t.price AND f.created*1000+COALESCE(f.subsecond_ms,0)=t.observed) END AS verified FROM pnl_ticks t WHERE t.seq>? ORDER BY t.seq LIMIT 96")
            .bind(cursor)
            .fetch_all(&mut *c)
            .await?;
        for row in rows {
            ensure(row.get::<bool, _>("verified"), "行情采样待核对")?;
            cursor = row.get("seq");
            let Some(m) = tape.get_mut(row.get::<&str, _>("symbol")) else {
                continue;
            };
            let tick = Tick {
                price: row.get("price"),
                at: row.get("observed"),
                fill: row.get("fill"),
            };
            if tick.fill.is_some() {
                if s.source != "contract" {
                    continue;
                }
                m.last = Some(tick);
            } else {
                if m.mark.is_some_and(|old| old.at >= tick.at) {
                    continue;
                }
                m.mark = Some(tick);
            }
            hit = crossed(&s, &book, &tape, row.get("recorded"), now_ms())?;
            if hit.is_some() {
                break;
            }
        }
    }
    let now = now_ms();
    if now >= expiry {
        return expire(c, id, now).await;
    }
    if let Some((outcome, frame)) = hit {
        // A recorded price crossing survives a subsequent bounce. Both the
        // historical and the current risk marks must still be fresh.
        let current = prices(c, &book, &s.source).await?;
        if !valid(&current, &s.source, now) {
            return postpone(c, id, 250).await;
        }
        ensure(fees(c, &tape).await? == context["fees"], CHANGED)?;
        let mut limits = Vec::new();
        for g in frame["items"].as_array().ok_or_else(|| bad(CHANGED))? {
            let sym = text(g, "symbol", 12)?;
            let id_rev = text(&context["fees"][sym], "revision", 20)?;
            limits.push(Limit {
                symbol: sym.to_owned(),
                is_long: g["side"] == "long",
                price: text(g, "bound", 40)?.into(),
                fee_revision: (id_rev != "0").then(|| id_rev.to_string()),
            });
        }
        let batch = begin_batch(c, &u, &format!("pnl/{id}"), &limits, now, true).await?;
        let decision = pack(
            &a.market_cursor_key,
            id,
            "end",
            json!({"frame":frame,"lots":book,"tape":tape,"batch":batch["id"],"created":now,"state":outcome}),
        );
        let changed=sqlx::query("UPDATE pnl_targets SET state=?,finished_ms=?,batch=?,decision=?,reason=? WHERE id=? AND state='armed'")
        .bind(outcome).bind(now).bind(text(&batch,"id",36)?).bind(decision.to_string())
        .bind(if outcome=="profit"{"总浮盈达到目标，已提交市价全平"}else{"总浮亏达到限额，已提交市价全平"})
        .bind(id).execute(&mut *c).await?.rows_affected();
        ensure(changed == 1, CHANGED)?;
    } else {
        let (_, updated) = samples(&a.market_cursor_key, id, &tape, cursor);
        sqlx::query("UPDATE pnl_watch SET cursor=?,samples=?,dirty=0,turn_ms=? WHERE plan=?")
            .bind(cursor)
            .bind(updated)
            .bind(now)
            .bind(id)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}
async fn advance(a: &App) -> Result<bool> {
    let due: Option<String> = sqlx::query_scalar(NEXT)
        .bind(now_ms())
        .fetch_optional(&a.trade_reads)
        .await?;
    let Some(id) = due else {
        let garbage:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pnl_ticks WHERE seq<=COALESCE((SELECT MIN(cursor) FROM pnl_watch),9223372036854775807))").fetch_one(&a.trade_reads).await?;
        if garbage {
            let mut c = a.writer.acquire().await?;
            prune(&mut c).await?;
        }
        return Ok(garbage);
    };
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    match evaluate(a, &mut tx, &id).await {
        Ok(()) => {
            prune(&mut tx).await?;
            tx.commit().await?;
        }
        Err(e) => {
            tx.rollback().await?;
            let mut c = a.writer.acquire().await?;
            postpone(&mut c, &id, 500).await?;
            return Err(e);
        }
    }
    Ok(true)
}
pub async fn worker(a: App) {
    loop {
        let delay = match advance(&a).await {
            Ok(true) => 0,
            Ok(false) => 180,
            Err(e) => {
                eprintln!("总盈亏全平将重试 {}", e.1);
                100
            }
        };
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await
        } else {
            tokio::task::yield_now().await
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn t(at: i64) -> Tick {
        Tick {
            price: 100 * SCALE,
            at,
            fill: None,
        }
    }
    #[test]
    fn both_prices_must_be_fresh_at_observation_and_at_processing() {
        let mut market = Market {
            mark: Some(t(5000)),
            last: Some(Tick {
                fill: Some(1),
                ..t(1000)
            }),
        };
        assert!(selected(&market, "contract", 91000).is_some());
        assert!(selected(&market, "contract", 91001).is_none());
        assert!(selected(&market, "mark", 91001).is_some());
        assert!(selected(&market, "mark", 4999).is_none());
        market.mark = None;
        assert!(selected(&market, "contract", 2000).is_none());
    }
    #[test]
    fn exact_threshold_and_per_lot_settlement_cap() -> Result<()> {
        let mut s = parse(&json!({"days":1,"profit":"0.00000001","loss":"1","source":"mark"}))?;
        assert_eq!(s.hit(0)?, None);
        assert_eq!(s.hit(1)?, Some("profit"));
        assert_eq!(s.hit(-(SCALE as i128))?, Some("loss"));
        let book = vec![Lot {
            id: id(),
            symbol: "SOL".into(),
            long: true,
            quantity: SCALE,
            entry: 80 * SCALE,
            buy: SCALE,
            sell: 2 * SCALE,
        }];
        let tape = Tape::from([(
            "SOL".to_owned(),
            Market {
                mark: Some(t(1000)),
                last: None,
            },
        )]);
        assert_eq!(
            measure(&book, &tape, "mark", 1001)?.0,
            2 * i128::from(SCALE)
        );
        s.profit = Some("3".into());
        assert!(crossed(&s, &book, &tape, 1500, 1500)?.is_none());
        s.profit = Some("2".into());
        assert!(crossed(&s, &book, &tape, 1500, 91001)?.is_none());
        assert!(crossed(&s, &book, &tape, 1500, 1500)?.is_some());
        Ok(())
    }
    #[tokio::test]
    async fn deadline_runs_even_without_ticks_and_is_terminal() -> Result<()> {
        let mut db = SqliteConnection::connect("sqlite::memory:").await?;
        sqlx::raw_sql(
            "CREATE TABLE pnl_watch(plan TEXT,turn_ms INT,cursor INT,dirty INT);
    CREATE TABLE pnl_ticks(seq INT);
    CREATE TABLE pnl_targets(id TEXT,expires_ms INT,state TEXT,finished_ms INT,reason TEXT);
    INSERT INTO pnl_watch VALUES('a',0,0,0);
    INSERT INTO pnl_targets VALUES('a',12345,'armed',NULL,'');",
        )
        .execute(&mut db)
        .await?;
        for (at, ready) in [(12344, false), (12345, true), (12346, false)] {
            let due: Option<String> = sqlx::query_scalar(NEXT)
                .bind(at)
                .fetch_optional(&mut db)
                .await?;
            assert_eq!(due.is_some(), ready);
            expire(&mut db, "a", at).await?;
        }
        let end: (String, i64) = sqlx::query_as("SELECT state,finished_ms FROM pnl_targets")
            .fetch_one(&mut db)
            .await?;
        assert_eq!(end, ("expired".into(), 12345));
        Ok(())
    }
}
