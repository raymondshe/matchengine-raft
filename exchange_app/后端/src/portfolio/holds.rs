use super::*;
use ring::hmac;
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteRow;

const SOURCES: &str = concat!(
    include_str!("sources.sql"),
    "
UNION ALL
SELECT uid,seq*16+11,'launch',id,'funding','XLAN',amount,'','',created_ms/1000,settled=0
FROM launch_members"
);
pub(super) async fn summaries(
    c: &mut SqliteConnection,
    owner: &str,
    pockets: &mut Balances,
) -> Result<()> {
    let sql = format!(
        "SELECT wallet,asset,COUNT(*) locks,SUM(amount) explained FROM ({SOURCES}) WHERE owner=? AND live=1 AND amount>0 GROUP BY wallet,asset"
    );
    for r in sqlx::query(&sql).bind(owner).fetch_all(c).await? {
        let b = pockets
            .entry((r.get("wallet"), r.get("asset")))
            .or_default();
        b.explained = r.get("explained");
        b.locks = r.get("locks");
    }
    Ok(())
}
fn facts(r: &SqliteRow) -> Value {
    let n = if r.get::<bool, _>("live") {
        r.get::<i64, _>("amount")
    } else {
        0
    };
    json!({"asset":r.get::<&str,_>("asset"),"wallet":r.get::<&str,_>("wallet"),"source":r.get::<&str,_>("kind"),
        "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),"amount":fmt(n),
        "state":if n>0{"reserved"}else{"released"},"created":r.get::<i64,_>("created")})
}
/// Immutable source identity remains resolvable after the lock was consumed or cancelled.
/// Do not disclose the wallet totals, receiving address or counterparty to the agent.
pub async fn card(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<Option<Value>> {
    let Some((kind, reference)) = id.split_once(':') else {
        return Ok(None);
    };
    let sql = format!("SELECT * FROM ({SOURCES}) WHERE owner=? AND kind=? AND origin=? LIMIT 1");
    Ok(sqlx::query(&sql)
        .bind(owner)
        .bind(kind)
        .bind(reference)
        .fetch_optional(c)
        .await?
        .as_ref()
        .map(facts))
}
pub fn record_query(search: bool) -> String {
    let pin = if search {
        " AND (kind||':'||origin)=?4"
    } else {
        ""
    };
    format!("SELECT ordinal seq,kind||':'||origin id,'' network,-1 entry,asset,amount,kind state,created,wallet
    FROM ({SOURCES}) WHERE owner=?1 AND live=1 AND amount>0 AND ordinal<?2{pin} ORDER BY ordinal DESC LIMIT ?3")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    wallet: String,
    asset: String,
    before: Option<String>,
    limit: Option<usize>,
}
pub async fn reserves(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    let mut c = a.trade_reads.begin().await?;
    let (actor, owner, scope) =
        authorized(&mut c, &a, &h, q.scope.as_deref(), q.uid.as_deref()).await?;
    let n = q.limit.unwrap_or(20);
    ensure(
        (1..=80).contains(&n)
            && q.wallet.len() <= 42
            && !q.wallet.is_empty()
            && q.asset.len() <= 16
            && !q.asset.is_empty(),
        "请核对钱包、币种和页大小",
    )?;
    let invalid = || bad("冻结明细已变化或翻页位置无效，请刷新后重试");
    let (skip, signature) = if let Some(s) = q.before.as_deref() {
        let (pos, raw) = s.split_once('.').ok_or_else(invalid)?;
        ensure(pos.len() <= 12 && raw.len() == 64, "翻页位置无效")?;
        (
            pos.parse::<usize>()
                .ok()
                .filter(|x| *x > 0 && x % n == 0)
                .ok_or_else(invalid)?,
            Some(hex::decode(raw).map_err(|_| invalid())?),
        )
    } else {
        (0, None)
    };
    let held: Option<i64> =
        sqlx::query_scalar("SELECT held FROM wallets WHERE uid=? AND wallet=? AND asset=?")
            .bind(&owner)
            .bind(&q.wallet)
            .bind(&q.asset)
            .fetch_optional(&mut *c)
            .await?;
    let held = held.unwrap_or(0);
    let sql = format!(
        "SELECT * FROM ({SOURCES}) WHERE owner=? AND wallet=? AND asset=? AND live=1 AND amount>0 ORDER BY created DESC,ordinal DESC"
    );
    let mut stream = sqlx::query(&sql)
        .bind(&owner)
        .bind(&q.wallet)
        .bind(&q.asset)
        .fetch(&mut *c);
    let mut items = Vec::with_capacity(n);
    let mut hash = Sha256::new();
    hash.update(
        json!([
            "wallet-holds-v1",
            actor,
            owner,
            scope,
            q.wallet,
            q.asset,
            n,
            held
        ])
        .to_string(),
    );
    let (mut count, mut explained) = (0usize, 0i128);
    while let Some(row) = stream.try_next().await? {
        let amount = row.get::<i64, _>("amount");
        explained += i128::from(amount);
        let reference = row.get::<&str, _>("origin");
        let kind = row.get::<&str, _>("kind");
        hash.update(row.get::<i64, _>("ordinal").to_be_bytes());
        hash.update(amount.to_be_bytes());
        hash.update((reference.len() as u64).to_be_bytes());
        hash.update(reference.as_bytes());
        if count >= skip && items.len() < n {
            let mut item = facts(&row);
            item["id"] = json!(format!("{kind}:{reference}"));
            item["reference"] = json!(reference);
            items.push(item);
        }
        count += 1;
    }
    drop(stream);
    ensure(
        held > 0
            || count > 0
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM wallets WHERE uid=? AND wallet=? AND asset=?)",
            )
            .bind(&owner)
            .bind(&q.wallet)
            .bind(&q.asset)
            .fetch_one(&mut *c)
            .await?,
        "未找到对应钱包",
    )?;
    let base = hex::encode(hash.finalize());
    if let Some(sig) = signature {
        hmac::verify(
            &a.market_cursor_key,
            format!("{base}/{skip}").as_bytes(),
            &sig,
        )
        .map_err(|_| invalid())?;
    }
    let end = skip + items.len();
    let next = (end < count).then(|| {
        format!(
            "{end}.{}",
            hex::encode(
                hmac::sign(&a.market_cursor_key, format!("{base}/{end}").as_bytes()).as_ref()
            )
        )
    });
    Ok(Json(
        json!({"owner":owner,"actor":actor,"scope":scope,"wallet":q.wallet,"asset":q.asset,
        "held":fmt(held),"explained":fmt_wide(explained),"count":count,"offset":skip,"items":items,"next":next,"serverMs":now_ms()}),
    ))
}

// Independently compare the active business obligations with the wallet journal,
// even where an inconsistent balance would still pass the currency-level checks.
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, i64)> {
    let modern: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_list_proceeds')",
        [],
        |r| r.get(0),
    )?;
    if !modern {
        return Ok((0, 0));
    }
    let has_launch: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='launch_members')",
        [],
        |r| r.get(0),
    )?;
    let sources = if has_launch {
        SOURCES
    } else {
        include_str!("sources.sql")
    };
    let sql=format!("WITH obligations AS ({sources}), parts AS (
      SELECT owner,wallet,asset,amount,1 entry FROM obligations WHERE live=1 AND amount>0
      UNION ALL SELECT uid,wallet,asset,-held,0 FROM wallets WHERE held<>0
    ), checks AS (
       SELECT p.owner,p.wallet,p.asset,SUM(entry) entries,
          SUM(p.amount/100000000) whole,SUM(p.amount%100000000) atoms
       FROM parts p JOIN users u ON u.id=p.owner AND u.role='customer'
       GROUP BY p.owner,p.wallet,p.asset)
       SELECT COALESCE(SUM(entries),0),COUNT(*) FILTER(WHERE whole+atoms/100000000<>0 OR atoms%100000000<>0) FROM checks");
    Ok(db.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?)
}
