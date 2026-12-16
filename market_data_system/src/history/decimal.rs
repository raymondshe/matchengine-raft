//! Exact decimal handling for the TDengine bar path.
//!
//! TDengine stores prices and volumes in `DECIMAL(38,18)`. The database is
//! exact, but a 96-bit client decimal is not: the `taos` connector maps DECIMAL
//! to `rust_decimal`, which silently loses the low digits of a 38-digit value.
//! This module therefore does two things only:
//!
//! * format an engine `Fixed` as a canonical 18-fractional-digit SQL literal;
//! * parse a `CAST(column AS VARCHAR)` result back into `Fixed` strictly.
//!
//! It also validates a complete [`BarRow`] before SQL construction. A bad row
//! is returned as a typed error instead of being allowed to poison an interval
//! batch. There is deliberately no `f64` conversion anywhere in this path.

use std::fmt;

use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::fixed::SCALE;

use super::BarRow;

/// First raw value outside the positive `DECIMAL(38,18)` range.
pub const DECIMAL_MAX_RAW: i128 = 100_000_000_000_000_000_000_000_000_000_000_000_000;

/// Formats a fixed value as `[-]<integer>.<exactly 18 digits>`.
///
/// `Fixed::to_string()` trims trailing zeros, which is fine for JSON but not
/// for a canonical SQL literal or a wire string that promises 18 decimals.
/// Call [`validate_bar`] before using this on a persisted bar.
pub fn to_sql(value: Fixed) -> String {
    let raw = value.raw();
    let sign = if raw < 0 { "-" } else { "" };
    let abs = raw.unsigned_abs();
    let whole = abs / SCALE as u128;
    let fraction = abs % SCALE as u128;
    format!("{sign}{whole}.{fraction:018}")
}

/// Alias used by the serving path: the wire carries the same canonical text.
pub fn to_wire(value: Fixed) -> String {
    to_sql(value)
}

/// Parses decimal text into an 18-scale `Fixed`, rejecting anything the
/// database could only round or overflow.
pub fn parse(text: &str) -> Option<Fixed> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.as_bytes()[0] {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (digits, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 18
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: i128 = whole.parse().ok()?;
    let fraction: i128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<i128>().ok()? * 10i128.pow((18 - fraction.len()) as u32)
    };
    let raw = whole.checked_mul(SCALE)?.checked_add(fraction)?;
    // DECIMAL(38,18) is symmetric at the endpoint: the minimum is
    // -10^38 + 1 raw unit, while +10^38 is already outside the positive range.
    if raw >= DECIMAL_MAX_RAW {
        return None;
    }
    Some(Fixed::from_raw(if negative { -raw } else { raw }))
}

/// A canonical zero, used for flat/synthetic fields.
pub fn zero_wire() -> String {
    to_sql(Fixed::ZERO)
}

/// The numeric storage constraint that rejected a [`BarRow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BarRowValidationErrorKind {
    /// A price/volume field is outside `DECIMAL(38,18)`.
    DecimalOutOfRange { raw: i128 },
    /// An OHLC price must be strictly positive.
    NonPositivePrice { raw: i128 },
    /// A volume field must be non-negative.
    NegativeValue { raw: i128 },
    /// A TDengine TIMESTAMP cannot be represented by its signed 64-bit storage.
    TimestampOutOfRange { value: u64 },
    /// A signed BIGINT/INT field exceeds its TDengine column range.
    IntegerOutOfRange { value: u64, max: u64 },
}

/// A row-level validation failure. `window_us` and `field` identify the exact
/// value to quarantine; no SQL has been constructed when this is returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarRowValidationError {
    pub window_us: u64,
    pub field: &'static str,
    pub kind: BarRowValidationErrorKind,
}

impl BarRowValidationError {
    pub fn window_us(&self) -> u64 {
        self.window_us
    }

    pub fn field(&self) -> &'static str {
        self.field
    }

    pub fn is_decimal_out_of_range(&self) -> bool {
        matches!(
            self.kind,
            BarRowValidationErrorKind::DecimalOutOfRange { .. }
        )
    }
}

impl fmt::Display for BarRowValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "bar window {} field {} is outside its TDengine numeric range",
            self.window_us, self.field
        )?;
        match self.kind {
            BarRowValidationErrorKind::DecimalOutOfRange { raw } => {
                write!(
                    formatter,
                    " (DECIMAL(38,18), raw={raw}, value={})",
                    to_sql(Fixed::from_raw(raw))
                )
            }
            BarRowValidationErrorKind::NonPositivePrice { raw } => {
                write!(
                    formatter,
                    " (price must be positive, raw={raw}, value={})",
                    to_sql(Fixed::from_raw(raw))
                )
            }
            BarRowValidationErrorKind::NegativeValue { raw } => {
                write!(
                    formatter,
                    " (value must be non-negative, raw={raw}, value={})",
                    to_sql(Fixed::from_raw(raw))
                )
            }
            BarRowValidationErrorKind::TimestampOutOfRange { value } => {
                write!(formatter, " (TIMESTAMP, max={}, value={value})", i64::MAX)
            }
            BarRowValidationErrorKind::IntegerOutOfRange { value, max } => {
                write!(formatter, " (integer, max={max}, value={value})")
            }
        }
    }
}

impl std::error::Error for BarRowValidationError {}

/// Validates every numeric field in `row` against its TDengine column type.
///
/// The eight `Fixed` fields are checked against the exact `DECIMAL(38,18)`
/// endpoints. TIMESTAMP and BIGINT columns are signed 64-bit, ordinal columns
/// are signed 32-bit INT, `trades` is BIGINT UNSIGNED, and `rev`/`source` are
/// already bounded by their Rust `i32`/`i8` types.
pub fn validate_bar(row: &BarRow) -> Result<(), BarRowValidationError> {
    fn decimal(value: Fixed) -> Result<(), BarRowValidationErrorKind> {
        let raw = value.raw();
        if raw <= -DECIMAL_MAX_RAW || raw >= DECIMAL_MAX_RAW {
            return Err(BarRowValidationErrorKind::DecimalOutOfRange { raw });
        }
        Ok(())
    }

    fn price(value: Fixed) -> Result<(), BarRowValidationErrorKind> {
        decimal(value)?;
        if value <= Fixed::ZERO {
            return Err(BarRowValidationErrorKind::NonPositivePrice { raw: value.raw() });
        }
        Ok(())
    }

    fn volume(value: Fixed) -> Result<(), BarRowValidationErrorKind> {
        decimal(value)?;
        if value < Fixed::ZERO {
            return Err(BarRowValidationErrorKind::NegativeValue { raw: value.raw() });
        }
        Ok(())
    }

    fn timestamp(value: u64) -> Result<(), BarRowValidationErrorKind> {
        if value > i64::MAX as u64 {
            return Err(BarRowValidationErrorKind::TimestampOutOfRange { value });
        }
        Ok(())
    }

    fn bigint(value: u64) -> Result<(), BarRowValidationErrorKind> {
        integer(value, i64::MAX as u64)
    }

    fn integer(value: u64, max: u64) -> Result<(), BarRowValidationErrorKind> {
        if value > max {
            return Err(BarRowValidationErrorKind::IntegerOutOfRange { value, max });
        }
        Ok(())
    }

    macro_rules! check {
        ($field:literal, $value:expr, $validator:ident) => {
            $validator($value).map_err(|kind| BarRowValidationError {
                window_us: row.ts_us,
                field: $field,
                kind,
            })?
        };
    }

    check!("ts_us", row.ts_us, timestamp);
    check!("open", row.open, price);
    check!("high", row.high, price);
    check!("low", row.low, price);
    check!("close", row.close, price);
    check!("volume", row.volume, volume);
    check!("quote_volume", row.quote_volume, volume);
    check!("taker_base", row.taker_base, volume);
    check!("taker_quote", row.taker_quote, volume);
    if let Some(value) = row.last_ts_us {
        check!("last_ts_us", value, timestamp);
    }
    if let Some(value) = row.first_log {
        check!("first_log", value, bigint);
    }
    if let Some(value) = row.last_log {
        check!("last_log", value, bigint);
    }
    if let Some(value) = row.first_ord {
        integer(u64::from(value), i32::MAX as u64).map_err(|kind| BarRowValidationError {
            window_us: row.ts_us,
            field: "first_ord",
            kind,
        })?;
    }
    if let Some(value) = row.last_ord {
        integer(u64::from(value), i32::MAX as u64).map_err(|kind| BarRowValidationError {
            window_us: row.ts_us,
            field: "last_ord",
            kind,
        })?;
    }
    check!("seq", row.seq, bigint);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_text_round_trips() {
        let value = Fixed::from_raw(123_456_789_123_456_789_123);
        let text = to_sql(value);
        assert_eq!(text, "123.456789123456789123");
        assert_eq!(parse(&text), Some(value));
    }

    #[test]
    fn max_decimal_value_is_exact() {
        let text = "99999999999999999999.999999999999999999";
        let value = parse(text).expect("38-digit value");
        assert_eq!(to_sql(value), text);
    }

    #[test]
    fn decimal_endpoints_are_exact_on_both_signs() {
        let max_text = "99999999999999999999.999999999999999999";
        let min_text = "-99999999999999999999.999999999999999999";
        assert_eq!(parse(max_text).unwrap().raw(), DECIMAL_MAX_RAW - 1);
        assert_eq!(parse(min_text).unwrap().raw(), -DECIMAL_MAX_RAW + 1);
        assert_eq!(parse("100000000000000000000"), None);
        assert_eq!(parse("-100000000000000000000"), None);
        assert_eq!(
            parse("-99999999999999999999.999999999999999999"),
            Some(Fixed::from_raw(-DECIMAL_MAX_RAW + 1))
        );
    }

    #[test]
    fn rejects_rounding_and_overflow() {
        assert_eq!(parse("1.1234567890123456789"), None);
        assert_eq!(parse("100000000000000000000"), None);
        assert_eq!(parse("1e5"), None);
        assert_eq!(parse(""), None);
    }

    fn valid_row(ts_us: u64) -> BarRow {
        let mut row = BarRow::new(ts_us);
        let price = Fixed::from_raw(SCALE);
        row.open = price;
        row.high = price;
        row.low = price;
        row.close = price;
        row
    }

    #[test]
    fn validation_identifies_every_decimal_field() {
        let fields = [
            "open",
            "high",
            "low",
            "close",
            "volume",
            "quote_volume",
            "taker_base",
            "taker_quote",
        ];
        for field in fields {
            let mut row = valid_row(1_735_689_600_000_000);
            let value = Fixed::from_raw(DECIMAL_MAX_RAW);
            match field {
                "open" => row.open = value,
                "high" => row.high = value,
                "low" => row.low = value,
                "close" => row.close = value,
                "volume" => row.volume = value,
                "quote_volume" => row.quote_volume = value,
                "taker_base" => row.taker_base = value,
                "taker_quote" => row.taker_quote = value,
                _ => unreachable!(),
            }
            let error = validate_bar(&row).unwrap_err();
            assert_eq!(error.field, field);
            assert_eq!(error.window_us, row.ts_us);
            assert_eq!(
                error.kind,
                BarRowValidationErrorKind::DecimalOutOfRange {
                    raw: DECIMAL_MAX_RAW
                }
            );
        }
    }

    #[test]
    fn validation_accepts_exact_decimal_endpoints_and_rejects_the_next_unit() {
        let mut row = valid_row(7);
        row.open = Fixed::from_raw(DECIMAL_MAX_RAW - 1);
        row.close = Fixed::from_raw(1);
        assert!(validate_bar(&row).is_ok());
        row.open = Fixed::from_raw(DECIMAL_MAX_RAW);
        assert!(matches!(
            validate_bar(&row),
            Err(BarRowValidationError {
                field: "open",
                kind: BarRowValidationErrorKind::DecimalOutOfRange { .. },
                ..
            })
        ));
        row.open = Fixed::from_raw(DECIMAL_MAX_RAW - 1);
        row.close = Fixed::from_raw(DECIMAL_MAX_RAW);
        assert!(matches!(
            validate_bar(&row),
            Err(BarRowValidationError {
                field: "close",
                kind: BarRowValidationErrorKind::DecimalOutOfRange { .. },
                ..
            })
        ));
    }

    #[test]
    fn validation_rejects_non_positive_prices_and_negative_volumes() {
        for field in ["open", "high", "low", "close"] {
            for value in [Fixed::ZERO, Fixed::from_raw(-1)] {
                let mut row = valid_row(7);
                match field {
                    "open" => row.open = value,
                    "high" => row.high = value,
                    "low" => row.low = value,
                    "close" => row.close = value,
                    _ => unreachable!(),
                }
                let error = validate_bar(&row).unwrap_err();
                assert_eq!(error.field, field);
                assert_eq!(
                    error.kind,
                    BarRowValidationErrorKind::NonPositivePrice { raw: value.raw() }
                );
                assert!(error.to_string().contains("price must be positive"));
            }
        }
        for field in ["volume", "quote_volume", "taker_base", "taker_quote"] {
            let mut row = valid_row(7);
            match field {
                "volume" => row.volume = Fixed::from_raw(-1),
                "quote_volume" => row.quote_volume = Fixed::from_raw(-1),
                "taker_base" => row.taker_base = Fixed::from_raw(-1),
                "taker_quote" => row.taker_quote = Fixed::from_raw(-1),
                _ => unreachable!(),
            }
            let error = validate_bar(&row).unwrap_err();
            assert_eq!(error.field, field);
            assert_eq!(
                error.kind,
                BarRowValidationErrorKind::NegativeValue { raw: -1 }
            );
        }
    }

    #[test]
    fn validation_catches_aggregate_overflow_before_sql() {
        let mut row = valid_row(42);
        let first = Fixed::from_raw(60_000_000_000_000_000_000_000_000_000_000_000_000);
        let second = Fixed::from_raw(50_000_000_000_000_000_000_000_000_000_000_000_000);
        row.volume = first.saturating_add(second);
        let error = validate_bar(&row).unwrap_err();
        assert_eq!(error.field, "volume");
        assert!(matches!(
            error.kind,
            BarRowValidationErrorKind::DecimalOutOfRange { .. }
        ));
        assert!(error.to_string().contains("window 42"));
        assert!(error.to_string().contains("volume"));
    }

    #[test]
    fn validation_checks_non_decimal_numeric_storage_bounds() {
        let row = BarRow::new(i64::MAX as u64 + 1);
        assert!(matches!(
            validate_bar(&row),
            Err(BarRowValidationError {
                kind: BarRowValidationErrorKind::TimestampOutOfRange { .. },
                ..
            })
        ));

        let mut row = valid_row(42);
        row.first_log = Some(i64::MAX as u64 + 1);
        assert!(matches!(
            validate_bar(&row),
            Err(BarRowValidationError {
                field: "first_log",
                kind: BarRowValidationErrorKind::IntegerOutOfRange { .. },
                ..
            })
        ));

        row.first_log = None;
        row.first_ord = Some(i32::MAX as u32 + 1);
        assert!(matches!(
            validate_bar(&row),
            Err(BarRowValidationError {
                field: "first_ord",
                kind: BarRowValidationErrorKind::IntegerOutOfRange { .. },
                ..
            })
        ));
    }
}
