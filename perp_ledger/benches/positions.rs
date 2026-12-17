//! 1M-position margin/risk benchmark.
//!
//! Run with `cargo bench --bench positions`. `PERP_BENCH_POSITIONS` overrides
//! the position count (default 1,000,000). The fixture builds the sorted
//! canonical snapshot form directly, then times the derived-index rebuild that
//! a restart performs, the serialized state hash, the apply-lock state clone,
//! the canonical snapshot encode/size, bounded liquidation queries, one
//! 10k-position funding chunk and the fill apply p50/p99.

use std::time::Instant;

use matchengine_perp_ledger::state::AccountKey;
use matchengine_perp_ledger::state::Bucket;
use matchengine_perp_ledger::state::Buckets;
use matchengine_perp_ledger::state::CanonicalState;
use matchengine_perp_ledger::state::Hold;
use matchengine_perp_ledger::state::PerpState;
use matchengine_perp_ledger::types::FundingState;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::InsuranceFund;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::MarkPoint;
use matchengine_perp_ledger::types::OrderIntent;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::OrderState;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_perp_ledger::types::Position;
use matchengine_perp_ledger::types::PositionState;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;

const INSTRUMENT: u32 = 1;
const QUOTE: u32 = 2;
const FILL_ENTRIES: usize = 10_000;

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
            max_notional: Fixed::from_units(1_000_000),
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
        max_position: Fixed::from_units(1_000_000),
        max_order: Fixed::from_units(1_000_000),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
    }
}

fn order(id: u128, user: u64, side: OrderSide, hold_id: u128, sequence: u64) -> OrderIntent {
    OrderIntent {
        id,
        client_key: id,
        user,
        instrument: INSTRUMENT,
        side,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(FILL_ENTRIES as i128 * 2),
        filled_volume: Fixed::ZERO,
        reduce_only: false,
        leverage: 10,
        hold_id,
        hold_asset: QUOTE,
        hold_amount: Fixed::from_units(10_000_000),
        state: OrderState::Open,
        cancel_pending: false,
        pending_amend: None,
        engine_id: Some(1),
        engine_sequence: Some(sequence),
        cell: 0,
        decision_id: None,
        engine_order: matchengine_raft::order_book::Order::new(
            match side {
                OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
            },
            Fixed::from_units(100),
            Fixed::from_units(FILL_ENTRIES as i128 * 2),
            0,
        ),
        created_seq: 0,
        updated_seq: 0,
    }
}

fn canonical(count: usize, all_long: bool) -> CanonicalState {
    let mut positions = Vec::with_capacity(count);
    for index in 0..count {
        let user = index as u64 + 3;
        let long = all_long || index % 2 == 0;
        let (size, liquidation_price) = if long {
            (1, 50 + (index % 100) as i128)
        } else {
            (-1, 150 + (index % 100) as i128)
        };
        positions.push((
            (user, INSTRUMENT),
            Position {
                user,
                instrument: INSTRUMENT,
                size: Fixed::from_units(size),
                entry_price: Fixed::from_units(100),
                margin: Fixed::from_units(10),
                realized_pnl: Fixed::ZERO,
                funding_index: Fixed::ZERO,
                liquidation_price: Fixed::from_units(liquidation_price),
                state: PositionState::Open,
                opened_seq: 1,
                updated_seq: 1,
            },
        ));
    }
    positions.sort_by_key(|(key, _)| *key);
    let hold = |id: u128, user: u64, order_id: u128| Hold {
        id,
        user,
        asset: QUOTE,
        remaining: Fixed::from_units(10_000_000),
        order_id: Some(order_id),
    };
    CanonicalState {
        accounts: vec![
            (
                AccountKey::user(1, QUOTE, Bucket::Held),
                Buckets {
                    available: Fixed::ZERO,
                    held: Fixed::from_units(10_000_000),
                },
            ),
            (
                AccountKey::user(2, QUOTE, Bucket::Held),
                Buckets {
                    available: Fixed::ZERO,
                    held: Fixed::from_units(10_000_000),
                },
            ),
            (
                AccountKey::external(QUOTE),
                Buckets {
                    available: Fixed::from_units(-20_000_000),
                    held: Fixed::ZERO,
                },
            ),
        ],
        holds: vec![(12, hold(12, 1, 10)), (22, hold(22, 2, 20))],
        instruments: vec![(INSTRUMENT, spec())],
        positions,
        orders: vec![
            (10, order(10, 1, OrderSide::Buy, 12, 1)),
            (20, order(20, 2, OrderSide::Sell, 22, 2)),
        ],
        client_keys: Vec::new(),
        client_order_ids: Vec::new(),
        sequence_orders: vec![((1, 1), 10), ((1, 2), 20)],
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
    let count = std::env::var("PERP_BENCH_POSITIONS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1_000_000);
    println!(
        "positions={count} position_bytes={} estimated_fixture_bytes={:.1} MiB",
        std::mem::size_of::<Position>(),
        (count * std::mem::size_of::<Position>()) as f64 / (1024.0 * 1024.0)
    );

    let fixture = canonical(count, false);
    let started = Instant::now();
    let state = PerpState::from_canonical(fixture);
    let restore = started.elapsed();
    println!(
        "restore/rebuild derived indexes: {:?} ({:.1}M positions/s)",
        restore,
        count as f64 / restore.as_secs_f64() / 1_000_000.0
    );
    println!(
        "open interest={} positions={}",
        state.instrument_risk(INSTRUMENT).unwrap().open_interest,
        state.instrument_risk(INSTRUMENT).unwrap().positions
    );

    let (hash_time, _hash) = best_of(1, || state.state_hash());
    println!("canonical encode + blake3 state hash: {hash_time:?}");

    // Snapshot path: the state machine clones the state under the apply lock,
    // then encodes the canonical form on a blocking task.
    let (clone_time, _) = best_of(1, || state.clone());
    let cap: usize = std::env::var("PERP_SNAPSHOT_CAP_BYTES")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(256 * 1024 * 1024);
    let (snapshot_time, snapshot_bytes) = best_of(1, || {
        let canonical = state.canonical();
        postcard::to_allocvec(&canonical).expect("encode snapshot")
    });
    println!("snapshot state clone (apply-lock hold): {clone_time:?}");
    println!(
        "snapshot encode: {snapshot_time:?} bytes={} mib={:.1} cap={} fits={}",
        snapshot_bytes.len(),
        snapshot_bytes.len() as f64 / (1024.0 * 1024.0),
        cap,
        snapshot_bytes.len() <= cap
    );

    let (risk_time, risk) = best_of(10, || {
        state.position_risk(3, INSTRUMENT, Fixed::from_units(100))
    });
    let risk = risk.expect("filler position exists");
    println!(
        "single position risk: {risk_time:?} health={} liq={}",
        risk.health, risk.liquidation_price
    );

    let (liq_time, candidates) = best_of(10, || {
        state.liquidation_candidates(INSTRUMENT, Fixed::from_units(60), 100)
    });
    println!(
        "bounded liquidation query (mark=60, limit=100): {liq_time:?} returned={}",
        candidates.len()
    );

    let (wide_time, wide) = best_of(5, || {
        state.liquidation_candidates(INSTRUMENT, Fixed::from_units(251), 4096)
    });
    println!(
        "wide liquidation query (mark=251, limit=4096): {wide_time:?} returned={}",
        wide.len()
    );

    // Mass-crash drill at the bounded page size: scan a 10k-position book and
    // start one liquidation per candidate. This exercises the O(1) active
    // liquidation index that replaced the per-position order scan.
    let mass_count = std::env::var("PERP_MASS_POSITIONS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(100_000);
    let mass_long = std::env::var("PERP_MASS_LONG").is_ok();
    let mut mass = PerpState::from_canonical(canonical(mass_count, mass_long));
    assert!(
        mass.apply(&PerpCommand::SetMarkCheckpoint {
            epoch: 1,
            marks: vec![(
                INSTRUMENT,
                MarkPoint {
                    index: Fixed::from_units(40),
                    mark: Fixed::from_units(40),
                    timestamp_ms: 1,
                },
            )],
        })
        .is_ok()
    );
    let started = Instant::now();
    let candidates = mass.liquidation_candidates(INSTRUMENT, Fixed::from_units(40), 4096);
    let scan = started.elapsed();
    mass.warm_adl_index(INSTRUMENT, Fixed::from_units(40));
    let mut liquidation_samples = Vec::with_capacity(mass_count);
    let mut accepted = 0usize;
    let mass_started = Instant::now();
    for index in 0..mass_count {
        let user = index as u64 + 3;
        let Some(risk) = mass.position_risk(user, INSTRUMENT, Fixed::from_units(40)) else {
            continue;
        };
        if risk.size.raw() <= 0 || risk.liquidation_price < Fixed::from_units(40) {
            continue;
        }
        let started = Instant::now();
        let outcome = mass.apply(&PerpCommand::StartLiquidationAuction {
            decision_id: user as u128 + 1,
            user,
            instrument: INSTRUMENT,
            position_seq: 1,
            volume: risk.size.abs(),
            mark_epoch: 1,
            mark: Fixed::from_units(40),
            reason: "mass crash drill".to_string(),
            evidence: "positions bench".to_string(),
        });
        liquidation_samples.push(started.elapsed());
        if outcome.is_ok() {
            accepted += 1;
        }
    }
    let drain = mass_started.elapsed();
    if liquidation_samples.is_empty() {
        eprintln!("mass drill found no liquidatable positions");
        std::process::exit(1);
    }
    liquidation_samples.sort();
    let p50 = liquidation_samples
        .get(liquidation_samples.len() / 2)
        .copied()
        .unwrap_or_default();
    let p99 = liquidation_samples
        .get(liquidation_samples.len().saturating_mul(99) / 100)
        .copied()
        .unwrap_or_default();
    let max = liquidation_samples.last().copied().unwrap_or_default();
    let stats = mass.stats();
    let adl_decisions = stats.decisions.saturating_sub(stats.liquidations);
    println!(
        "mass crash (positions={mass_count}, mode={}, page=4096): scan={scan:?} scan_returned={} accepted={accepted} \
         adl_decisions={adl_decisions} drain={drain:?} decision p50={p50:?} p99={p99:?} max={max:?}",
        if mass_long { "all-long" } else { "mixed" },
        candidates.len()
    );
    let decision_p99_us = p99.as_secs_f64() * 1_000_000.0;
    let slo_p99_us = std::env::var("PERP_SLO_DECISION_P99_US")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| *value > 0.0)
        .unwrap_or(50.0);
    let slo_drain_ms = std::env::var("PERP_SLO_DRAIN_MS")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| *value > 0.0)
        .unwrap_or(2_000.0);
    let slo_ok = decision_p99_us <= slo_p99_us && drain.as_secs_f64() * 1_000.0 <= slo_drain_ms;
    println!(
        "liquidation slo: decision_p99={decision_p99_us:.2}us<={slo_p99_us:.2}us \
         drain={:.2}ms<={slo_drain_ms:.2}ms pass={slo_ok}",
        drain.as_secs_f64() * 1_000.0
    );
    if (std::env::args().any(|argument| argument == "--check")
        || std::env::var("PERP_SLO_CHECK").is_ok())
        && !slo_ok
    {
        std::process::exit(1);
    }

    // Per-user position read: a BFF poll should be O(rows), not O(cell).
    let (view_time, view) = best_of(1, || state.positions_view(3));
    println!(
        "positions_view(one user, {} rows): {view_time:?}",
        view.len()
    );

    // The BFF poll unit: account, positions, conditionals, transfers and risk
    // under one state lock. 100 pollers model the terminal fan-out; warm the
    // first allocation before reporting the steady-state read.
    let _ = state.user_state_view(3, QUOTE, INSTRUMENT, 64, 64);
    let (user_state_time, user_state) =
        best_of(5, || state.user_state_view(3, QUOTE, INSTRUMENT, 64, 64));
    println!(
        "user_state_view(one user, {} positions): {user_state_time:?}",
        user_state.positions.len()
    );
    let (pollers_time, _) = best_of(1, || {
        for user in 3..103 {
            let _ = state.user_state_view(user, QUOTE, INSTRUMENT, 8, 8);
        }
    });
    println!("100 sequential user_state polls: {pollers_time:?}");

    let mut funded = state;
    let _ = funded.apply(&PerpCommand::BeginFundingSweep {
        instrument: INSTRUMENT,
        funding_epoch: 1,
        funding_index: Fixed::from_units(1),
        timestamp_ms: 1,
    });
    let (chunk_time, _) = best_of(1, || {
        funded.apply(&PerpCommand::SettleFundingChunk {
            instrument: INSTRUMENT,
            funding_epoch: 1,
            chunk_id: 1,
            funding_index: Fixed::from_units(1),
            max_positions: 10_000,
        })
    });
    println!("funding chunk (10,000 positions): {chunk_time:?}");

    // Fill apply path: one taker+maker fill per entry on the same 1M-position
    // state, reporting p50/p99/max over 10k entries.
    let mut samples = Vec::with_capacity(FILL_ENTRIES);
    for index in 0..FILL_ENTRIES as u64 {
        let event = PerpEvent {
            event_id: EventId {
                log_index: index + 1,
                ordinal: 0,
            },
            kind: PerpEventKind::Fill,
            order_sequence: 1,
            counterparty_sequence: Some(2),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        let started = Instant::now();
        let response = funded.apply(&PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![event]),
        });
        samples.push(started.elapsed());
        assert!(response.is_ok(), "{response:?}");
    }
    samples.sort();
    let p50 = samples[samples.len() / 2];
    let p99 = samples[samples.len() * 99 / 100 - 1];
    let max = *samples.last().unwrap();
    println!(
        "fill apply p50={p50:?} p99={p99:?} max={max:?} over {} entries",
        samples.len()
    );
}
