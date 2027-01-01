//! A target prices one side of a fixed exit. The estimate is evidence at
//! placement, never a promise about liquidity, fill price or later quantity.
use super::*;
use ring::hmac;

const VALID_MS: i64 = 120_000;
const STALE: &str = "仓位、可平量、费率或试算条件已变化，请重新试算";

struct Estimate {
    terms: Value,
    seal: Vec<u8>,
}

fn estimate(
    a: &App,
    h: &HeaderMap,
    owner: &str,
    r: &Request,
    m: &Model,
    rates: Rates,
    at: i64,
) -> Result<Estimate> {
    let leg = r
        .trigger_leg
        .as_deref()
        .ok_or_else(|| bad("请指定止盈或止损"))?;
    ensure(
        matches!(leg, "takeProfit" | "stopLoss")
            && matches!(r.trigger_source.as_deref(), Some("contract" | "mark"))
            && m.other.is_some()
            && r.exit_role == "taker"
            && matches!(r.target_mode.as_str(), "net" | "roi"),
        "仅支持持仓按净盈亏或收益率试算保护市价触发线",
    )?;
    let (goal, price) = m.target(&r.target_mode, &r.target)?;
    let price = price.ok_or_else(|| bad("目标超出可试算范围，请调整目标"))?;
    ensure(
        !m.risk.triggered(price),
        "试算价已触及本仓或对手维持保证金线，请调整目标",
    )?;
    let v = m.value(price)?;
    ensure(
        v.paid == v.due && v.raw == v.gross,
        "当前保证金不足以按该目标估算，请调整目标",
    )?;
    // Decimal input can have leading/trailing zeros. Persist the canonical
    // signed amount so every client can validate even an API-created plan.
    let target = if let Some(n) = r.target.strip_prefix('-') {
        fmt(-nonnegative_fixed(n)?)
    } else {
        fmt(nonnegative_fixed(&r.target)?)
    };
    let terms = json!({
        "leg":leg,"workingType":r.trigger_source,"mode":r.target_mode,"target":target,
        "targetNet":goal.map(fmt_wide),"trigger":fmt(price),"quantity":fmt(m.qty),
        "sizeMode":if r.size_mode=="available" {"all"} else {"fixed"},
        "positionQuantity":fmt(m.risk.quantity),"closeable":m.closeable.map(fmt),
        "positionMargin":fmt(if m.long{m.risk.long_margin}else{m.risk.short_margin}),
        "entry":fmt(m.risk.entry),"initialMargin":fmt(m.own),"gross":fmt_wide(v.gross),
        "exitFee":fmt(v.due),"feeRevision":rates.revision.to_string(),"takerPpm":rates.taker,
        "net":fmt_wide(v.net),"roi":roi(v.net,m.own),"atMs":at,"expiresMs":at+VALID_MS
    });
    // Bind both margins without revealing the counterparty's balance.
    let seal = serde_json::to_vec(&(
        "perp-exit-target/1",
        a.environment(),
        auth::secret(h)?,
        owner,
        &r.symbol,
        &r.contract,
        m.long,
        m.risk.long_margin,
        m.risk.short_margin,
        &terms,
    ))
    .map_err(|_| bad(STALE))?;
    Ok(Estimate { terms, seal })
}

pub(super) fn preview(
    a: &App,
    h: &HeaderMap,
    owner: &str,
    r: &Request,
    m: &Model,
    rates: Rates,
    at: i64,
    reference: i64,
) -> Result<Value> {
    let e = estimate(a, h, owner, r, m, rates, at)?;
    let price = number(&e.terms, "trigger")?;
    let above = m.long == (e.terms["leg"] == "takeProfit");
    if (above && price <= reference) || (!above && price >= reference) {
        let side = if above { "高于" } else { "低于" };
        let name = if e.terms["leg"] == "takeProfit" {
            "止盈"
        } else {
            "止损"
        };
        return Err(bad(&format!(
            "试算价 {}，{name}触发价须{side}当前参考价 {}",
            fmt(price),
            fmt(reference)
        )));
    }
    Ok(
        json!({"terms":e.terms,"stamp":hex::encode(hmac::sign(&a.market_cursor_key,&e.seal).as_ref())}),
    )
}

// Called inside the same writer transaction as replacing the previous plan.
// Recompute every amount even when the old signature still verifies.
pub(crate) async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
) -> Result<Value> {
    ensure(
        u.role == "customer" && v.get("feeRevision").is_some(),
        STALE,
    )?;
    let items = v["triggerEstimates"]
        .as_object()
        .ok_or_else(|| bad(STALE))?;
    ensure(
        !items.is_empty()
            && items
                .keys()
                .all(|k| matches!(k.as_str(), "takeProfit" | "stopLoss")),
        STALE,
    )?;
    let symbol = base(v)?;
    let cid = text(v, "contract", 64)?;
    let working = choice(v, "workingType", &["mark", "contract"])?;
    let fixed = choice(v, "sizeMode", &["all", "fixed"])? == "fixed";
    let rates = commissions::quoted(c, "perp", symbol, v).await?;
    let free = balance(c, &u.id, "futures", "USDT").await?.0;
    let mut verified = json!({});
    for (leg, item) in items {
        let t = &item["terms"];
        let at = t["atMs"].as_i64().ok_or_else(|| bad(STALE))?;
        ensure(
            (0..VALID_MS).contains(&now_ms().saturating_sub(at)),
            "触发价试算已过期，请重新试算",
        )?;
        let r = Request {
            symbol: symbol.to_owned(),
            contract: Some(cid.to_owned()),
            entry: None,
            side: None,
            leverage: None,
            open_role: None,
            exit_role: "taker".to_owned(),
            size_mode: if fixed { "quantity" } else { "available" }.to_owned(),
            size: if fixed {
                Some(text(v, "quantity", 24)?.to_owned())
            } else {
                None
            },
            target_mode: choice(t, "mode", &["net", "roi"])?.to_owned(),
            target: text(t, "target", 24)?.to_owned(),
            trigger_leg: Some(leg.clone()),
            trigger_source: Some(working.to_owned()),
        };
        let m = Model::position(c, &u.id, cid, &r, rates, free).await?;
        let e = estimate(a, h, &u.id, &r, &m, rates, at)?;
        let stamp = text(item, "stamp", 64)?;
        ensure(
            t == &e.terms
                && item.as_object().is_some_and(|o| o.len() == 2)
                && v[leg.as_str()] == json!({"trigger":e.terms["trigger"],"execution":"market"})
                && hmac::verify(
                    &a.market_cursor_key,
                    &e.seal,
                    &hex::decode(stamp).unwrap_or_default(),
                )
                .is_ok(),
            STALE,
        )?;
        verified[leg.as_str()] = e.terms;
    }
    Ok(verified)
}
