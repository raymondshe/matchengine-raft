//! Work only in integral lot steps. Allocation is stable for tied timestamps
//! and remainders, and never consumes the quantity backing a resting order.
use super::*;
#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Request {
    pub symbol: String,
    pub direction: String,
    pub allocation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity: Option<String>,
    pub band_bps: i64,
}
impl Request {
    pub fn long(&self) -> bool {
        self.direction == "long"
    }
    pub fn step(&self) -> i64 {
        trade::quantity_step("perp", &self.symbol)
    }
    pub fn validate(&self) -> Result<()> {
        ensure(
            BASES.contains(&self.symbol.as_str())
                && matches!(self.direction.as_str(), "long" | "short"),
            "请选择合约和方向",
        )?;
        ensure(
            matches!(
                self.allocation.as_str(),
                "oldest" | "newest" | "proportional"
            ),
            "请选择减仓顺序",
        )?;
        match (self.percent, &self.quantity) {
            (Some(1..=100), None) => (),
            (None, Some(q)) if q.len() <= 32 => {
                ensure(fixed(q)? % self.step() == 0, "数量须为 0.0001 的整数倍")?
            }
            _ => return Err(bad("请选择 1 至 100 的整数比例或填写减仓数量")),
        }
        price_limits(SCALE, self.band_bps)?;
        Ok(())
    }
    pub fn target(&self, available: i64) -> Result<i64> {
        self.validate()?;
        let step = self.step();
        let n = if let Some(q) = &self.quantity {
            fixed(q)?
        } else {
            mul(available / step, self.percent.unwrap(), 100)? * step
        };
        ensure(available > 0, "当前方向没有可平数量，请核对平仓挂单")?;
        ensure(n > 0, "减仓数量不足 0.0001，请提高比例")?;
        ensure(
            n <= available && n <= MAX_FIXED,
            "减仓数量超过可平数量或单笔上限",
        )?;
        Ok(n)
    }
}
// Largest remainder apportionment, oldest lot breaks ties. Results are in
// execution order. A zero-sized share never creates a command or fill.
pub(super) fn split(mode: &str, available: &[i64], target: i64) -> Result<Vec<(usize, i64)>> {
    let sum: i128 = available.iter().map(|&x| i128::from(x)).sum();
    ensure(
        target > 0 && i128::from(target) <= sum && available.iter().all(|&n| n >= 0),
        "可平数量有误",
    )?;
    let mut left = target;
    let mut plan = Vec::new();
    if mode == "proportional" {
        let mut shares = Vec::new();
        let mut tails = Vec::new();
        for (i, &n) in available.iter().enumerate() {
            let prod = i128::from(target) * i128::from(n);
            let q = (prod / sum) as i64;
            shares.push(q);
            left -= q;
            if prod % sum != 0 {
                tails.push((std::cmp::Reverse(prod % sum), i));
            }
        }
        tails.sort_unstable();
        for &(_, i) in tails.iter().take(left as usize) {
            shares[i] += 1;
            left -= 1;
        }
        plan.extend(shares.into_iter().enumerate().filter(|&(_, n)| n > 0));
    } else {
        for j in 0..available.len() {
            let i = if mode == "newest" {
                available.len() - j - 1
            } else {
                j
            };
            let q = left.min(available[i]);
            if q > 0 {
                plan.push((i, q));
                left -= q;
            }
            if left == 0 {
                break;
            }
        }
    }
    ensure(
        left == 0 && plan.len() <= MAX_ORDERS,
        "一次最多减 32 笔仓位，请减少数量或更换平仓顺序",
    )?;
    Ok(plan)
}

pub(super) struct Lot {
    pub contract: String,
    pub opened: i64,
    pub size: i64,
    pub entry: i64,
    pub margin: i64,
    pub available: i64,
    pub leverage: Option<i64>,
    pub stops: i64,
    pub guard: String,
    pub risk: bool,
    revision: Value,
}
pub(super) struct Group {
    pub lots: Vec<Lot>,
    pub size: i64,
    pub available: i64,
    pub margin: i128,
    pub average: i64,
    pub pnl: i128,
}
impl Group {
    pub fn revisions(&self) -> String {
        digest(
            json!(self.lots.iter().map(|l| &l.revision).collect::<Vec<_>>())
                .to_string()
                .as_bytes(),
        )
    }
    pub async fn load(
        c: &mut SqliteConnection,
        uid: &str,
        sym: &str,
        long: bool,
        mark: Option<i64>,
    ) -> Result<Self> {
        let owner = if long { "buyer" } else { "seller" };
        let sql=format!("SELECT c.id,c.created,c.entry,c.quantity,c.long_margin,c.short_margin,t.long_leverage,t.short_leverage,
          (SELECT COALESCE(SUM(o.remaining),0) FROM deadline_orders o WHERE o.contract_id=c.id AND o.uid=?1
           AND o.state='open' AND o.intent='close' AND (o.good_till_ms IS NULL OR o.good_till_ms>?3)) locked,
          (SELECT COUNT(*) FROM exit_plans e WHERE e.uid=?1 AND e.contract_id=c.id AND e.state='armed') stops,
          (SELECT MAX(e.seq) FROM exit_plans e WHERE e.uid=?1 AND e.contract_id=c.id) last_stop,
          r.mode guard, w.rule guard_id
          FROM contracts c LEFT JOIN position_margin_terms t ON t.contract_id=c.id
          LEFT JOIN perp_guard_watch w ON w.uid=?1 AND w.contract=c.id LEFT JOIN perp_guard_rules r ON r.seq=w.rule
          WHERE c.{owner}=?1 AND c.symbol=?2 AND c.state='open' ORDER BY c.created,c.rowid");
        let rows = sqlx::query(&sql)
            .bind(uid)
            .bind(sym)
            .bind(now_ms())
            .fetch_all(c)
            .await?;
        let mut lots = Vec::with_capacity(rows.len());
        let (mut size, mut available, mut margin, mut weight, mut pnl) =
            (0i64, 0i64, 0i128, 0i128, 0i128);
        let step = trade::quantity_step("perp", sym);
        for r in rows {
            let t = Terms::read(&r);
            let locked: i64 = r.get("locked");
            ensure(
                (0..=t.quantity).contains(&locked)
                    && (t.quantity - locked) % step == 0
                    && t.quantity > 0,
                "平仓挂单与仓位数量不符",
            )?;
            let id: String = r.get("id");
            let free = t.quantity - locked;
            let own = if long { t.long_margin } else { t.short_margin };
            let profit = trade::collateralized_pnl(
                t.quantity,
                mark.unwrap_or(t.entry) - t.entry,
                t.long_margin,
                t.short_margin,
            ) * if long { 1 } else { -1 };
            let lev = r.get(if long {
                "long_leverage"
            } else {
                "short_leverage"
            });
            let stops = r.get("stops");
            let revision = json!([
                id,
                t.entry,
                t.quantity,
                t.long_margin,
                t.short_margin,
                lev,
                locked,
                stops,
                r.get::<Option<i64>, _>("last_stop"),
                r.get::<Option<i64>, _>("guard_id")
            ]);
            size = size
                .checked_add(t.quantity)
                .ok_or_else(|| bad("合计持仓超出范围"))?;
            available += free;
            margin += i128::from(own);
            weight = weight
                .checked_add(i128::from(t.quantity) * i128::from(t.entry))
                .ok_or_else(|| bad("合计金额超出范围"))?;
            pnl += i128::from(profit);
            lots.push(Lot {
                contract: id,
                opened: r.get("created"),
                size: t.quantity,
                entry: t.entry,
                margin: own,
                available: free,
                leverage: lev,
                stops,
                guard: r
                    .get::<Option<String>, _>("guard")
                    .unwrap_or_else(|| "off".into()),
                revision,
                risk: mark.is_some_and(|m| t.triggered(m)),
            });
        }
        let average = ((weight + i128::from(size) / 2) / i128::from(size.max(1))) as i64;
        Ok(Self {
            lots,
            size,
            available,
            margin,
            average,
            pnl,
        })
    }
}
pub async fn groups(State(a): State<App>, h: HeaderMap) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "仅可查询本人合约持仓")?;
    auth::rate(&a, format!("reduce-groups:{}", u.id), 90)?;
    let mut items = Vec::new();
    for symbol in BASES {
        let mark = trade::stored_mark(&mut tx, symbol).await?;
        let live = mark.filter(|&(p, t)| p > 0 && trade::fresh_mark(t));
        for long in [true, false] {
            let g = Group::load(&mut tx, &u.id, symbol, long, live.map(|m| m.0)).await?;
            if g.lots.is_empty() {
                continue;
            }
            items.push(json!({"symbol":symbol,"direction":if long{"long"}else{"short"},"positions":g.lots.len(),
                "quantity":fmt(g.size),"available":fmt(g.available),"locked":fmt(g.size-g.available),"average":fmt(g.average),
                "mark":live.map(|m|fmt(m.0)),"observedMs":mark.map(|m|m.1),"margin":fmt_wide(g.margin),"pnl":live.map(|_|fmt_wide(g.pnl)),
                "step":fmt(trade::quantity_step("perp",symbol)),"risk":g.lots.iter().any(|l|l.risk)}));
        }
    }
    Ok(Json(
        json!({"owner":u.id,"items":items,"serverMs":now_ms(),"maxOrders":MAX_ORDERS}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ties_and_direction() {
        let v = [3, 0, 3, 3];
        assert_eq!(
            split("proportional", &v, 5).unwrap(),
            [(0, 2), (2, 2), (3, 1)]
        );
        assert_eq!(split("oldest", &v, 5).unwrap(), [(0, 3), (2, 2)]);
        assert_eq!(split("newest", &v, 5).unwrap(), [(3, 3), (2, 2)]);
    }
    #[test]
    fn never_exceeds_reserved_balance() {
        for a in 0..8 {
            for b in 0..8 {
                for c in 0..8 {
                    for q in 1..=a + b + c {
                        let v = [a, b, c];
                        for mode in ["oldest", "newest", "proportional"] {
                            let output = split(mode, &v, q).unwrap();
                            assert_eq!(output.iter().map(|(_, s)| s).sum::<i64>(), q);
                            for (i, s) in output {
                                assert!(s > 0 && s <= v[i]);
                            }
                        }
                    }
                }
            }
        }
        assert!(split("proportional", &[1; 33], 33).is_err());
    }
}
