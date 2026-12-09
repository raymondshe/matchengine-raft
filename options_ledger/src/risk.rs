//! Off-ledger options risk: stress surface, checkpoints and chain models.
//!
//! The ledger applies the policy floors/caps and buffers; this module computes
//! the raw per-contract worst stress loss (`stress_im`/`stress_mm`), the mark
//! and IV, and the display/supervisor chain view.

use std::collections::BTreeMap;

use matchengine_raft::order_book::Fixed;
use serde::{Deserialize, Serialize};

use crate::pricing::Greeks as RawGreeks;
use crate::pricing::OptionRight as PricingRight;
use crate::pricing::PricingError;
use crate::pricing::PricingInput;
use crate::pricing::implied_vol;
use crate::types::ContractId;
use crate::types::OptionContractSpec;
use crate::types::OptionMark;
use crate::types::OptionRight;
use crate::types::OptionRiskCheckpoint;
use crate::types::UnderlyingId;

/// One contract's static terms used by the risk service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskContract {
    pub contract: ContractId,
    pub underlying_id: UnderlyingId,
    pub strike: Fixed,
    pub expiry_ts: u64,
    pub right: OptionRight,
    pub multiplier: Fixed,
}

impl RiskContract {
    pub fn from_spec(spec: &OptionContractSpec) -> Self {
        Self {
            contract: spec.contract_id,
            underlying_id: spec.underlying_id,
            strike: spec.strike,
            expiry_ts: spec.expiry_ts,
            right: spec.right,
            multiplier: spec.contract_multiplier,
        }
    }

    fn pricing_right(self) -> PricingRight {
        match self.right {
            OptionRight::Call => PricingRight::Call,
            OptionRight::Put => PricingRight::Put,
        }
    }
}

/// A current option quote. Prices are per contract (the engine/ledger price
/// convention); the pricing module works per base unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionQuote {
    pub contract: ContractId,
    #[serde(default)]
    pub bid: Fixed,
    #[serde(default)]
    pub ask: Fixed,
    #[serde(default)]
    pub last: Fixed,
    #[serde(default)]
    pub volume: Fixed,
    #[serde(default)]
    pub open_interest: Fixed,
    #[serde(default)]
    pub ts_ms: u64,
}

impl OptionQuote {
    pub fn mid(&self) -> Option<Fixed> {
        if self.bid > Fixed::ZERO && self.ask > Fixed::ZERO && self.ask >= self.bid {
            Some((self.bid + self.ask) / Fixed::from_units(2))
        } else if self.last > Fixed::ZERO {
            Some(self.last)
        } else if self.ask > Fixed::ZERO {
            Some(self.ask)
        } else if self.bid > Fixed::ZERO {
            Some(self.bid)
        } else {
            None
        }
    }

    pub fn is_stale(&self, now_ms: u64, max_age_ms: u64) -> bool {
        self.ts_ms == 0 || now_ms.saturating_sub(self.ts_ms) > max_age_ms
    }
}

/// Policy scenario grid evaluated off-ledger.
#[derive(Clone, Copy, Debug)]
pub struct RiskParams {
    pub underlying_id: UnderlyingId,
    pub rate: f64,
    pub dividend: f64,
    /// Adverse spot move (0.20 = 20%).
    pub stress_spot: f64,
    /// Adverse volatility move in vol points (0.10 = +10 points).
    pub stress_vol: f64,
    /// Time stress in milliseconds (usually one day).
    pub stress_time_ms: u64,
}

impl Default for RiskParams {
    fn default() -> Self {
        Self {
            underlying_id: 1,
            rate: 0.0,
            dividend: 0.0,
            stress_spot: 0.20,
            stress_vol: 0.10,
            stress_time_ms: 24 * 60 * 60 * 1_000,
        }
    }
}

impl RiskParams {
    pub fn validate(&self) -> Result<(), RiskError> {
        if self.underlying_id == 0
            || !self.rate.is_finite()
            || !self.dividend.is_finite()
            || !self.stress_spot.is_finite()
            || !self.stress_vol.is_finite()
            || self.stress_spot < 0.0
            || self.stress_spot >= 1.0
            || self.stress_vol < 0.0
        {
            return Err(RiskError::InvalidConfig);
        }
        Ok(())
    }
}

/// Per-contract Greeks in quote currency. `vega` is per vol point, `theta` per
/// day and `rho` per 1% rate move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractGreeks {
    pub delta: Fixed,
    pub gamma: Fixed,
    pub vega: Fixed,
    pub theta: Fixed,
    pub rho: Fixed,
}

/// One evaluated contract.
#[derive(Clone, Copy, Debug)]
pub struct EvaluatedOption {
    pub contract: RiskContract,
    pub quote: OptionQuote,
    /// Mid premium per contract.
    pub mid: Fixed,
    /// Fair/mark premium per contract.
    pub mark: Fixed,
    pub iv: Fixed,
    pub bid_iv: Option<Fixed>,
    pub ask_iv: Option<Fixed>,
    pub greeks: ContractGreeks,
    pub stress_im_per_contract: Fixed,
    pub stress_mm_per_contract: Fixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskError {
    InvalidConfig,
    InvalidContract,
    InvalidQuote,
    NoImpliedVol,
    NoUnderlying,
    NoMarks,
}

impl RiskError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_config",
            Self::InvalidContract => "invalid_contract",
            Self::InvalidQuote => "invalid_quote",
            Self::NoImpliedVol => "no_implied_vol",
            Self::NoUnderlying => "no_underlying",
            Self::NoMarks => "no_marks",
        }
    }
}

/// Evaluates one contract: mid → IV → mark/Greeks → worst stress loss.
pub fn evaluate_contract(
    params: &RiskParams,
    contract: RiskContract,
    quote: OptionQuote,
    underlying_price: Fixed,
    now_ms: u64,
) -> Result<EvaluatedOption, RiskError> {
    params.validate()?;
    if contract.contract == 0
        || contract.underlying_id != params.underlying_id
        || contract.strike <= Fixed::ZERO
        || contract.multiplier <= Fixed::ZERO
        || contract.expiry_ts <= now_ms
        || underlying_price <= Fixed::ZERO
    {
        return Err(RiskError::InvalidContract);
    }
    if quote.bid > Fixed::ZERO && quote.ask > Fixed::ZERO && quote.ask < quote.bid {
        return Err(RiskError::InvalidQuote);
    }
    let mid = quote.mid().ok_or(RiskError::InvalidQuote)?;
    if mid <= Fixed::ZERO {
        return Err(RiskError::InvalidQuote);
    }
    let multiplier = contract.multiplier.to_f64();
    let per_share = mid.to_f64() / multiplier;
    let time_years = PricingInput::time_years(now_ms, contract.expiry_ts);
    let base = PricingInput {
        spot: underlying_price.to_f64(),
        strike: contract.strike.to_f64(),
        rate: params.rate,
        dividend: params.dividend,
        vol: 0.0,
        time_years,
        right: contract.pricing_right(),
    };
    if time_years <= 0.0 {
        return Err(RiskError::InvalidContract);
    }
    let iv = implied_vol(per_share, &base, 1e-8).map_err(|error| match error {
        PricingError::InvalidInput => RiskError::InvalidContract,
        PricingError::NoSolution => RiskError::NoImpliedVol,
    })?;
    let priced = base
        .with_vol(iv)
        .price()
        .map_err(|_| RiskError::InvalidQuote)?;
    let mark = priced.price * multiplier;
    let side_iv = |price: Fixed| -> Option<Fixed> {
        if price <= Fixed::ZERO {
            return None;
        }
        implied_vol(price.to_f64() / multiplier, &base, 1e-8)
            .ok()
            .map(Fixed::from)
    };
    let bid_iv = side_iv(quote.bid);
    let ask_iv = side_iv(quote.ask);
    let worst = worst_stress_loss(params, &base, iv, multiplier, now_ms, contract.expiry_ts);
    Ok(EvaluatedOption {
        contract,
        quote,
        mid,
        mark: Fixed::from(mark),
        iv: Fixed::from(iv),
        bid_iv,
        ask_iv,
        greeks: contract_greeks(priced.greeks, multiplier),
        stress_im_per_contract: Fixed::from(worst),
        stress_mm_per_contract: Fixed::from(worst),
    })
}

fn contract_greeks(raw: RawGreeks, multiplier: f64) -> ContractGreeks {
    ContractGreeks {
        delta: Fixed::from(raw.delta * multiplier),
        gamma: Fixed::from(raw.gamma * multiplier),
        vega: Fixed::from(raw.vega * multiplier / 100.0),
        theta: Fixed::from(raw.theta * multiplier / 365.0),
        rho: Fixed::from(raw.rho * multiplier / 100.0),
    }
}

fn worst_stress_loss(
    params: &RiskParams,
    base: &PricingInput,
    iv: f64,
    multiplier: f64,
    now_ms: u64,
    expiry_ts: u64,
) -> f64 {
    let t0 = PricingInput::time_years(now_ms, expiry_ts);
    let base_value = base.with_vol(iv).price().map_or(0.0, |value| value.price);
    let time_stress = params.stress_time_ms as f64 / crate::pricing::YEAR_MS as f64;
    let times = [t0, (t0 - time_stress).max(0.0)];
    let spots = [
        1.0 - params.stress_spot,
        (1.0 - params.stress_spot / 2.0).max(0.0),
        1.0,
        1.0 + params.stress_spot / 2.0,
        1.0 + params.stress_spot,
    ];
    let vols = [iv, iv + params.stress_vol];
    let mut worst: f64 = 0.0;
    for spot_factor in spots {
        for vol in vols {
            for time_years in times {
                let mut scenario = *base;
                scenario.spot = base.spot * spot_factor;
                scenario.vol = vol;
                scenario.time_years = time_years;
                let value = scenario.price().map_or(0.0, |value| value.price);
                let loss = (value - base_value).max(0.0) * multiplier;
                worst = worst.max(loss);
            }
        }
    }
    worst
}

/// A checkpoint for the ledger. Marks are sorted by contract id.
pub fn checkpoint(
    params: &RiskParams,
    epoch: u64,
    now_ms: u64,
    underlying_price: Fixed,
    evaluated: &[EvaluatedOption],
) -> Result<OptionRiskCheckpoint, RiskError> {
    if underlying_price <= Fixed::ZERO || evaluated.is_empty() {
        return Err(RiskError::NoMarks);
    }
    let mut marks: Vec<OptionMark> = evaluated
        .iter()
        .map(|option| OptionMark {
            contract: option.contract.contract,
            mark: option.mark,
            iv: option.iv,
            stress_im_per_contract: option.stress_im_per_contract,
            stress_mm_per_contract: option.stress_mm_per_contract,
        })
        .collect();
    marks.sort_by_key(|mark| mark.contract);
    Ok(OptionRiskCheckpoint {
        underlying_id: params.underlying_id,
        underlying_price,
        epoch,
        ts_ms: now_ms,
        marks,
    })
}

/// One chain row for the HTTP/NATS read model.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainRow {
    pub contract: ContractId,
    pub expiry_ts: u64,
    pub right: OptionRight,
    pub strike: Fixed,
    pub bid: Fixed,
    pub ask: Fixed,
    pub last: Fixed,
    pub mark: Fixed,
    pub iv: Fixed,
    #[serde(default)]
    pub bid_iv: Option<Fixed>,
    #[serde(default)]
    pub ask_iv: Option<Fixed>,
    pub greeks: ContractGreeks,
    pub open_interest: Fixed,
    pub volume: Fixed,
    pub stress_im_per_contract: Fixed,
    pub stress_mm_per_contract: Fixed,
    pub ts_ms: u64,
}

impl ChainRow {
    pub fn from_evaluated(option: &EvaluatedOption) -> Self {
        Self {
            contract: option.contract.contract,
            expiry_ts: option.contract.expiry_ts,
            right: option.contract.right,
            strike: option.contract.strike,
            bid: option.quote.bid,
            ask: option.quote.ask,
            last: option.quote.last,
            mark: option.mark,
            iv: option.iv,
            bid_iv: option.bid_iv,
            ask_iv: option.ask_iv,
            greeks: option.greeks,
            open_interest: option.quote.open_interest,
            volume: option.quote.volume,
            stress_im_per_contract: option.stress_im_per_contract,
            stress_mm_per_contract: option.stress_mm_per_contract,
            ts_ms: option.quote.ts_ms,
        }
    }
}

/// One page of the chain, sorted by expiry, right (call first), strike and id.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainPage {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub contracts: Vec<ChainRow>,
}

pub fn chain_page(
    mut rows: Vec<ChainRow>,
    expiry_ts: Option<u64>,
    right: Option<OptionRight>,
    offset: usize,
    limit: usize,
) -> ChainPage {
    rows.retain(|row| {
        expiry_ts.is_none_or(|expiry| row.expiry_ts == expiry)
            && right.is_none_or(|wanted| row.right == wanted)
    });
    rows.sort_by_key(|row| {
        (
            row.expiry_ts,
            match row.right {
                OptionRight::Call => 0u8,
                OptionRight::Put => 1u8,
            },
            row.strike,
            row.contract,
        )
    });
    let total = rows.len();
    let limit = limit.clamp(1, 500);
    let offset = offset.min(total);
    let contracts = rows.into_iter().skip(offset).take(limit).collect();
    ChainPage {
        total,
        offset,
        limit,
        contracts,
    }
}

/// Observed IV points per expiry/right, sorted by strike.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Surface {
    pub expiry_ts: u64,
    pub right: OptionRight,
    pub points: Vec<SurfacePoint>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfacePoint {
    pub strike: Fixed,
    pub iv: Fixed,
}

pub fn surfaces(rows: &[ChainRow]) -> Vec<Surface> {
    let mut grouped: BTreeMap<(u64, OptionRight), Vec<SurfacePoint>> = BTreeMap::new();
    for row in rows {
        grouped
            .entry((row.expiry_ts, row.right))
            .or_default()
            .push(SurfacePoint {
                strike: row.strike,
                iv: row.iv,
            });
    }
    grouped
        .into_iter()
        .map(|((expiry_ts, right), mut points)| {
            points.sort_by_key(|point| point.strike);
            Surface {
                expiry_ts,
                right,
                points,
            }
        })
        .collect()
}

/// One underlying observation from a configured source.
#[derive(Clone, Copy, Debug)]
pub struct SourceSample {
    pub price: f64,
    pub ts_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    TooFewSources,
    Stale,
    InvalidPrice,
}

impl SourceError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::TooFewSources => "too_few_sources",
            Self::Stale => "stale_underlying",
            Self::InvalidPrice => "invalid_underlying_price",
        }
    }
}

fn within_bps(left: f64, right: f64, bps: f64) -> bool {
    if right <= 0.0 {
        return false;
    }
    ((left - right).abs() / right) * 10_000.0 <= bps
}

/// Median of fresh, mutually consistent source prices.
///
/// The median is computed first, then samples farther than `quorum_bps` from
/// it are dropped as outliers. At least `min_sources` must remain.
pub fn quorum_price(
    samples: &[SourceSample],
    now_ms: u64,
    max_age_ms: u64,
    min_sources: usize,
    quorum_bps: f64,
) -> Result<f64, SourceError> {
    let mut prices: Vec<f64> = samples
        .iter()
        .filter(|sample| {
            sample.price.is_finite()
                && sample.price > 0.0
                && now_ms.saturating_sub(sample.ts_ms) <= max_age_ms
        })
        .map(|sample| sample.price)
        .collect();
    if prices.len() < min_sources.max(1) {
        return Err(if prices.is_empty() {
            SourceError::Stale
        } else {
            SourceError::TooFewSources
        });
    }
    prices.sort_by(|left, right| left.total_cmp(right));
    let median = prices[prices.len() / 2];
    let accepted: Vec<f64> = prices
        .into_iter()
        .filter(|price| within_bps(*price, median, quorum_bps))
        .collect();
    if accepted.len() < min_sources.max(1) {
        return Err(SourceError::TooFewSources);
    }
    let middle = accepted.len() / 2;
    let value = if accepted.len().is_multiple_of(2) {
        (accepted[middle - 1] + accepted[middle]) / 2.0
    } else {
        accepted[middle]
    };
    if !value.is_finite() || value <= 0.0 {
        return Err(SourceError::InvalidPrice);
    }
    Ok(value)
}

/// Rejects a new price that jumps more than `max_bps` from the previous one.
/// `max_bps == 0` disables the guard.
pub fn move_allowed(previous: f64, next: f64, max_bps: f64) -> bool {
    if max_bps <= 0.0 || previous <= 0.0 {
        return true;
    }
    within_bps(next, previous, max_bps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract(right: OptionRight, strike: &str, multiplier: &str) -> RiskContract {
        RiskContract {
            contract: 1,
            underlying_id: 1,
            strike: strike.parse().unwrap(),
            expiry_ts: 2_000_000_000_000,
            right,
            multiplier: multiplier.parse().unwrap(),
        }
    }

    fn quote(price: &str) -> OptionQuote {
        OptionQuote {
            contract: 1,
            bid: price.parse().unwrap(),
            ask: price.parse().unwrap(),
            last: price.parse().unwrap(),
            volume: Fixed::from_units(10),
            open_interest: Fixed::from_units(100),
            ts_ms: 1_000,
        }
    }

    #[test]
    fn evaluation_recovers_iv_and_produces_stress_margin() {
        let params = RiskParams {
            underlying_id: 1,
            rate: 0.0,
            dividend: 0.0,
            stress_spot: 0.2,
            stress_vol: 0.1,
            stress_time_ms: 86_400_000,
        };
        let contract = contract(OptionRight::Call, "100", "100");
        let now = 1_900_000_000_000;
        let time = PricingInput::time_years(now, contract.expiry_ts);
        let model = PricingInput {
            spot: 100.0,
            strike: 100.0,
            rate: 0.0,
            dividend: 0.0,
            vol: 0.25,
            time_years: time,
            right: PricingRight::Call,
        };
        let per_contract = model.price().unwrap().price * 100.0;
        let evaluated = evaluate_contract(
            &params,
            contract,
            quote(&format!("{per_contract:.12}")),
            Fixed::from_units(100),
            now,
        )
        .unwrap();
        assert!(
            (evaluated.iv.to_f64() - 0.25).abs() < 1e-4,
            "{:?}",
            evaluated.iv
        );
        assert!(evaluated.mark > Fixed::ZERO);
        assert!(
            evaluated.stress_im_per_contract > evaluated.mark,
            "stress must exceed the premium: {:?} vs {:?}",
            evaluated.stress_im_per_contract,
            evaluated.mark
        );
        assert_eq!(
            evaluated.stress_im_per_contract,
            evaluated.stress_mm_per_contract
        );
        assert!(evaluated.greeks.delta > Fixed::ZERO);
        assert!(evaluated.greeks.gamma > Fixed::ZERO);
    }

    #[test]
    fn deep_out_of_the_money_options_still_have_stress_margin() {
        let params = RiskParams::default();
        let now = 1_900_000_000_000;
        let contract = contract(OptionRight::Call, "200", "100");
        let evaluated = evaluate_contract(
            &params,
            contract,
            quote("0.01"),
            Fixed::from_units(100),
            now,
        )
        .unwrap();
        assert!(evaluated.stress_im_per_contract > Fixed::ZERO);
    }

    #[test]
    fn checkpoint_sorts_marks_and_rejects_empty_input() {
        let params = RiskParams::default();
        let evaluated = evaluate_contract(
            &params,
            contract(OptionRight::Call, "100", "100"),
            quote("5"),
            Fixed::from_units(100),
            1_900_000_000_000,
        )
        .unwrap();
        let built = checkpoint(
            &params,
            7,
            1_900_000_000_000,
            Fixed::from_units(100),
            &[evaluated],
        )
        .unwrap();
        assert_eq!(7, built.epoch);
        assert_eq!(1, built.marks.len());
        assert_eq!(1, built.marks[0].contract);
        assert!(checkpoint(&params, 1, 1, Fixed::from_units(100), &[]).is_err());
    }

    #[test]
    fn invalid_quotes_are_rejected_and_staleness_is_visible() {
        let params = RiskParams::default();
        let mut bad = quote("5");
        bad.ask = Fixed::from_units(1);
        assert!(matches!(
            evaluate_contract(
                &params,
                contract(OptionRight::Call, "100", "100"),
                bad,
                Fixed::from_units(100),
                1_900_000_000_000,
            ),
            Err(RiskError::InvalidQuote)
        ));
        let quiet = quote("5");
        assert!(!quiet.is_stale(1_000, 1_000));
        assert!(quiet.is_stale(2_001, 1_000));
        let mut empty = quote("0");
        empty.bid = Fixed::ZERO;
        empty.ask = Fixed::ZERO;
        empty.last = Fixed::ZERO;
        assert!(matches!(
            evaluate_contract(
                &params,
                contract(OptionRight::Call, "100", "100"),
                empty,
                Fixed::from_units(100),
                1_900_000_000_000,
            ),
            Err(RiskError::InvalidQuote)
        ));
    }

    #[test]
    fn puts_and_calls_both_receive_stress_margin() {
        let params = RiskParams::default();
        let now = 1_900_000_000_000;
        let call = evaluate_contract(
            &params,
            contract(OptionRight::Call, "100", "100"),
            quote("5"),
            Fixed::from_units(100),
            now,
        )
        .unwrap();
        let put = evaluate_contract(
            &params,
            contract(OptionRight::Put, "100", "100"),
            quote("5"),
            Fixed::from_units(100),
            now,
        )
        .unwrap();
        assert!(call.stress_im_per_contract > Fixed::ZERO);
        assert!(put.stress_im_per_contract > Fixed::ZERO);
        assert!(call.greeks.delta > Fixed::ZERO);
        assert!(put.greeks.delta < Fixed::ZERO);
    }

    #[test]
    fn chain_pages_are_sorted_and_bounded() {
        let rows = vec![
            ChainRow {
                contract: 3,
                expiry_ts: 20,
                right: OptionRight::Put,
                strike: Fixed::from_units(110),
                bid: Fixed::ZERO,
                ask: Fixed::ZERO,
                last: Fixed::ZERO,
                mark: Fixed::ZERO,
                iv: Fixed::ZERO,
                bid_iv: None,
                ask_iv: None,
                greeks: ContractGreeks::default(),
                open_interest: Fixed::ZERO,
                volume: Fixed::ZERO,
                stress_im_per_contract: Fixed::ZERO,
                stress_mm_per_contract: Fixed::ZERO,
                ts_ms: 1,
            },
            ChainRow {
                contract: 2,
                expiry_ts: 20,
                right: OptionRight::Call,
                strike: Fixed::from_units(105),
                bid: Fixed::ZERO,
                ask: Fixed::ZERO,
                last: Fixed::ZERO,
                mark: Fixed::ZERO,
                iv: Fixed::ZERO,
                bid_iv: None,
                ask_iv: None,
                greeks: ContractGreeks::default(),
                open_interest: Fixed::ZERO,
                volume: Fixed::ZERO,
                stress_im_per_contract: Fixed::ZERO,
                stress_mm_per_contract: Fixed::ZERO,
                ts_ms: 1,
            },
            ChainRow {
                contract: 1,
                expiry_ts: 20,
                right: OptionRight::Call,
                strike: Fixed::from_units(100),
                bid: Fixed::ZERO,
                ask: Fixed::ZERO,
                last: Fixed::ZERO,
                mark: Fixed::ZERO,
                iv: Fixed::ZERO,
                bid_iv: None,
                ask_iv: None,
                greeks: ContractGreeks::default(),
                open_interest: Fixed::ZERO,
                volume: Fixed::ZERO,
                stress_im_per_contract: Fixed::ZERO,
                stress_mm_per_contract: Fixed::ZERO,
                ts_ms: 1,
            },
        ];
        let page = chain_page(rows, Some(20), Some(OptionRight::Call), 0, 1);
        assert_eq!(2, page.total);
        assert_eq!(1, page.contracts[0].contract);
        let page = chain_page(page.contracts, Some(20), None, 1, 10);
        assert_eq!(1, page.total);
        let empty = chain_page(Vec::new(), Some(20), None, 5, 0);
        assert_eq!(0, empty.total);
        assert_eq!(1, empty.limit);
        assert!(empty.contracts.is_empty());
    }

    #[test]
    fn surfaces_group_by_expiry_and_right() {
        let row = |contract, right, strike| ChainRow {
            contract,
            expiry_ts: 20,
            right,
            strike: Fixed::from_units(strike),
            bid: Fixed::ZERO,
            ask: Fixed::ZERO,
            last: Fixed::ZERO,
            mark: Fixed::ZERO,
            iv: Fixed::from_units(25),
            bid_iv: None,
            ask_iv: None,
            greeks: ContractGreeks::default(),
            open_interest: Fixed::ZERO,
            volume: Fixed::ZERO,
            stress_im_per_contract: Fixed::ZERO,
            stress_mm_per_contract: Fixed::ZERO,
            ts_ms: 1,
        };
        let surfaces = surfaces(&[
            row(2, OptionRight::Call, 110),
            row(1, OptionRight::Call, 100),
            row(3, OptionRight::Put, 100),
        ]);
        assert_eq!(2, surfaces.len());
        assert_eq!(OptionRight::Call, surfaces[0].right);
        assert_eq!(100, surfaces[0].points[0].strike.to_f64() as i64);
        assert_eq!(110, surfaces[0].points[1].strike.to_f64() as i64);
    }

    #[test]
    fn quorum_drops_outliers_and_stale_samples() {
        let samples = [
            SourceSample {
                price: 100.0,
                ts_ms: 1_000,
            },
            SourceSample {
                price: 100.2,
                ts_ms: 1_000,
            },
            SourceSample {
                price: 130.0,
                ts_ms: 1_000,
            },
            SourceSample {
                price: 99.9,
                ts_ms: 1,
            },
        ];
        let price = quorum_price(&samples, 1_000, 100, 2, 50.0).unwrap();
        assert!((price - 100.1).abs() < 0.2, "{price}");
        assert_eq!(
            Err(SourceError::TooFewSources),
            quorum_price(&samples, 1_000, 1_000, 3, 10.0)
        );
        assert_eq!(
            Err(SourceError::Stale),
            quorum_price(&samples[3..], 1_000, 100, 1, 50.0)
        );
    }

    #[test]
    fn move_guard_rejects_a_large_jump() {
        assert!(move_allowed(100.0, 101.0, 200.0));
        assert!(!move_allowed(100.0, 110.0, 200.0));
        assert!(move_allowed(100.0, 110.0, 0.0));
    }
}
