use super::*;
pub(super) struct Event<'a> {
    pub id: &'a str,
    pub action: &'a str,
    pub owner: &'a str,
    pub at: i64,
    pub delta: i64,
    pub left: i64,
    pub weight: i128,
    pub paid: i64,
}
impl Event<'_> {
    async fn write(
        &self,
        c: &mut SqliteConnection,
        p: &Pool,
        command: Option<(&str, &Value)>,
    ) -> Result<Value> {
        let what = reason(self.action);
        let lock = change_recorded(
            c,
            self.owner,
            "funding",
            "XLAN",
            (-self.delta, self.delta),
            self.id,
            if self.action == "settle" {
                "奖励池到期解锁"
            } else {
                what
            },
        )
        .await?;
        let (from, to) = match self.action {
            "publish" => ("funding", VAULT),
            "settle" => (VAULT, "spot"),
            _ => (VAULT, "funding"),
        };
        let debit = change_recorded(
            c,
            &p.sponsor,
            from,
            &p.asset,
            (-self.paid, 0),
            self.id,
            what,
        )
        .await?;
        let credit =
            change_recorded(c, self.owner, to, &p.asset, (self.paid, 0), self.id, what).await?;
        let seq=sqlx::query("INSERT INTO launch_events(id,pool,uid,action,at_ms,after_fill,delta,remaining,weight,paid,lock_move,debit,credit,nonce,intent)
            VALUES(?,?,?,?,?,(SELECT COALESCE(MAX(seq),0) FROM fills),?,?,?,?,?,?,?,?,?)")
            .bind(self.id).bind(&p.id).bind(self.owner).bind(self.action).bind(self.at).bind(self.delta).bind(self.left)
            .bind(self.weight.to_string()).bind(self.paid).bind(lock).bind(debit).bind(credit)
            .bind(command.map(|x|x.0)).bind(command.map(|x|x.1.to_string())).execute(&mut *c).await?.last_insert_rowid();
        crate::core::audit(c, self.owner, &kind(self.action), self.id, &p.id).await?;
        Ok(self.receipt(&p.id, &p.asset, seq, lock, debit, credit))
    }
    pub fn receipt(
        &self,
        pool: &str,
        asset: &str,
        seq: i64,
        lock: Option<i64>,
        debit: Option<i64>,
        credit: Option<i64>,
    ) -> Value {
        json!({"id":self.id,"seq":seq.to_string(),"pool":pool,"owner":self.owner,"action":self.action,"asset":asset,"atMs":self.at,
         "delta":fmt(self.delta),"position":fmt(self.left),"weight":self.weight.to_string(),"paid":fmt(self.paid),
         "lockMove":lock.map(|n|n.to_string()),"debit":debit.map(|n|n.to_string()),"credit":credit.map(|n|n.to_string())})
    }
}
pub(super) async fn apply(
    c: &mut SqliteConnection,
    t: &Terms,
    at: i64,
    nonce: &str,
    v: &Value,
) -> Result<Value> {
    let action = t.action.as_str();
    if action == "publish" {
        sqlx::query("INSERT INTO launch_pools(id,sponsor,asset,budget,cap,start_ms,end_ms,through_ms,policy) VALUES (?,?,?,?,?,?,?,?,?)")
          .bind(&t.id).bind(&t.owner).bind(&t.asset).bind(fixed(&t.budget)?).bind(fixed(&t.cap)?).bind(at)
          .bind(at+t.minutes*60000).bind(at).bind(&t.id).execute(&mut *c).await?;
    }
    let p = Pool::load(c, &t.pool).await?;
    let mut event = Event {
        id: &t.id,
        action,
        owner: &t.owner,
        at,
        delta: 0,
        left: 0,
        weight: 0,
        paid: 0,
    };
    match action {
        "publish" => event.paid = p.budget,
        "pause" | "resume" => {
            let weight = p.value(at)?;
            sqlx::query(
                "UPDATE launch_pools SET paused=?,policy=?,weight=?,through_ms=? WHERE id=?",
            )
            .bind(action == "pause")
            .bind(&t.id)
            .bind(weight.to_string())
            .bind(at)
            .bind(&p.id)
            .execute(&mut *c)
            .await?;
        }
        "stake" | "redeem" => {
            let m = Member::load(c, &p.id, &t.owner).await?;
            event.delta = if action == "stake" {
                fixed(&t.amount)?
            } else {
                -fixed(&t.amount)?
            };
            event.left = m.amount + event.delta;
            event.weight = m.value(at)?;
            let total = p.value(at)?;
            ensure(
                event.left >= 0
                    && event.left <= p.cap
                    && fmt(event.left) == t.remaining
                    && event.weight <= total,
                "池内份额已变化",
            )?;
            sqlx::query("INSERT INTO launch_members(id,pool,uid,created_ms,since_ms,amount,weight,revision,settled)
                VALUES(?1,?2,?3,?4,?4,?5,?6,?1,0) ON CONFLICT(pool,uid) DO UPDATE SET
                since_ms=excluded.since_ms,amount=excluded.amount,weight=excluded.weight,revision=excluded.revision")
                .bind(&t.id).bind(&p.id).bind(&t.owner).bind(at).bind(event.left).bind(event.weight.to_string()).execute(&mut *c).await?;
            sqlx::query("UPDATE launch_pools SET locked=locked+?,through_ms=?,weight=?,participants=participants+? WHERE id=?")
                .bind(event.delta).bind(at).bind(total.to_string()).bind(m.id.is_empty() as i64).bind(&p.id).execute(&mut *c).await?;
        }
        _ => return Err(bad("不支持的奖励池操作")),
    }
    event.write(c, &p, Some((nonce, v))).await
}

// After the deadline no principal changes are accepted. Advance the pool
// integral to the deadline exactly once, even across restarts and payouts.
async fn batch(a: &App, key: &str) -> Result<bool> {
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let c = &mut *tx;
    let p = Pool::load(c, key).await?;
    let at = now_ms();
    if p.completed.is_some() || at < p.end {
        return Ok(false);
    }
    native_deposits::asset_available(c, &p.asset).await?;
    ensure(
        balance(c, &p.sponsor, VAULT, &p.asset).await? == (p.budget - p.paid, 0),
        "奖励专户余额不符",
    )?;
    let total = p.value(p.end)?;
    let (mut paid, mut done, mut locked) = (p.paid, p.done, p.locked);
    let rows = sqlx::query(
        "SELECT * FROM launch_members WHERE pool=? AND settled=0 ORDER BY seq LIMIT 16",
    )
    .bind(key)
    .fetch_all(&mut *c)
    .await?;
    for row in rows {
        let m = Member::row(&row)?;
        let uid: &str = row.get("uid");
        let weight = m.value(p.end)?;
        let reward = share(p.budget, weight, total)?;
        ensure(
            m.amount <= locked && reward <= p.budget - paid,
            "结算超过池内额度",
        )?;
        let eid = id();
        // Both changes are incoming. A restricted account receives its own
        // principal and rewards with the same outbound restrictions intact.
        Event {
            id: &eid,
            action: "settle",
            owner: uid,
            at,
            delta: -m.amount,
            left: 0,
            weight,
            paid: reward,
        }
        .write(c, &p, None)
        .await?;
        sqlx::query("UPDATE launch_members SET amount=0,settled=1,since_ms=?,weight=?,revision=? WHERE id=? AND settled=0")
            .bind(p.end).bind(weight.to_string()).bind(eid).bind(&m.id).execute(&mut *c).await?;
        paid += reward;
        locked -= m.amount;
        done += 1;
    }
    let final_batch = done == p.participants;
    let returned = if final_batch { p.budget - paid } else { 0 };
    if final_batch {
        ensure(locked == 0, "仍有尚未解锁的 XLAN")?;
        Event {
            id: &id(),
            action: "return",
            owner: &p.sponsor,
            at,
            delta: 0,
            left: 0,
            weight: total,
            paid: returned,
        }
        .write(c, &p, None)
        .await?;
    } else {
        ensure(done > p.done, "待结算人数与份额不符")?;
    }
    sqlx::query("UPDATE launch_pools SET locked=?,through_ms=end_ms,weight=?,paid=?,done=?,returned=?,completed_ms=? WHERE id=?")
        .bind(locked).bind(total.to_string()).bind(paid).bind(done).bind(returned).bind(final_batch.then_some(at)).bind(key).execute(c).await?;
    tx.commit().await?;
    Ok(!final_batch)
}
pub async fn worker(a: App) {
    loop {
        let mut more = false;
        match sqlx::query_scalar::<_, String>(
            "SELECT id FROM launch_pools WHERE completed_ms IS NULL AND end_ms<=? ORDER BY end_ms",
        )
        .bind(now_ms())
        .fetch_all(&a.db)
        .await
        {
            Ok(keys) => {
                for key in keys {
                    match batch(&a, &key).await {
                        Ok(pending) => more |= pending,
                        Err(e) => eprintln!("奖励池待重试 {key}: {e:?}"),
                    }
                }
            }
            Err(e) => eprintln!("读取奖励池失败: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(if more {
            70
        } else {
            1000
        }))
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maximum_weight_and_floor_rounding() {
        let w = accrue(0, CAP, 500, 2592000500).unwrap();
        assert_eq!(share(MAX_FIXED, w, w).unwrap(), MAX_FIXED);
        assert_eq!(share(MAX_FIXED, w - 1, w).unwrap(), MAX_FIXED - 1);
        assert_eq!(share(1, 1, 3).unwrap(), 0);
        assert!(share(2, 3, 2).is_err());
        assert!(accrue(0, 1, 19, 18).is_err());
    }
    #[test]
    fn multiple_changes_and_early_exit() {
        let partial = accrue(0, 10, 1, 11).unwrap();
        let exited = accrue(partial, 5, 11, 21).unwrap();
        assert_eq!(accrue(exited, 0, 21, 201).unwrap(), 150);
        assert_eq!(share(31, exited, 300).unwrap(), 15);
    }
}
