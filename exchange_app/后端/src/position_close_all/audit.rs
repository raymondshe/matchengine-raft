use super::*;
use axum::extract::Path;
use sqlx::sqlite::SqliteConnectOptions;
use std::{collections::BTreeMap, path::Path as FilePath};

async fn check(c: &mut SqliteConnection, b: &SqliteRow) -> Result<Value> {
    let seq = b.get::<i64, _>("seq");
    let uid = b.get::<&str, _>("uid");
    let id = b.get::<&str, _>("id");
    let released = b.get::<i64, _>("released");
    let cancellations=sqlx::query("SELECT count(*) FILTER(WHERE kind='order') orders,
        count(*) FILTER(WHERE kind<>'order') conditions,COALESCE(sum(reserve),0) released FROM close_cancellations WHERE batch=?")
        .bind(seq).fetch_one(&mut *c).await?;
    let mut cash = i64::from(
        cancellations.get::<i64, _>("orders") != b.get::<i64, _>("orders")
            || cancellations.get::<i64, _>("conditions") != b.get::<i64, _>("conditions")
            || cancellations.get::<i64, _>("released") != released,
    );
    let journal =
        sqlx::query("SELECT uid,wallet,asset,free_delta,held_delta FROM movements WHERE ref=? AND reason='全部平仓撤单解冻'")
            .bind(id)
            .fetch_all(&mut *c)
            .await?;
    cash += i64::from(
        journal.len() != usize::from(released > 0)
            || journal.iter().any(|m| {
                m.get::<&str, _>("uid") != uid
                    || m.get::<&str, _>("wallet") != "futures"
                    || m.get::<&str, _>("asset") != "USDT"
                    || m.get::<i64, _>("free_delta") != released
                    || m.get::<i64, _>("held_delta") != -released
            }),
    );
    let revoked:i64=sqlx::query_scalar("SELECT count(*) FROM close_cancellations x WHERE batch=?1 AND (
        (kind='order' AND NOT EXISTS(SELECT 1 FROM orders o WHERE o.id=x.subject AND o.uid=?2 AND o.venue='perp' AND o.symbol=x.symbol AND o.side=x.side
         AND o.state='cancelled' AND o.remaining=x.quantity AND o.reserve=0)) OR
        (kind NOT IN ('order','entry_exit','conditional_open') AND NOT EXISTS(SELECT 1 FROM exit_plans p WHERE p.id=x.subject AND p.uid=?2 AND p.symbol=x.symbol AND p.strategy=x.kind
         AND x.side=CASE WHEN p.is_long THEN 'sell' ELSE 'buy' END AND x.quantity IS p.quantity AND x.reserve=0 AND p.state='cancelled' AND p.reason='市价全部平仓撤销条件')))")
        .bind(seq).bind(uid).fetch_one(&mut *c).await?;
    let entry_revokes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM close_cancellations WHERE batch=? AND kind='entry_exit'",
    )
    .bind(seq)
    .fetch_one(&mut *c)
    .await?;
    let revoked = if entry_revokes > 0 {
        let correct:i64=sqlx::query_scalar("SELECT count(*) FROM close_cancellations x JOIN perp_entry_exits p ON p.order_id=x.subject
            WHERE x.batch=? AND x.kind='entry_exit' AND p.uid=? AND p.symbol=x.symbol AND x.side=CASE WHEN p.is_long THEN 'sell' ELSE 'buy' END
            AND p.quantity=x.quantity AND x.reserve=0 AND p.state='cancelled' AND p.reason='市价全部平仓撤销条件'")
            .bind(seq).bind(uid).fetch_one(&mut *c).await?;
        revoked + entry_revokes - correct
    } else {
        revoked
    };
    let opens: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM close_cancellations WHERE batch=? AND kind='conditional_open'",
    )
    .bind(seq)
    .fetch_one(&mut *c)
    .await?;
    let revoked = if opens > 0 {
        let correct:i64=sqlx::query_scalar("SELECT count(*) FROM close_cancellations x JOIN perp_conditional_orders p ON p.id=x.subject
            WHERE x.batch=? AND x.kind='conditional_open' AND p.uid=? AND p.symbol=x.symbol AND p.side=x.side AND p.quantity=x.quantity AND x.reserve=0
            AND p.state='cancelled' AND p.reason='市价全部平仓撤销条件'").bind(seq).bind(uid).fetch_one(&mut *c).await?;
        revoked + opens - correct
    } else {
        revoked
    };
    let orders:i64=sqlx::query_scalar("SELECT count(*) FROM close_legs l LEFT JOIN orders o ON o.id=l.child
        WHERE l.batch=?1 AND ((l.filled>0)<>(l.child IS NOT NULL) OR (l.child IS NOT NULL AND
        (o.uid IS NOT ?2 OR o.contract_id<>l.contract OR o.symbol<>l.symbol OR o.venue<>'perp' OR o.intent<>'close' OR o.kind<>'market'
        OR o.side<>CASE WHEN l.is_long THEN 'sell' ELSE 'buy' END OR l.filled<>o.quantity-o.remaining-o.stp_prevented OR o.state NOT IN ('filled','cancelled')
        OR (l.is_long AND (o.price<l.bound OR EXISTS(SELECT 1 FROM fills WHERE sell=o.id AND (price<o.price OR venue<>'perp' OR symbol<>o.symbol)) OR l.filled<>(SELECT COALESCE(SUM(quantity),0) FROM fills WHERE sell=o.id)))
        OR (NOT l.is_long AND (o.price>l.bound OR EXISTS(SELECT 1 FROM fills WHERE buy=o.id AND (price>o.price OR venue<>'perp' OR symbol<>o.symbol)) OR l.filled<>(SELECT COALESCE(SUM(quantity),0) FROM fills WHERE buy=o.id))))))")
        .bind(seq).bind(uid).fetch_one(&mut *c).await?;
    let mut expected = BTreeMap::<(String, bool), [i128; 5]>::new();
    let mut roots = BTreeMap::<(String, bool), i128>::new();
    let mut leg_count = 0;
    let mut mismatched_legs = 0;
    use futures_util::TryStreamExt;
    let mut rows=sqlx::query("SELECT l.*,c.buyer,c.seller,c.symbol source_symbol FROM close_legs l LEFT JOIN contracts c ON c.id=l.contract WHERE l.batch=?")
        .bind(seq).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        leg_count += 1;
        let long = r.get::<bool, _>("is_long");
        let symbol = r.get::<&str, _>("symbol");
        let root = r.get::<&str, _>("root");
        let original = root == r.get::<&str, _>("contract");
        let qty = i128::from(r.get::<i64, _>("requested"));
        let filled = i128::from(r.get::<i64, _>("filled"));
        let other = i128::from(r.get::<i64, _>("other_closed"));
        let moved = i128::from(r.get::<i64, _>("moved"));
        let state = r.get::<&str, _>("state");
        let left = qty - moved - filled - other;
        let consistent = match state {
            "waiting" => {
                r.get::<Option<i64>, _>("finished_ms").is_none()
                    && filled + other == 0
                    && b.get::<&str, _>("state") == "running"
            }
            "carried" => qty == moved,
            "settled" => left == 0 && other > 0 && filled == 0,
            "filled" => left == 0 && filled > 0,
            "partial" => filled > 0,
            "unfilled" => filled == 0 && left > 0,
            "stopped" => filled + other == 0,
            _ => false,
        };
        if !consistent
            || left < 0
            || (state != "waiting" && r.get::<Option<i64>, _>("finished_ms").is_none())
            || r.get::<Option<&str>, _>(if long { "buyer" } else { "seller" }) != Some(uid)
            || r.get::<Option<&str>, _>("source_symbol") != Some(symbol)
        {
            mismatched_legs += 1;
        }
        let sums = expected.entry((symbol.to_owned(), long)).or_default();
        sums[0] += i128::from(original);
        sums[1] += i128::from(state == "waiting");
        sums[2] += if original { qty } else { 0 };
        sums[3] += filled;
        sums[4] += other;
        *roots.entry((root.to_owned(), long)).or_default() +=
            moved - if original { 0 } else { qty };
    }
    drop(rows);
    let stored = sqlx::query("SELECT * FROM close_totals WHERE batch=?")
        .bind(seq)
        .fetch_all(&mut *c)
        .await?;
    let mut balances = i64::from(stored.len() != expected.len());
    for r in stored {
        let amount = |u: &str, a: &str| {
            i128::from(r.get::<i64, _>(u)) * i128::from(SCALE) + i128::from(r.get::<i64, _>(a))
        };
        let actual = [
            i128::from(r.get::<i64, _>("roots")),
            i128::from(r.get::<i64, _>("waiting")),
            amount("original_units", "original_atoms"),
            amount("fill_units", "fill_atoms"),
            amount("settled_units", "settled_atoms"),
        ];
        balances += i64::from(
            expected.get(&(r.get::<String, _>("symbol"), r.get("is_long"))) != Some(&actual),
        );
    }
    let carries = roots.values().filter(|v| **v != 0).count() as i64;
    Ok(
        json!({"batch":id,"owner":uid,"legs":leg_count,"walletDifferences":cash,"cancellationDifferences":revoked,
        "orderDifferences":orders,"legDifferences":mismatched_legs,"carryDifferences":carries,"totalDifferences":balances,
        "mismatches":cash+revoked+orders+mismatched_legs+carries+balances}),
    )
}
pub async fn audit(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let r = sqlx::query("SELECT * FROM close_batches WHERE id=?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    Ok(Json(check(&mut tx, &r).await?))
}
pub async fn cli(path: &FilePath) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut tx = c.begin().await?;
    let mut last = 0;
    let mut count = 0;
    let mut differences = 0;
    loop {
        let rows = sqlx::query("SELECT * FROM close_batches WHERE seq>? ORDER BY seq LIMIT 64")
            .bind(last)
            .fetch_all(&mut *tx)
            .await?;
        if rows.is_empty() {
            break;
        }
        for b in rows {
            last = b.get("seq");
            count += 1;
            let result = check(&mut tx, &b).await?;
            differences += result["mismatches"].as_i64().unwrap_or_default();
            if result["mismatches"] != 0 {
                println!("{}", result)
            }
        }
    }
    let orphan:i64=sqlx::query_scalar("SELECT count(*) FROM movements m WHERE reason='全部平仓撤单解冻' AND NOT EXISTS(SELECT 1 FROM close_batches b WHERE b.id=m.ref)").fetch_one(&mut *tx).await?;
    differences += orphan;
    tx.commit().await?;
    println!(
        "{}",
        json!({"batches":count,"unmatchedMovements":orphan,"mismatches":differences})
    );
    ensure(differences == 0, "全部平仓账本存在差异")
}
