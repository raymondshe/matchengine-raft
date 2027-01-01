//! Signed perpetual quotes use the same fill, commission and settlement arithmetic.
use super::*;
use serde::Serialize;
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Leg {
    pub(super) count: i64,
    pub(super) quote: String,
    pub(super) average: String,
    pub(super) best: String,
    pub(super) worst: String,
    pub(super) margin: String,
    pub(super) pnl: String,
    pub(super) fee: String,
    pub(super) waived: String,
    pub(super) bnb_fee: String,
    pub(super) xlan_delta: String,
    pub(super) xlan_refund: String,
    pub(super) vip_usdt: String,
    pub(super) vip_bnb: String,
    pub(super) levels: String,
}
pub(super) async fn tip(c: &mut SqliteConnection, uid: &str) -> Result<String> {
    let n:i64=sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=? AND wallet='futures' AND asset='USDT'").bind(uid).fetch_one(c).await?;
    Ok(n.to_string())
}
// Keep the original price/size breakdown in the signature without quoting
// private maker identifiers or exposing tentative order and movement IDs.
pub(super) const FILLS:&str="SELECT f.seq,f.price,f.quantity,COALESCE(t.paid,0) fee,COALESCE(t.waived,0) waived,
 CASE WHEN b.state='applied' THEN b.bnb ELSE 0 END bnb,COALESCE(x.delta,0) token,COALESCE(x.refund,0) offset_x,
 CASE WHEN r.asset='USDT' THEN r.refund ELSE 0 END vu,CASE WHEN r.asset='BNB' THEN r.refund ELSE 0 END vb,
 CASE o.side WHEN 'sell' THEN k.long_margin ELSE k.short_margin END margin,
 CASE o.side WHEN 'sell' THEN k.pnl ELSE -k.pnl END pnl
 FROM orders o JOIN fills f ON (f.buy=o.id OR f.sell=o.id)
 LEFT JOIN trade_fill_fees t ON t.fill_seq=f.seq AND t.order_id=o.id
 LEFT JOIN bnb_fee_fills b ON b.fill_seq=f.seq AND b.order_id=o.id
 LEFT JOIN xlan_settlements x ON x.fill_seq=f.seq AND x.order_id=o.id
 LEFT JOIN vip_entries v ON v.fill_seq=f.seq AND v.order_id=o.id
 LEFT JOIN vip_rebates r ON r.id=v.id
 LEFT JOIN perp_close_receipts p ON p.fill_seq=f.seq AND p.order_id=o.id
 LEFT JOIN contracts k ON k.id=p.settled
 WHERE o.id=?1 AND f.taker_side=o.side AND f.symbol=o.symbol AND f.venue='perp' ORDER BY f.seq";
#[derive(Default)]
pub(super) struct Sums {
    pub(super) trades: Vec<(i64, i64)>,
    qty: i128,
    weight: i128,
    cash: i128,
    margin: i128,
    pnl: i128,
    fees: [i128; 7],
}
pub(super) const COLUMNS: [&str; 7] = ["fee", "waived", "bnb", "token", "offset_x", "vu", "vb"];
impl Sums {
    pub(super) fn add(
        &mut self,
        p: i64,
        q: i64,
        margin: i64,
        pnl: i64,
        fees: [i64; 7],
        bounds: (i64, i64),
    ) -> Result<()> {
        ensure(
            (bounds.0..=bounds.1).contains(&p) && q > 0 && margin > 0,
            "成交超出确认范围，请重新试算",
        )?;
        self.trades.push((p, q));
        self.qty += i128::from(q);
        self.weight += i128::from(p) * i128::from(q);
        self.cash += i128::from(notional(q, p)?);
        self.margin += i128::from(margin);
        self.pnl += i128::from(pnl);
        for (i, x) in fees.into_iter().enumerate() {
            self.fees[i] += i128::from(x);
        }
        Ok(())
    }
    pub(super) fn finish(self, q: i64) -> Result<Leg> {
        ensure(
            self.qty == i128::from(q) && q > 0 && (1..=64).contains(&self.trades.len()),
            "盘口深度不足，无法全额反手",
        )?;
        let [
            fee,
            waived,
            bnb_fee,
            xlan_delta,
            xlan_refund,
            vip_usdt,
            vip_bnb,
        ] = self.fees.map(fmt_wide);
        Ok(Leg {
            count: self.trades.len() as i64,
            quote: fmt_wide(self.cash),
            average: fmt_wide((self.weight + self.qty / 2) / self.qty),
            best: fmt(self.trades[0].0),
            worst: fmt(self.trades.last().unwrap().0),
            margin: fmt_wide(self.margin),
            pnl: fmt_wide(self.pnl),
            fee,
            waived,
            bnb_fee,
            xlan_delta,
            xlan_refund,
            vip_usdt,
            vip_bnb,
            levels: digest(json!(self.trades).to_string().as_bytes()),
        })
    }
}
pub(super) fn signed(n: &str) -> Result<i128> {
    if let Some(v) = n.strip_prefix('-') {
        Ok(-i128::from(decimal_atoms(v)?))
    } else {
        Ok(i128::from(decimal_atoms(n)?))
    }
}
const TICK: i64 = 1_000_000;
pub(super) fn price_limits(mark: i64, band_bps: i64) -> Result<(i64, i64)> {
    ensure(
        matches!(band_bps, 50 | 100 | 300 | 500 | 1000),
        "请选择有效的价格保护范围",
    )?;
    ensure((1..=MAX_FIXED).contains(&mark), "标记价无效")?;
    let delta = mul(mark, band_bps, 10000)?;
    let low = (mark - delta + TICK - 1) / TICK * TICK;
    let high = (mark + delta).min(MAX_FIXED) / TICK * TICK;
    ensure(low > 0 && high >= low, "保护范围内没有有效价格档位")?;
    Ok((low, high))
}
