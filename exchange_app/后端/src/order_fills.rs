use crate::core::*;
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

pub(crate) const ACCOUNT_COLUMNS: &str = "f.seq,f.price,f.quantity,f.venue,f.symbol,f.taker_side,
    f.created*1000+COALESCE(f.subsecond_ms,0) at_ms,o.id,o.wallet,o.side,
    x.paid,x.waived,x.revision,s.maker_ppm,s.taker_ppm,bp.*,xl.id xlan_id,xl.status xlan_status,xl.delta xlan_delta,xl.refund xlan_refund,ve.id vip_id,ve.tier vip_level,vr.asset vip_asset,vr.refund vip_refund,ia.id invite_id,ia.asset invite_asset,ia.reason invite_reason,ia.friend invite_amount,ia.share invite_pct";
pub(crate) const ACCOUNT_SOURCE: &str = " FROM account_ticks t
    CROSS JOIN fills f ON f.seq=t.seq
    CROSS JOIN orders o ON o.id=CASE t.side WHEN 'buy' THEN f.buy ELSE f.sell END AND o.uid=t.uid";
pub(crate) const ACCOUNT_FEES: &str =
    " LEFT JOIN trade_fill_fees x ON x.fill_seq=f.seq AND x.order_id=o.id
    LEFT JOIN trade_fee_schedules s ON s.seq=x.revision
    LEFT JOIN bnb_fee_proofs bp ON bp.bnb_fill=f.seq AND bp.bnb_order=o.id
    LEFT JOIN xlan_settlements xl ON xl.fill_seq=f.seq AND xl.order_id=o.id AND xl.uid=o.uid
    LEFT JOIN vip_entries ve ON ve.fill_seq=f.seq AND ve.order_id=o.id AND ve.uid=o.uid
    LEFT JOIN vip_rebates vr ON vr.id=ve.id
    LEFT JOIN invite_awards ia ON ia.fill_seq=f.seq AND ia.order_id=o.id AND ia.guest=o.uid";
pub(crate) const ACCOUNT_CLOSE_COLUMNS: &str = ",o.intent,f.subsecond_ms,
    CASE WHEN o.intent='close' THEN (SELECT CASE o.side WHEN 'sell' THEN k.pnl ELSE -k.pnl END
        FROM perp_close_receipts r JOIN contracts k ON k.id=r.settled
        WHERE r.fill_seq=f.seq AND r.order_id=o.id AND r.uid=t.uid) END realized_pnl";

pub(crate) fn account_execution(row: &sqlx::sqlite::SqliteRow) -> Value {
    let mut fill = describe(row, row.get("side"));
    fill["order"] = json!(row.get::<&str, _>("id"));
    for field in ["side", "symbol", "wallet"] {
        fill[field] = json!(row.get::<&str, _>(field));
    }
    fill
}

pub(crate) fn account_detail(r: &sqlx::sqlite::SqliteRow) -> Value {
    let mut fill = account_execution(r);
    fill["intent"] = json!(r.get::<&str, _>("intent"));
    fill["venue"] = json!(r.get::<&str, _>("venue"));
    fill["precision"] = json!(if r.get::<Option<i64>, _>("subsecond_ms").is_some() {
        "ms"
    } else {
        "s"
    });
    fill["realizedPnl"] = json!(r.get::<Option<i64>, _>("realized_pnl").map(fmt));
    fill
}

#[derive(Default, Clone, Copy)]
pub struct Totals {
    through: i64,
    count: i64,
    quantity: i64,
    weighted: i128,
    quote_amount: i128,
}
impl Totals {
    fn add(&mut self, seq: i64, price: i64, quantity: i64) -> Result<()> {
        ensure(
            (1..=MAX_FIXED).contains(&price) && (1..=MAX_FIXED - self.quantity).contains(&quantity),
            "累计成交数量或成交价异常",
        )?;
        let value = i128::from(price) * i128::from(quantity);
        self.weighted += value;
        self.quote_amount += value / i128::from(SCALE);
        self.quantity += quantity;
        self.count += 1;
        self.through = seq;
        Ok(())
    }
    fn report(self) -> Value {
        let size = i128::from(self.quantity);
        let average = (size > 0).then(|| fmt_wide((self.weighted + size / 2) / size));
        json!({"count":self.count.to_string(),"quantity":fmt(self.quantity),"quoteAmount":fmt_wide(self.quote_amount),
            "averagePrice":average,"quoteAsset":"USDT"})
    }
}

/// Fills are immutable. A receipt may see an older SQLite snapshot than a parallel reader.
/// Cache only totals that agree with the order in the same read transaction.
pub async fn summary(
    app: &App,
    c: &mut SqliteConnection,
    order: &str,
    side: &str,
    filled: i64,
) -> Result<Option<Value>> {
    if filled == 0 {
        return Ok(Some(Totals::default().report()));
    }
    let cached = app.fill_totals.get(order).await.unwrap_or_default();
    if cached.quantity == filled {
        return Ok(Some(cached.report()));
    }
    let mut total = if cached.quantity < filled {
        cached
    } else {
        Totals::default()
    };
    let col = if side == "buy" { "buy" } else { "sell" };
    let sql = format!("SELECT seq,price,quantity FROM fills WHERE {col}=? AND seq>? ORDER BY seq");
    let mut rows = sqlx::query_as::<_, (i64, i64, i64)>(&sql)
        .bind(order)
        .bind(total.through)
        .fetch(c);
    while let Some((seq, price, size)) = rows.try_next().await? {
        total.add(seq, price, size)?;
    }
    if total.quantity != filled {
        return Ok(None);
    }
    if cached.quantity < filled {
        app.fill_totals.insert(order.to_owned(), total).await;
    }
    Ok(Some(total.report()))
}

pub(crate) fn describe(r: &sqlx::sqlite::SqliteRow, side: &str) -> Value {
    let price: i64 = r.get("price");
    let size: i64 = r.get("quantity");
    let amount = i128::from(price) * i128::from(size) / i128::from(SCALE);
    let role = r
        .get::<Option<&str>, _>("taker_side")
        .map(|t| if t == side { "taker" } else { "maker" });
    let mut v = json!({
        "seq":r.get::<i64,_>("seq").to_string(), "price":fmt(price), "quantity":fmt(size),
        "amount":fmt_wide(amount), "atMs":r.get::<i64,_>("at_ms"), "role":role
    });
    if let Some(rev) = r.get::<Option<i64>, _>("revision") {
        let asset = crate::trade::commissions::asset_for(r.get("venue"), side, r.get("symbol"));
        v["commission"] = json!({"asset":asset,
                    "ratePpm":r.get::<i64,_>(if role==Some("maker"){"maker_ppm"}else{"taker_ppm"}),
                    "paid":fmt(r.get("paid")),"waived":fmt(r.get("waived")),"revision":rev.to_string()});
        crate::trade::commissions::vip::attach(r, &mut v["commission"]);
        crate::invite::attach(r, &mut v["commission"]);
        crate::trade::commissions::xlan::attach(r, &mut v["commission"]);
        crate::trade::commissions::bnb::attach(r, &mut v["commission"], asset, r.get("venue"));
    }
    v
}

/// Loaded after the caller has verified ownership of the order and its parent record.
pub async fn page(
    c: &mut SqliteConnection,
    order: &str,
    side: &str,
    after: i64,
    through: i64,
    before: Option<i64>,
    limit: usize,
) -> Result<(Vec<Value>, Option<String>)> {
    ensure((1..=100).contains(&limit), "每页 1 至 100 笔")?;
    let col = if side == "buy" { "buy" } else { "sell" };
    let last = match before {
        Some(cursor) => {
            ensure(cursor > after && cursor <= through, "成交分页位置无效")?;
            let exists: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(SELECT 1 FROM fills WHERE seq=? AND {col}=?)"
            ))
            .bind(cursor)
            .bind(order)
            .fetch_one(&mut *c)
            .await?;
            ensure(exists, "成交分页位置无效")?;
            cursor - 1
        }
        None => through,
    };
    let sql = format!(
        "SELECT f.seq,f.price,f.quantity,f.venue,f.symbol,f.taker_side,f.created*1000+COALESCE(f.subsecond_ms,0) at_ms,
          o.intent,x.paid,x.waived,x.revision,s.maker_ppm,s.taker_ppm,bp.*,xl.id xlan_id,xl.status xlan_status,xl.delta xlan_delta,xl.refund xlan_refund,ve.id vip_id,ve.tier vip_level,vr.asset vip_asset,vr.refund vip_refund,ia.id invite_id,ia.asset invite_asset,ia.reason invite_reason,ia.friend invite_amount,ia.share invite_pct FROM fills f JOIN orders o ON o.id=f.{col}
          LEFT JOIN trade_fill_fees x ON x.fill_seq=f.seq AND x.order_id=f.{col}
          LEFT JOIN trade_fee_schedules s ON s.seq=x.revision
          LEFT JOIN bnb_fee_proofs bp ON bp.bnb_fill=f.seq AND bp.bnb_order=o.id
    LEFT JOIN xlan_settlements xl ON xl.fill_seq=f.seq AND xl.order_id=o.id AND xl.uid=o.uid
    LEFT JOIN vip_entries ve ON ve.fill_seq=f.seq AND ve.order_id=o.id AND ve.uid=o.uid
    LEFT JOIN vip_rebates vr ON vr.id=ve.id
    LEFT JOIN invite_awards ia ON ia.fill_seq=f.seq AND ia.order_id=o.id AND ia.guest=o.uid
          WHERE f.{col}=? AND f.seq>? AND f.seq<=? ORDER BY f.seq DESC LIMIT ?"
    );
    let rows = sqlx::query(&sql)
        .bind(order)
        .bind(after)
        .bind(last)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *c)
        .await?;
    let mut items: Vec<Value> = rows.iter().take(limit).map(|r| describe(r, side)).collect();
    if rows.first().is_some_and(|r| {
        r.get::<&str, _>("venue") == "perp" && r.get::<&str, _>("intent") == "close"
    }) {
        crate::perp_close::enrich(c, order, &mut items).await?;
    }
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok((items, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_amounts_above_i64_and_half_atoms_in_a_weighted_average() {
        let mut largest = Totals::default();
        largest.add(1, MAX_FIXED, MAX_FIXED).unwrap();
        let r = largest.report();
        assert_eq!(r["averagePrice"], "1000000000");
        assert_eq!(r["quoteAmount"], "1000000000000000000");
        assert!(largest.add(2, SCALE, 1).is_err());
        let mut half = Totals::default();
        half.add(1, 100 * SCALE, SCALE).unwrap();
        half.add(2, 100 * SCALE + 1, SCALE).unwrap();
        assert_eq!(half.report()["averagePrice"], "100.00000001");
    }
}
