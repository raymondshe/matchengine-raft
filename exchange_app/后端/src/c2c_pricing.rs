// Whole-cent CNY settlement on a six-decimal USDT book.
use crate::{core::*, p2p};
use serde_json::Value;

pub const CENT: i64 = 1_000_000;
pub const MICRO: i64 = 100;

pub fn input(unit: &str, raw: &str) -> Result<i64> {
    ensure(
        matches!(unit, "CNY" | "USDT") && raw.len() <= 32,
        "请选择有效币种和金额",
    )?;
    let n = fixed(raw)?;
    ensure(
        n % if unit == "CNY" { CENT } else { MICRO } == 0,
        "CNY 最多两位小数，USDT 最多六位小数",
    )?;
    Ok(n)
}

// A booked cash total is the product of two permitted inputs. It can exceed
// either individual input limit, while still fitting the integer ledger.
pub fn settlement_amount(value: &Value, field: &str) -> Result<i64> {
    let amount = decimal_atoms(text(value, field, 32)?)?;
    ensure(
        amount > 0 && amount % CENT == 0,
        "人民币金额须为正数并精确到分",
    )?;
    Ok(amount)
}

// All arguments are internal SQL expressions. One cent corresponds to one
// million scaled CNY atoms. The upper half-cent belongs to the next cent.
pub fn cash_predicate(amount: &str, cap: &str) -> String {
    format!("(a.price>=1000000 AND a.price%1000000=0 AND MAX((a.minimum+99)/100,1+({amount}-500001)/(a.price/1000000))
        <=MIN(({cap})/100,({amount}+499999)/(a.price/1000000)))")
}
pub enum Preference {
    Down,
    Nearest,
}

pub fn quantity(
    unit: &str,
    entered: i64,
    price: i64,
    min: i64,
    cap: i64,
    preference: Preference,
) -> Result<Option<i64>> {
    if price <= 0 || min <= 0 || cap < min {
        return Ok(None);
    }
    if unit == "USDT" {
        return Ok(
            (entered >= min && entered <= cap && p2p::fiat_amount(entered, price)? > 0)
                .then_some(entered),
        );
    }
    if price % CENT != 0 {
        return Ok(None);
    }
    let cents = price / CENT;
    let low = ((min + MICRO - 1) / MICRO).max(1 + (entered - CENT / 2 - 1) / cents);
    let high = (cap / MICRO).min((entered + CENT / 2 - 1) / cents);
    if low > high {
        return Ok(None);
    }
    let preferred = match preference {
        Preference::Down => entered / cents,
        Preference::Nearest => (entered + cents / 2) / cents,
    };
    Ok(Some(preferred.clamp(low, high) * MICRO))
}
