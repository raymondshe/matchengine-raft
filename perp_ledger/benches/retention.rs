//! Terminal-retention and outbox-index benchmark (#46i).
//!
//! Run with `cargo bench --bench retention`.
//! `PERP_BENCH_TERMINAL` (default 1,000,000) historical orders are loaded from
//! a canonical snapshot and trimmed to the retention cap; the snapshot body is
//! encoded to show the bound. `PERP_BENCH_PENDING` (default 100,000) pending
//! outbox records are then claimed to compare the per-target index with the
//! legacy full-map scan/sort.

use std::time::Instant;

use matchengine_perp_ledger::state::CanonicalState;
use matchengine_perp_ledger::state::MAX_TERMINAL_ORDERS;
use matchengine_perp_ledger::state::PerpState;
use matchengine_perp_ledger::types::FundingState;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::InsuranceFund;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderIntent;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::OrderState;
use matchengine_perp_ledger::types::OutboxKind;
use matchengine_perp_ledger::types::OutboxRecord;
use matchengine_perp_ledger::types::OutboxState;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;

const INSTRUMENT: u32 = 1;
const QUOTE: u32 = 2;
const USER: u64 = 1;

fn spec() -> InstrumentSpec {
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
        max_position: Fixed::from_units(100_000_000),
        max_order: Fixed::from_units(1),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
    }
}

fn order(id: u128, terminal: bool) -> OrderIntent {
    let price = Fixed::from_units(100);
    let volume = Fixed::from_units(1);
    let mut engine = Order::new(EngineSide::Buy, price, volume, 0);
    engine.symbol_id = 1;
    engine.owner_id = Some(USER);
    engine.id = id as u64;
    OrderIntent {
        id,
        client_key: id,
        user: USER,
        instrument: INSTRUMENT,
        side: OrderSide::Buy,
        price,
        volume,
        filled_volume: if terminal { volume } else { Fixed::ZERO },
        reduce_only: false,
        leverage: 1,
        hold_id: 0,
        hold_asset: QUOTE,
        hold_amount: Fixed::ZERO,
        state: if terminal {
            OrderState::Filled
        } else {
            OrderState::Open
        },
        cancel_pending: false,
        pending_amend: None,
        engine_id: Some(1),
        engine_sequence: Some(id as u64),
        cell: 0,
        decision_id: None,
        engine_order: engine,
        created_seq: id as u64,
        updated_seq: id as u64,
    }
}

fn canonical(orders: Vec<OrderIntent>, outbox: Vec<OutboxRecord>) -> CanonicalState {
    let order_rows = orders
        .into_iter()
        .map(|order| (order.id, order))
        .collect::<Vec<_>>();
    let outbox_rows = outbox
        .into_iter()
        .map(|record| ((record.order_id, record.kind), record))
        .collect::<Vec<_>>();
    CanonicalState {
        accounts: Vec::new(),
        holds: Vec::new(),
        instruments: vec![(INSTRUMENT, spec())],
        positions: Vec::new(),
        orders: order_rows,
        client_keys: Vec::new(),
        client_order_ids: Vec::new(),
        sequence_orders: Vec::new(),
        outbox: outbox_rows,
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

fn env_count(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|count| *count > 0)
        .unwrap_or(default)
}

fn main() {
    let terminal_count = env_count("PERP_BENCH_TERMINAL", 1_000_000);
    let fill_count = env_count("PERP_BENCH_FILLS", 1_000_000);
    let pending_count = env_count("PERP_BENCH_PENDING", 100_000);
    let cap = 256 * 1024 * 1024;

    let historical = (0..terminal_count)
        .map(|index| order(index as u128 + 1, true))
        .collect::<Vec<_>>();
    let mut snapshot = canonical(historical, Vec::new());
    snapshot.seen_fills = (0..fill_count).map(|index| (1, index as u64, 0)).collect();
    let started = Instant::now();
    let state = PerpState::from_canonical(snapshot);
    let load_time = started.elapsed();
    let snapshot_state = state.canonical();
    let retained = snapshot_state.orders.len();
    let retained_fills = snapshot_state.seen_fills.len();
    let watermark = snapshot_state.terminal_watermark;
    let started = Instant::now();
    let body = postcard::to_allocvec(&snapshot_state).expect("encode terminal-retention state");
    let encode_time = started.elapsed();
    println!(
        "terminal orders: loaded={terminal_count} retained={retained} cap={MAX_TERMINAL_ORDERS} \
         watermark={watermark}"
    );
    println!(
        "seen fills: loaded={fill_count} retained={retained_fills} cap={}",
        matchengine_perp_ledger::state::MAX_SEEN_FILLS
    );
    println!("terminal load/trim: {load_time:?}; encode: {encode_time:?}");
    println!(
        "terminal snapshot: bytes={} mib={:.1} cap={} fits={}",
        body.len(),
        body.len() as f64 / (1024.0 * 1024.0),
        cap,
        body.len() <= cap
    );
    drop(state);
    let started = Instant::now();
    let reloaded = PerpState::from_canonical(snapshot_state);
    println!(
        "retained reload/rebuild: {:?} (orders={})",
        started.elapsed(),
        reloaded.stats().orders
    );
    drop(reloaded);
    drop(body);

    let pending = (0..pending_count)
        .map(|index| {
            let id = index as u128 + 1;
            OutboxRecord {
                order_id: id,
                kind: OutboxKind::Submit,
                state: OutboxState::Pending,
                attempts: 0,
                seq: id as u64,
            }
        })
        .collect::<Vec<_>>();
    let open_orders = (0..pending_count)
        .map(|index| order(index as u128 + 1, false))
        .collect::<Vec<_>>();
    let started = Instant::now();
    let mut state = PerpState::from_canonical(canonical(open_orders, pending));
    println!("pending load/index: {:?}", started.elapsed());

    let started = Instant::now();
    let mut scan: Vec<OutboxRecord> = state
        .outbox()
        .values()
        .filter(|record| record.state == OutboxState::Pending)
        .copied()
        .collect();
    scan.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
    scan.truncate(128);
    println!("legacy pending scan/sort/truncate: {:?}", started.elapsed());

    let started = Instant::now();
    let claimed = state.claim_outbox(1, 1_000_000, 1_000, 128, &[1]);
    println!(
        "indexed claim 128 of {pending_count}: {:?} ({} rows; scan rows {})",
        started.elapsed(),
        claimed.len(),
        scan.len()
    );
}
