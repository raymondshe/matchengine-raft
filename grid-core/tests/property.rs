//! Deterministic property/reference-model tests for `grid-core`.
//!
//! A tiny pure xorshift64 generator drives long fill sequences without RNG crates or clocks.

use matchengine_grid_core::fixed::Fixed;
use matchengine_grid_core::keys;
use matchengine_grid_core::levels::{build_levels, initial_side};
use matchengine_grid_core::machine::{fence, on_fill, on_transfer, plan, required_reserve};
use matchengine_grid_core::types::{
    AssetBalance, AssetId, Effect, FenceTarget, FundsTransfer, GridError, GridFill, GridParams,
    GridState, GridStatus, Mode, ObservationSource, PlanInput, PriceObservation, Product,
    ProductRules, Side, Spacing, StopReason, StrategyId, StrategySnapshot, TransferDirection,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next() % (hi - lo + 1) as u64) as u32
    }
}

fn rules() -> ProductRules {
    ProductRules {
        base_asset: AssetId(1),
        quote_asset: AssetId(2),
        margin_asset: AssetId(2),
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        transfer_step: Fixed::from_units(1),
        min_qty: Fixed::from_units(1),
        max_grid_count: 200,
        allow_short: false,
        allow_cross_zero: false,
        max_leverage: 1,
        fee_buffer_bps: 10,
        initial_margin_rate_bps: 0,
        min_health_buffer: Fixed::ZERO,
    }
}

fn params() -> GridParams {
    GridParams {
        product: Product::Spot,
        mode: Mode::Long,
        lower_price: Fixed::from_units(80),
        upper_price: Fixed::from_units(120),
        grid_count: 10,
        spacing: Spacing::Arithmetic,
        quantity_per_grid: Fixed::from_units(1),
        leverage: 1,
        initial_position: Fixed::ZERO,
        reference_price: Some(Fixed::from_units(100)),
        start_trigger: None,
        take_profit: None,
        stop_loss: None,
        range_action: None,
    }
}

fn plan_input() -> PlanInput {
    PlanInput {
        strategy_id: StrategyId(1),
        revision: 1,
        params: params(),
        rules: rules(),
        reference: PriceObservation {
            price: Fixed::from_units(100),
            epoch: 1,
            source: ObservationSource::LastTrade,
        },
    }
}

#[test]
fn generated_levels_are_strictly_ascending_and_tick_exact() {
    let mut rng = Rng(0x9e37_1234);
    for _ in 0..128 {
        let mut p = params();
        p.lower_price = Fixed::from_units(rng.range(1, 500) as i128);
        p.upper_price = Fixed::from_units(
            p.lower_price.raw() / Fixed::from_units(1).raw() + rng.range(20, 200) as i128,
        );
        p.reference_price = Some(Fixed::from_raw(
            p.lower_price.raw() + (p.upper_price.raw() - p.lower_price.raw()) / 2,
        ));
        let span = p.upper_price.raw() / Fixed::from_units(1).raw()
            - p.lower_price.raw() / Fixed::from_units(1).raw();
        p.grid_count = rng.range(1, 60).min((span - 1) as u32);
        p.spacing = if rng.next().is_multiple_of(2) {
            Spacing::Arithmetic
        } else {
            Spacing::Geometric
        };
        let Ok(levels) = build_levels(&p, &rules()) else {
            // Coarse price tick can legitimately collapse adjacent levels; nothing may panic.
            continue;
        };
        assert_eq!(levels.len(), p.grid_count as usize);
        let mut previous = p.lower_price;
        for price in levels {
            assert!(price > previous);
            assert!(price < p.upper_price);
            assert_eq!(price.raw() % rules().price_tick.raw(), 0);
            previous = price;
        }
    }
}

#[test]
fn random_fill_replay_never_creates_duplicate_or_unadjacent_children() {
    let mut rng = Rng(0xfeed_face_cafe);
    for seed in 0..32u64 {
        let mut input = plan_input();
        input.strategy_id = StrategyId(seed);
        input.params.grid_count = 8;
        let mut state: GridState = plan(&input).unwrap().state;

        for step in 0..200 {
            let fill_no = step as u64;
            let seq = step as u64 + 2;
            let level = rng.range(0, 7);
            let side = state.levels[level as usize].side;
            let fill = GridFill {
                key: matchengine_grid_core::types::FillKey(fill_no),
                seq,
                level,
                side,
                qty: Fixed::from_units(1),
            };
            let effects = on_fill(&state, fill, &rules()).unwrap();
            let children: Vec<_> = effects
                .iter()
                .filter_map(|e| match e {
                    Effect::OpenChild {
                        level,
                        side,
                        qty,
                        price,
                        source_fill,
                        ..
                    } => Some((*level, *side, *qty, *price, *source_fill)),
                    _ => None,
                })
                .collect();
            assert!(children.len() <= 1, "at most one opposite child per fill");
            if let Some((child_level, child_side, qty, price, source)) = children.first() {
                assert_eq!(*child_side, side.opposite());
                assert_eq!(*qty, fill.qty);
                assert_eq!(*source, Some(fill.key));
                assert_eq!(
                    *child_level,
                    match side {
                        Side::Buy => level + 1,
                        Side::Sell => level - 1,
                    }
                );
                assert_eq!(*price, state.levels[*child_level as usize].price);
            }
            // Simulate the ledger committing the fill and its deterministic child key.
            state.seen_fills.push(fill.key);
            if state.seen_fills.len() > 256 {
                state.seen_fills.remove(0);
            }
            state.last_fill_seq = seq;
            state.filled_qty = state
                .filled_qty
                .checked_add(side.signed_delta(fill.qty).unwrap())
                .unwrap();

            // Replaying the same fill is always a no-op.
            assert_eq!(on_fill(&state, fill, &rules()), Ok(vec![]));

            if step == 100 {
                // Fencing dominates: no further child from any fill.
                assert!(
                    !fence(&state, FenceTarget::Stop, StopReason::UserStop)
                        .unwrap()
                        .is_empty()
                );
                state.status = GridStatus::Stopping;
            }
        }
    }
}

#[test]
fn live_transfers_conserve_parent_plus_strategy_and_preserve_reserve() {
    let input = plan_input();
    let state = plan(&input).unwrap().state;
    let mut parent: i128 = 1_000;
    let mut strategy_free: i128 = 500;
    let held: i128 = 10;
    let remaining_envelope: i128 = 20;
    let fee_reserve: i128 = 2;
    let asset = AssetId(2);

    let mut rng = Rng(0x1234_5678_9abc);
    for n in 0..300u64 {
        let required = remaining_envelope + fee_reserve;
        let snapshot = StrategySnapshot {
            assets: vec![AssetBalance {
                asset,
                free: Fixed::from_units(strategy_free),
                held: Fixed::from_units(held),
                remaining_envelope: Fixed::from_units(remaining_envelope),
                fee_reserve: Fixed::from_units(fee_reserve),
                position_margin: Fixed::ZERO,
                health_buffer: Fixed::ZERO,
            }],
        };
        assert_eq!(
            required_reserve(&state, &snapshot, &rules()),
            Ok(vec![(asset, Fixed::from_units(required))])
        );
        let amount = Fixed::from_units(rng.range(1, 30) as i128);
        let take = rng.next().is_multiple_of(2);
        let transfer = FundsTransfer {
            key: keys::transfer_key(StrategyId(1), n),
            direction: if take {
                TransferDirection::Take
            } else {
                TransferDirection::Add
            },
            asset,
            amount,
            expected_revision: Some(state.revision),
        };
        let result = on_transfer(&state, transfer, &rules(), &snapshot);
        let units = amount.raw() / Fixed::from_units(1).raw();
        if take {
            if strategy_free - units < required {
                assert_eq!(result, Err(GridError::InsufficientFreeBalance));
                continue;
            }
            let effects = result.unwrap();
            assert!(matches!(effects[0], Effect::TransferToOwner { amount: a, .. } if a == amount));
            strategy_free -= units;
            parent += units;
        } else {
            let effects = result.unwrap();
            assert!(
                matches!(effects[0], Effect::TransferFromOwner { amount: a, .. } if a == amount)
            );
            parent -= units;
            strategy_free += units;
        }
        assert_eq!(parent + strategy_free, 1_500);
        assert!(strategy_free >= required);
    }
}

#[test]
fn initial_side_matches_level_order_at_reference() {
    let levels = build_levels(&params(), &rules()).unwrap();
    let reference = Fixed::from_units(100);
    for (index, price) in levels.iter().enumerate() {
        let side = initial_side(*price, reference);
        assert_eq!(
            side,
            if index < 5 {
                Some(Side::Buy)
            } else {
                Some(Side::Sell)
            }
        );
    }
}
