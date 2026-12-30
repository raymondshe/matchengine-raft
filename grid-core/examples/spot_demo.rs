//! Spot grid demo on an existing symbol: GBP/USD with its real tick/lot rules.
//!
//! Run with `cargo run --example spot_demo`. The fixture uses the GBP/USD
//! symbol config used by the lab (0.00001 price tick, 0.01 lot step).

use matchengine_grid_core::Fixed;
use matchengine_grid_core::machine::{
    on_fill, on_observation, on_transfer, plan, required_reserve,
};
use matchengine_grid_core::types::{
    AssetBalance, AssetId, Effect, FundsTransfer, GridError, GridFill, GridParams, GridStatus,
    Mode, ObservationDecision, ObservationKind, ObservationSource, PlanInput, PriceObservation,
    Product, ProductRules, Side, Spacing, StopReason, StrategyId, StrategySnapshot,
    TransferDirection,
};

/// 1.30000 expressed at the GBP/USD 0.00001 tick.
fn price(value5: i128) -> Fixed {
    Fixed::from_raw(value5 * matchengine_grid_core::SCALE / 100_000)
}

fn main() -> Result<(), GridError> {
    let tick = Fixed::from_raw(matchengine_grid_core::SCALE / 100_000);
    let lot = Fixed::from_raw(matchengine_grid_core::SCALE / 100);
    let gbp = AssetId(1);
    let usd = AssetId(2);
    let params = GridParams {
        product: Product::Spot,
        mode: Mode::Long,
        lower_price: price(129_800), // 1.29800
        upper_price: price(130_200), // 1.30200
        grid_count: 8,
        spacing: Spacing::Arithmetic,
        quantity_per_grid: Fixed::from_raw(769 * matchengine_grid_core::SCALE / 100), // 7.69 GBP
        leverage: 1,
        initial_position: Fixed::ZERO,
        reference_price: Some(price(130_000)), // 1.30000
        start_trigger: None,
        take_profit: Some(price(130_100)),
        stop_loss: Some(price(129_700)),
        range_action: None,
    };
    let rules = ProductRules {
        base_asset: gbp,
        quote_asset: usd,
        margin_asset: usd,
        price_tick: tick,
        qty_step: lot,
        transfer_step: lot,
        min_qty: lot,
        max_grid_count: 200,
        allow_short: false,
        allow_cross_zero: false,
        max_leverage: 1,
        fee_buffer_bps: 2,
        initial_margin_rate_bps: 0,
        min_health_buffer: Fixed::ZERO,
    };
    let reference = params.reference_price.unwrap();
    let result = plan(&PlanInput {
        strategy_id: StrategyId(1),
        revision: 1,
        params: params.clone(),
        rules: rules.clone(),
        reference: PriceObservation {
            price: reference,
            epoch: 1,
            source: ObservationSource::LastTrade,
        },
    })?;
    println!(
        "GBP/USD spot grid activated with {} levels",
        result.state.levels.len()
    );
    let mut children = 0;
    for effect in &result.effects {
        match effect {
            Effect::TransferFromOwner { asset, amount, .. } => {
                println!(
                    "  fund GBP/USD strategy asset {:?}: {}",
                    asset,
                    amount.raw()
                );
            }
            Effect::OpenChild {
                level,
                side,
                qty,
                price,
                ..
            } => {
                children += 1;
                println!("  child #{level} {side:?} {:?} @ {}", qty, price.raw());
            }
            _ => {}
        }
    }
    println!("  children: {children}");

    let fill = GridFill {
        key: matchengine_grid_core::types::FillKey(100),
        seq: 2,
        level: 3,
        side: Side::Buy,
        qty: params.quantity_per_grid,
    };
    let fill_effects = on_fill(&result.state, fill, &rules)?;
    println!(
        "  fill replenishment: {}",
        fill_effects.iter().any(|e| matches!(
            e,
            Effect::OpenChild {
                side: Side::Sell,
                ..
            }
        ))
    );

    let snapshot = StrategySnapshot {
        assets: vec![
            AssetBalance {
                asset: gbp,
                free: Fixed::from_raw(matchengine_grid_core::SCALE * 40),
                held: Fixed::from_raw(matchengine_grid_core::SCALE * 30),
                remaining_envelope: Fixed::ZERO,
                fee_reserve: Fixed::ZERO,
                position_margin: Fixed::ZERO,
                health_buffer: Fixed::ZERO,
            },
            AssetBalance {
                asset: usd,
                free: Fixed::from_raw(matchengine_grid_core::SCALE * 100),
                held: Fixed::from_raw(matchengine_grid_core::SCALE * 50),
                remaining_envelope: Fixed::ZERO,
                fee_reserve: Fixed::ZERO,
                position_margin: Fixed::ZERO,
                health_buffer: Fixed::ZERO,
            },
        ],
    };
    println!(
        "  required reserve: {:?}",
        required_reserve(&result.state, &snapshot, &rules)?
    );
    let add = on_transfer(
        &result.state,
        FundsTransfer {
            key: matchengine_grid_core::keys::transfer_key(StrategyId(1), 1),
            direction: TransferDirection::Add,
            asset: usd,
            amount: Fixed::from_units(10),
            expected_revision: Some(1),
        },
        &rules,
        &snapshot,
    )?;
    println!("  live add-funds effects: {}", add.len());
    let take = on_transfer(
        &result.state,
        FundsTransfer {
            key: matchengine_grid_core::keys::transfer_key(StrategyId(1), 2),
            direction: TransferDirection::Take,
            asset: usd,
            amount: Fixed::from_units(5),
            expected_revision: Some(1),
        },
        &rules,
        &snapshot,
    )?;
    println!("  live take-funds effects: {}", take.len());
    let tp_effects = on_observation(
        &result.state,
        ObservationDecision {
            decision_id: matchengine_grid_core::keys::decision_key(StrategyId(1), 5, 1),
            epoch: 5,
            revision: 1,
            kind: ObservationKind::TakeProfit,
            price: price(130_100),
            source: ObservationSource::LastTrade,
        },
        &rules,
    )?;
    let fenced = tp_effects.iter().any(|e| {
        matches!(
            e,
            Effect::SetStatus {
                status: GridStatus::Stopping,
                reason: StopReason::TakeProfit,
                ..
            }
        )
    });
    println!("  TP fence: {fenced}");
    Ok(())
}
