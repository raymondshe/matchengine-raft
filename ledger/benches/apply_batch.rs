//! Large-state batch apply: allocations and wall time for one engine event page.
//!
//! The old batch path cloned the complete order/outbox maps before applying.
//! This bench builds a large idle cell, applies one fill through
//! `ApplyEngineEvents`, and reports allocations and elapsed time. Run with
//! `LEDGER_BENCH_ORDERS=445000 cargo bench --bench apply_batch`.

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;

use matchengine_ledger::LedgerState;
use matchengine_ledger::types::EngineEvent;
use matchengine_ledger::types::EngineEventKind;
use matchengine_ledger::types::FeeLeg;
use matchengine_ledger::types::FillInstruction;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::OrderSide;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;

struct CountingAllocator;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const BASE: u32 = 1;
const QUOTE: u32 = 2;
const TAKER_SEQUENCE: u64 = 900_000;
const MAKER_SEQUENCE: u64 = 900_001;

fn engine_order(side: EngineSide, price: i128, volume: i128) -> Order {
    let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

fn place(state: &mut LedgerState, order_id: u128, user: u64, side: OrderSide, hold_asset: u32) {
    let engine_side = match side {
        OrderSide::Buy => EngineSide::Buy,
        OrderSide::Sell => EngineSide::Sell,
    };
    let response = state.apply(&LedgerCommand::PlaceIntent {
        order_id,
        client_key: order_id,
        user,
        target: 1,
        side,
        base_asset: BASE,
        quote_asset: QUOTE,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        hold_id: order_id,
        hold_asset,
        hold_amount: Fixed::from_units(100),
        engine_order: engine_order(engine_side, 100, 1),
    });
    assert!(response.is_ok(), "{response}");
}

fn bind(state: &mut LedgerState, order_id: u128, sequence: u64) {
    let response = state.apply(&LedgerCommand::BindOrder {
        order_id,
        engine_id: 7,
        engine_sequence: sequence,
    });
    assert!(response.is_ok(), "{response}");
}

fn main() {
    let check = std::env::args().any(|argument| argument == "--check");
    let count = std::env::var("LEDGER_BENCH_ORDERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 10)
        .unwrap_or(200_000);
    let mut state = LedgerState::default();
    for (user, asset) in [(7, QUOTE), (8, BASE)] {
        let response = state.apply(&LedgerCommand::Deposit {
            user,
            asset,
            amount: Fixed::from_units(1_000_000_000),
            external_ref: user as u128,
        });
        assert!(response.is_ok(), "{response}");
    }

    let setup = Instant::now();
    for index in 0..count {
        let order_id = index as u128 + 1;
        let (user, side, hold_asset) = if index % 2 == 0 {
            (7, OrderSide::Buy, QUOTE)
        } else {
            (8, OrderSide::Sell, BASE)
        };
        place(&mut state, order_id, user, side, hold_asset);
    }
    // One real crossing pair at the end, unrelated to the idle mass.
    let taker = u128::MAX - 1;
    let maker = u128::MAX;
    place(&mut state, taker, 7, OrderSide::Buy, QUOTE);
    place(&mut state, maker, 8, OrderSide::Sell, BASE);
    bind(&mut state, taker, TAKER_SEQUENCE);
    bind(&mut state, maker, MAKER_SEQUENCE);
    let stats = state.stats();
    println!(
        "fixture orders={} outbox={} setup={:?}",
        stats.orders,
        stats.outbox,
        setup.elapsed()
    );

    let event = EngineEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: EngineEventKind::Fill,
        order_sequence: TAKER_SEQUENCE,
        counterparty_sequence: Some(MAKER_SEQUENCE),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        taker_fee_leg: FeeLeg::Quote,
        maker_fee: Fixed::ZERO,
        maker_fee_leg: FeeLeg::Quote,
    };
    let command = LedgerCommand::ApplyEngineEvents {
        target: 1,
        engine_id: 7,
        events: vec![event],
    };

    ALLOCATIONS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    let started = Instant::now();
    let response = state.apply(&command);
    let elapsed = started.elapsed();
    assert!(response.is_ok(), "{response}");
    let apply_allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let apply_bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "ApplyEngineEvents one fill on {} orders: {:?}, allocations={}, bytes={}",
        stats.orders, elapsed, apply_allocations, apply_bytes
    );

    // Repeat through the explicit settlement path.
    let taker = taker - 2;
    let maker = maker - 2;
    place(&mut state, taker, 7, OrderSide::Buy, QUOTE);
    place(&mut state, maker, 8, OrderSide::Sell, BASE);
    bind(&mut state, taker, TAKER_SEQUENCE + 2);
    bind(&mut state, maker, MAKER_SEQUENCE + 2);
    let command = LedgerCommand::SettleBatch {
        settlement_id: 1,
        fills: vec![FillInstruction {
            event: (1, 7, 3, 0),
            taker_order: taker,
            maker_order: maker,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: QUOTE,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: QUOTE,
        }],
    };
    ALLOCATIONS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    let started = Instant::now();
    let response = state.apply(&command);
    let elapsed = started.elapsed();
    assert!(response.is_ok(), "{response}");
    let settle_allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let settle_bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "SettleBatch one fill on {} orders: {:?}, allocations={}, bytes={}",
        stats.orders, elapsed, settle_allocations, settle_bytes
    );
    if check {
        let allocations = apply_allocations.max(settle_allocations);
        let bytes = apply_bytes.max(settle_bytes);
        let ok = allocations <= 100 && bytes <= 1_048_576;
        println!(
            "batch allocation check: allocations={allocations}<=100 bytes={bytes}<=1048576 pass={ok}"
        );
        if !ok {
            std::process::exit(1);
        }
    }
}
