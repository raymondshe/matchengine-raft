use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use tokio::sync::Semaphore;
static ACTIVE: Semaphore = Semaphore::const_new(1);
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let count: i64 = sqlx::query_scalar(TABLE_COUNT).fetch_one(&mut *c).await?;
    if count == 0 {
        let missing: i64 = sqlx::query_scalar(PRIOR_USE).fetch_one(c).await?;
        return Ok(
            json!({"mismatches":missing,"fills":0,"plans":0,"inventoryMoves":0,"events":0,"legacy":true}),
        );
    }
    ensure(count == 4, "闪兑账本结构不完整")?;
    let postings: i64 = sqlx::query_scalar(include_str!("postings.sql"))
        .fetch_one(&mut *c)
        .await?;
    let invalid:i64=sqlx::query_scalar("SELECT COUNT(*) FROM (
      SELECT f.id FROM convert_fills f LEFT JOIN convert_events e ON e.fill=f.id LEFT JOIN convert_plans p ON p.id=f.plan
       WHERE e.seq IS NULL OR e.owner<>f.owner OR e.action<>'filled' OR e.plan IS NOT f.plan OR e.at_ms<>f.booked_ms OR e.slot_ms<>f.slot_ms
       OR (f.mode='instant' AND (f.slot_ms<>0 OR f.expires_ms<>f.quoted_ms+10000 OR f.booked_ms<f.quoted_ms))
       OR (f.plan IS NOT NULL AND (f.quoted_ms<>f.booked_ms OR f.unit<>'from' OR p.id IS NULL OR p.owner<>f.owner OR p.mode<>f.mode OR p.source<>f.source OR p.target<>f.target OR p.pay_wallet<>f.pay_wallet OR p.receive_wallet<>f.receive_wallet
            OR p.quantity<>f.pay OR p.minimum>f.receive OR f.slot_ms>f.booked_ms OR (p.mode='limit' AND (p.state<>'filled' OR f.booked_ms>=p.expires_ms OR f.slot_ms<>p.created_ms))))
      UNION ALL SELECT p.id FROM convert_plans p WHERE (SELECT COUNT(*) FROM convert_events e WHERE e.plan=p.id AND e.action='created')<>1
       OR (p.mode='limit' AND (p.expires_ms-p.created_ms NOT IN (86400000,259200000,604800000,2592000000) OR p.due_ms<>p.expires_ms OR p.first_cycle<>0))
       OR (p.mode='limit' AND (p.state='filled')<>(EXISTS(SELECT 1 FROM convert_fills f WHERE f.plan=p.id)))
       OR (p.state IN('cancelled','expired','restricted') AND NOT EXISTS(SELECT 1 FROM convert_events e WHERE e.plan=p.id AND e.action=p.state))
      UNION ALL SELECT e.plan FROM convert_events e JOIN convert_plans p ON p.id=e.plan WHERE p.owner<>e.owner
      UNION ALL SELECT q.owner FROM (SELECT owner,pay_wallet,source,SUM(quantity) held FROM convert_plans WHERE mode='limit' AND state='active' GROUP BY owner,pay_wallet,source) q
       LEFT JOIN wallets w ON (w.uid,w.wallet,w.asset)=(q.owner,q.pay_wallet,q.source) WHERE q.held>COALESCE(w.held,0)
    )").fetch_one(&mut *c).await?;
    let mut pricing = 0i64;
    {
        let mut rows=sqlx::query("SELECT source,target,unit,requested,pay,receive,from_price,to_price,spread_bps,from_mark_ms,to_mark_ms,quoted_ms FROM convert_fills").fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            let price = Price {
                from: r.get("from_price"),
                to: r.get("to_price"),
                from_ms: r.get("from_mark_ms"),
                to_ms: r.get("to_mark_ms"),
                spread: r.get("spread_bps"),
            };
            let issued: i64 = r.get("quoted_ms");
            if price.amounts(r.get("requested"), r.get("unit")).ok()
                != Some((r.get("pay"), r.get("receive")))
                || !matches!(price.spread, SPREAD | small::RATE)
                || (r.get::<&str, _>("source") == "USDT"
                    && (price.from != SCALE || price.from_ms != issued))
                || (r.get::<&str, _>("target") == "USDT"
                    && (price.to != SCALE || price.to_ms != issued))
                || [price.from_ms, price.to_ms]
                    .iter()
                    .any(|ms| !(0..=90_000).contains(&issued.saturating_sub(*ms)))
            {
                pricing += 1
            }
        }
    }
    let mut scheduling = 0i64;
    {
        let mut rows=sqlx::query("SELECT p.id,p.created_ms,p.cadence,p.first_cycle,p.cycle,p.due_ms,p.state,e.action,e.at_ms,e.slot_ms,e.missed FROM convert_plans p JOIN convert_events e ON e.plan=p.id WHERE p.mode='recurring' ORDER BY p.id,e.seq").fetch(&mut *c);
        let mut prior = String::new();
        let mut expected = 0;
        let mut final_cycle = 0;
        while let Some(r) = rows.try_next().await? {
            let (id, anchor, cadence, at) = (
                r.get::<&str, _>("id"),
                r.get("created_ms"),
                r.get("cadence"),
                r.get("at_ms"),
            );
            if id != prior {
                if !prior.is_empty() && expected != final_cycle {
                    scheduling += 1;
                }
                prior = id.to_owned();
                expected = r.get("first_cycle");
                final_cycle = r.get("cycle");
                if plans::occurrence(anchor, cadence, final_cycle).ok() != Some(r.get("due_ms")) {
                    scheduling += 1;
                }
            }
            let action = r.get::<&str, _>("action");
            if matches!(action, "filled" | "skipped" | "paused" | "resumed") {
                let Ok(n) = plans::latest_cycle(anchor, cadence, at) else {
                    scheduling += 1;
                    continue;
                };
                let slot: i64 = r.get("slot_ms");
                let missed: i64 = r.get("missed");
                if action == "resumed" {
                    expected = (n + 1).max(expected);
                    if missed != 0
                        || plans::occurrence(anchor, cadence, expected).ok() != Some(slot)
                    {
                        scheduling += 1;
                    }
                } else {
                    if n < expected
                        || missed != n - expected
                        || plans::occurrence(anchor, cadence, n).ok() != Some(slot)
                        || slot > at
                    {
                        scheduling += 1;
                    }
                    expected = n + 1;
                }
            } else if r.get::<i64, _>("missed") != 0 || r.get::<i64, _>("slot_ms") != 0 {
                scheduling += 1;
            }
        }
        if !prior.is_empty() && expected != final_cycle {
            scheduling += 1;
        }
    }
    let (batches, batch_differences) = small::reconcile(c).await?;
    let (fills,plans,inventory,events):(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT COUNT(*) FROM convert_fills),(SELECT COUNT(*) FROM convert_plans),(SELECT COUNT(*) FROM convert_inventory_moves),(SELECT COUNT(*) FROM convert_events)").fetch_one(c).await?;
    Ok(
        json!({"fills":fills,"plans":plans,"inventoryMoves":inventory,"events":events,"postingDifferences":postings,"authorizationDifferences":invalid,"priceDifferences":pricing,"scheduleDifferences":scheduling,"smallBatches":batches,"smallDifferences":batch_differences,"mismatches":postings+invalid+pricing+scheduling+batch_differences}),
    )
}
pub async fn report(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _gate = ACTIVE
        .try_acquire()
        .map_err(|_| unavailable("闪兑账本正在核对"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let data = inspect(&mut tx).await?;
    println!("{}", data);
    ensure(data["mismatches"] == 0, "闪兑账本存在差异")
}
