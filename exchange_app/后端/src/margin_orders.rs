use crate::{
    core::*,
    margin::{self, Cause},
};
use serde_json::Value;
use sqlx::SqliteConnection;

pub const NONE: &str = "NO_SIDE_EFFECT";
pub fn borrowing(effect: &str) -> bool {
    matches!(effect, "MARGIN_BUY" | "AUTO_BORROW_REPAY")
}
pub fn repaying(effect: &str) -> bool {
    matches!(effect, "AUTO_REPAY" | "AUTO_BORROW_REPAY")
}
pub fn options<'a>(v: &'a Value, wallet: &str) -> Result<(&'a str, bool)> {
    let effect = match v.get("sideEffectType") {
        None => NONE,
        Some(_) => choice(
            v,
            "sideEffectType",
            &[NONE, "MARGIN_BUY", "AUTO_REPAY", "AUTO_BORROW_REPAY"],
        )?,
    };
    ensure(
        margin::Market::wallet(wallet).is_some() || effect == NONE,
        "自动借还只支持逐仓委托",
    )?;
    let on_cancel = match v.get("autoRepayAtCancel") {
        None => true,
        Some(v) => {
            ensure(borrowing(effect), "撤单还款选项需要自动借款")?;
            v.as_bool().ok_or_else(|| bad("撤单还款选项无效"))?
        }
    };
    Ok((effect, on_cancel))
}
pub fn borrow_cap(v: &Value, effect: &str) -> Result<Option<i64>> {
    if v.get("maxBorrow").is_none() {
        return Ok(None);
    }
    ensure(borrowing(effect), "借款上限只用于自动借款")?;
    let raw = text(v, "maxBorrow", 32)?;
    Ok(Some(nonnegative_fixed(raw)?))
}
pub async fn reserve(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    coin: &str,
    amount: i64,
    mark: i64,
    order: &str,
    cap: Option<i64>,
) -> Result<i64> {
    let market = margin::Market::get(symbol)?;
    let available = balance(c, uid, market.wallet, coin).await?.0;
    let deficit = (amount - available).max(0);
    ensure(
        cap.is_none_or(|max| deficit <= max),
        "所需借款超过已确认上限，请重新核对委托",
    )?;
    if deficit > 0 {
        margin::borrow(
            c,
            uid,
            market,
            coin,
            deficit,
            mark,
            Cause {
                source: "order",
                order: Some(order),
            },
        )
        .await?;
    }
    Ok(deficit)
}
pub async fn release(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    coin: &str,
    order: &str,
    amount: i64,
    source: &str,
    on_cancel: bool,
) -> Result<Option<String>> {
    if on_cancel && amount > 0 {
        return Ok(margin::repay(
            c,
            uid,
            margin::Market::get(symbol)?,
            coin,
            amount,
            Cause {
                source,
                order: Some(order),
            },
            true,
        )
        .await?
        .1);
    }
    Ok(None)
}
// Consume the customer's own collateral first. The unused loan is split between the
// remaining order and the money just freed by execution at a better price.
pub fn unspent(reserve: i64, borrowed: i64, released: i64, spent: i64) -> (i64, i64) {
    let unused = borrowed - (spent - (reserve - borrowed)).max(0);
    let still_locked = unused.min(reserve - released);
    (still_locked, unused - still_locked)
}
pub async fn proceeds(
    c: &mut SqliteConnection,
    uid: &str,
    symbol: &str,
    coin: &str,
    order: &str,
    amount: i64,
    effect: &str,
) -> Result<Option<String>> {
    if repaying(effect) {
        return Ok(margin::repay(
            c,
            uid,
            margin::Market::get(symbol)?,
            coin,
            amount,
            Cause {
                source: "fill",
                order: Some(order),
            },
            false,
        )
        .await?
        .1);
    }
    Ok(None)
}
