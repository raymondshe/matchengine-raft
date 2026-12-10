//! Pricer/risk parity with the options ledger and the ledger's margin quote.
//!
//! These tests do not need Raft: they build the same `OptionState` the ledger
//! applies and feed it the checkpoint produced by the pricing/risk modules.

use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionOutcome;
use matchengine_options_ledger::pricing::OptionRight as PricingRight;
use matchengine_options_ledger::pricing::PricingInput;
use matchengine_options_ledger::risk::OptionQuote;
use matchengine_options_ledger::risk::RiskContract;
use matchengine_options_ledger::risk::RiskParams;
use matchengine_options_ledger::risk::checkpoint;
use matchengine_options_ledger::risk::evaluate_contract;
use matchengine_options_ledger::state::OptionState;
use matchengine_options_ledger::types::ContractStatus;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionErrorCode;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_raft::order_book::Fixed;

const NOW: u64 = 1_900_000_000_000;
const DAY_MS: u64 = 86_400_000;

fn contract() -> OptionContractSpec {
    OptionContractSpec {
        contract_id: 1,
        target: 1,
        symbol_id: 1,
        underlying_id: 1,
        contract_multiplier: Fixed::from_units(100),
        quote_asset: 2,
        settlement_asset: 2,
        premium_asset: 2,
        expiry_ts: NOW + 30 * DAY_MS,
        last_trade_ts: NOW + 30 * DAY_MS,
        settlement_ts: NOW + 30 * DAY_MS + DAY_MS,
        strike: Fixed::from_units(100),
        right: OptionRight::Call,
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(100),
        max_position: Fixed::from_units(1_000),
        max_exercise: Fixed::from_units(1_000),
        status: ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 0,
        max_leverage: 8,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

fn risk_contract(spec: &OptionContractSpec) -> RiskContract {
    RiskContract::from_spec(spec)
}

#[test]
fn pricer_checkpoint_matches_the_ledger_margin_quote() {
    let spec = contract();
    let mut state = OptionState::default();
    assert!(matches!(
        state
            .apply(&OptionCommand::ConfigureContract { spec: spec.clone() })
            .outcome,
        OptionOutcome::Configured { .. }
    ));
    let policy = OptionRiskPolicy::default();
    assert!(matches!(
        state
            .apply(&OptionCommand::SetRiskPolicy {
                policy: policy.clone()
            })
            .outcome,
        OptionOutcome::RiskPolicy { .. }
    ));

    let params = RiskParams {
        underlying_id: 1,
        rate: 0.0,
        dividend: 0.0,
        stress_spot: 0.20,
        stress_vol: 0.10,
        stress_time_ms: DAY_MS,
    };
    let underlying = Fixed::from_units(100);
    let model = PricingInput {
        spot: 100.0,
        strike: 100.0,
        rate: 0.0,
        dividend: 0.0,
        vol: 0.25,
        time_years: PricingInput::time_years(NOW, spec.expiry_ts),
        right: PricingRight::Call,
    };
    let premium = Fixed::from(model.price().unwrap().price);
    let quote = OptionQuote {
        contract: 1,
        bid: premium,
        ask: premium,
        last: premium,
        volume: Fixed::from_units(10),
        open_interest: Fixed::from_units(100),
        ts_ms: NOW,
    };
    let evaluated = evaluate_contract(&params, risk_contract(&spec), quote, underlying, NOW)
        .expect("evaluate contract");
    // The quote and mark are per share; the ledger applies the multiplier to
    // premium/notional and the stress fields are already per contract.
    assert!(
        (evaluated.mark.to_f64() - model.price().unwrap().price).abs() < 1e-6,
        "mark must be per share: {}",
        evaluated.mark
    );
    let checkpoint = checkpoint(&params, 1, NOW, underlying, &[evaluated]).unwrap();
    assert!(matches!(
        state
            .apply(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint.clone()
            })
            .outcome,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    let stored = state.mark_view(1).expect("stored mark");
    assert_eq!(evaluated.mark, stored.mark);
    assert_eq!(evaluated.iv, stored.iv);
    assert_eq!(
        evaluated.stress_im_per_contract,
        stored.stress_im_per_contract
    );

    let quote = state
        .margin_quote(
            7,
            1,
            OrderSide::Sell,
            Fixed::from_units(10),
            Fixed::from_units(1),
            false,
            MarginMode::Standard,
            0,
            NOW,
        )
        .expect("margin quote");
    let per_contract_notional = underlying.max(spec.strike) * spec.contract_multiplier;
    let expected_im = (policy.im_buffer
        * evaluated
            .stress_im_per_contract
            .max(policy.im_floor_rate * per_contract_notional)
            .max(per_contract_notional / Fixed::from_units(5)))
    .ceil_to_multiple(Fixed::from_units(1));
    let expected_mm = (policy.mm_buffer
        * evaluated
            .stress_mm_per_contract
            .max(policy.mm_floor_rate * per_contract_notional))
    .ceil_to_multiple(Fixed::from_units(1));
    assert_eq!(expected_im, quote.initial_margin);
    assert_eq!(expected_mm, quote.maintenance_margin);
    assert_eq!(1, quote.risk_epoch);

    // Standard and market-maker policies are both published in the policy:
    // 6x is above the standard cap, 8x is allowed for a market maker, 9x is not.
    assert!(
        state
            .margin_quote(
                7,
                1,
                OrderSide::Sell,
                Fixed::from_units(10),
                Fixed::from_units(1),
                false,
                MarginMode::MarketMaker,
                8,
                NOW,
            )
            .is_ok()
    );
    for (mode, leverage) in [(MarginMode::Standard, 6), (MarginMode::MarketMaker, 9)] {
        let error = state
            .margin_quote(
                7,
                1,
                OrderSide::Sell,
                Fixed::from_units(10),
                Fixed::from_units(1),
                false,
                mode,
                leverage,
                NOW,
            )
            .expect_err("leverage above policy cap");
        assert_eq!(OptionErrorCode::LeverageAboveCap, error);
    }

    // The checkpoint aging out blocks new short risk but not a paid-in-full
    // buy or a reduce-only order.
    let stale_at = NOW + policy.max_risk_age_ms + 1;
    let stale = state.margin_quote(
        7,
        1,
        OrderSide::Sell,
        Fixed::from_units(10),
        Fixed::from_units(1),
        false,
        MarginMode::Standard,
        0,
        stale_at,
    );
    assert_eq!(
        Err(OptionErrorCode::StaleRisk),
        stale.map(|quote| quote.initial_margin)
    );
    assert!(
        state
            .margin_quote(
                7,
                1,
                OrderSide::Buy,
                Fixed::from_units(10),
                Fixed::from_units(1),
                false,
                MarginMode::Standard,
                0,
                stale_at,
            )
            .is_ok()
    );
}
