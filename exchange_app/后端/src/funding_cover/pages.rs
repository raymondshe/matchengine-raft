use super::*;
use futures_util::TryStreamExt;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Market {
    symbol: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    symbol: Option<String>,
    scope: Option<String>,
    uid: Option<String>,
    reference: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
const RECORD:&str="SELECT g.*,r.state,r.period,r.closed_ms,r.source_before,r.futures_before,r.expected,COALESCE(r.amount,0) moved,
 r.debit,r.credit,p.state window_state,p.mark,p.rate FROM funding_covers g
 LEFT JOIN funding_cover_results r ON r.cover=g.id LEFT JOIN perp_funding_periods p ON p.seq=r.period";
fn record(r: &SqliteRow, share: bool) -> Result<Value> {
    let amount = |k: &str| r.get::<Option<i64>, _>(k).map(fmt);
    let seq = |k: &str| r.get::<Option<i64>, _>(k).map(|x| x.to_string());
    let due = r
        .get::<Option<&str>, _>("expected")
        .map(|x| x.parse::<i128>().map_err(|_| bad("资金费金额异常")))
        .transpose()?;
    let mut out = json!({"id":r.get::<&str,_>("id"),"symbol":r.get::<&str,_>("symbol"),"endsMs":r.get::<i64,_>("ends_ms"),
        "source":r.get::<&str,_>("source"),"asset":"USDT","cap":fmt(r.get("cap")),
        "amount":fmt(r.get("moved")),"state":r.get::<Option<&str>,_>("state").unwrap_or("armed"),
        "created":r.get::<i64,_>("armed_ms")/1000,"armedMs":r.get::<i64,_>("armed_ms"),"closedMs":r.get::<Option<i64>,_>("closed_ms"),
        "period":seq("period"),"periodState":r.get::<Option<&str>,_>("window_state"),
        "ratePercent":r.get::<Option<i64>,_>("rate").map(|x|fmt(x*100)),"mark":amount("mark"),
        "expected":due.map(fmt_wide),"debit":seq("debit"),"credit":seq("credit")});
    if !share {
        out["seq"] = json!(r.get::<i64, _>("seq").to_string());
        out["owner"] = json!(r.get::<&str, _>("uid"));
        out["keep"] = json!(fmt(r.get("keep_free")));
        out["sourceBefore"] = json!(amount("source_before"));
        out["futuresBefore"] = json!(amount("futures_before"));
        out["remaining"] = json!(due.map(|n| {
            fmt_wide(
                (n - i128::from(r.get::<i64, _>("futures_before"))
                    - i128::from(r.get::<i64, _>("moved")))
                .max(0),
            )
        }));
    }
    Ok(out)
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    key: &str,
) -> Result<Option<Value>> {
    sqlx::query(&format!("{RECORD} WHERE g.uid=? AND g.id=?"))
        .bind(owner)
        .bind(key)
        .fetch_optional(c)
        .await?
        .as_ref()
        .map(|row| record(row, true))
        .transpose()
}
pub async fn status(State(a): State<App>, h: HeaderMap, Query(q): Query<Market>) -> Reply {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(
        u.role == "customer" && BASES.contains(&q.symbol.as_str()),
        "仅本人可查，请核对合约",
    )?;
    auth::rate(&a, format!("funding-cover:{}", u.id), 90)?;
    let symbol = &q.symbol;
    let r = sqlx::query("SELECT * FROM perp_funding_windows WHERE symbol=?")
        .bind(symbol)
        .fetch_one(&mut *tx)
        .await?;
    let end: i64 = r.get("ends_ms");
    let at = now_ms();
    let slot: i64 = r.get("last_slot");
    let samples: i64 = r.get("samples");
    let possible = reachable(end, slot, samples, at);
    let mark = trade::stored_mark(&mut tx, symbol)
        .await?
        .filter(|&(p, t)| p > 0 && trade::fresh_mark(t));
    let rate = perp_funding::average(&r)
        .map(perp_funding::rate)
        .filter(|_| {
            end > at
                && r.get::<&str, _>("quality") == "sampled"
                && (0..=15_000).contains(&(at - slot))
        });
    let futures = balance(&mut tx, &u.id, "futures", "USDT").await?.0;
    let funding = balance(&mut tx, &u.id, "funding", "USDT").await?.0;
    let spot = balance(&mut tx, &u.id, "spot", "USDT").await?.0;
    let (key, active) = head(&mut tx, &u.id, symbol).await?;
    let current = if active {
        let grant = sqlx::query(&format!("{RECORD} WHERE g.uid=? AND g.id=?"))
            .bind(&u.id)
            .bind(&key)
            .fetch_one(&mut *tx)
            .await?;
        let mut rec = record(&grant, false)?;
        rec["deviceChanged"] =
            json!(grant.get::<i64, _>("generation") != generation(&mut tx, &u.id).await?);
        Some(rec)
    } else {
        None
    };
    let mut size = [0i128; 2];
    let mut max = [0i128; 2];
    let mut fees = [0i128; 2];
    let mut count = [0u64; 2];
    // Never net an expected receipt against the gross payment.
    let mut rows=sqlx::query("SELECT 0,quantity FROM contracts WHERE buyer=?1 AND symbol=?2 AND state='open' AND created<?3
        UNION ALL SELECT 1,quantity FROM contracts WHERE seller=?1 AND symbol=?2 AND state='open' AND created<?3")
        .bind(&u.id).bind(symbol).bind(end/1000).fetch(&mut *tx);
    while let Some(lot) = rows.try_next().await? {
        let i = lot.get::<i64, _>(0) as usize;
        let qty: i64 = lot.get(1);
        count[i] += 1;
        size[i] += i128::from(qty);
        if let Some((price, _)) = mark {
            max[i] += i128::from(perp_funding::fee(qty, price, perp_funding::CAP)?);
            if let Some(rate) = rate {
                fees[i] += i128::from(perp_funding::fee(qty, price, rate)?);
            }
        }
    }
    let estimated=rate.zip(mark).filter(|_|possible).map(|(rate,_)|{
        let i=usize::from(rate<0);
        json!({"due":fmt_wide(fees[i]),"incoming":fmt_wide(fees[1-i]),"gap":fmt_wide((fees[i]-i128::from(futures)).max(0))})
    });
    Ok(Json(
        json!({"owner":u.id,"symbol":symbol,"serverMs":at,"endsMs":end,"previous":key,"active":current,
        "restricted":u.frozen||u.banned,"free":{"funding":fmt(funding),"spot":fmt(spot),"futures":fmt(futures)},
        "count":count,"long":fmt_wide(size[0]),"short":fmt_wide(size[1]),"samples":samples,"required":perp_funding::REQUIRED,
        "possible":possible,"mark":mark.map(|(p,_)|fmt(p)),"markMs":mark.map(|(_,t)|t),"ratePercent":rate.map(|r|fmt(r*100)),
        "capPercent":fmt(perp_funding::CAP*100),"atCap":mark.map(|_|fmt_wide(max[0].max(max[1]))),"estimate":estimated}),
    ))
}

pub async fn history(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => {
            ensure(u.role == "customer" && q.uid.is_none(), "只能查看本人记录")?;
            false
        }
        "platform" => {
            u.admin()?;
            true
        }
        _ => return Err(bad("授权查询范围无效")),
    };
    let size = q.limit.unwrap_or(20);
    ensure(
        (1..=50).contains(&size) && q.before.is_none_or(|v| v > 0),
        "分页范围无效",
    )?;
    let mut b = sqlx::QueryBuilder::<sqlx::Sqlite>::new(RECORD);
    b.push(" WHERE g.seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(owner) = if platform {
        q.uid.as_ref()
    } else {
        Some(&u.id)
    } {
        ensure(!owner.is_empty() && owner.len() <= 64, "账户编号无效")?;
        b.push(" AND g.uid=").push_bind(owner);
    }
    if let Some(s) = &q.symbol {
        ensure(BASES.contains(&s.as_str()), "合约无效")?;
        b.push(" AND g.symbol=").push_bind(s);
    }
    if let Some(id) = &q.reference {
        ensure(!id.is_empty() && id.len() <= 64, "授权编号无效")?;
        b.push(" AND g.id=").push_bind(id);
    }
    b.push(" ORDER BY g.seq DESC LIMIT ")
        .push_bind(size as i64 + 1);
    let rows = b.build().fetch_all(&mut *tx).await?;
    let items = rows
        .iter()
        .take(size)
        .map(|r| record(r, false))
        .collect::<Result<Vec<_>>>()?;
    let next = (rows.len() > size).then(|| items[size - 1]["seq"].clone());
    Ok(Json(
        json!({"owner":u.id,"scope":if platform{"platform"}else{"mine"},"items":items,"next":next}),
    ))
}
