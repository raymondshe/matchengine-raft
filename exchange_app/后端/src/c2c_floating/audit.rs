use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub async fn inspect(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64, i64)> {
    let tables: i64 = sqlx::query_scalar(super::TABLES).fetch_one(&mut *c).await?;
    if tables != 6 {
        let missing = tables != 0
            || sqlx::query_scalar::<_, bool>(super::EVIDENCE)
                .fetch_one(c)
                .await?;
        if missing {
            emit(json!({"checks":["floating_schema"]}));
        }
        return Ok((0, 0, 0, i64::from(missing)));
    }
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT COUNT(*) FROM c2c_price_samples),(SELECT COUNT(*) FROM c2c_float_ads WHERE online=1),(SELECT COUNT(*) FROM c2c_float_orders)").fetch_one(&mut *c).await?;
    let mut bad = 0;
    let mut rows=sqlx::query("SELECT f.ad item,'floating_ad' flag FROM c2c_float_ads f LEFT JOIN ads a ON a.id=f.ad
      LEFT JOIN c2c_price_samples s ON s.asof=f.applied LEFT JOIN c2c_price_samples init ON init.asof=f.opened
      WHERE s.asof IS NULL OR init.asof IS NULL OR a.id IS NULL OR a.active<>f.online OR a.price<>(s.rate*f.bps+5000000000)/10000000000*1000000
      UNION ALL SELECT h.ad,'floating_ad_history' FROM c2c_ad_changes h JOIN c2c_float_ads f ON f.ad=h.ad
      LEFT JOIN c2c_float_change_rates r ON r.listing=h.listing AND r.revision=h.revision LEFT JOIN c2c_price_samples s ON s.asof=r.sample
      WHERE s.asof IS NULL OR r.sample<f.opened OR s.asof>h.at_ms/1000 OR h.price<>(s.rate*f.bps+5000000000)/10000000000*1000000
      UNION ALL SELECT o.id,'floating_order' FROM p2p_orders o JOIN c2c_float_ads f ON f.ad=o.ad
      LEFT JOIN c2c_float_orders p ON p.order_id=o.id LEFT JOIN c2c_price_samples q ON q.asof=p.quoted LEFT JOIN c2c_price_samples h ON h.asof=p.accepted
      LEFT JOIN c2c_order_events e ON e.seq=(SELECT min(i.seq) FROM c2c_order_events i WHERE i.order_id=o.id)
      LEFT JOIN c2c_express_orders x ON x.order_id=o.id LEFT JOIN c2c_offer_receipts z ON z.order_id=o.id
      WHERE p.ad IS NOT o.ad OR q.asof IS NULL OR h.asof IS NULL OR q.source<>h.source OR q.asof>h.asof OR h.asof>p.at OR p.at>=q.asof+180
        OR o.created<>p.at OR (x.order_id IS NULL)=(z.order_id IS NULL)
        OR e.price IS NOT ((q.rate*f.bps+5000000000)/10000000000*1000000) OR e.price IS NOT ((h.rate*f.bps+5000000000)/10000000000*1000000)
      UNION ALL SELECT p.order_id,'floating_order' FROM c2c_float_orders p LEFT JOIN p2p_orders o ON o.id=p.order_id WHERE p.ad IS NOT o.ad
      UNION ALL SELECT c.ad,'floating_ad_history' FROM c2c_float_change_rates r JOIN c2c_ad_changes c ON c.listing=r.listing AND c.revision=r.revision
        WHERE NOT EXISTS(SELECT 1 FROM c2c_float_ads f WHERE f.ad=c.ad)
      UNION ALL SELECT json_extract(k.result,'$.id'),'floating_ad' FROM commands k WHERE json_type(k.result,'$.floatingPrice')='object'
        AND NOT EXISTS(SELECT 1 FROM c2c_float_ads f WHERE f.ad=json_extract(k.result,'$.id'))
        AND NOT EXISTS(SELECT 1 FROM c2c_float_orders o WHERE o.order_id=json_extract(k.result,'$.id'))").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        bad += 1;
        emit(json!({"target":r.get::<Option<&str>,_>("item"),"checks":[r.get::<&str,_>("flag")]}));
    }
    drop(rows);
    let mut priced = sqlx::query(super::ORDER_PRICE).fetch(c);
    while let Some(row) = priced.try_next().await? {
        if super::checked_receipt(&row).is_none() {
            bad += 1;
            emit(
                json!({"order":row.get::<&str,_>("order_id"),"checks":["floating_order_receipt"]}),
            );
        }
    }
    Ok((counts.0, counts.1, counts.2, bad))
}
