use super::*;
use futures_util::TryStreamExt;
use sqlx::sqlite::SqliteRow;

const ROWS:&str="SELECT z.*,o.ad,o.buyer,o.seller,o.quantity,o.fiat,o.payinfo,o.method,o.created,o.deadline,a.side,e.listing,e.edition,e.minutes,
  entry.price booked_price,entry.actor,entry.action,choice.method payee,choice.revision,op.action operation,op.target,op.order_id recorded_order,k.result
  FROM c2c_offer_receipts z LEFT JOIN p2p_orders o ON o.id=z.order_id LEFT JOIN ads a ON a.id=o.ad LEFT JOIN c2c_ad_editions e ON e.ad=o.ad
  LEFT JOIN c2c_order_events entry ON entry.seq=(SELECT seq FROM c2c_order_events WHERE order_id=o.id ORDER BY seq LIMIT 1)
  LEFT JOIN c2c_order_payees choice ON choice.order_id=o.id LEFT JOIN commands k ON k.uid=z.taker AND k.nonce=z.nonce
  LEFT JOIN c2c_operations op ON op.uid=z.taker AND op.nonce=z.nonce";
fn consistent(key: &hmac::Key, environment: &str, r: &SqliteRow) -> Result<bool> {
    let taker = r.get::<&str, _>("taker");
    let auth = Signer {
        key,
        scope: SCOPE,
        environment,
        owner: taker,
        session: r.get("session_binding"),
    };
    let Ok(t) = auth.open::<Terms>(r.get("proof")) else {
        return Ok(false);
    };
    let at = r.get::<i64, _>("accepted_ms");
    let party = |field: &str| r.get::<Option<&str>, _>(field);
    let method = party("payee").map(|id| Selection {
        id: id.into(),
        revision: r.get("revision"),
    });
    let ack = party("result").and_then(|s| serde_json::from_str::<Value>(s).ok());
    let Some(ack) = ack else { return Ok(false) };
    let buy = t.side == "buy";
    Ok(t.id == r.get::<&str, _>("quote_id")
        && t.bond > 0
        && t.quantity > 0
        && t.quantity % 100 == 0
        && t.price > 0
        && t.price % c2c_pricing::CENT == 0
        && party("ad") == Some(&t.ad)
        && party("listing") == Some(&t.listing)
        && r.get::<Option<i64>, _>("edition") == Some(t.edition)
        && party("side") == Some(if buy { "sell" } else { "buy" })
        && party(if buy { "seller" } else { "buyer" }) == Some(&t.merchant)
        && party(if buy { "buyer" } else { "seller" }) == Some(taker)
        && t.merchant != taker
        && matches!(t.side.as_str(), "buy" | "sell")
        && r.get::<Option<i64>, _>("minutes") == Some(t.minutes)
        && r.get::<Option<i64>, _>("deadline")
            .zip(r.get::<Option<i64>, _>("created"))
            .is_some_and(|(d, c)| c >= at / 1000 && d.checked_sub(c) == Some(t.minutes * 60))
        && t.expires.checked_sub(t.issued) == Some(crate::c2c_express::LIFETIME_MS)
        && (t.issued..t.expires).contains(&at)
        && r.get::<Option<i64>, _>("quantity") == Some(t.quantity)
        && r.get::<Option<i64>, _>("fiat") == Some(t.fiat)
        && r.get::<Option<i64>, _>("booked_price") == Some(t.price)
        && p2p::fiat_amount(t.quantity, t.price).ok() == Some(t.fiat)
        && matches!(t.unit.as_str(), "CNY" | "USDT")
        && t.requested == if t.unit == "CNY" { t.fiat } else { t.quantity }
        && party("method")
            == Some(if t.channel.is_empty() {
                "转账"
            } else {
                sandbox::name(&t.channel)?
            })
        && payment_tag(key, &t.id, party("payinfo").unwrap_or(""), method.as_ref())? == t.receiving
        && party("action") == Some("create")
        && party("actor") == Some(taker)
        && party("operation") == Some("create")
        && party("target") == Some(&t.ad)
        && party("recorded_order") == Some(r.get("order_id"))
        && ack["id"] == r.get::<&str, _>("order_id")
        && ack["floatingPrice"] == json!(t.floating)
        && ack["remarks"] == json!(t.remarks)
        && ack["fiat"] == fmt(t.fiat)
        && ack["offerQuote"] == t.receipt(at))
}
pub async fn inspect(c: &mut SqliteConnection, emit: &mut impl FnMut(Value)) -> Result<(i64, i64)> {
    if !sqlx::query_scalar::<_, bool>(HAS_TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        let miss: bool = sqlx::query_scalar(EVIDENCE).fetch_one(c).await?;
        if miss {
            emit(json!({"checks":["selected_offer_schema"]}));
        }
        return Ok((0, i64::from(miss)));
    }
    let raw: Vec<u8> = sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
        .fetch_one(&mut *c)
        .await?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &raw);
    let environment = crate::ledger::environment_name(
        sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut *c)
            .await?,
    )?;
    let mut n = 0;
    let mut differences = 0;
    let mut rows = sqlx::query(ROWS).fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        n += 1;
        if !consistent(&key, environment, &r)? {
            differences += 1;
            emit(
                json!({"user":r.get::<&str,_>("taker"),"order":r.get::<&str,_>("order_id"),"checks":["selected_offer_terms"]}),
            );
        }
    }
    drop(rows);
    let mut rows=sqlx::query("SELECT k.uid,json_extract(k.result,'$.id') id FROM commands k WHERE json_type(k.result,'$.offerQuote.id')='text'
       AND NOT EXISTS(SELECT 1 FROM c2c_offer_receipts z WHERE z.quote_id=json_extract(k.result,'$.offerQuote.id') AND z.nonce=k.nonce AND z.taker=k.uid)").fetch(c);
    while let Some(r) = rows.try_next().await? {
        differences += 1;
        emit(
            json!({"user":r.get::<&str,_>("uid"),"order":r.get::<Option<&str>,_>("id"),"checks":["missing_selected_offer"]}),
        );
    }
    Ok((n, differences))
}
pub async fn receipt(c: &mut SqliteConnection, app: &App, order: &str) -> Result<Option<Value>> {
    let row=sqlx::query("SELECT taker,session_binding,proof,accepted_ms,quote_id FROM c2c_offer_receipts WHERE order_id=?").bind(order).fetch_optional(c).await?;
    let Some(r) = row else { return Ok(None) };
    let t: Terms = signer(app, r.get("taker"), r.get("session_binding")).open(r.get("proof"))?;
    ensure(t.id == r.get::<&str, _>("quote_id"), "订单与原报价不一致")?;
    Ok(Some(t.receipt(r.get("accepted_ms"))))
}
