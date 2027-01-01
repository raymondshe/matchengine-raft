use super::*;

pub(super) async fn apply(
    c: &mut SqliteConnection,
    p: &mut Product,
    pos: &mut Position,
    a: Action<'_>,
) -> Result<String> {
    ensure(
        a.time >= p.updated
            && pos.due == pos.next(p)
            && balance(c, a.uid, "earn", &p.asset).await? == (pos.principal, 0),
        "活期持仓与钱包或结算时点不一致",
    )?;
    let (reward, carry) = pos.accrued(p, a.time)?;
    let roll = reinvest::decide(c, p, pos, &a, reward).await?;
    let a = if let Some(plan) = &roll {
        Action {
            op: if a.op == "reinvest" { "collect" } else { a.op },
            amount: plan.amount,
            ..a
        }
    } else {
        a
    };
    let delta = match a.op {
        "subscribe" => {
            ensure(p.enabled, "本期已暂停申购，仍可赎回")?;
            ensure(
                a.amount <= p.cap - p.principal && a.amount <= p.personal - pos.principal,
                "超过本期剩余额度或个人上限",
            )?;
            a.amount
        }
        "redeem" | "mature" => {
            ensure(
                a.amount > 0 && a.amount <= pos.principal,
                "赎回数量超过本期持仓",
            )?;
            -a.amount
        }
        "collect" | "reward" => {
            ensure(reward > 0, "暂无可领取奖励，请稍后再试")?;
            roll.as_ref().map_or(0, |plan| plan.amount)
        }
        _ => return Err(bad("不支持的活期操作")),
    };
    ensure(
        reward <= p.budget - p.paid && pos.paid <= p.paid && p.principal >= pos.principal,
        "奖励或本金记录不一致",
    )?;
    p.principal += delta;
    p.paid += reward;
    p.updated = a.time;
    pos.principal += delta;
    pos.carry = carry;
    pos.paid += reward;
    pos.updated = a.time.min(p.ends);
    pos.due = pos.next(p);
    let reference = a.record(c, p, pos, reward).await?;
    if let Some(plan) = roll {
        sqlx::query("INSERT INTO earn_roll_postings(event,rule,reason) VALUES((SELECT seq FROM earn_events WHERE id=?),?,?)")
            .bind(&reference).bind(plan.rule).bind(plan.reason).execute(&mut *c).await?;
    }
    pos.save(c, p, a.uid).await?;
    p.save(c).await?;
    Ok(reference)
}

// A wakeup is only a hint. Check the due time again after obtaining the
// database write lock, including when two hosts picked up the same item.
async fn settle(c: &mut SqliteConnection, key: &str, uid: Option<&str>, t: i64) -> Result<()> {
    let mut p = Product::read(c, key).await?;
    ensure(t >= p.updated, "结算时钟异常")?;
    if let Some(uid) = uid {
        let mut pos = Position::read(c, key, uid).await?;
        if pos.due.is_some_and(|d| d <= t) {
            let (op, amount) = if t >= p.ends {
                ("mature", pos.principal)
            } else {
                ("reward", 0)
            };
            apply(
                c,
                &mut p,
                &mut pos,
                Action {
                    op,
                    amount,
                    uid,
                    nonce: None,
                    account: "spot",
                    time: t,
                },
            )
            .await?;
        }
    } else if t >= p.ends && p.principal == 0 {
        ensure(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM earn_positions WHERE product=? AND principal>0)",
            )
            .bind(key)
            .fetch_one(&mut *c)
            .await?,
            "尚有待返还的活期本金",
        )?;
        let a = Action {
            op: "close",
            uid: &p.admin,
            account: "funding",
            amount: p.budget - p.paid,
            nonce: None,
            time: t,
        };
        a.record(c, &p, &Position::default(), 0).await?;
        p.enabled = false;
        p.closed = Some(t);
        p.updated = t;
        p.save(c).await?;
    }
    Ok(())
}
type Cursor = (i64, String, String);
// Walk the due index even if an entire batch cannot settle. A bad account
// must not starve unrelated products, and the next pass retries failures.
async fn batch(c: &mut SqliteConnection, t: i64, cursor: &mut Cursor) -> Result<Vec<Cursor>> {
    let rows = sqlx::query_as::<_, Cursor>(
        "SELECT due,product,uid FROM earn_positions WHERE due<=? AND (due,product,uid)>(?,?,?)
        ORDER BY due,product,uid LIMIT 32",
    )
    .bind(t)
    .bind(cursor.0)
    .bind(&cursor.1)
    .bind(&cursor.2)
    .fetch_all(c)
    .await?;
    *cursor = if rows.len() == 32 {
        rows[31].clone()
    } else {
        Cursor::default()
    };
    Ok(rows)
}
async fn tick(a: &App, cursor: &mut Cursor) -> Result<bool> {
    let t = now();
    let due = batch(&mut *a.db.acquire().await?, t, cursor).await?;
    let full = due.len() == 32;
    let closing = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id,NULL FROM earn_products WHERE closed IS NULL AND ends<=? AND principal=0",
    )
    .bind(t)
    .fetch_all(&a.db)
    .await?;
    let mut failed = false;
    for (key, uid) in due
        .into_iter()
        .map(|(_, p, uid)| (p, Some(uid)))
        .chain(closing)
    {
        let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM earn_products WHERE id=? AND closed IS NULL)",
        )
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?
        {
            tx.rollback().await?;
            continue;
        }
        if let Err(e) = settle(&mut tx, &key, uid.as_deref(), now()).await {
            tx.rollback().await?;
            eprintln!("earn settlement {key}: {}", e.1);
            failed = true;
        } else {
            tx.commit().await?
        }
    }
    Ok(full && !failed)
}
pub async fn worker(a: App) {
    let mut cursor = Cursor::default();
    loop {
        let full = tick(&a, &mut cursor).await.unwrap_or_else(|e| {
            eprintln!("earn worker: {}", e.1);
            false
        });
        tokio::time::sleep(std::time::Duration::from_millis(if full {
            120
        } else {
            1500
        }))
        .await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn due_queue_passes_a_full_failed_batch_then_retries() {
        use sqlx::Connection;
        let mut c = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE earn_positions(due INTEGER,product TEXT,uid TEXT);
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<33)
            INSERT INTO earn_positions SELECT 100,'p',printf('user-%02d',i) FROM n;
            INSERT INTO earn_positions VALUES(101,'p','later'),(NULL,'p','empty');",
        )
        .execute(&mut c)
        .await
        .unwrap();
        let mut cursor = Cursor::default();
        assert_eq!(batch(&mut c, 100, &mut cursor).await.unwrap().len(), 32);
        assert_eq!(
            batch(&mut c, 100, &mut cursor).await.unwrap(),
            vec![(100, "p".into(), "user-33".into())]
        );
        assert_eq!(
            batch(&mut c, 100, &mut cursor).await.unwrap()[0].2,
            "user-01"
        );
    }
    #[tokio::test]
    async fn scheduled_reward_uses_only_the_budget_and_catches_up_exactly_once() {
        use sqlx::Connection;
        let mut c = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../../schema.sql"))
            .execute(&mut c)
            .await
            .unwrap();
        install(&mut c).await.unwrap();
        sqlx::raw_sql("INSERT INTO users(id,login,nick,hash,created,role) VALUES('a','staff','staff','x',0,'admin'),('u','customer','customer','y',0,'customer');
          INSERT INTO wallets(uid,wallet,asset,free) VALUES('a','funding','USDT',1000000000),('u','spot','USDT',50000000000);")
          .execute(&mut c).await.unwrap();
        let a = User {
            id: "a".into(),
            role: "admin".into(),
            frozen: false,
            banned: false,
            merchant: "none".into(),
        };
        // 1,000 USDT at 8.76% over ten hours costs at most 0.1 USDT.
        let v = json!({"cap":"1000","personal":"500","minutes":600,"bps":876,"asset":"USDT","budget":"0.1"});
        let start = now() - 50000;
        publish(&mut c, &a, &v, "publish-test", start)
            .await
            .unwrap();
        let key: String = sqlx::query_scalar("SELECT id FROM earn_products")
            .fetch_one(&mut c)
            .await
            .unwrap();
        let mut p = Product::read(&mut c, &key).await.unwrap();
        let mut x = Position::default();
        let intent = Action {
            op: "subscribe",
            uid: "u",
            account: "spot",
            amount: 500 * SCALE,
            nonce: Some("subscribe-test"),
            time: start,
        };
        apply(&mut c, &mut p, &mut x, intent).await.unwrap();
        for hours in [1, 1, 4, 4, 10, 10] {
            settle(&mut c, &key, Some("u"), start + hours * 3600)
                .await
                .unwrap();
            let (earn, spot) = if hours == 10 {
                (0, 500 * SCALE)
            } else {
                (500 * SCALE, 0)
            };
            assert_eq!(
                balance(&mut c, "u", "earn", "USDT").await.unwrap(),
                (earn, 0)
            );
            assert_eq!(
                balance(&mut c, "u", "spot", "USDT").await.unwrap(),
                (spot + hours * 500000, 0)
            );
            assert_eq!(
                balance(&mut c, "a", "earn_budget", "USDT").await.unwrap(),
                (10000000 - hours * 500000, 0)
            );
        }
        settle(&mut c, &key, None, p.ends + 60).await.unwrap();
        assert_eq!(
            balance(&mut c, "a", "funding", "USDT").await.unwrap(),
            (995000000, 0)
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM earn_events WHERE op='reward'")
                .fetch_one(&mut c)
                .await
                .unwrap(),
            2
        );
    }
    fn offer() -> Product {
        Product {
            id: "p".into(),
            asset: "ETH".into(),
            admin: "a".into(),
            cap: 5000 * SCALE,
            personal: 1000 * SCALE,
            bps: 321,
            start: 1000000,
            ends: 1000000 + YEAR,
            budget: 0,
            enabled: true,
            revision: 1,
            principal: 0,
            paid: 0,
            updated: 1000000,
            closed: None,
        }
    }
    #[test]
    fn quota_rounds_up_and_extremes_do_not_overflow() {
        let mut p = offer();
        assert_eq!(p.required().unwrap(), 160 * SCALE + SCALE / 2);
        p.cap = MAX_FIXED;
        p.bps = 2000;
        assert_eq!(p.required().unwrap(), MAX_FIXED / 5);
        p.cap = 1;
        p.personal = 1;
        p.bps = 1;
        assert_eq!(p.required().unwrap(), 1);
        let pos = Position {
            principal: 1,
            updated: p.start,
            ..Default::default()
        };
        assert_eq!(pos.next(&p), Some(p.ends));
        assert_eq!(pos.accrued(&p, p.ends + 500).unwrap().0, 0);
    }
    #[test]
    fn splitting_payouts_never_rounds_up_or_discards_fraction() {
        let p = offer();
        let mut pos = Position {
            principal: 17 * SCALE + 16,
            updated: p.start,
            ..Default::default()
        };
        let full = pos.accrued(&p, p.ends).unwrap();
        for t in [
            p.start + 1,
            p.start + 59,
            p.start + 3666,
            p.start + 2678400,
            p.ends + 864000,
        ] {
            let (n, rest) = pos.accrued(&p, t).unwrap();
            pos.paid += n;
            pos.carry = rest;
            pos.updated = t.min(p.ends);
        }
        assert_eq!((pos.paid, pos.carry), full);
        assert!(pos.accrued(&p, p.start).is_err());
    }
    #[test]
    fn three_balances_accrue_for_their_actual_time_and_stop_at_maturity() {
        let mut p = offer();
        p.bps = 1000;
        let mut pos = Position {
            principal: 500 * SCALE,
            updated: p.start,
            ..Default::default()
        };
        assert_eq!(pos.next(&p), Some(p.start + 3600));
        let (first, carry) = pos.accrued(&p, p.start + YEAR / 2).unwrap();
        pos.principal = 0;
        pos.carry = carry;
        pos.updated = p.start + YEAR / 2;
        assert_eq!(pos.accrued(&p, p.start + 3 * YEAR / 4).unwrap().0, 0);
        pos.principal = 200 * SCALE;
        pos.updated = p.start + 3 * YEAR / 4;
        let (final_paid, _) = pos.accrued(&p, p.ends + YEAR).unwrap();
        assert_eq!((first, final_paid), (25 * SCALE, 5 * SCALE));
    }
}
