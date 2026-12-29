//! Independent exact-decimal oracle for public REST accounting assertions.
//!
//! Wire decimal fields are strings parsed with `Decimal::from_str_exact`; JSON
//! numbers (integers included) are rejected for price/quantity/balance fields
//! so a contract regression cannot slip past via serde's numeric coercion.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{Failure, TestResult};

pub const ZERO: Decimal = Decimal::ZERO;

pub fn parse_decimal_str(text: &str, field: &str) -> TestResult<Decimal> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Failure::new(format!("{field}: empty decimal")));
    }
    Decimal::from_str_exact(trimmed)
        .map_err(|error| Failure::new(format!("{field}: invalid decimal {text:?}: {error}")))
}

pub fn parse_decimal_value(value: &Value, field: &str) -> TestResult<Decimal> {
    let text = value.as_str().ok_or_else(|| {
        Failure::new(format!(
            "{field}: expected exact decimal string, got {value}"
        ))
    })?;
    parse_decimal_str(text, field)
}

pub fn decimal_text(value: Decimal) -> String {
    if value.is_zero() {
        return "0".to_string();
    }
    let normalized = value.normalize();
    normalized.to_string()
}

pub fn sum_decimals<I>(values: I) -> Decimal
where
    I: IntoIterator<Item = Decimal>,
{
    let mut total = Decimal::ZERO;
    for value in values {
        total += value;
    }
    total
}

pub fn is_multiple(value: Decimal, step: Decimal) -> bool {
    if step <= Decimal::ZERO {
        return false;
    }
    (value % step).is_zero()
}

pub fn floor_multiple(value: Decimal, step: Decimal) -> TestResult<Decimal> {
    if step <= Decimal::ZERO {
        return Err(Failure::new("step must be positive"));
    }
    Ok((value / step).floor() * step)
}

pub fn option_premium(price: Decimal, contracts: Decimal, multiplier: Decimal) -> Decimal {
    price * contracts * multiplier
}

/// Preserve a live hold/principal ratio across an amend using the ledger's
/// 18-decimal truncating fixed-point arithmetic.
pub fn amended_hold_amount(
    previous_hold: Decimal,
    current_principal: Decimal,
    new_principal: Decimal,
) -> Decimal {
    let scale = if current_principal > Decimal::ZERO {
        (previous_hold / current_principal).trunc_with_scale(18)
    } else {
        Decimal::ONE
    };
    let hold = (new_principal * scale).trunc_with_scale(18);
    hold.max(new_principal).max(Decimal::new(1, 18))
}

pub fn perp_initial_margin(
    price: Decimal,
    quantity: Decimal,
    leverage: u32,
) -> TestResult<Decimal> {
    if leverage == 0 {
        return Err(Failure::new("leverage must be positive"));
    }
    Ok(price * quantity / Decimal::from(leverage))
}

pub fn inverse_long_pnl(
    contracts: Decimal,
    entry_price: Decimal,
    exit_price: Decimal,
    multiplier: Decimal,
) -> TestResult<Decimal> {
    if entry_price <= Decimal::ZERO || exit_price <= Decimal::ZERO {
        return Err(Failure::new("prices must be positive"));
    }
    Ok(contracts * multiplier * (Decimal::ONE / entry_price - Decimal::ONE / exit_price))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balance {
    pub free: Decimal,
    pub locked: Decimal,
}

impl Balance {
    pub fn total(&self) -> Decimal {
        self.free + self.locked
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "free": decimal_text(self.free),
            "locked": decimal_text(self.locked),
        })
    }
}

pub fn balances_from_rows(rows: &[Value]) -> TestResult<BTreeMap<String, Balance>> {
    let mut result = BTreeMap::new();
    for row in rows {
        let object = row
            .as_object()
            .ok_or_else(|| Failure::new(format!("balance row is not an object: {row}")))?;
        let asset = object
            .get("asset")
            .and_then(Value::as_str)
            .filter(|asset| !asset.is_empty())
            .ok_or_else(|| Failure::new(format!("balance row has invalid asset: {row}")))?;
        if result.contains_key(asset) {
            return Err(Failure::new(format!("duplicate balance asset {asset}")));
        }
        let free = parse_decimal_value(
            object
                .get("free")
                .ok_or_else(|| Failure::new(format!("{asset}: missing free balance")))?,
            &format!("{asset}.free"),
        )?;
        let locked = match object.get("locked") {
            Some(value) => parse_decimal_value(value, &format!("{asset}.locked"))?,
            None => Decimal::ZERO,
        };
        result.insert(asset.to_string(), Balance { free, locked });
    }
    Ok(result)
}

pub fn balances_from_assets_body(body: &Value) -> TestResult<BTreeMap<String, Balance>> {
    let rows = body
        .as_object()
        .and_then(|object| object.get("balances"))
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("assets response is missing a balances list"))?;
    balances_from_rows(rows)
}

pub fn balances_from_account_body(body: &Value) -> TestResult<BTreeMap<String, Balance>> {
    let rows = body
        .as_object()
        .and_then(|object| object.get("balances"))
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("v3 account response is missing a balances list"))?;
    balances_from_rows(rows)
}

pub fn balance_differences(
    expected: &BTreeMap<String, Balance>,
    actual: &BTreeMap<String, Balance>,
) -> Vec<String> {
    let assets: BTreeSet<&String> = expected.keys().chain(actual.keys()).collect();
    let mut differences = Vec::new();
    for asset in assets {
        match (expected.get(asset), actual.get(asset)) {
            (Some(want), Some(got)) => {
                if want.free != got.free || want.locked != got.locked {
                    differences.push(format!(
                        "{asset}: expected free={} locked={}, got free={} locked={}",
                        want.free, want.locked, got.free, got.locked
                    ));
                }
            }
            (Some(want), None) => {
                differences.push(format!("{asset}: missing balance, expected {want:?}"))
            }
            (None, Some(got)) => differences.push(format!("{asset}: unexpected balance {got:?}")),
            (None, None) => {}
        }
    }
    differences
}

pub fn adjust_free(
    balances: &BTreeMap<String, Balance>,
    asset: &str,
    delta: Decimal,
) -> BTreeMap<String, Balance> {
    let mut updated = balances.clone();
    let current = updated.get(asset).cloned().unwrap_or(Balance {
        free: Decimal::ZERO,
        locked: Decimal::ZERO,
    });
    updated.insert(
        asset.to_string(),
        Balance {
            free: current.free + delta,
            locked: current.locked,
        },
    );
    updated
}

pub fn adjust_locked(
    balances: &BTreeMap<String, Balance>,
    asset: &str,
    delta: Decimal,
) -> BTreeMap<String, Balance> {
    let mut updated = balances.clone();
    let current = updated.get(asset).cloned().unwrap_or(Balance {
        free: Decimal::ZERO,
        locked: Decimal::ZERO,
    });
    updated.insert(
        asset.to_string(),
        Balance {
            free: current.free,
            locked: current.locked + delta,
        },
    );
    updated
}

pub fn lock_and_reduce_free(
    balances: &BTreeMap<String, Balance>,
    asset: &str,
    amount: Decimal,
) -> BTreeMap<String, Balance> {
    let mut updated = balances.clone();
    let current = updated.get(asset).cloned().unwrap_or(Balance {
        free: Decimal::ZERO,
        locked: Decimal::ZERO,
    });
    updated.insert(
        asset.to_string(),
        Balance {
            free: current.free - amount,
            locked: current.locked + amount,
        },
    );
    updated
}

/// Applies public spot fill rows to a balance snapshot using the independent
/// exact-decimal oracle. Each row carries `isBuyer`, `qty`, `quoteQty`,
/// `commission` and `commissionAsset`; a self-trade can contribute both a buy
/// and a sell row.
pub fn apply_spot_trade_rows(
    balances: &BTreeMap<String, Balance>,
    rows: &[serde_json::Value],
    base_asset: &str,
    quote_asset: &str,
) -> TestResult<BTreeMap<String, Balance>> {
    let mut updated = balances.clone();
    for row in rows {
        let is_buyer = row
            .get("isBuyer")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| Failure::new(format!("spot trade row missing isBuyer: {row}")))?;
        let side = if is_buyer { "BUY" } else { "SELL" };
        let qty = parse_decimal_value(
            row.get("qty")
                .ok_or_else(|| Failure::new(format!("spot trade row missing qty: {row}")))?,
            "spot.qty",
        )?;
        let quote = parse_decimal_value(
            row.get("quoteQty")
                .ok_or_else(|| Failure::new(format!("spot trade row missing quoteQty: {row}")))?,
            "spot.quoteQty",
        )?;
        let commission = match row.get("commission") {
            Some(value) => parse_decimal_value(value, "spot.commission")?,
            None => Decimal::ZERO,
        };
        let commission_asset = row
            .get("commissionAsset")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty());
        updated = apply_spot_fill(
            &updated,
            side,
            qty,
            quote,
            base_asset,
            quote_asset,
            commission,
            commission_asset,
        )?;
    }
    Ok(updated)
}

/// Independent exact-decimal model of one perpetual position fill.
///
/// Matches the ledger's 18-decimal truncating `Fixed` arithmetic: products and
/// quotients are truncated toward zero at 18 fractional digits before the next
/// operation. Fees are settled separately against the available balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerpPosition {
    pub size: Decimal,
    pub entry_price: Decimal,
    pub margin: Decimal,
    pub realized_pnl: Decimal,
}

fn fixed18(value: Decimal) -> Decimal {
    value.trunc_with_scale(18)
}

fn fixed_mul(left: Decimal, right: Decimal) -> Decimal {
    fixed18(left * right)
}

fn fixed_div(left: Decimal, right: Decimal) -> TestResult<Decimal> {
    if right.is_zero() {
        return Err(Failure::new("fixed division by zero"));
    }
    Ok(fixed18(left / right))
}

const FIXED_SCALE_I128: i128 = 1_000_000_000_000_000_000;
const DELIVERY_BASE_STEP_RAW: i128 = 10_000_000_000;

fn fixed_to_raw(value: Decimal) -> TestResult<i128> {
    let scale = value.scale();
    if scale > 18 {
        return Err(Failure::new(format!(
            "value {value} has more than 18 fractional digits"
        )));
    }
    let factor = 10_i128.pow(18 - scale);
    value
        .mantissa()
        .checked_mul(factor)
        .ok_or_else(|| Failure::new(format!("value {value} does not fit Fixed raw")))
}

fn raw_to_fixed(raw: i128) -> Decimal {
    Decimal::from_i128_with_scale(raw, 18)
}

#[derive(Clone, Copy, Default)]
struct U256 {
    hi: u128,
    lo: u128,
}

impl U256 {
    fn is_zero(self) -> bool {
        self.hi == 0 && self.lo == 0
    }

    fn mul_u128(left: u128, right: u128) -> Self {
        let left_lo = (left as u64) as u128;
        let left_hi = (left >> 64) as u64 as u128;
        let right_lo = (right as u64) as u128;
        let right_hi = (right >> 64) as u64 as u128;
        let p0 = left_lo * right_lo;
        let p1 = left_lo * right_hi;
        let p2 = left_hi * right_lo;
        let p3 = left_hi * right_hi;
        let mid = (p0 >> 64) + (p1 as u64 as u128) + (p2 as u64 as u128);
        let lo = (p0 as u64 as u128) | ((mid as u64 as u128) << 64);
        let hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
        Self { hi, lo }
    }

    fn bit(self, index: usize) -> u128 {
        if index < 128 {
            (self.lo >> index) & 1
        } else if index < 256 {
            (self.hi >> (index - 128)) & 1
        } else {
            0
        }
    }

    fn set_bit(&mut self, index: usize) {
        if index < 128 {
            self.lo |= 1u128 << index;
        } else if index < 256 {
            self.hi |= 1u128 << (index - 128);
        }
    }
}

fn abs_u128(value: i128) -> u128 {
    if value < 0 {
        value.unsigned_abs()
    } else {
        value as u128
    }
}

fn div_u256_by_u128_magnitude(numerator: U256, divisor: u128) -> (U256, u128) {
    let mut remainder: u128 = 0;
    let mut quotient = U256::default();
    for index in (0..256).rev() {
        remainder = (remainder << 1) | numerator.bit(index);
        if remainder >= divisor {
            remainder -= divisor;
            quotient.set_bit(index);
        }
    }
    (quotient, remainder)
}

fn quotient_to_i128(quotient: U256, message: &str) -> TestResult<i128> {
    if !quotient.is_zero() && (quotient.hi != 0 || quotient.lo > i128::MAX as u128) {
        return Err(Failure::new(message.to_string()));
    }
    Ok(quotient.lo as i128)
}

/// Divide a 256-bit unsigned value by a 128-bit divisor, requiring the
/// quotient to fit a signed 128-bit raw Fixed value.
fn div_u256_by_u128(numerator: U256, divisor: u128) -> TestResult<i128> {
    if divisor == 0 {
        return Err(Failure::new("fixed division by zero"));
    }
    let (quotient, _) = div_u256_by_u128_magnitude(numerator, divisor);
    quotient_to_i128(quotient, "fixed operation overflow")
}

fn signed_product(left: i128, right: i128) -> TestResult<i128> {
    let negative = (left < 0) != (right < 0);
    let magnitude = U256::mul_u128(abs_u128(left), abs_u128(right));
    let (quotient, _) = div_u256_by_u128_magnitude(magnitude, FIXED_SCALE_I128 as u128);
    let value = quotient_to_i128(quotient, "fixed multiply overflow")?;
    Ok(if negative { -value } else { value })
}

/// Exact 18-decimal truncated multiply matching `matchengine_raft` `Fixed`.
pub fn fixed_raw_mul(left: Decimal, right: Decimal) -> TestResult<Decimal> {
    let raw_left = fixed_to_raw(left)?;
    let raw_right = fixed_to_raw(right)?;
    if let Some(product) = raw_left.checked_mul(raw_right) {
        return Ok(raw_to_fixed(product / FIXED_SCALE_I128));
    }
    Ok(raw_to_fixed(signed_product(raw_left, raw_right)?))
}

/// Exact 18-decimal truncated divide matching `matchengine_raft` `Fixed`.
pub fn fixed_raw_div(left: Decimal, right: Decimal) -> TestResult<Decimal> {
    let raw_left = fixed_to_raw(left)?;
    let raw_right = fixed_to_raw(right)?;
    if raw_right == 0 {
        return Err(Failure::new("fixed division by zero"));
    }
    let negative = (raw_left < 0) != (raw_right < 0);
    let numerator = U256::mul_u128(abs_u128(raw_left), FIXED_SCALE_I128 as u128);
    let quotient = div_u256_by_u128(numerator, abs_u128(raw_right))?;
    Ok(raw_to_fixed(if negative { -quotient } else { quotient }))
}

/// Round a positive value up to the delivery ledger's 1e-8 base precision.
pub fn delivery_round_up_base(value: Decimal) -> TestResult<Decimal> {
    let raw = fixed_to_raw(value)?;
    if raw <= 0 {
        return Ok(Decimal::ZERO);
    }
    let units = (raw + DELIVERY_BASE_STEP_RAW - 1) / DELIVERY_BASE_STEP_RAW;
    Ok(raw_to_fixed(units * DELIVERY_BASE_STEP_RAW))
}

pub fn delivery_notional_base(
    contracts: Decimal,
    multiplier: Decimal,
    price: Decimal,
) -> TestResult<Decimal> {
    if price <= Decimal::ZERO || multiplier <= Decimal::ZERO || contracts.is_zero() {
        return Err(Failure::new("inverse notional requires positive inputs"));
    }
    fixed_raw_div(fixed_raw_mul(contracts.abs(), multiplier)?, price)
}

pub fn delivery_initial_margin(
    contracts: Decimal,
    multiplier: Decimal,
    price: Decimal,
    leverage: u32,
) -> TestResult<Decimal> {
    if leverage == 0 {
        return Err(Failure::new("leverage must be positive"));
    }
    let notional = delivery_notional_base(contracts, multiplier, price)?;
    delivery_round_up_base(fixed_raw_div(notional, Decimal::from(leverage))?)
}

pub fn delivery_fee_base(
    contracts: Decimal,
    multiplier: Decimal,
    price: Decimal,
    rate: Decimal,
) -> TestResult<Decimal> {
    if rate <= Decimal::ZERO {
        return Ok(Decimal::ZERO);
    }
    let notional = delivery_notional_base(contracts, multiplier, price)?;
    delivery_round_up_base(fixed_raw_mul(notional, rate)?)
}

pub fn delivery_realized_pnl(
    closed_signed_contracts: Decimal,
    entry_price: Decimal,
    fill_price: Decimal,
    multiplier: Decimal,
) -> TestResult<Decimal> {
    if closed_signed_contracts.is_zero()
        || entry_price <= Decimal::ZERO
        || fill_price <= Decimal::ZERO
    {
        return Err(Failure::new(
            "inverse realized pnl requires positive prices",
        ));
    }
    let diff = fill_price - entry_price;
    let denominator = fixed_raw_mul(entry_price, fill_price)?;
    let numerator = fixed_raw_mul(fixed_raw_mul(closed_signed_contracts, multiplier)?, diff)?;
    fixed_raw_div(numerator, denominator)
}

pub fn delivery_unrealized_pnl(
    signed_size: Decimal,
    entry_price: Decimal,
    mark: Decimal,
    multiplier: Decimal,
) -> TestResult<Decimal> {
    if signed_size.is_zero() || entry_price <= Decimal::ZERO || mark <= Decimal::ZERO {
        return Err(Failure::new(
            "inverse unrealized pnl requires positive prices",
        ));
    }
    let diff = mark - entry_price;
    let denominator = fixed_raw_mul(entry_price, mark)?;
    let size_mult = fixed_raw_mul(signed_size, multiplier)?;
    let numerator = fixed_raw_mul(size_mult, diff)?;
    fixed_raw_div(numerator, denominator)
}

pub fn delivery_entry_price_after_add(
    old_size: Decimal,
    old_entry: Decimal,
    add_size: Decimal,
    fill_price: Decimal,
) -> TestResult<Decimal> {
    if old_size.is_zero() {
        return if fill_price > Decimal::ZERO {
            Ok(fill_price)
        } else {
            Err(Failure::new("fill price must be positive"))
        };
    }
    if add_size.is_zero() {
        return Ok(old_entry);
    }
    if old_entry <= Decimal::ZERO
        || fill_price <= Decimal::ZERO
        || (old_size > Decimal::ZERO) != (add_size > Decimal::ZERO)
    {
        return Err(Failure::new("invalid add sizes"));
    }
    let old_abs = old_size.abs();
    let add_abs = add_size.abs();
    let total = old_abs + add_abs;
    let old_term = fixed_raw_div(old_abs, old_entry)?;
    let add_term = fixed_raw_div(add_abs, fill_price)?;
    let denominator = old_term + add_term;
    fixed_raw_div(total, denominator)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptionPositionOracle {
    pub size: Decimal,
    pub entry_price: Decimal,
    pub margin: Decimal,
    pub realized_pnl: Decimal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptionAccountOracle {
    pub available: Decimal,
    pub held: Decimal,
    pub position: OptionPositionOracle,
}

/// Apply one options fill (premium, fee, position margin and realized PnL)
/// matching the options ledger's linear premium accounting.
pub fn option_apply_fill(
    state: OptionAccountOracle,
    signed_contracts: Decimal,
    price: Decimal,
    multiplier: Decimal,
    fee: Decimal,
    im_per_contract: Decimal,
) -> TestResult<OptionAccountOracle> {
    if signed_contracts.is_zero() || price <= Decimal::ZERO {
        return Err(Failure::new(
            "options fill requires nonzero contracts and positive price",
        ));
    }
    let qty = signed_contracts.abs();
    let premium = fixed_raw_mul(fixed_raw_mul(price, multiplier)?, qty)?;
    let old = state.position;
    let buying = signed_contracts > Decimal::ZERO;
    let closing = old.size != Decimal::ZERO
        && ((old.size > Decimal::ZERO && !buying) || (old.size < Decimal::ZERO && buying));
    let old_abs = old.size.abs();
    let close_qty = if closing {
        old_abs.min(qty)
    } else {
        Decimal::ZERO
    };
    let open_qty = qty - close_qty;
    let realized_delta = if close_qty > Decimal::ZERO {
        let diff = if old.size > Decimal::ZERO {
            price - old.entry_price
        } else {
            old.entry_price - price
        };
        fixed_raw_mul(fixed_raw_mul(diff, multiplier)?, close_qty)?
    } else {
        Decimal::ZERO
    };
    let released = if close_qty > Decimal::ZERO {
        if close_qty >= old_abs {
            old.margin
        } else {
            fixed_raw_div(fixed_raw_mul(old.margin, close_qty)?, old_abs)?
        }
    } else {
        Decimal::ZERO
    };
    let new_size = old.size + signed_contracts;
    let entry_price = if new_size.is_zero() {
        Decimal::ZERO
    } else if closing && close_qty == old_abs && open_qty > Decimal::ZERO {
        price
    } else if closing {
        old.entry_price
    } else {
        let before = old.size.abs();
        let new_abs = before + qty;
        let old_notional = fixed_raw_mul(old.entry_price, before)?;
        let add_notional = fixed_raw_mul(price, qty)?;
        fixed_raw_div(old_notional + add_notional, new_abs)?
    };
    let margin_target = if open_qty > Decimal::ZERO && new_size < Decimal::ZERO {
        fixed_raw_mul(im_per_contract, open_qty)?
    } else {
        Decimal::ZERO
    };
    let margin = if new_size.is_zero() {
        Decimal::ZERO
    } else {
        old.margin - released + margin_target
    };
    let cash_delta = if buying {
        -premium - fee + released
    } else {
        premium - fee - margin_target
    };
    Ok(OptionAccountOracle {
        available: state.available + cash_delta,
        held: state.held - released + margin_target,
        position: OptionPositionOracle {
            size: new_size,
            entry_price,
            margin,
            realized_pnl: old.realized_pnl + realized_delta,
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryAccountOracle {
    pub available: Decimal,
    pub held: Decimal,
    pub size: Decimal,
    pub entry_price: Decimal,
    pub margin: Decimal,
    pub realized_pnl: Decimal,
    pub liquidation_price: Decimal,
}

/// Apply one full delivery fill to a flat/idle account (no other resting
/// holds) using the ledger's inverse margin, PnL, release and fee ordering.
#[allow(clippy::too_many_arguments)]
pub fn delivery_apply_fill(
    state: DeliveryAccountOracle,
    signed_contracts: Decimal,
    fill_price: Decimal,
    leverage: u32,
    fee: Decimal,
    multiplier: Decimal,
    maintenance_margin_rate: Decimal,
    maintenance_amount_base: Decimal,
) -> TestResult<DeliveryAccountOracle> {
    if signed_contracts.is_zero() || fill_price <= Decimal::ZERO {
        return Err(Failure::new(
            "fill requires nonzero contracts and positive price",
        ));
    }
    let old_abs = state.size.abs();
    let fill_abs = signed_contracts.abs();
    let closes = state.size != Decimal::ZERO
        && (state.size > Decimal::ZERO) != (signed_contracts > Decimal::ZERO);
    let close_qty = if closes {
        old_abs.min(fill_abs)
    } else {
        Decimal::ZERO
    };
    let open_qty = fill_abs - close_qty;
    let new_size = state.size + signed_contracts;
    let closed_signed = if close_qty > Decimal::ZERO {
        if state.size > Decimal::ZERO {
            close_qty
        } else {
            -close_qty
        }
    } else {
        Decimal::ZERO
    };
    let realized_delta = if close_qty > Decimal::ZERO {
        delivery_realized_pnl(closed_signed, state.entry_price, fill_price, multiplier)?
    } else {
        Decimal::ZERO
    };
    let released_margin = if close_qty > Decimal::ZERO && old_abs > Decimal::ZERO {
        if new_size.is_zero() {
            state.margin
        } else {
            fixed_raw_div(fixed_raw_mul(state.margin, close_qty)?, old_abs)?
        }
    } else {
        Decimal::ZERO
    };
    let entry_price = if new_size.is_zero() {
        Decimal::ZERO
    } else if close_qty == old_abs && open_qty > Decimal::ZERO {
        fill_price
    } else if close_qty.is_zero() && open_qty > Decimal::ZERO {
        delivery_entry_price_after_add(state.size, state.entry_price, signed_contracts, fill_price)?
    } else {
        state.entry_price
    };
    let margin_target = if open_qty > Decimal::ZERO {
        delivery_initial_margin(open_qty, multiplier, fill_price, leverage)?
    } else {
        Decimal::ZERO
    };
    let mut margin = state.margin - released_margin;
    if new_size.is_zero() {
        margin = Decimal::ZERO;
    }
    margin += margin_target;
    let liquidation_price = if new_size.is_zero() {
        Decimal::ZERO
    } else {
        delivery_liquidation_price(
            new_size,
            entry_price,
            margin,
            multiplier,
            maintenance_margin_rate,
            maintenance_amount_base,
        )?
    };
    Ok(DeliveryAccountOracle {
        available: state.available - fee - margin_target + released_margin + realized_delta,
        held: state.held - released_margin + margin_target,
        size: new_size,
        entry_price,
        margin,
        realized_pnl: state.realized_pnl + realized_delta,
        liquidation_price,
    })
}

pub fn delivery_liquidation_price(
    signed_size: Decimal,
    entry_price: Decimal,
    margin: Decimal,
    multiplier: Decimal,
    maintenance_margin_rate: Decimal,
    maintenance_amount_base: Decimal,
) -> TestResult<Decimal> {
    if signed_size.is_zero() || entry_price <= Decimal::ZERO || margin <= Decimal::ZERO {
        return Ok(Decimal::ZERO);
    }
    let q_m = fixed_raw_mul(signed_size.abs(), multiplier)?;
    let q_m_over_entry = fixed_raw_div(q_m, entry_price)?;
    let one = Decimal::ONE;
    if signed_size > Decimal::ZERO {
        let numerator = fixed_raw_mul(q_m, one + maintenance_margin_rate)?;
        let denominator = margin + q_m_over_entry + maintenance_amount_base;
        if denominator <= Decimal::ZERO {
            return Ok(Decimal::ZERO);
        }
        fixed_raw_div(numerator, denominator)
    } else {
        let numerator = fixed_raw_mul(q_m, one - maintenance_margin_rate)?;
        let denominator = q_m_over_entry - margin - maintenance_amount_base;
        if denominator <= Decimal::ZERO {
            return Ok(Decimal::ZERO);
        }
        fixed_raw_div(numerator, denominator)
    }
}

pub fn apply_perp_fill(
    position: PerpPosition,
    signed_qty: Decimal,
    price: Decimal,
    leverage: u32,
) -> TestResult<PerpPosition> {
    if signed_qty.is_zero() {
        return Ok(position);
    }
    if leverage == 0 {
        return Err(Failure::new("leverage must be positive"));
    }
    if price <= Decimal::ZERO {
        return Err(Failure::new("fill price must be positive"));
    }
    let old_size = position.size;
    let old_abs = old_size.abs();
    let volume = signed_qty.abs();
    let opposite =
        !old_size.is_zero() && ((old_size > Decimal::ZERO) != (signed_qty > Decimal::ZERO));
    let close_qty = if opposite {
        old_abs.min(volume)
    } else {
        Decimal::ZERO
    };
    let open_qty = volume - close_qty;
    let new_size = old_size + signed_qty;
    let new_abs = new_size.abs();
    let actual_realized = if close_qty.is_zero() {
        Decimal::ZERO
    } else if old_size > Decimal::ZERO {
        fixed_mul(price - position.entry_price, close_qty)
    } else {
        fixed_mul(position.entry_price - price, close_qty)
    };
    let entry_price = if new_size.is_zero() {
        Decimal::ZERO
    } else if close_qty == old_abs && open_qty > Decimal::ZERO {
        price
    } else if close_qty.is_zero() && open_qty > Decimal::ZERO {
        fixed_div(
            fixed_mul(position.entry_price, old_abs) + fixed_mul(price, open_qty),
            new_abs,
        )?
    } else {
        position.entry_price
    };
    let released_margin = if close_qty > Decimal::ZERO && old_abs > Decimal::ZERO {
        if new_size.is_zero() {
            position.margin
        } else {
            fixed_div(fixed_mul(position.margin, close_qty), old_abs)?
        }
    } else {
        Decimal::ZERO
    };
    let target_margin = if open_qty > Decimal::ZERO {
        fixed_div(fixed_mul(price, open_qty), Decimal::from(leverage))?
    } else {
        Decimal::ZERO
    };
    let margin = if new_size.is_zero() {
        Decimal::ZERO
    } else {
        position.margin - released_margin + target_margin
    };
    Ok(PerpPosition {
        size: new_size,
        entry_price,
        margin,
        realized_pnl: position.realized_pnl + actual_realized,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn apply_spot_fill(
    balances: &BTreeMap<String, Balance>,
    side: &str,
    quantity: Decimal,
    quote_quantity: Decimal,
    base_asset: &str,
    quote_asset: &str,
    commission: Decimal,
    commission_asset: Option<&str>,
) -> TestResult<BTreeMap<String, Balance>> {
    let normalized = side.trim().to_ascii_uppercase();
    let mut result = match normalized.as_str() {
        "BUY" => {
            let updated = adjust_free(balances, base_asset, quantity);
            adjust_free(&updated, quote_asset, -quote_quantity)
        }
        "SELL" => {
            let updated = adjust_free(balances, base_asset, -quantity);
            adjust_free(&updated, quote_asset, quote_quantity)
        }
        _ => return Err(Failure::new(format!("invalid spot side {side:?}"))),
    };
    if !commission.is_zero() {
        let default_asset = if normalized == "BUY" {
            base_asset
        } else {
            quote_asset
        };
        let fee_asset = commission_asset.unwrap_or(default_asset);
        result = adjust_free(&result, fee_asset, -commission);
    }
    Ok(result)
}

pub fn apply_position_fill(
    size: Decimal,
    entry_price: Decimal,
    signed_fill_quantity: Decimal,
    fill_price: Decimal,
) -> (Decimal, Decimal, Decimal) {
    if signed_fill_quantity.is_zero() {
        return (size, entry_price, Decimal::ZERO);
    }
    if size.is_zero() {
        return (signed_fill_quantity, fill_price, Decimal::ZERO);
    }
    let same_direction = (size > Decimal::ZERO && signed_fill_quantity > Decimal::ZERO)
        || (size < Decimal::ZERO && signed_fill_quantity < Decimal::ZERO);
    if same_direction {
        let old_abs = size.abs();
        let add_abs = signed_fill_quantity.abs();
        let new_size = size + signed_fill_quantity;
        let new_notional = old_abs * entry_price + add_abs * fill_price;
        return (new_size, new_notional / new_size.abs(), Decimal::ZERO);
    }
    let closing = size.abs().min(signed_fill_quantity.abs());
    let realized = if size > Decimal::ZERO {
        (fill_price - entry_price) * closing
    } else {
        (entry_price - fill_price) * closing
    };
    let new_size = size + signed_fill_quantity;
    let new_entry = if new_size.is_zero() {
        Decimal::ZERO
    } else if (new_size > Decimal::ZERO) == (size > Decimal::ZERO) {
        entry_price
    } else {
        fill_price
    };
    (new_size, new_entry, realized)
}

pub fn position_differences(
    expected_size: Decimal,
    expected_entry: Decimal,
    expected_realized: Decimal,
    observed: &Value,
) -> Vec<String> {
    let Some(object) = observed.as_object() else {
        return vec![format!("position is not an object: {observed}")];
    };
    let mut differences = Vec::new();
    for (key, expected) in [
        ("size", expected_size),
        ("entry_price", expected_entry),
        ("realized_pnl", expected_realized),
    ] {
        let Some(value) = object.get(key) else {
            differences.push(format!("missing {key}"));
            continue;
        };
        match parse_decimal_value(value, key) {
            Ok(actual) if actual == expected => {}
            Ok(actual) => differences.push(format!("{key}: expected {expected}, got {actual}")),
            Err(error) => differences.push(error.to_string()),
        }
    }
    differences
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str_exact(text).unwrap()
    }

    fn balance(free: &str, locked: &str) -> Balance {
        Balance {
            free: dec(free),
            locked: dec(locked),
        }
    }

    fn balances() -> BTreeMap<String, Balance> {
        BTreeMap::from([
            ("GBP".to_string(), balance("100", "0")),
            ("USD".to_string(), balance("1000", "0")),
        ])
    }

    #[test]
    fn decimal_parsing_is_strict_and_exact() {
        assert_eq!(parse_decimal_str(" 1.20 ", "x").unwrap(), dec("1.2"));
        assert_eq!(
            parse_decimal_value(&json!("0.0001"), "qty").unwrap(),
            dec("0.0001")
        );
        assert!(parse_decimal_value(&json!(1.2), "price").is_err());
        assert!(parse_decimal_value(&json!(1), "price").is_err());
        assert!(parse_decimal_value(&json!(true), "price").is_err());
        assert!(parse_decimal_value(&json!(null), "price").is_err());
        assert!(parse_decimal_str("", "x").is_err());
        assert!(parse_decimal_str("abc", "x").is_err());
        assert_eq!(decimal_text(dec("1.20")), "1.2");
        assert_eq!(decimal_text(dec("0.000")), "0");
        assert_eq!(decimal_text(dec("-2.50")), "-2.5");
        assert_eq!(decimal_text(Decimal::ZERO), "0");
    }

    #[test]
    fn arithmetic_helpers_and_floor_multiple() {
        assert_eq!(sum_decimals(vec![dec("0.1"), dec("0.2")]), dec("0.3"));
        assert_eq!(sum_decimals(Vec::<Decimal>::new()), Decimal::ZERO);
        assert!(is_multiple(dec("0.03"), dec("0.01")));
        assert!(!is_multiple(dec("0.031"), dec("0.01")));
        assert!(!is_multiple(dec("1"), dec("0")));
        assert_eq!(
            floor_multiple(dec("1.239"), dec("0.01")).unwrap(),
            dec("1.23")
        );
        assert!(floor_multiple(dec("1"), dec("0")).is_err());
        assert_eq!(
            option_premium(dec("40.5"), dec("2"), dec("100")),
            dec("8100")
        );
        let amended = amended_hold_amount(dec("0.07"), dec("0.0601204"), dec("0.0450903"));
        assert!(amended < dec("1"));
        assert!(amended > dec("0.0450903"));
        assert_eq!(
            amended_hold_amount(dec("0.07"), dec("0"), dec("0.5")),
            dec("0.5")
        );
        assert_eq!(
            amended_hold_amount(dec("0.07"), dec("1"), Decimal::ZERO),
            Decimal::new(1, 18)
        );
        assert_eq!(
            perp_initial_margin(dec("48808.77"), dec("0.0001"), 5).unwrap(),
            dec("0.9761754")
        );
        assert!(perp_initial_margin(dec("1"), dec("1"), 0).is_err());
        assert_eq!(
            inverse_long_pnl(dec("1"), dec("50000"), dec("40000"), dec("100")).unwrap(),
            dec("-0.0005")
        );
        assert!(inverse_long_pnl(dec("1"), dec("0"), dec("40000"), dec("100")).is_err());
    }

    #[test]
    fn balance_parsing_and_differences() {
        let parsed = balances_from_assets_body(&json!({
            "balances": [
                {"asset": "USD", "free": "1000.00", "locked": "2.5"},
                {"asset": "GBP", "free": "10"}
            ]
        }))
        .unwrap();
        assert_eq!(parsed.get("USD").unwrap(), &balance("1000.00", "2.5"));
        assert_eq!(parsed.get("GBP").unwrap().locked, Decimal::ZERO);
        assert_eq!(parsed.get("USD").unwrap().total(), dec("1002.5"));
        assert_eq!(
            parsed.get("USD").unwrap().to_json(),
            json!({"free": "1000", "locked": "2.5"})
        );
        let parsed2 = balances_from_account_body(&json!({"balances": [{"asset":"USD","free":"1000","locked":"2.5"},{"asset":"GBP","free":"10","locked":"0"}]})).unwrap();
        assert!(balance_differences(&parsed, &parsed2).is_empty());
        assert!(
            balances_from_rows(
                json!([{"asset": "X", "free": "1"}, {"asset": "X", "free": "2"}])
                    .as_array()
                    .unwrap()
            )
            .is_err()
        );
        assert!(balances_from_assets_body(&json!({})).is_err());
        assert!(balances_from_account_body(&json!({})).is_err());
        assert!(balances_from_rows(&[json!({"asset": "", "free": "1"})]).is_err());
        assert!(balances_from_rows(&[json!({"asset": "X", "free": 1})]).is_err());
        assert!(balances_from_rows(&[json!({"asset": "X"})]).is_err());
        let mut actual = parsed.clone();
        actual.insert("USD".into(), balance("999", "2.5"));
        actual.insert("EUR".into(), balance("1", "0"));
        actual.remove("GBP");
        let diffs = balance_differences(&parsed, &actual);
        assert_eq!(diffs.len(), 3);
        assert!(diffs.iter().any(|line| line.contains("unexpected balance")));
        assert!(diffs.iter().any(|line| line.contains("missing balance")));
        assert!(diffs.iter().any(|line| line.contains("free=1000")));
    }

    #[test]
    fn spot_fill_accounting_handles_buy_sell_and_fees() {
        let start = balances();
        let after_buy = apply_spot_fill(
            &start,
            "Buy",
            dec("2"),
            dec("2.4"),
            "GBP",
            "USD",
            dec("0"),
            None,
        )
        .unwrap();
        assert_eq!(after_buy.get("GBP").unwrap().free, dec("102"));
        assert_eq!(after_buy.get("USD").unwrap().free, dec("997.6"));
        let after_buy_fee = apply_spot_fill(
            &start,
            "buy",
            dec("2"),
            dec("2.4"),
            "GBP",
            "USD",
            dec("0.01"),
            None,
        )
        .unwrap();
        assert_eq!(after_buy_fee.get("GBP").unwrap().free, dec("101.99"));
        let after_sell_fee = apply_spot_fill(
            &start,
            "SELL",
            dec("2"),
            dec("2.4"),
            "GBP",
            "USD",
            dec("0.01"),
            Some("GBP"),
        )
        .unwrap();
        assert_eq!(after_sell_fee.get("GBP").unwrap().free, dec("97.99"));
        assert_eq!(after_sell_fee.get("USD").unwrap().free, dec("1002.4"));
        let new_asset = apply_spot_fill(
            &start,
            "BUY",
            dec("1"),
            dec("1"),
            "NEW",
            "USD",
            dec("0"),
            None,
        )
        .unwrap();
        assert_eq!(new_asset.get("NEW").unwrap().free, dec("1"));
        assert!(
            apply_spot_fill(
                &start,
                "HOLD",
                dec("1"),
                dec("1"),
                "GBP",
                "USD",
                dec("0"),
                None
            )
            .is_err()
        );
        let adjusted = adjust_free(&start, "EUR", dec("5"));
        assert_eq!(adjusted.get("EUR").unwrap().free, dec("5"));
    }

    #[test]
    fn position_fill_handles_open_add_reduce_close_and_flip() {
        let (size, entry, pnl) =
            apply_position_fill(Decimal::ZERO, Decimal::ZERO, dec("2"), dec("100"));
        assert_eq!((size, entry, pnl), (dec("2"), dec("100"), Decimal::ZERO));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("2"), dec("110"));
        assert_eq!((size, entry, pnl), (dec("4"), dec("105"), Decimal::ZERO));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("-1"), dec("120"));
        assert_eq!((size, entry, pnl), (dec("3"), dec("105"), dec("15")));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("-2"), dec("90"));
        assert_eq!((size, entry, pnl), (dec("1"), dec("105"), dec("-30")));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("-2"), dec("80"));
        assert_eq!((size, entry, pnl), (dec("-1"), dec("80"), dec("-25")));
        // short entry, partial close, close, flip
        let (size, entry, pnl) =
            apply_position_fill(Decimal::ZERO, Decimal::ZERO, dec("-2"), dec("50"));
        assert_eq!((size, entry, pnl), (dec("-2"), dec("50"), Decimal::ZERO));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("-2"), dec("60"));
        assert_eq!((size, entry, pnl), (dec("-4"), dec("55"), Decimal::ZERO));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("1"), dec("40"));
        assert_eq!((size, entry, pnl), (dec("-3"), dec("55"), dec("15")));
        let (size, entry, pnl) = apply_position_fill(size, entry, dec("3"), dec("70"));
        assert_eq!(
            (size, entry, pnl),
            (Decimal::ZERO, Decimal::ZERO, dec("-45"))
        );
        let (size, entry, pnl) = apply_position_fill(dec("-1"), dec("55"), dec("1"), dec("40"));
        assert_eq!(
            (size, entry, pnl),
            (Decimal::ZERO, Decimal::ZERO, dec("15"))
        );
        let (size, entry, pnl) = apply_position_fill(dec("-1"), dec("55"), dec("2"), dec("40"));
        assert_eq!((size, entry, pnl), (dec("1"), dec("40"), dec("15")));
        let (size, entry, pnl) = apply_position_fill(dec("3"), dec("10"), Decimal::ZERO, dec("99"));
        assert_eq!((size, entry, pnl), (dec("3"), dec("10"), Decimal::ZERO));
    }

    #[test]
    fn locked_helpers_and_trade_rows_apply_exact_fees() {
        let start = balances();
        let locked = lock_and_reduce_free(&start, "USD", dec("2.5"));
        assert_eq!(locked.get("USD").unwrap().free, dec("997.5"));
        assert_eq!(locked.get("USD").unwrap().locked, dec("2.5"));
        let adjusted = adjust_locked(&locked, "USD", dec("-1"));
        assert_eq!(adjusted.get("USD").unwrap().locked, dec("1.5"));
        let rows = vec![
            json!({
                "isBuyer": true, "qty": "2", "quoteQty": "2.4",
                "commission": "0.002", "commissionAsset": "GBP"
            }),
            json!({
                "isBuyer": false, "qty": "2", "quoteQty": "2.5",
                "commission": "0.005", "commissionAsset": "USD"
            }),
        ];
        let after = apply_spot_trade_rows(&start, &rows, "GBP", "USD").unwrap();
        assert_eq!(after.get("GBP").unwrap().free, dec("99.998"));
        assert_eq!(after.get("USD").unwrap().free, dec("1000.095"));
        assert!(apply_spot_trade_rows(&start, &[json!({"qty": "1"})], "GBP", "USD").is_err());
        assert!(
            apply_spot_trade_rows(
                &start,
                &[json!({"isBuyer": true, "qty": "1", "quoteQty": "1", "commission": "x"})],
                "GBP",
                "USD"
            )
            .is_err()
        );
    }

    #[test]
    fn perp_position_oracle_matches_ledger_truncating_math() {
        let start = PerpPosition {
            size: dec("0.0011"),
            entry_price: dec("47672.848431905540925"),
            margin: dec("12.05576151649819575"),
            realized_pnl: dec("1.292840275096095018"),
        };
        let opened = apply_perp_fill(start, dec("0.0001"), dec("48583.22"), 5).unwrap();
        assert_eq!(opened.size, dec("0.0012"));
        assert_eq!(opened.entry_price, dec("47748.7127292467458475"));
        assert_eq!(opened.margin, dec("13.02742591649819575"));
        assert_eq!(opened.realized_pnl, dec("1.292840275096095018"));
        let closed = apply_perp_fill(opened, dec("-0.0001"), dec("48563.22"), 5).unwrap();
        assert_eq!(closed.size, dec("0.0011"));
        assert_eq!(closed.entry_price, dec("47748.7127292467458475"));
        assert_eq!(closed.margin, dec("11.941807090123346584"));
        assert_eq!(closed.realized_pnl, dec("1.374291002171420433"));

        let flat = apply_perp_fill(closed, dec("-0.0011"), dec("48600"), 5).unwrap();
        assert_eq!(flat.size, Decimal::ZERO);
        assert_eq!(flat.entry_price, Decimal::ZERO);
        assert_eq!(flat.margin, Decimal::ZERO);
        assert_eq!(
            flat.realized_pnl,
            closed.realized_pnl + fixed_mul(dec("48600") - closed.entry_price, dec("0.0011"))
        );
        let flipped = apply_perp_fill(start, dec("-0.0012"), dec("48000"), 5).unwrap();
        assert_eq!(flipped.size, dec("-0.0001"));
        assert_eq!(flipped.entry_price, dec("48000"));
        // Releasing the old margin by truncating multiply-then-divide leaves
        // the ledger's low-digit residue on the remaining margin.
        assert_eq!(flipped.margin, dec("0.960000000000000296"));
        assert_eq!(flipped.realized_pnl, dec("1.652707000000000000"));
        let same = apply_perp_fill(start, Decimal::ZERO, dec("1"), 5).unwrap();
        assert_eq!(same, start);
        assert!(apply_perp_fill(start, dec("1"), dec("1"), 0).is_err());
        assert!(apply_perp_fill(start, dec("1"), dec("0"), 5).is_err());
        assert!(fixed_div(dec("1"), Decimal::ZERO).is_err());
    }

    #[test]
    fn delivery_inverse_math_matches_live_probe_values() {
        let dec = |text: &str| Decimal::from_str_exact(text).unwrap();
        let multiplier = dec("100");
        let price = dec("48304.3");
        let notional = delivery_notional_base(dec("1"), multiplier, price).unwrap();
        assert_eq!(decimal_text(notional), "0.002070209070414021");
        let margin = delivery_initial_margin(dec("1"), multiplier, price, 5).unwrap();
        assert_eq!(margin, dec("0.00041405"));
        assert_eq!(
            delivery_fee_base(dec("1"), multiplier, price, dec("0.0005")).unwrap(),
            dec("0.00000104")
        );
        assert_eq!(
            delivery_fee_base(dec("1"), multiplier, price, dec("0.0002")).unwrap(),
            dec("0.00000042")
        );
        assert_eq!(
            decimal_text(
                delivery_realized_pnl(dec("1"), dec("48304.3"), dec("48304.4"), multiplier)
                    .unwrap()
            ),
            "0.000000004285756722"
        );
        assert_eq!(
            decimal_text(
                delivery_liquidation_price(
                    dec("-1"),
                    price,
                    margin,
                    multiplier,
                    dec("0.01"),
                    Decimal::ZERO
                )
                .unwrap()
            ),
            "59776.866708371872677986"
        );
        assert_eq!(
            decimal_text(
                delivery_liquidation_price(
                    dec("1"),
                    price,
                    margin,
                    multiplier,
                    dec("0.01"),
                    Decimal::ZERO
                )
                .unwrap()
            ),
            "40655.985200113435975686"
        );
        assert_eq!(
            delivery_entry_price_after_add(dec("1"), dec("100"), dec("1"), dec("200")).unwrap(),
            dec("133.333333333333333333")
        );
        assert_eq!(
            decimal_text(
                delivery_unrealized_pnl(dec("-1"), dec("48280.8"), dec("48301.62"), multiplier)
                    .unwrap()
            ),
            "-0.000000892780242519"
        );
        assert!(delivery_notional_base(dec("1"), multiplier, Decimal::ZERO).is_err());
        assert!(delivery_initial_margin(dec("1"), multiplier, price, 0).is_err());
        assert_eq!(
            delivery_fee_base(dec("1"), multiplier, price, Decimal::ZERO).unwrap(),
            Decimal::ZERO
        );
        assert!(delivery_realized_pnl(Decimal::ZERO, price, price, multiplier).is_err());
        assert!(delivery_entry_price_after_add(dec("1"), price, dec("-1"), price).is_err());
    }

    #[test]
    fn options_fill_oracle_matches_live_probe_accounting() {
        let dec = |text: &str| Decimal::from_str_exact(text).unwrap();
        let mult = Decimal::from(100);
        let base = OptionAccountOracle {
            available: Decimal::from(20000),
            held: Decimal::ZERO,
            position: OptionPositionOracle::default(),
        };
        let main_long = option_apply_fill(
            base,
            Decimal::ONE,
            dec("38.65"),
            mult,
            Decimal::ZERO,
            dec("13523"),
        )
        .unwrap();
        assert_eq!(main_long.available, dec("16135"));
        assert_eq!(main_long.held, Decimal::ZERO);
        assert_eq!(main_long.position.size, Decimal::ONE);
        assert_eq!(main_long.position.entry_price, dec("38.65"));
        assert_eq!(main_long.position.margin, Decimal::ZERO);
        assert_eq!(main_long.position.realized_pnl, Decimal::ZERO);

        let other_short = option_apply_fill(
            base,
            Decimal::from(-1),
            dec("38.65"),
            mult,
            dec("1.1595"),
            dec("13523"),
        )
        .unwrap();
        assert_eq!(other_short.available, dec("10340.8405"));
        assert_eq!(other_short.held, dec("13523"));
        assert_eq!(other_short.position.size, Decimal::from(-1));
        assert_eq!(other_short.position.margin, dec("13523"));

        let main_flat = option_apply_fill(
            main_long,
            Decimal::from(-1),
            dec("38.66"),
            mult,
            Decimal::ZERO,
            Decimal::ZERO,
        )
        .unwrap();
        assert_eq!(main_flat.available, dec("20001"));
        assert_eq!(main_flat.held, Decimal::ZERO);
        assert_eq!(main_flat.position.realized_pnl, Decimal::ONE);
        assert_eq!(main_flat.position.size, Decimal::ZERO);
        assert_eq!(main_flat.position.entry_price, Decimal::ZERO);

        let other_flat = option_apply_fill(
            other_short,
            Decimal::ONE,
            dec("38.66"),
            mult,
            dec("1.1598"),
            Decimal::ZERO,
        )
        .unwrap();
        assert_eq!(other_flat.available, dec("19996.6807"));
        assert_eq!(other_flat.held, Decimal::ZERO);
        assert_eq!(other_flat.position.realized_pnl, dec("-1"));
        assert!(
            option_apply_fill(
                base,
                Decimal::ZERO,
                dec("1"),
                mult,
                Decimal::ZERO,
                Decimal::ZERO
            )
            .is_err()
        );
    }

    #[test]
    fn position_differences_reports_mismatches() {
        let observed = json!({"size": "2", "entry_price": "105", "realized_pnl": "0"});
        assert!(position_differences(dec("2"), dec("105"), Decimal::ZERO, &observed).is_empty());
        let diffs = position_differences(dec("3"), dec("105"), dec("1"), &observed);
        assert_eq!(diffs.len(), 2);
        let missing =
            position_differences(dec("2"), dec("105"), Decimal::ZERO, &json!({"size": "2"}));
        assert_eq!(missing.len(), 2);
        let malformed = position_differences(
            dec("2"),
            dec("105"),
            Decimal::ZERO,
            &json!({"size": 2, "entry_price": "bad", "realized_pnl": "0"}),
        );
        assert_eq!(malformed.len(), 2);
        let not_object = position_differences(dec("2"), dec("105"), Decimal::ZERO, &json!([]));
        assert_eq!(not_object.len(), 1);
    }
}
