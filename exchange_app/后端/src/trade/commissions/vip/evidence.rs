//! Recompute membership from source fills in sequence order. Do not trust the
//! saved rolling prefixes, tier, fee currency or either side of the refund.
use super::*;
use futures_util::TryStreamExt;
use std::collections::{BTreeMap, VecDeque};

const INVALID:&str="SELECT EXISTS(SELECT 1 FROM vip_policies p LEFT JOIN users u ON u.id=p.actor
 WHERE u.role IS NOT 'admin' OR p.version<>1 OR p.active=COALESCE((SELECT active FROM vip_policies WHERE seq<p.seq ORDER BY seq DESC LIMIT 1),0)
 OR (p.after_fill<>0 AND NOT EXISTS(SELECT 1 FROM fills WHERE seq=p.after_fill))
 OR p.after_fill<COALESCE((SELECT after_fill FROM vip_policies WHERE seq<p.seq ORDER BY seq DESC LIMIT 1),0)
 OR (SELECT COUNT(*) FROM audit a WHERE a.actor=p.actor AND a.action='set_vip_program' AND a.target=CAST(p.seq AS TEXT)
     AND a.reason=CASE p.active WHEN 1 THEN 'enable' ELSE 'pause' END)<>1)
 OR EXISTS(SELECT 1 FROM audit a WHERE action='set_vip_program' AND NOT EXISTS(SELECT 1 FROM vip_policies p WHERE p.seq=CAST(a.target AS INTEGER) AND a.actor=p.actor))
 OR EXISTS(SELECT 1 FROM trade_fill_fees f LEFT JOIN bnb_fee_fills b ON b.fill_seq=f.fill_seq AND b.order_id=f.order_id
 LEFT JOIN vip_entries v ON v.fill_seq=f.fill_seq AND v.order_id=f.order_id
 WHERE f.fill_seq>(SELECT MIN(after_fill) FROM vip_policies) AND (f.paid>0 OR b.state='applied')
 AND v.policy IS NOT (SELECT CASE WHEN active=1 THEN seq END FROM vip_policies WHERE after_fill<f.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1))
 OR EXISTS(SELECT 1 FROM vip_entries v LEFT JOIN trade_fill_fees t ON t.fill_seq=v.fill_seq AND t.order_id=v.order_id
 LEFT JOIN fills f ON f.seq=v.fill_seq LEFT JOIN orders o ON o.id=v.order_id LEFT JOIN vip_rebates r ON r.id=v.id
 LEFT JOIN bnb_fee_fills b ON b.fill_seq=v.fill_seq AND b.order_id=v.order_id
 LEFT JOIN xlan_settlements x ON x.fill_seq=v.fill_seq AND x.order_id=v.order_id
 LEFT JOIN movements a ON a.seq=r.payout LEFT JOIN movements d ON d.seq=r.debit
 WHERE t.order_id IS NULL OR o.uid IS NOT v.uid OR f.symbol IS NOT o.symbol OR f.venue IS NOT o.venue
 OR v.order_id IS NOT CASE WHEN o.side='buy' THEN f.buy ELSE f.sell END
 OR (t.paid=0 AND b.state IS NOT 'applied') OR (b.state IS 'pending')<>(r.id IS NULL)
 OR v.xlan<>COALESCE((SELECT s.before_amount+s.delta FROM xlan_settlements s WHERE s.uid=v.uid AND s.fill_seq<v.fill_seq ORDER BY s.fill_seq DESC LIMIT 1),0)
 OR (r.id IS NOT NULL AND (r.asset IS NOT CASE WHEN b.state='applied' THEN 'BNB' WHEN f.venue='spot' AND o.side='buy' THEN o.symbol ELSE 'USDT' END
 OR r.basis IS NOT CASE WHEN b.state='applied' THEN b.bnb ELSE t.paid-COALESCE(x.refund,0) END
 OR r.at_ms IS NOT MAX(v.at_ms,COALESCE(b.settled_ms,v.at_ms))
 OR (r.refund>0 AND (a.uid IS NOT v.uid OR a.wallet<>'funding' OR a.ref<>r.id OR a.reason<>'VIP成交返费' OR a.asset<>r.asset
 OR a.free_delta<>r.refund OR a.held_delta<>0 OR d.uid IS NOT '@reserve' OR d.wallet<>'commissions' OR d.ref<>r.id OR d.reason<>'平台退回VIP手续费'
 OR d.asset<>r.asset OR d.free_delta<>-r.refund OR d.held_delta<>0 OR d.seq>=a.seq)))))
 OR EXISTS(SELECT 1 FROM vip_rebates r WHERE NOT EXISTS(SELECT 1 FROM vip_entries v WHERE v.id=r.id))
 OR EXISTS(SELECT 1 FROM movements m LEFT JOIN vip_rebates r ON r.id=m.ref WHERE (m.reason IN('VIP成交返费','平台退回VIP手续费') OR r.id IS NOT NULL)
 AND (r.id IS NULL OR (m.seq IS NOT r.payout AND m.seq IS NOT r.debit)))";
const POLICY: &str = "SELECT json_array(p.seq,p.active,p.after_fill,p.at_ms,c.fingerprint,c.result) FROM vip_policies p LEFT JOIN commands c ON c.uid=p.actor AND c.nonce=p.nonce ORDER BY p.seq";
const RECORDS:&str="SELECT json_array(v.uid,f.created*1000+f.subsecond_ms,f.venue,f.price,f.quantity,v.at_ms,v.volume,v.spot_total,v.perp_total,v.spot_window,v.perp_window,v.xlan,v.tier,r.asset,r.basis,r.refund)
 FROM vip_entries v JOIN fills f ON f.seq=v.fill_seq LEFT JOIN vip_rebates r ON r.id=v.id ORDER BY v.uid,v.fill_seq";
#[derive(Default)]
struct Audit {
    prior: i64,
    owner: String,
    time: i64,
    total: [i128; 2],
    rolling: [i128; 2],
    queue: VecDeque<(i64, usize, i128)>,
    count: usize,
    paid: usize,
    totals: BTreeMap<String, i128>,
}
impl Audit {
    fn change(&mut self, s: &str) -> bool {
        let Ok((seq, active, bound, at, hash, result)) =
            serde_json::from_str::<(i64, i64, i64, i64, String, String)>(s)
        else {
            return false;
        };
        let body =
            json!({"kind":ACTION,"version":1,"active":active==1,"expected":self.prior.to_string()});
        self.prior = seq;
        hash==digest(body.to_string().as_bytes()) && result==json!({"active":active==1,"version":1,"afterFill":bound.to_string(),"revision":seq.to_string(),"atMs":at}).to_string().as_str()
    }
    fn record(&mut self, s: &str) -> bool {
        type Fact = (
            String,
            i64,
            String,
            i64,
            i64,
            i64,
            i64,
            String,
            String,
            String,
            String,
            i64,
            usize,
            Option<String>,
            Option<i64>,
            Option<i64>,
        );
        let Ok((
            uid,
            matched,
            market,
            p,
            q,
            at,
            net,
            st,
            pt,
            sw,
            pw,
            held,
            level,
            coin,
            base,
            refund,
        )) = serde_json::from_str::<Fact>(s)
        else {
            return false;
        };
        self.count += 1;
        if self.owner != uid {
            self.owner = uid;
            self.queue.clear();
            self.total = [0; 2];
            self.rolling = [0; 2];
            self.time = 0;
        }
        self.time = self.time.max(matched);
        if at != self.time
            || matched <= WINDOW
            || net <= 0
            || p <= 0
            || q <= 0
            || i128::from(net) != i128::from(p) * i128::from(q) / i128::from(SCALE)
        {
            return false;
        }
        while self
            .queue
            .front()
            .is_some_and(|(ms, _, _)| *ms <= at - WINDOW)
        {
            let (_, k, n) = self.queue.pop_front().unwrap();
            self.rolling[k] -= n;
        }
        if sw != self.rolling[0].to_string()
            || pw != self.rolling[1].to_string()
            || tier(self.rolling, held) != level
        {
            return false;
        }
        let side = usize::from(market == "perp");
        self.total[side] += i128::from(net);
        self.rolling[side] += i128::from(net);
        self.queue.push_back((at, side, i128::from(net)));
        if st != self.total[0].to_string() || pt != self.total[1].to_string() {
            return false;
        }
        match (coin, base, refund) {
            (Some(a), Some(b), Some(n))
                if b > 0 && i128::from(n) == i128::from(b) * i128::from(LEVELS[level].3) / 100 =>
            {
                if n > 0 {
                    self.paid += 1;
                    *self.totals.entry(a).or_default() += i128::from(n);
                }
                true
            }
            (None, None, None) => true,
            _ => false,
        }
    }
}
pub fn ledger(db: &rusqlite::Connection) -> Result<(i64, bool)> {
    if db.query_row(SCHEMA, [], |r| r.get::<_, i64>(0))? != 3 {
        return Ok((
            0,
            db.query_row(SCHEMA, [], |r| r.get::<_, i64>(0))? == 0
                && !db.query_row(USED, [], |r| r.get::<_, bool>(0))?,
        ));
    }
    let mut a = Audit::default();
    let mut ok = !db.query_row(INVALID, [], |r| r.get::<_, bool>(0))?;
    for sql in [POLICY, RECORDS] {
        let mut stmt = db.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let s = r.get::<_, String>(0)?;
            ok &= if sql == POLICY {
                a.change(&s)
            } else {
                a.record(&s)
            };
        }
    }
    Ok((a.paid as i64, ok))
}
pub async fn inspect(
    c: &mut SqliteConnection,
    treasury: &mut BTreeMap<String, i128>,
) -> Result<(Value, bool)> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n != 3 {
        return Ok((
            Value::Null,
            n == 0 && !sqlx::query_scalar::<_, bool>(USED).fetch_one(c).await?,
        ));
    }
    let mut a = Audit::default();
    let mut ok = !sqlx::query_scalar::<_, bool>(INVALID)
        .fetch_one(&mut *c)
        .await?;
    for sql in [POLICY, RECORDS] {
        let mut rows = sqlx::query_scalar::<_, String>(sql).fetch(&mut *c);
        while let Some(s) = rows.try_next().await? {
            ok &= if sql == POLICY {
                a.change(&s)
            } else {
                a.record(&s)
            };
        }
    }
    for (coin, v) in &a.totals {
        *treasury.entry(coin.clone()).or_default() -= v;
    }
    Ok((
        json!({"entries":a.count,"credits":a.paid,"refunds":a.totals.iter().map(|(k,v)|json!({"asset":k,"amount":fmt_wide(*v)})).collect::<Vec<_>>()}),
        ok,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prior_fill_same_millisecond_and_exact_window_boundary() {
        let mut a = Audit::default();
        let n = SCALE * 1000;
        let at = 1_700_000_000_000i64;
        let fact = |ms: i64, k: i64, prior: i64, l: i64| {
            json!([
                "user",
                ms,
                "spot",
                2000 * SCALE,
                SCALE / 2,
                ms,
                n,
                (k * n).to_string(),
                "0",
                (prior * n).to_string(),
                "0",
                SCALE / 20,
                l,
                "USDT",
                100,
                5 * l
            ])
            .to_string()
        };
        assert!(a.record(&fact(at, 1, 0, 0)));
        assert!(a.record(&fact(at, 2, 1, 1)));
        assert!(a.record(&fact(at + WINDOW - 1, 3, 2, 1)));
        assert!(a.record(&fact(at + WINDOW, 4, 1, 1)));
        assert!(a.record(&fact(at + 2 * WINDOW, 5, 0, 0)));
    }
}
