use crate::{
    alert_feed::{self, DAY, PAGE, Sample, Topic},
    core::*,
    price_alerts,
};
use futures_util::{StreamExt, stream};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const RULE_PAGE: i64 = 96;
struct Rule {
    id: String,
    uid: String,
    seq: i64,
    condition: String,
    frequency: String,
    target: i64,
    after: i64,
    created: i64,
    expires: i64,
    last_cursor: i64,
    last_at: Option<i64>,
}
impl Rule {
    fn crossed(&self, old: Option<i64>, new: i64) -> bool {
        let up = old.is_none_or(|p| p < self.target) && new >= self.target;
        let down = old.is_none_or(|p| p > self.target) && new <= self.target;
        match self.condition.as_str() {
            "reaches" if old.is_none() => new == self.target,
            "reaches" => up || down,
            "above" | "change_up" | "day_up" => up,
            "below" | "change_down" | "day_down" => down,
            _ => false,
        }
    }
    fn hits(&self, mut old: Option<i64>, ticks: &[Sample]) -> Vec<Sample> {
        let mut hits = Vec::new();
        let mut last = self.last_at;
        for &tick in ticks {
            if tick.cursor > self.after.max(self.last_cursor)
                && tick.at >= self.created
                && tick.at < self.expires
                && self.crossed(old, tick.value)
                && (self.frequency != "daily" || last.is_none_or(|prev| tick.at - prev >= DAY))
            {
                hits.push(tick);
                if self.frequency == "once" {
                    break;
                }
                last = Some(tick.at);
            }
            old = Some(tick.value);
        }
        hits
    }
}
async fn emit(c: &mut SqliteConnection, rule: &Rule, hits: &[Sample]) -> Result<()> {
    let Some(last) = hits.last() else {
        return Ok(());
    };
    for chunk in hits.chunks(128) {
        let mut sql: QueryBuilder<Sqlite> = QueryBuilder::new(
            "INSERT INTO price_alert_events(rule_id,uid,cursor,at_ms,price,value) ",
        );
        sql.push_values(chunk, |mut b, t| {
            b.push_bind(&rule.id)
                .push_bind(&rule.uid)
                .push_bind(t.cursor)
                .push_bind(t.at)
                .push_bind(t.price)
                .push_bind(t.value);
        });
        sql.build().execute(&mut *c).await?;
    }
    sqlx::query("UPDATE price_alerts SET last_cursor=?,last_fired_ms=?,fire_count=fire_count+?,state=CASE WHEN frequency='once' THEN 'fired' ELSE state END WHERE id=?")
        .bind(last.cursor).bind(last.at).bind(hits.len() as i64).bind(&rule.id).execute(c).await?;
    Ok(())
}
async fn expire(c: &mut SqliteConnection, t: &Topic, cutoff: i64) -> Result<()> {
    sqlx::query("UPDATE price_alerts SET state='expired' WHERE source=? AND symbol=? AND metric=? AND state='active' AND expires_ms<=?")
        .bind(&t.source).bind(&t.symbol).bind(&t.metric).bind(cutoff).execute(&mut *c).await?;
    price_alerts::release(c, t).await
}
async fn idle(app: &App, t: &Topic, cursor: i64) -> Result<()> {
    let cutoff = now_ms();
    let expired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM price_alerts WHERE source=? AND symbol=? AND metric=? AND state='active' AND expires_ms<=?)")
        .bind(&t.source).bind(&t.symbol).bind(&t.metric).bind(cutoff).fetch_one(&app.db).await?;
    if expired {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        if price_alerts::head(&mut tx, t)
            .await?
            .is_some_and(|(id, _)| id == cursor)
            && (t.public()
                || alert_feed::local(&mut tx, t, None)
                    .await?
                    .last()
                    .is_none_or(|s| s.cursor <= cursor))
        {
            expire(&mut tx, t, cutoff).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}
async fn process(app: &App, t: &Topic, cursor: i64, old: Option<i64>) -> Result<bool> {
    let ticks = alert_feed::batch(app, t, cursor).await?;
    let Some(last) = ticks.last() else {
        idle(app, t, cursor).await?;
        return Ok(false);
    };
    let (min, max) = if let Some(p) = old {
        ticks
            .iter()
            .fold((p, p), |(lo, hi), s| (lo.min(s.value), hi.max(s.value)))
    } else {
        (i64::MIN, i64::MAX)
    };
    let mut boundary = (i64::MIN, 0_i64);
    loop {
        // Fan-out is a separately scheduled writer. Release the lock between keyset pages.
        // Each rule's last fired source cursor is committed alongside its inbox events.
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        if price_alerts::head(&mut tx, t).await? != Some((cursor, old)) {
            return Ok(false);
        }
        let rows=sqlx::query("SELECT id,uid,seq,condition,frequency,target,after_cursor,created_ms,expires_ms,last_cursor,last_fired_ms
            FROM price_alerts WHERE source=?1 AND symbol=?2 AND metric=?3 AND state='active' AND target BETWEEN ?4 AND ?5
            AND (target,seq)>(?6,?7) AND after_cursor<?8 ORDER BY target,seq LIMIT ?9")
            .bind(&t.source).bind(&t.symbol).bind(&t.metric).bind(min).bind(max).bind(boundary.0).bind(boundary.1).bind(last.cursor).bind(RULE_PAGE)
            .fetch_all(&mut *tx).await?;
        let more = rows.len() == RULE_PAGE as usize;
        for r in rows {
            let rule = Rule {
                id: r.get("id"),
                uid: r.get("uid"),
                seq: r.get("seq"),
                condition: r.get("condition"),
                frequency: r.get("frequency"),
                target: r.get("target"),
                after: r.get("after_cursor"),
                created: r.get("created_ms"),
                expires: r.get("expires_ms"),
                last_cursor: r.get("last_cursor"),
                last_at: r.get("last_fired_ms"),
            };
            boundary = (rule.target, rule.seq);
            let hits = rule.hits(old, &ticks);
            emit(&mut tx, &rule, &hits).await?;
        }
        if !more {
            sqlx::query("UPDATE alert_heads SET cursor=?,observed_ms=?,price=?,value=? WHERE source=? AND symbol=? AND metric=?")
                .bind(last.cursor).bind(last.at).bind(last.price).bind(last.value).bind(&t.source).bind(&t.symbol).bind(&t.metric).execute(&mut *tx).await?;
            expire(&mut tx, t, last.at).await?;
        }
        tx.commit().await?;
        if !more {
            break;
        }
        tokio::task::yield_now().await;
    }
    Ok(ticks.len() == PAGE as usize)
}
async fn topics(app: &App, public: bool) -> Result<Vec<(Topic, i64, Option<i64>)>> {
    let rows=sqlx::query("SELECT source,symbol,metric,cursor,value FROM alert_heads WHERE (source IN ('spot','mark'))=?")
        .bind(public).fetch_all(&app.db).await?;
    rows.iter()
        .map(|r| {
            Ok((
                Topic::new(r.get("source"), r.get("symbol"), r.get("metric"))?,
                r.get("cursor"),
                r.get("value"),
            ))
        })
        .collect()
}
pub async fn run(app: App, public: bool) {
    let mut due = HashMap::new();
    loop {
        if let Ok(topics) = topics(&app, public).await {
            due.retain(|t, _| topics.iter().any(|(active, _, _)| active == t));
            let now = Instant::now();
            let ready = topics
                .into_iter()
                .filter(|(t, _, _)| due.get(t).is_none_or(|next| now >= *next))
                .collect::<Vec<_>>();
            let app = &app;
            let mut work = stream::iter(ready)
                .map(|(t, cursor, old)| async move {
                    let result = process(app, &t, cursor, old).await;
                    let delay = match result {
                        Ok(true) => 0,
                        Ok(false) if public => 2000,
                        Ok(false) => 150,
                        Err(e) if matches!(e.0.as_u16(), 418 | 429 | 451) => 60_000,
                        Err(_) => {
                            if public {
                                3000
                            } else {
                                500
                            }
                        }
                    };
                    (t, Instant::now() + Duration::from_millis(delay))
                })
                .buffer_unordered(if public { 8 } else { 4 });
            while let Some((t, next)) = work.next().await {
                due.insert(t, next);
            }
        }
        tokio::time::sleep(Duration::from_millis(if public { 150 } else { 100 })).await;
    }
}
