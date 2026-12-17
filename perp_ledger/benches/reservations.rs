//! Reduce-only reservation benchmark (TODO #46h).
//!
//! Run with `cargo bench --bench reservations`. `PERP_BENCH_ORDERS` overrides
//! the live order count (default 1,000,000). The fixture loads a state with
//! that many non-terminal reduce-only orders and one position, then times:
//!
//! - a new reduce-only placement (reservation check + index insert), and
//! - an amend of one resting reduce-only order (reservation check + hold
//!   delta).
//!
//! Before #46h both operations scanned every order; the times should stay flat
//! as `PERP_BENCH_ORDERS` grows.

use std::time::Instant;

use matchengine_perp_ledger::state::AccountKey;
use matchengine_perp_ledger::state::Bucket;
use matchengine_perp_ledger::state::Buckets;
use matchengine_perp_ledger::state::CanonicalState;
use matchengine_perp_ledger::state::PerpState;
use matchengine_perp_ledger::types::FundingState;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::InsuranceFund;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderIntent;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::OrderState;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::Position;
use matchengine_perp_ledger::types::PositionState;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;

const INSTRUMENT: u32 = 1;
const QUOTE: u32 = 2;
const USER: u64 = 1;

fn spec(order_count: usize) -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: INSTRUMENT,
        target: 1,
        symbol_id: 1,
        base_asset: 1,
        quote_asset: QUOTE,
        settlement_asset: QUOTE,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        max_leverage: 20,
        margin_tiers: vec![MarginTier {
            max_notional: Fixed::from_units(1_000_000_000),
            max_leverage: 20,
            maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
        }],
        funding_interval_ms: 8 * 60 * 60 * 1000,
        funding_notional: matchengine_perp_ledger::types::FundingNotional::Mark,
        funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
        interest_rate: Fixed::ZERO,
        liquidation_fee_rate: Fixed::ZERO,
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        max_position: Fixed::from_units(order_count as i128 + 10_000),
        max_order: Fixed::from_units(1),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
    }
}

fn resting_order(id: u128) -> OrderIntent {
    let price = Fixed::from_units(100);
    let volume = Fixed::from_units(1);
    let mut engine_order = Order::new(EngineSide::Sell, price, volume, 0);
    engine_order.symbol_id = 1;
    engine_order.owner_id = Some(USER);
    engine_order.id = id as u64;
    OrderIntent {
        id,
        client_key: id,
        user: USER,
        instrument: INSTRUMENT,
        side: OrderSide::Sell,
        price,
        volume,
        filled_volume: Fixed::ZERO,
        reduce_only: true,
        leverage: 1,
        hold_id: 0,
        hold_asset: QUOTE,
        hold_amount: Fixed::ZERO,
        state: OrderState::Open,
        cancel_pending: false,
        pending_amend: None,
        engine_id: Some(1),
        engine_sequence: Some(id as u64),
        cell: 0,
        decision_id: None,
        engine_order,
        created_seq: 0,
        updated_seq: 0,
    }
}

fn canonical(order_count: usize) -> CanonicalState {
    let mut orders = Vec::with_capacity(order_count);
    for index in 0..order_count {
        orders.push((index as u128 + 1, resting_order(index as u128 + 1)));
    }
    let position = Position {
        user: USER,
        instrument: INSTRUMENT,
        // The fixture position covers every resting order plus 100 timed
        // placements and one amend.
        size: Fixed::from_units(order_count as i128 + 10_000),
        entry_price: Fixed::from_units(100),
        margin: Fixed::ZERO,
        realized_pnl: Fixed::ZERO,
        funding_index: Fixed::ZERO,
        liquidation_price: Fixed::from_units(90),
        state: PositionState::Open,
        opened_seq: 1,
        updated_seq: 1,
    };
    CanonicalState {
        accounts: vec![(
            AccountKey::user(USER, QUOTE, Bucket::Available),
            Buckets {
                available: Fixed::from_units(1_000_000_000),
                held: Fixed::ZERO,
            },
        )],
        holds: Vec::new(),
        instruments: vec![(INSTRUMENT, spec(order_count))],
        positions: vec![((USER, INSTRUMENT), position)],
        orders,
        client_keys: Vec::new(),
        client_order_ids: Vec::new(),
        sequence_orders: Vec::new(),
        outbox: Vec::new(),
        seen_transfers: Vec::new(),
        seen_fills: Vec::new(),
        engine_cursors: Vec::new(),
        mark_checkpoint: Vec::new(),
        funding: vec![(
            INSTRUMENT,
            FundingState::new(
                8 * 60 * 60 * 1000,
                Fixed::from_units(1) / Fixed::from_units(100),
            ),
        )],
        funding_sweeps: Vec::new(),
        insurance_pools: vec![(
            1,
            InsuranceFund {
                pool: 1,
                balance: Fixed::ZERO,
            },
        )],
        mark_epoch: 0,
        outbox_seq: 0,
        seq: 0,
        outbox_leases: Vec::new(),
        conditionals: Vec::new(),
        conditional_client_keys: Vec::new(),
        decisions: Vec::new(),
        target_status: Vec::new(),
        bindings: Vec::new(),
        router_seq: 0,
        bridge_transfers: Vec::new(),
        bridge_backing: Vec::new(),
        terminal_watermark: 0,
    }
}

fn best_of<T>(rounds: usize, mut run: impl FnMut() -> T) -> (std::time::Duration, T) {
    let mut best = std::time::Duration::MAX;
    let mut result = None;
    for _ in 0..rounds {
        let started = Instant::now();
        let value = run();
        let elapsed = started.elapsed();
        if elapsed < best {
            best = elapsed;
            result = Some(value);
        }
    }
    (best, result.expect("at least one round"))
}

fn main() {
    let order_count: usize = std::env::var("PERP_BENCH_ORDERS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|count| *count > 0)
        .unwrap_or(1_000_000);
    println!("orders={order_count}");

    let started = Instant::now();
    let mut state = PerpState::from_canonical(canonical(order_count));
    println!("load + rebuild derived indexes: {:?}", started.elapsed());

    let place_order_id = order_count as u128 + 1;
    let mut next_place = place_order_id;
    let (place_time, placed) = best_of(100, || {
        let order_id = next_place;
        next_place += 1;
        let mut engine = Order::new(
            EngineSide::Sell,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        engine.symbol_id = 1;
        engine.owner_id = Some(USER);
        engine.id = order_id as u64;
        state.apply(&PerpCommand::PlacePerpIntent {
            order_id,
            client_key: order_id,
            user: USER,
            instrument: INSTRUMENT,
            side: OrderSide::Sell,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            leverage: 1,
            reduce_only: true,
            hold_id: order_id,
            hold_amount: Fixed::ZERO,
            engine_order: engine,
        })
    });
    println!(
        "reduce-only place (best of 100): {place_time:?} ({})",
        match placed.outcome {
            PerpOutcome::Intent { .. } => "accepted",
            other => {
                panic!("placement failed: {other:?}")
            }
        }
    );

    let mut next_amend = 0u128;
    let (amend_time, amended) = best_of(100, || {
        next_amend += 1;
        state.apply(&PerpCommand::AmendPerpIntent {
            order_id: next_amend,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(1),
            new_hold_amount: Fixed::from_units(1),
        })
    });
    println!(
        "reduce-only amend (best of 100): {amend_time:?} ({})",
        match amended.outcome {
            PerpOutcome::Applied { .. } => "accepted",
            other => {
                panic!("amend failed: {other:?}")
            }
        }
    );
}
