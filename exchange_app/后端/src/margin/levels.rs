use super::*;

pub(super) const CALL: i64 = 122;
pub(super) const LIQUIDATION: i64 = 110;
pub(super) const TARGET: i64 = 150;

pub(super) fn target_value(debt: i128) -> i128 {
    debt + (debt + 1) / 2
}
pub(super) fn ratio(assets: i128, debt: i128) -> Option<String> {
    (debt > 0).then(|| format!("{}.{:02}", assets / debt, (assets % debt) * 100 / debt))
}
impl Portfolio {
    pub(super) fn at_or_below(&self, mark: i64, percent: i64) -> bool {
        let (assets, debt) = self.values(mark);
        let threshold =
            (debt / 100) * i128::from(percent) + (debt % 100) * i128::from(percent) / 100;
        debt > 0 && assets <= threshold
    }
    // Solve 100*(quoteAssets + baseAssets*price) <= percent*(quoteDebt + baseDebt*price).
    // Use the risk engine's 1e-8 price grid. A descending boundary rounds down, a rising one up.
    pub(super) fn boundary(&self, percent: i64) -> Value {
        let [quote, base] = &self.coins;
        if quote.loan.owed() == 0 && base.loan.owed() == 0 {
            return json!({"direction":"none","price":null});
        }
        let coefficient = |h: &Holding| {
            (i128::from(h.free) + i128::from(h.held)) * 100
                - i128::from(h.loan.owed()) * i128::from(percent)
        };
        let fixed = coefficient(quote) * i128::from(SCALE);
        let slope = coefficient(base);
        let max = i128::from(MAX_FIXED);
        let (direction, price) = if slope > 0 && fixed < 0 {
            let cut = (-fixed) / slope;
            if cut >= max {
                ("always", None)
            } else if cut == 0 {
                ("none", None)
            } else {
                ("down", Some(cut))
            }
        } else if slope < 0 && fixed > 0 {
            let cut = (fixed + (-slope) - 1) / (-slope);
            if cut <= 1 {
                ("always", None)
            } else if cut > max {
                ("none", None)
            } else {
                ("up", Some(cut))
            }
        } else if fixed <= 0 && slope <= 0 {
            ("always", None)
        } else {
            ("none", None)
        };
        json!({"direction":direction,"price":price.map(fmt_wide)})
    }
    pub(super) fn levels(&self, mark: i64, fresh: bool) -> Value {
        json!({"asOfMs":now_ms(),"callPercent":CALL,"liquidationPercent":LIQUIDATION,"targetPercent":TARGET,
            "call":self.boundary(CALL),"liquidation":self.boundary(LIQUIDATION),
            "atCall":fresh.then(||self.at_or_below(mark,CALL))})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(free: i64, held: i64, owed: i64) -> Holding {
        Holding {
            free,
            held,
            loan: Loan {
                principal: owed,
                ..Default::default()
            },
        }
    }
    #[test]
    fn exact_boundaries_match_risk_worker_on_both_sides_at_extremes() {
        let values = [
            0,
            1,
            3,
            110,
            122,
            150,
            SCALE,
            2 * SCALE,
            i64::MAX / 2,
            i64::MAX,
        ];
        for &q in &values {
            for &b in &values {
                for &dq in &values {
                    for &db in &values {
                        let p = Portfolio {
                            coins: [h(q, q / 3, dq), h(b, b / 3, db)],
                        };
                        for pct in [CALL, LIQUIDATION] {
                            let level = p.boundary(pct);
                            let cut = level["price"].as_str().map(fixed_amount);
                            let mut points = vec![1, SCALE, MAX_FIXED];
                            if let Some(n) = cut {
                                points.extend([n - 1, n, n + 1]);
                            }
                            for mark in points.into_iter().filter(|m| (1..=MAX_FIXED).contains(m)) {
                                let predicted = match level["direction"].as_str().unwrap() {
                                    "down" => mark <= cut.unwrap(),
                                    "up" => mark >= cut.unwrap(),
                                    "always" => true,
                                    "none" => false,
                                    _ => unreachable!(),
                                };
                                assert_eq!(predicted, p.at_or_below(mark, pct));
                                if pct == LIQUIDATION {
                                    assert_eq!(predicted, !p.within(mark, LIQUIDATION));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    fn fixed_amount(s: &str) -> i64 {
        crate::core::fixed(s).unwrap()
    }
}
