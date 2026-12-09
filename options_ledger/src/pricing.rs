//! European Black-Scholes pricing, implied volatility and Greeks.
//!
//! This module is off-ledger: the ledger never performs Black-Scholes. Values
//! are computed in `f64` here and converted to 18-scale `Fixed` only at the
//! risk-checkpoint / API boundary.

use matchengine_raft::order_book::Fixed;

/// One year in milliseconds (365 days). Expiry time is quoted in milliseconds
/// from the Unix epoch throughout the engine and ledger.
pub const YEAR_MS: u64 = 365 * 24 * 60 * 60 * 1_000;

/// A Black-Scholes input per base unit.
#[derive(Clone, Copy, Debug)]
pub struct PricingInput {
    pub spot: f64,
    pub strike: f64,
    /// Continuously compounded risk-free rate.
    pub rate: f64,
    /// Continuous dividend / carry yield.
    pub dividend: f64,
    /// Implied volatility as a fraction (0.25 = 25%).
    pub vol: f64,
    /// Time to expiry in years.
    pub time_years: f64,
    pub right: OptionRight,
}

/// Greeks per base unit. `vega` is per 1.0 volatility (divide by 100 for one
/// vol point); `theta` is per year.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Greeks {
    pub delta: f64,
    pub gamma: f64,
    pub vega: f64,
    pub theta: f64,
    pub rho: f64,
}

/// A price and its Greeks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pricing {
    pub price: f64,
    pub greeks: Greeks,
}

/// Option right, mirrored from the ledger's enum to keep this module free of
/// wire types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionRight {
    Call,
    Put,
}

/// Errors from an IV solve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PricingError {
    InvalidInput,
    NoSolution,
}

impl PricingInput {
    /// Normalizes time/vol and handles expiry/intrinsic values.
    pub fn validate(&self) -> Result<(), PricingError> {
        if !self.spot.is_finite()
            || !self.strike.is_finite()
            || !self.rate.is_finite()
            || !self.dividend.is_finite()
            || self.spot <= 0.0
            || self.strike <= 0.0
            || !self.vol.is_finite()
            || self.vol < 0.0
            || !self.time_years.is_finite()
            || self.time_years < 0.0
        {
            return Err(PricingError::InvalidInput);
        }
        Ok(())
    }

    pub fn time_years(now_ms: u64, expiry_ms: u64) -> f64 {
        expiry_ms.saturating_sub(now_ms) as f64 / YEAR_MS as f64
    }

    pub fn with_time(mut self, time_years: f64) -> Self {
        self.time_years = time_years.max(0.0);
        self
    }

    pub fn with_vol(mut self, vol: f64) -> Self {
        self.vol = vol.max(0.0);
        self
    }

    pub fn with_spot(mut self, spot: f64) -> Self {
        self.spot = spot.max(0.0);
        self
    }

    /// Black-Scholes price and Greeks. Expired or zero-vol inputs return the
    /// intrinsic value (and a step delta), never NaN.
    pub fn price(&self) -> Result<Pricing, PricingError> {
        self.validate()?;
        if self.time_years <= 0.0 || self.vol <= 0.0 {
            let intrinsic = self.intrinsic();
            let delta = match (self.right, self.spot - self.strike) {
                (OptionRight::Call, spread) if spread > 0.0 => 1.0,
                (OptionRight::Put, spread) if spread < 0.0 => -1.0,
                _ => 0.0,
            };
            return Ok(Pricing {
                price: intrinsic,
                greeks: Greeks {
                    delta,
                    ..Greeks::default()
                },
            });
        }
        let sqrt_t = self.time_years.sqrt();
        let vol_sqrt_t = self.vol * sqrt_t;
        let d1 = ((self.spot / self.strike).ln()
            + (self.rate - self.dividend + 0.5 * self.vol * self.vol) * self.time_years)
            / vol_sqrt_t;
        let d2 = d1 - vol_sqrt_t;
        let nd1 = normal_cdf(d1);
        let nd2 = normal_cdf(d2);
        let discount_r = (-self.rate * self.time_years).exp();
        let discount_q = (-self.dividend * self.time_years).exp();
        let density = normal_pdf(d1);
        let (price, delta, theta, rho) = match self.right {
            OptionRight::Call => (
                self.spot * discount_q * nd1 - self.strike * discount_r * nd2,
                discount_q * nd1,
                -self.spot * discount_q * density * self.vol / (2.0 * sqrt_t)
                    - self.rate * self.strike * discount_r * nd2
                    + self.dividend * self.spot * discount_q * nd1,
                self.strike * self.time_years * discount_r * nd2,
            ),
            OptionRight::Put => (
                self.strike * discount_r * normal_cdf(-d2)
                    - self.spot * discount_q * normal_cdf(-d1),
                -discount_q * normal_cdf(-d1),
                -self.spot * discount_q * density * self.vol / (2.0 * sqrt_t)
                    + self.rate * self.strike * discount_r * normal_cdf(-d2)
                    - self.dividend * self.spot * discount_q * normal_cdf(-d1),
                -self.strike * self.time_years * discount_r * normal_cdf(-d2),
            ),
        };
        let gamma = discount_q * density / (self.spot * vol_sqrt_t);
        let vega = self.spot * discount_q * density * sqrt_t;
        Ok(Pricing {
            price: price.max(0.0),
            greeks: Greeks {
                delta,
                gamma,
                vega,
                theta,
                rho,
            },
        })
    }

    pub fn intrinsic(&self) -> f64 {
        match self.right {
            OptionRight::Call => (self.spot - self.strike).max(0.0),
            OptionRight::Put => (self.strike - self.spot).max(0.0),
        }
    }

    /// No-arbitrage lower bound used by the IV solver. Negative rates/dividends
    /// are allowed, so the bound is the discounted intrinsic value, not the
    /// undiscounted expiry intrinsic.
    fn lower_bound(&self) -> f64 {
        let discount_q = (-self.dividend * self.time_years.max(0.0)).exp();
        let discount_r = (-self.rate * self.time_years.max(0.0)).exp();
        match self.right {
            OptionRight::Call => (self.spot * discount_q - self.strike * discount_r).max(0.0),
            OptionRight::Put => (self.strike * discount_r - self.spot * discount_q).max(0.0),
        }
    }

    /// Upper bound used by the IV solver. A European call cannot exceed the
    /// discounted spot and a put cannot exceed the discounted strike.
    fn upper_bound(&self) -> f64 {
        let discount_q = (-self.dividend * self.time_years.max(0.0)).exp();
        let discount_r = (-self.rate * self.time_years.max(0.0)).exp();
        match self.right {
            OptionRight::Call => self.spot * discount_q,
            OptionRight::Put => self.strike * discount_r,
        }
    }
}

/// Solves implied volatility from a premium per base unit.
///
/// Uses bisection so a flat or discontinuous vega near expiry cannot diverge.
pub fn implied_vol(
    target_price: f64,
    input: &PricingInput,
    tolerance: f64,
) -> Result<f64, PricingError> {
    input.validate()?;
    if !target_price.is_finite() || target_price < 0.0 {
        return Err(PricingError::InvalidInput);
    }
    if input.time_years <= 0.0 {
        return Err(PricingError::NoSolution);
    }
    let lower = input.lower_bound();
    if target_price + tolerance < lower {
        return Err(PricingError::NoSolution);
    }
    let upper = input.upper_bound();
    if target_price > upper + tolerance {
        return Err(PricingError::NoSolution);
    }
    let mut low = 1e-6;
    let mut high = 5.0;
    let target = target_price;
    let low_price = input.with_vol(low).price()?.price;
    if target <= low_price + tolerance {
        return Ok(low);
    }
    let high_price = input.with_vol(high).price()?.price;
    if target >= high_price - tolerance {
        return Ok(high);
    }
    for _ in 0..200 {
        let mid = 0.5 * (low + high);
        let price = input.with_vol(mid).price()?.price;
        if (price - target).abs() <= tolerance {
            return Ok(mid);
        }
        if price < target {
            low = mid;
        } else {
            high = mid;
        }
        if high - low < 1e-9 {
            break;
        }
    }
    Ok(0.5 * (low + high))
}

/// Converts a per-base-unit price to the ledger's `Fixed`.
pub fn fixed_price(value: f64) -> Fixed {
    Fixed::from(value)
}

fn normal_pdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// Standard normal CDF using the Abramowitz-Stegun 7.1.26 error function.
fn normal_cdf(x: f64) -> f64 {
    0.5 * (1.0 + erf(x / std::f64::consts::SQRT_2))
}

fn erf(x: f64) -> f64 {
    // Maximum absolute error ~1.5e-7, sufficient for pricing/IV display.
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-x * x).exp();
    sign * y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(right: OptionRight, vol: f64) -> PricingInput {
        PricingInput {
            spot: 100.0,
            strike: 100.0,
            rate: 0.05,
            dividend: 0.0,
            vol,
            time_years: 1.0,
            right,
        }
    }

    #[test]
    fn at_the_money_black_scholes_matches_the_reference_values() {
        let call = input(OptionRight::Call, 0.2).price().unwrap();
        let put = input(OptionRight::Put, 0.2).price().unwrap();
        // Reference: 10.4506 (r=5%, T=1, sigma=20%).
        assert!((call.price - 10.450_584).abs() < 1e-5, "{}", call.price);
        assert!((put.price - 5.573_526).abs() < 1e-5, "{}", put.price);
        assert!((call.greeks.delta - 0.636_831).abs() < 1e-5);
        assert!((put.greeks.delta + 0.363_169).abs() < 1e-5);
        assert!(call.greeks.gamma > 0.0);
        assert!(call.greeks.vega > 0.0);
    }

    #[test]
    fn put_call_parity_holds() {
        let call = input(OptionRight::Call, 0.35).price().unwrap();
        let put = input(OptionRight::Put, 0.35).price().unwrap();
        let parity = 100.0 - 100.0 * (-0.05_f64).exp();
        assert!((call.price - put.price - parity).abs() < 1e-6);
    }

    #[test]
    fn implied_vol_round_trips_a_range_of_strikes_and_vols() {
        for vol in [0.08, 0.15, 0.25, 0.5, 1.2] {
            for strike in [50.0, 80.0, 100.0, 120.0, 200.0] {
                for right in [OptionRight::Call, OptionRight::Put] {
                    let mut base = input(right, vol);
                    base.strike = strike;
                    let price = base.price().unwrap().price;
                    if price <= 1e-8 || base.with_vol(vol).price().unwrap().greeks.vega < 1e-4 {
                        // A deeply in-the-money contract is insensitive to
                        // volatility; IV is not recoverable at display precision.
                        continue;
                    }
                    let solved = implied_vol(price, &base, 1e-10).unwrap_or_else(|error| {
                        panic!(
                            "vol {vol} strike {strike} right {right:?} price {price} lower {} upper {}: {error:?}",
                            base.lower_bound(), base.upper_bound()
                        )
                    });
                    assert!(
                        (solved - vol).abs() < 2e-5,
                        "vol {vol} strike {strike} right {right:?}: {solved}"
                    );
                }
            }
        }
    }

    #[test]
    fn greeks_match_finite_differences() {
        let base = input(OptionRight::Call, 0.3);
        let value = base.price().unwrap();
        let eps = 1e-4;
        let up = base.with_spot(base.spot + eps).price().unwrap().price;
        let down = base.with_spot(base.spot - eps).price().unwrap().price;
        let delta = (up - down) / (2.0 * eps);
        let gamma = (up - 2.0 * value.price + down) / (eps * eps);
        assert!((value.greeks.delta - delta).abs() < 1e-5);
        assert!((value.greeks.gamma - gamma).abs() < 1e-4);

        let vol_up = base.with_vol(base.vol + eps).price().unwrap().price;
        let vol_down = base.with_vol(base.vol - eps).price().unwrap().price;
        let vega = (vol_up - vol_down) / (2.0 * eps);
        assert!((value.greeks.vega - vega).abs() < 1e-3);
    }

    #[test]
    fn expired_options_return_intrinsic_value() {
        let mut base = input(OptionRight::Call, 0.3);
        base.time_years = 0.0;
        let value = base.price().unwrap();
        assert_eq!(0.0, value.price);
        assert_eq!(0.0, value.greeks.gamma);
        base.spot = 120.0;
        assert_eq!(20.0, base.price().unwrap().price);
        assert_eq!(1.0, base.price().unwrap().greeks.delta);
    }

    #[test]
    fn an_impossible_price_has_no_implied_vol() {
        let base = input(OptionRight::Call, 0.2);
        assert_eq!(
            Err(PricingError::InvalidInput),
            implied_vol(-1.0, &base, 1e-6)
        );
        assert_eq!(
            Err(PricingError::NoSolution),
            implied_vol(1_000.0, &base, 1e-6)
        );
        assert_eq!(
            Err(PricingError::InvalidInput),
            implied_vol(1.0, &base.with_spot(0.0), 1e-6)
        );
    }
}
