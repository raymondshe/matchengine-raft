//! Options-ledger 100k/1M-position acceptance benchmark (#57).
//!
//! Builds a canonical fixture with 100+ option contracts and 100k/1M open
//! positions, then measures:
//! - snapshot encode/write and restart restore/rebuild;
//! - copy-on-write snapshot overlap and apply-lock hold;
//! - hot read p50/p99 (risk page, contract risk, position, user state);
//! - contract-scoped risk-sweep cost across every contract;
//! - placement apply p50/p99 (uncontended and while readers contend);
//! - per-apply state-lock wait under reader load.
//!
//! ```sh
//! cargo bench --manifest-path options_ledger/Cargo.toml \
//!   --features bench-support --bench positions
//! OPTIONS_BENCH_POSITIONS=100000 OPTIONS_BENCH_CONTRACTS=128 \
//!   cargo bench --manifest-path options_ledger/Cargo.toml \
//!   --features bench-support --bench positions
//! ```

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::stream;
use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionState;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::OptionTypeConfig;
use matchengine_options_ledger::state::AccountKey;
use matchengine_options_ledger::state::Buckets;
use matchengine_options_ledger::state::CanonicalState;
use matchengine_options_ledger::store::state_machine::write_benchmark_snapshot;
use matchengine_options_ledger::types::ContractStatus;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::InsuranceFund;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionMark;
use matchengine_options_ledger::types::OptionPosition;
use matchengine_options_ledger::types::OptionPositionState;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use openraft::Entry;
use openraft::EntryPayload;
use openraft::RaftSnapshotBuilder;
use openraft::alias::EntryOf;
use openraft::storage::RaftStateMachine;

const NOW: u64 = 1_799_998_500_000;
const PAGE_LIMIT: usize = 128;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value: &usize| *value > 0)
        .unwrap_or(default)
}

fn unique_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "options-acceptance-{label}-{}-{stamp}",
        std::process::id()
    ))
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn percentile_u64(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn report(label: &str, mut latencies: Vec<Duration>) {
    latencies.sort_unstable();
    let p50 = percentile(&latencies, 0.50);
    let p99 = percentile(&latencies, 0.99);
    let max = latencies.last().copied().unwrap_or_default();
    println!(
        "{label}: n={} p50={p50:?} p99={p99:?} max={max:?}",
        latencies.len()
    );
}

fn report_us(label: &str, mut latencies: Vec<u64>) {
    latencies.sort_unstable();
    let p50 = percentile_u64(&latencies, 0.50);
    let p99 = percentile_u64(&latencies, 0.99);
    let max = latencies.last().copied().unwrap_or_default();
    println!(
        "{label}: n={} p50={p50}us p99={p99}us max={max}us",
        latencies.len()
    );
}

fn contract_spec(contract: u32, usd: u32, qqq: u32) -> OptionContractSpec {
    OptionContractSpec {
        contract_id: contract,
        target: u64::from(contract),
        symbol_id: contract,
        underlying_id: qqq,
        contract_multiplier: Fixed::from_units(100),
        quote_asset: usd,
        settlement_asset: usd,
        premium_asset: usd,
        expiry_ts: 1_800_000_000_000,
        last_trade_ts: 1_799_999_000_000,
        settlement_ts: 1_800_000_100_000,
        strike: Fixed::from_units(400 + i128::from(contract)),
        right: if contract.is_multiple_of(2) {
            OptionRight::Put
        } else {
            OptionRight::Call
        },
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1) / Fixed::from_units(100),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(10_000),
        max_position: Fixed::from_units(10_000),
        max_exercise: Fixed::from_units(10_000),
        status: ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 500,
        max_leverage: 5,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

fn risk_policy(qqq: u32) -> OptionRiskPolicy {
    OptionRiskPolicy {
        underlying_id: qqq,
        max_leverage_standard: 5,
        max_leverage_market_maker: 8,
        im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
        mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
        im_buffer: Fixed::from_units(1),
        mm_buffer: Fixed::from_units(1),
        max_short_notional_per_account: Fixed::ZERO,
        max_short_contracts_per_contract: Fixed::ZERO,
        max_open_interest_per_contract: Fixed::ZERO,
        close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
        liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
        liquidation_penalty: Fixed::ZERO,
        max_risk_age_ms: 5_000,
    }
}

fn fixture(positions_count: usize, contracts_count: usize, funded_users: usize) -> CanonicalState {
    let usd = asset_id("USD");
    let qqq = asset_id("QQQ");
    let contracts: Vec<OptionContractSpec> = (1..=contracts_count as u32)
        .map(|contract| contract_spec(contract, usd, qqq))
        .collect();
    let marks: Vec<OptionMark> = (1..=contracts_count as u32)
        .map(|contract| OptionMark {
            contract,
            mark: Fixed::from_units(100),
            iv: Fixed::from_units(1) / Fixed::from_units(4),
            stress_im_per_contract: Fixed::from_units(5_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
        })
        .collect();
    let checkpoint = OptionRiskCheckpoint {
        underlying_id: qqq,
        underlying_price: Fixed::from_units(500),
        epoch: 1,
        ts_ms: NOW,
        marks,
    };

    let mut positions = Vec::with_capacity(positions_count);
    let mut accounts: Vec<(AccountKey, Buckets)> = Vec::new();
    let mut total_credit = Fixed::ZERO;
    let short_margin = Fixed::from_units(10_000);
    let short_cash = Fixed::from_units(100_000);
    for index in 0..positions_count {
        let user = index as u64 + 1;
        let contract = (index % contracts_count) as u32 + 1;
        let short = index % 2 == 1;
        positions.push(OptionPosition {
            user,
            contract,
            size: if short {
                -Fixed::from_units(1)
            } else {
                Fixed::from_units(1)
            },
            entry_price: Fixed::from_units(100),
            margin: if short { short_margin } else { Fixed::ZERO },
            realized_pnl: Fixed::ZERO,
            im_per_contract: if short {
                Fixed::from_units(10_000)
            } else {
                Fixed::ZERO
            },
            mm_per_contract: if short {
                Fixed::from_units(3_000)
            } else {
                Fixed::ZERO
            },
            risk_epoch: 1,
            margin_mode: MarginMode::Standard,
            requested_leverage: 5,
            state: OptionPositionState::Open,
            opened_seq: 1,
            updated_seq: 1,
        });
        if short {
            accounts.push((
                AccountKey::user(user, usd),
                Buckets {
                    available: short_cash,
                    held: short_margin,
                },
            ));
            total_credit += short_cash + short_margin;
        }
    }

    let funded_credit = Fixed::from_units(1_000_000);
    for index in 0..funded_users {
        let user = positions_count as u64 + 1 + index as u64;
        accounts.push((
            AccountKey::user(user, usd),
            Buckets {
                available: funded_credit,
                held: Fixed::ZERO,
            },
        ));
        total_credit += funded_credit;
    }
    if total_credit != Fixed::ZERO {
        accounts.push((
            AccountKey::external(usd),
            Buckets {
                available: -total_credit,
                held: Fixed::ZERO,
            },
        ));
    }

    CanonicalState {
        accounts,
        holds: Vec::new(),
        contracts,
        risk_policies: vec![risk_policy(qqq)],
        risk_checkpoints: vec![checkpoint],
        positions,
        orders: Vec::new(),
        outbox: Vec::new(),
        outbox_leases: Vec::new(),
        target_status: Vec::new(),
        engine_cursors: Vec::new(),
        seen_fills: Vec::new(),
        insurance: vec![InsuranceFund {
            pool: 1,
            balance: Fixed::ZERO,
        }],
        settlements: Vec::new(),
        settlement_records: Vec::new(),
        margin_decisions: Vec::new(),
        liquidation_decisions: Vec::new(),
        bridge_transfers: Vec::new(),
        bridge_backing: Vec::new(),
        transfers: Vec::new(),
        terminal_orders: Vec::new(),
        bridge_terminal: Vec::new(),
        seq: 0,
        client_order_ids: Vec::new(),
        fill_records: Vec::new(),
    }
}

fn placement(order_id: u128, user: u64, contract: u32) -> OptionCommand {
    let price = Fixed::from_units(10);
    let volume = Fixed::from_units(1);
    let mut engine_order = Order::new(
        matchengine_raft::order_book::OrderSide::Buy,
        price,
        volume,
        0,
    );
    engine_order.symbol_id = contract;
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: order_id,
        user,
        contract,
        side: OrderSide::Buy,
        price,
        volume,
        margin_mode: MarginMode::Standard,
        requested_leverage: 5,
        expected_risk_epoch: 0,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id: order_id,
        now_ms: NOW,
        engine_order,
    }
}

fn entry(log_index: u64, command: OptionCommand) -> EntryOf<OptionTypeConfig> {
    let leader = openraft::impls::leader_id_adv::LeaderId {
        term: 1,
        node_id: 1,
    };
    Entry {
        log_id: openraft::LogId::new(leader, log_index),
        payload: EntryPayload::Normal(command),
    }
}

async fn apply_one(
    writer: &mut OptionStateMachine,
    log_index: u64,
    command: OptionCommand,
) -> Duration {
    let started = Instant::now();
    let entry = entry(log_index, command);
    writer
        .apply(stream::iter(vec![Ok::<_, io::Error>((entry, None))]))
        .await
        .expect("apply benchmark entry");
    started.elapsed()
}

async fn read_latency(
    machine: &OptionStateMachine,
    positions_count: usize,
    contracts_count: usize,
    funded_users: usize,
) -> (
    Vec<Duration>,
    Vec<Duration>,
    Vec<Duration>,
    Vec<Duration>,
    Vec<Duration>,
) {
    let reads = env_usize("OPTIONS_BENCH_READS", 10_000);
    let usd = asset_id("USD");
    let user_base = positions_count as u64;
    let funded_count = funded_users.max(1) as u64;
    let mut page = Vec::with_capacity(reads);
    let mut risk = Vec::with_capacity(reads);
    let mut position = Vec::with_capacity(reads);
    let mut user_state = Vec::with_capacity(reads);
    let mut all_risks = Vec::with_capacity(reads);
    for index in 0..reads {
        let contract = (index % contracts_count) as u32 + 1;
        let user = (index as u64 % positions_count as u64) + 1;
        let start = if index % 2 == 0 { 0 } else { user };
        let started = Instant::now();
        let result = machine
            .positions_by_contract(contract, start, PAGE_LIMIT)
            .await;
        std::hint::black_box(result);
        page.push(started.elapsed());

        let started = Instant::now();
        let result = machine.contract_risk(contract).await;
        std::hint::black_box(result);
        risk.push(started.elapsed());

        let started = Instant::now();
        let result = machine.contract_risks().await;
        std::hint::black_box(result);
        all_risks.push(started.elapsed());

        let started = Instant::now();
        let result = machine.position_view(user, contract).await;
        std::hint::black_box(result);
        position.push(started.elapsed());

        let funded_user = user_base + (index as u64 % funded_count) + 1;
        let started = Instant::now();
        let result = machine
            .user_state_view(funded_user, usd, contract, 64)
            .await;
        std::hint::black_box(result);
        user_state.push(started.elapsed());
    }
    (page, risk, all_risks, position, user_state)
}

async fn risk_sweep(
    machine: &OptionStateMachine,
    contracts_count: usize,
) -> (Duration, usize, u64, u64, u64) {
    let started = Instant::now();
    let mut pages = 0usize;
    let mut scanned = 0u64;
    let mut shorts = 0u64;
    let mut health_reads = 0u64;
    for contract in 1..=contracts_count as u32 {
        let mut start_user = 0u64;
        loop {
            let page = machine
                .positions_by_contract(contract, start_user, PAGE_LIMIT)
                .await;
            if page.is_empty() {
                break;
            }
            pages += 1;
            let len = page.len();
            let mut last_user = None;
            for position in page.positions {
                last_user = Some(position.user);
                scanned += 1;
                if position.size < Fixed::ZERO {
                    shorts += 1;
                    let risk = machine.account_risk(position.user, contract).await;
                    health_reads += 1;
                    std::hint::black_box(risk);
                }
            }
            let Some(last_user) = last_user else {
                break;
            };
            if len < PAGE_LIMIT || last_user == u64::MAX {
                break;
            }
            start_user = last_user + 1;
        }
    }
    (started.elapsed(), pages, scanned, shorts, health_reads)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let positions_count = env_usize("OPTIONS_BENCH_POSITIONS", 1_000_000);
    let contracts_count = env_usize("OPTIONS_BENCH_CONTRACTS", 128);
    let writes = env_usize("OPTIONS_BENCH_WRITES", 4_000);
    let readers = env_usize("OPTIONS_BENCH_READERS", 4);
    let funded_users = env_usize("OPTIONS_BENCH_FUNDED_USERS", writes.max(2_000));
    assert!(
        contracts_count >= 100,
        "acceptance requires 100+ contracts (got {contracts_count})"
    );
    println!(
        "fixture positions={positions_count} contracts={contracts_count} funded_users={funded_users} writes={writes} readers={readers} page_limit={PAGE_LIMIT}"
    );

    let fixture_started = Instant::now();
    let canonical = fixture(positions_count, contracts_count, funded_users);
    let fixture_time = fixture_started.elapsed();
    let started = Instant::now();
    let state = OptionState::from_canonical(canonical);
    let rewrite_time = started.elapsed();
    let stats = state.stats();
    assert_eq!(stats.positions, positions_count as u64);
    assert_eq!(stats.contracts, contracts_count as u64);
    println!(
        "fixture build: {fixture_time:?}; in-memory derived rebuild: {rewrite_time:?} positions={} contracts={} accounts={}",
        stats.positions, stats.contracts, stats.accounts
    );

    let snapshot_dir = unique_dir("snapshot");
    let snapshot_started = Instant::now();
    let bytes = write_benchmark_snapshot(&snapshot_dir, &state).expect("write benchmark snapshot");
    println!(
        "benchmark canonical snapshot encode+write: {:?} bytes={bytes} mib={:.1}",
        snapshot_started.elapsed(),
        bytes as f64 / (1024.0 * 1024.0)
    );
    drop(state);

    let restore_started = Instant::now();
    let machine = OptionStateMachine::open(&snapshot_dir).expect("open benchmark snapshot");
    let restore_time = restore_started.elapsed();
    let restored = machine.stats().await;
    assert_eq!(restored.positions, positions_count as u64);
    assert_eq!(restored.contracts, contracts_count as u64);
    println!(
        "restore/rebuild/validate from snapshot: {:?} positions={} contracts={} accounts={}",
        restore_time, restored.positions, restored.contracts, restored.accounts
    );

    // Hot read percentiles on the full fixture.
    let (page, risk, all_risks, position, user_state) =
        read_latency(&machine, positions_count, contracts_count, funded_users).await;
    report("read positions_by_contract(128)", page);
    report("read contract_risk", risk);
    report("read contract_risks(all contracts)", all_risks);
    report("read position_view", position);
    report("read user_state_view", user_state);

    // Contract-scoped risk sweep over every contract; short positions pay one
    // account-health lock acquisition like the risk worker's per-short read.
    let (sweep_time, pages, scanned, shorts, checks) = risk_sweep(&machine, contracts_count).await;
    println!(
        "risk sweep (all {contracts_count} contracts, page_limit={PAGE_LIMIT}): {sweep_time:?} pages={pages} scanned={scanned} shorts={shorts} health_reads={checks} per_contract_avg={:?}",
        sweep_time / contracts_count as u32
    );

    // Snapshot through the state machine: O(1) Arc clone under the lock plus
    // off-lock canonical encode/write, then an overlapping apply pays one COW
    // state copy.
    let mut snapshot_builder = machine.clone();
    let started = Instant::now();
    let snapshot = snapshot_builder
        .build_snapshot()
        .await
        .expect("build snapshot");
    let snapshot_time = started.elapsed();
    let metrics = machine.snapshot_metrics();
    println!(
        "state-machine snapshot: duration={snapshot_time:?} total_metric_ms={} clone_us={} encode_ms={} write_ms={} bytes={} mib={:.1}",
        metrics.last_duration_ms,
        metrics.last_clone_us,
        metrics.last_encode_ms,
        metrics.last_write_ms,
        snapshot.snapshot.len(),
        snapshot.snapshot.len() as f64 / (1024.0 * 1024.0)
    );

    let mut overlap_builder = machine.clone();
    let before_clones = machine.snapshot_metrics().cow_clones;
    let overlap_task = tokio::spawn(async move { overlap_builder.build_snapshot().await });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut overlap_writer = machine.clone();
    let overlap_apply = apply_one(&mut overlap_writer, 10_000_000, OptionCommand::Noop).await;
    let overlap_snapshot = overlap_task
        .await
        .expect("snapshot task")
        .expect("snapshot");
    let overlap_metrics = machine.snapshot_metrics();
    println!(
        "snapshot overlap apply: cow_clones={} delta={} copy_us={} apply_total={:?} snapshot_bytes={} snapshot_elapsed_metrics_ms={}",
        overlap_metrics.cow_clones,
        overlap_metrics.cow_clones.saturating_sub(before_clones),
        overlap_metrics.last_cow_clone_us,
        overlap_apply,
        overlap_snapshot.snapshot.len(),
        overlap_metrics.last_duration_ms
    );

    // Sequential leader apply path: placements against the pre-funded users.
    let user_base = positions_count as u64;
    let mut writer = machine.clone();
    let _ = machine.take_bench_lock_wait_us();
    let mut apply_samples = Vec::with_capacity(writes);
    for index in 0..writes {
        let order_id = 10_000_000u128 + index as u128;
        let user = user_base + (index % funded_users) as u64 + 1;
        let contract = (index % contracts_count) as u32 + 1;
        let command = placement(order_id, user, contract);
        apply_samples.push(apply_one(&mut writer, 2_000_000 + index as u64, command).await);
    }
    report("apply PlaceOptionIntent (uncontended)", apply_samples);
    let uncontended_wait = machine.take_bench_lock_wait_us();
    report_us("apply lock wait (uncontended)", uncontended_wait);

    // Contended leader apply: background readers contend on the same state lock.
    let stop = Arc::new(AtomicBool::new(false));
    let mut reader_tasks = Vec::with_capacity(readers);
    for worker in 0..readers {
        let machine = machine.clone();
        let stop = stop.clone();
        reader_tasks.push(tokio::spawn(async move {
            let usd = asset_id("USD");
            let funded_count = funded_users as u64;
            let mut index = worker as u64;
            while !stop.load(Ordering::Relaxed) {
                let contract = (index % contracts_count as u64) as u32 + 1;
                let user = (index % positions_count as u64) + 1;
                match index % 4 {
                    0 => {
                        let result = machine
                            .positions_by_contract(contract, user, PAGE_LIMIT)
                            .await;
                        std::hint::black_box(result);
                    }
                    1 => {
                        let result = machine.contract_risk(contract).await;
                        std::hint::black_box(result);
                    }
                    2 => {
                        let result = machine.position_view(user, contract).await;
                        std::hint::black_box(result);
                    }
                    _ => {
                        let funded_user = user_base + (index % funded_count) + 1;
                        let result = machine
                            .user_state_view(funded_user, usd, contract, 64)
                            .await;
                        std::hint::black_box(result);
                    }
                }
                index = index.wrapping_add(1);
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    let _ = machine.take_bench_lock_wait_us();
    let contended_writes = writes.min(2_000);
    let mut contended_samples = Vec::with_capacity(contended_writes);
    for index in 0..contended_writes {
        let order_id = 20_000_000u128 + index as u128;
        let user = user_base + (index % funded_users) as u64 + 1;
        let contract = (index % contracts_count) as u32 + 1;
        let command = placement(order_id, user, contract);
        contended_samples.push(apply_one(&mut writer, 3_000_000 + index as u64, command).await);
    }
    stop.store(true, Ordering::Relaxed);
    for task in reader_tasks {
        let _ = task.await;
    }
    report(
        "apply PlaceOptionIntent (4-reader contention)",
        contended_samples,
    );
    let contended_wait = machine.take_bench_lock_wait_us();
    report_us("apply lock wait (4-reader contention)", contended_wait);

    let final_stats = machine.stats().await;
    println!(
        "final state: seq={} orders={} holds={} pending_outbox={} positions={} accounts={}",
        final_stats.seq,
        final_stats.orders,
        final_stats.holds,
        final_stats.pending_outbox,
        final_stats.positions,
        final_stats.accounts
    );

    let _ = std::fs::remove_dir_all(&snapshot_dir);
}
