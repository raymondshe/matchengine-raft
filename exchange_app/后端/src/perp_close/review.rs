//! Execution attribution for a single conditional close. All figures describe
//! actual fills on this child order, even after a passive lot transfer.
use super::*;
use crate::{
    position_exits::targets,
    trade::{self, commissions::DEN},
};

struct Basis {
    long: bool,
    entry: i64,
    trigger: i64,
    observed: i64,
}
impl Basis {
    fn sign(&self) -> i128 {
        if self.long { 1 } else { -1 }
    }
    fn gross(&self, q: i64, exit: i64) -> i128 {
        self.sign() * trade::pnl_atoms(q, exit - self.entry)
    }
    fn price_parts(&self, t: Totals) -> Value {
        let line = self.gross(t.quantity, self.trigger);
        let at = self.gross(t.quantity, self.observed);
        // Compute from the exact price/quantity products, not the rounded VWAP.
        let raw = self.sign() * (t.weighted - i128::from(t.quantity) * i128::from(self.entry))
            / i128::from(SCALE);
        json!({"entry":fmt(self.entry),"trigger":fmt(self.trigger),"observed":fmt(self.observed),
              "weightedAtoms":t.weighted.to_string(),"linePnl":fmt_wide(line),
              "referenceEffect":fmt_wide(at-line),"executionEffect":fmt_wide(raw-at),
              "settlementEffect":fmt_wide(t.pnl-raw),"bnbValue":fmt_wide(t.bnb_value),
              "net":fmt_wide(t.pnl+t.insurance-t.fee-t.bnb_value)})
    }

    fn target(&self, t: Totals, terms: &Value, carried: bool) -> Result<Value> {
        let mismatch = "止盈止损试算与原始凭证不符";
        let ppm = terms["takerPpm"]
            .as_i64()
            .filter(|n| (0..=DEN).contains(n))
            .ok_or_else(|| bad(mismatch))?;
        let original = number(terms, "entry")?;
        let requested = number(terms, "quantity")?;
        ensure(
            (carried || original == self.entry) && number(terms, "trigger")? == self.trigger,
            mismatch,
        )?;
        let fee = |q| {
            let cash = i128::from(q) * i128::from(self.trigger) / i128::from(SCALE);
            cash * i128::from(ppm) / i128::from(DEN)
        };
        let gross = |q| self.sign() * trade::pnl_atoms(q, self.trigger - original);
        let planned = gross(requested) - fee(requested);
        ensure(
            terms["net"] == fmt_wide(planned) && terms["exitFee"] == fmt_wide(fee(requested)),
            mismatch,
        )?;
        let q = t.quantity;
        let expected = gross(q) - fee(q);
        let actual = t.pnl + t.insurance - t.fee - t.bnb_value;
        Ok(
            json!({"quantity":fmt(requested),"entry":fmt(original),"net":fmt_wide(planned),
            "takerPpm":ppm,"feeAtFilled":fmt_wide(fee(q)),"netAtFilled":fmt_wide(expected),
            "entryEffect":fmt_wide(self.gross(q,self.trigger)-gross(q)),
            "feeEffect":fmt_wide(fee(q)-t.fee-t.bnb_value),"difference":fmt_wide(actual-expected)}),
        )
    }
}

pub(super) async fn attach(
    c: &mut SqliteConnection,
    order: &str,
    t: Totals,
    report: &mut Value,
) -> Result<()> {
    if t.quantity == 0 || t.observed != t.quantity {
        return Ok(());
    }
    let Some(p) = sqlx::query(
        "SELECT p.id,p.uid,p.leg,p.working,p.is_long,p.observed_price,p.observed_ms,
        CASE WHEN p.strategy='trailing' THEN s.final_stop
          WHEN (p.leg='takeProfit')=p.is_long THEN p.high_trigger ELSE p.low_trigger END line,
        k.entry,COALESCE(g.root,p.id) root,p.symbol,p.strategy,
        o.uid=p.uid AND o.contract_id=p.contract_id AND o.venue='perp' AND o.intent='close'
        AND (o.side='sell')=p.is_long AND o.symbol=p.symbol valid_order
        FROM exit_plans p JOIN orders o ON o.id=p.order_id JOIN contracts k ON k.id=p.contract_id
        LEFT JOIN exit_coverage g ON g.plan=p.id LEFT JOIN trailing_terms s ON s.plan_seq=p.seq
        WHERE p.order_id=? AND p.state='triggered'",
    )
    .bind(order)
    .fetch_optional(&mut *c)
    .await?
    else {
        return Ok(());
    };
    let invalid = || bad("平仓与原触发条件不一致");
    let leg = p.get::<Option<&str>, _>("leg").ok_or_else(invalid)?;
    let side = p.get::<bool, _>("is_long");
    let basis = Basis {
        long: side,
        entry: p.get("entry"),
        trigger: p
            .get::<Option<i64>, _>("line")
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?,
        observed: p
            .get::<Option<i64>, _>("observed_price")
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?,
    };
    let above = side == (leg == "takeProfit");
    ensure(
        p.get::<bool, _>("valid_order")
            && matches!(leg, "takeProfit" | "stopLoss" | "trailingStop")
            && (if above {
                basis.observed >= basis.trigger
            } else {
                basis.observed <= basis.trigger
            }),
        "请核对平仓委托的触发行情",
    )?;
    let root = p.get::<&str, _>("root");
    let plan = p.get::<&str, _>("id");
    let mut comparison = basis.price_parts(t);
    let working = p.get::<&str, _>("working");
    comparison["plan"] = json!(plan);
    comparison["order"] = json!(order);
    comparison["symbol"] = json!(p.get::<&str, _>("symbol"));
    comparison["carried"] = json!(root != plan);
    comparison["side"] = json!(if side { "long" } else { "short" });
    comparison["leg"] = json!(leg);
    comparison["workingType"] = json!(working);
    comparison["observedMs"] = json!(p.get::<Option<i64>, _>("observed_ms").ok_or_else(invalid)?);
    if p.get::<&str, _>("strategy") == "fixed"
        && let Some(estimates) =
            targets::read_verified(c, root, p.get("uid"), side, p.get("symbol")).await?
        && let Some(terms) = estimates.get(leg)
    {
        ensure(
            terms["workingType"] == working && terms["leg"] == leg,
            "试算与条件依据不同",
        )?;
        comparison["estimate"] = basis.target(t, terms, root != plan)?;
    }
    report["exitReview"] = comparison;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_use_rounded_average_or_count_margin_as_profit() {
        let basis = Basis {
            long: false,
            entry: 100 * SCALE,
            trigger: 99 * SCALE,
            observed: 98 * SCALE,
        };
        let q = 3 * SCALE;
        let t = Totals {
            quantity: q,
            weighted: i128::from(q) * i128::from(97 * SCALE) + i128::from(SCALE),
            margin: 1_000_000_000,
            pnl: 8_0000_0000,
            insurance: 1_0000_0000,
            fee: 11,
            bnb_value: 9,
            ..Default::default()
        };
        let r = basis.price_parts(t);
        assert_eq!(r["linePnl"], "3");
        assert_eq!(r["referenceEffect"], "3");
        assert_eq!(r["executionEffect"], "2.99999999");
        assert_eq!(r["settlementEffect"], "-0.99999999");
        assert_eq!(r["net"], "8.9999998");
    }
}
