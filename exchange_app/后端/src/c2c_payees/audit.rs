use super::*;
use futures_util::TryStreamExt;

pub async fn inspect(
    c: &mut SqliteConnection,
    emit: &mut impl FnMut(Value),
) -> Result<(i64, i64, i64)> {
    let methods: i64 =
        sqlx::query_scalar("SELECT count(*) FROM c2c_payees WHERE removed_ms IS NULL")
            .fetch_one(&mut *c)
            .await?;
    let mut errors = 0;
    let mut rows=sqlx::query("SELECT p.id ref,'payee_revision' issue FROM c2c_payees p LEFT JOIN commands d ON d.uid=p.owner AND d.nonce=p.removed_nonce
      WHERE p.revision<>(SELECT count(*) FROM c2c_payee_versions v WHERE v.method=p.id)
        OR NOT EXISTS(SELECT 1 FROM c2c_payee_versions v WHERE v.method=p.id AND v.revision=p.revision)
        OR (p.removed_ms IS NOT NULL AND (json_extract(d.result,'$.paymentMethodAction') IS NOT 'remove' OR json_extract(d.result,'$.id') IS NOT p.id OR json_extract(d.result,'$.revision') IS NOT p.revision))
      UNION ALL SELECT v.method,'payee_authorization' FROM c2c_payee_versions v JOIN c2c_payees p ON p.id=v.method LEFT JOIN commands d ON d.uid=p.owner AND d.nonce=v.nonce
      WHERE json_extract(d.result,'$.id') IS NOT p.id OR json_extract(d.result,'$.revision') IS NOT v.revision OR json_extract(d.result,'$.channel') IS NOT p.channel
        OR json_extract(d.result,'$.paymentMethodAction') IS NOT CASE WHEN v.revision=1 THEN 'add' ELSE 'edit' END OR json_extract(d.result,'$.atMs') IS NOT v.at_ms
      UNION ALL SELECT x.ad,'ad_payee' FROM c2c_ad_payees x JOIN ads a ON a.id=x.ad JOIN c2c_ad_editions e ON e.ad=x.ad JOIN c2c_payees p ON p.id=x.method
      WHERE p.owner<>a.owner OR p.channel<>x.channel OR a.side<>'sell' OR (p.removed_ms IS NOT NULL AND e.state='online')
      UNION ALL SELECT o.id,'order_payee_missing' FROM c2c_ad_payees x JOIN p2p_orders o ON o.ad=x.ad JOIN c2c_payees p ON p.id=x.method
      WHERE o.method=CASE x.channel WHEN 'bank' THEN '银行卡' WHEN 'alipay' THEN '支付宝' ELSE '微信支付' END
      AND NOT EXISTS(SELECT 1 FROM c2c_order_payees s WHERE s.order_id=o.id AND s.method=p.id)").fetch(&mut *c);
    while let Some(r) = rows.try_next().await? {
        errors += 1;
        emit(json!({"reference":r.get::<&str,_>("ref"),"checks":[r.get::<&str,_>("issue")]}));
    }
    drop(rows);
    let mut orders = 0;
    let mut rows=sqlx::query("SELECT s.order_id,o.seller,o.method AS rail,o.payinfo,p.owner,p.channel,v.* FROM c2c_order_payees s
      JOIN p2p_orders o ON o.id=s.order_id JOIN c2c_payees p ON p.id=s.method JOIN c2c_payee_versions v ON v.method=s.method AND v.revision=s.revision").fetch(c);
    while let Some(r) = rows.try_next().await? {
        orders += 1;
        let f = Fields::from_row(&r);
        let rail: &str = r.get("channel");
        if r.get::<&str, _>("seller") != r.get::<&str, _>("owner")
            || sandbox::name(rail)? != r.get::<&str, _>("rail")
            || f.payinfo(rail)? != r.get::<&str, _>("payinfo")
            || (!f.qr.is_empty() && qr::validate(rail, &f.qr).is_err())
        {
            errors += 1;
            emit(json!({"order":r.get::<&str,_>("order_id"),"checks":["order_receiving_method"]}));
        }
    }
    Ok((methods, orders, errors))
}
