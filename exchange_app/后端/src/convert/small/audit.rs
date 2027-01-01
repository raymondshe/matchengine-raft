use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

// Replay the quote and the actual four-entry exchanges, including the customer
// balances after payment. A later transfer does not change the original evidence.
async fn verify(c: &mut SqliteConnection, r: &SqliteRow) -> Result<bool> {
    let uid: &str = r.get("owner");
    let key: &str = r.get("id");
    let at: i64 = r.get("booked_ms");
    let issued: i64 = r.get("quoted_ms");
    let request: &str = r.get("request");
    let raw: &str = r.get("receipt");
    let cmd: Value = serde_json::from_str(request).map_err(|_| bad("无法核对小额兑换申请"))?;
    let Some((body, tag)) = cmd["proof"]
        .as_str()
        .and_then(|proof| proof.split_once('.'))
    else {
        return Ok(false);
    };
    if cmd != json!({"kind":KIND,"quote":key,"proof":cmd["proof"]})
        || tag.len() != 43
        || r.get::<Option<&str>, _>("signature") != Some(digest(request.as_bytes()).as_str())
        || r.get::<Option<&str>, _>("result") != Some(raw)
        || issued <= 0
        || !(VALID_MS..=i64::MAX - HOUR).contains(&at)
        || !(0..VALID_MS).contains(&at.saturating_sub(issued))
        || r.get::<i64, _>("logged") != 1
        || r.get::<Option<i64>, _>("prior")
            .is_some_and(|prev| at.saturating_sub(prev) < HOUR)
    {
        return Ok(false);
    }
    let mut b = Basket {
        id: key.into(),
        wallet: r.get("wallet"),
        target: r.get("target"),
        ceiling: r.get("ceiling"),
        quoted: issued,
        legs: vec![],
    };
    if !valid(&b.wallet, &b.target, b.ceiling) {
        return Ok(false);
    }
    let rows=sqlx::query("SELECT f.*,l.ordinal,l.source expected,l.held,l.live_from,l.live_to,l.from_ms,l.to_ms,
   (SELECT count(*) FROM movements m WHERE m.ref=f.id AND m.uid=f.owner AND m.reason='闪兑支付' AND m.free_after=0 AND m.held_after=l.held) debits
   FROM small_legs l JOIN convert_fills f ON f.id=l.fill WHERE l.batch=? ORDER BY l.ordinal")
   .bind(key).fetch_all(&mut *c).await?;
    if rows.len() as i64 != r.get::<i64, _>("n") || !(1..=4).contains(&rows.len()) {
        return Ok(false);
    }
    let mut fills = vec![];
    for (i, f) in rows.iter().enumerate() {
        let l = Leg {
            source: f.get("source"),
            pay: f.get("pay"),
            held: f.get("held"),
            receive: f.get("receive"),
            price: Price {
                from: f.get("from_price"),
                to: f.get("to_price"),
                from_ms: f.get("from_mark_ms"),
                to_ms: f.get("to_mark_ms"),
                spread: f.get("spread_bps"),
            },
        };
        let p = Price {
            from: f.get("live_from"),
            to: f.get("live_to"),
            from_ms: f.get("from_ms"),
            to_ms: f.get("to_ms"),
            spread: RATE,
        };
        if f.get::<&str, _>("owner") != uid
            || f.get::<&str, _>("pay_wallet") != b.wallet
            || f.get::<&str, _>("target") != b.target
            || f.get::<&str, _>("receive_wallet") != "spot"
            || f.get::<&str, _>("expected") != l.source
            || f.get::<&str, _>("mode") != "instant"
            || f.get::<&str, _>("unit") != "from"
            || f.get::<i64, _>("requested") != l.pay
            || f.get::<i64, _>("booked_ms") != at
            || f.get::<i64, _>("quoted_ms") != issued
            || f.get::<i64, _>("ordinal") != i as i64
            || f.get::<i64, _>("debits") != 1
            || f.get::<&str, _>("dealer") != rows[0].get::<&str, _>("dealer")
            || l.price.spread != RATE
            || (p.from_ms < l.price.from_ms || p.to_ms < l.price.to_ms)
            || (b.target == "USDT" && p.to_ms != at)
            || (l.source == "USDT" && p.from_ms != at)
            || !fresh(&l.price, &l.source, &b.target, issued)
            || !below(l.pay, l.held, l.price.from, b.ceiling)
            || !protected(&l, &p, &b.target, at, b.ceiling)
            || l.price.amounts(l.pay, "from").ok() != Some((l.pay, l.receive))
        {
            return Ok(false);
        }
        fills.push(f.get::<String, _>("id"));
        b.legs.push(l);
    }
    // The command hash binds this exact signed payload. Old session secrets
    // are unnecessary for a backup audit.
    if serde_json::to_vec(&b)
        .ok()
        .map(|v| URL_SAFE_NO_PAD.encode(v))
        .as_deref()
        != Some(body)
    {
        return Ok(false);
    }
    let v = summary(&b, uid, Some(at), &fills)?;
    Ok(v.to_string().as_str() == raw
        && v["receive"] == fmt(r.get("receive"))
        && v["fee"] == fmt(r.get("fee")))
}

pub(in crate::convert) async fn reconcile(c: &mut SqliteConnection) -> Result<(i64, i64)> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n == 0 {
        return Ok((0, sqlx::query_scalar(USED).fetch_one(c).await?));
    }
    ensure(n == 2, "小额兑换账本不完整")?;
    let mut bad_rows:i64=sqlx::query_scalar("SELECT
   (SELECT COUNT(*) FROM convert_fills f LEFT JOIN small_legs l ON l.fill=f.id WHERE (f.spread_bps=200)<>(l.fill IS NOT NULL))
  +(SELECT COUNT(*) FROM small_legs l LEFT JOIN small_batches b ON b.id=l.batch LEFT JOIN convert_fills f ON f.id=l.fill WHERE f.id IS NULL OR b.id IS NULL)
  +(SELECT COUNT(*) FROM commands c LEFT JOIN small_batches b ON b.owner=c.uid AND b.nonce=c.nonce WHERE json_extract(c.result,'$.kind')='convert_small' AND b.id IS NULL)
  +(SELECT COUNT(*) FROM audit a LEFT JOIN small_batches b ON a.actor=b.owner AND a.target=b.id WHERE a.action='convert_small' AND b.id IS NULL)")
  .fetch_one(&mut *c).await?;
    let (mut after, mut count) = (0i64, 0i64);
    loop {
        let page=sqlx::query("SELECT b.*,c.fingerprint signature,c.result,
    (SELECT COUNT(*) FROM audit a WHERE a.action='convert_small' AND a.target=b.id AND a.actor=b.owner) logged,
    (SELECT booked_ms FROM small_batches p WHERE p.owner=b.owner AND p.seq<b.seq ORDER BY seq DESC LIMIT 1) prior
    FROM small_batches b LEFT JOIN commands c ON c.uid=b.owner AND c.nonce=b.nonce WHERE b.seq>? ORDER BY b.seq LIMIT 128")
    .bind(after).fetch_all(&mut *c).await?;
        for r in &page {
            after = r.get("seq");
            count += 1;
            if !verify(c, r).await? {
                bad_rows += 1
            }
        }
        if page.len() < 128 {
            break;
        }
    }
    let actual: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM small_batches")
        .fetch_one(c)
        .await?;
    Ok((count, bad_rows + (actual - count).abs()))
}
