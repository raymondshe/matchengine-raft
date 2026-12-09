//! 1M-account/hold snapshot, restart and soak benchmark.
//!
//! Builds a ledger with one user account pair plus one hold per user, writes a
//! canonical snapshot, reopens it through `LedgerStateMachine::open`, and runs
//! account reads plus release/reserve writes against the restored state.
//!
//! ```sh
//! cargo bench --manifest-path ledger/Cargo.toml --features bench-support --bench accounts
//! LEDGER_BENCH_USERS=1000000 LEDGER_BENCH_READS=200000 \
//!   LEDGER_BENCH_WRITE_PAIRS=100000 \
//!   cargo bench --manifest-path ledger/Cargo.toml --features bench-support --bench accounts
//! ```

use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerState;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::types::LedgerCommand;
use matchengine_raft::order_book::Fixed;

const ASSET: u32 = 1;
const STARTING: i128 = 1_000;
const HELD: i128 = 100;
const STEP: i128 = 10;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn unique_dir() -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "matchengine-ledger-accounts-{}-{stamp}",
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

#[cfg(unix)]
fn peak_rss_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if status != 0 {
        return 0;
    }
    let usage = unsafe { usage.assume_init() };
    let value = usage.ru_maxrss.max(0) as u64;
    // macOS reports bytes; Linux and the BSDs report KiB.
    if cfg!(target_os = "macos") {
        value
    } else {
        value.saturating_mul(1024)
    }
}

#[cfg(not(unix))]
fn peak_rss_bytes() -> u64 {
    0
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let users = env_usize("LEDGER_BENCH_USERS", 1_000_000);
    let reads = env_usize("LEDGER_BENCH_READS", 200_000);
    let write_pairs = env_usize("LEDGER_BENCH_WRITE_PAIRS", 100_000);

    let mut state = LedgerState::default();
    let setup = Instant::now();
    for index in 1..=users {
        let user = index as u64;
        let deposit = LedgerCommand::Deposit {
            user,
            asset: ASSET,
            amount: Fixed::from_units(STARTING),
            external_ref: index as u128,
        };
        let response = state.apply(&deposit);
        assert!(response.is_ok(), "{response}");
        let reserve = LedgerCommand::Reserve {
            hold_id: index as u128,
            user,
            asset: ASSET,
            amount: Fixed::from_units(HELD),
        };
        let response = state.apply(&reserve);
        assert!(response.is_ok(), "{response}");
    }
    let setup_elapsed = setup.elapsed();
    let stats = state.stats();
    assert_eq!(stats.holds, users);
    assert!(stats.account_rows > users * 2);
    println!(
        "fixture: users={users} accounts={} holds={} seq={} setup={setup_elapsed:?} peak_rss={:.1} MiB",
        stats.account_rows,
        stats.holds,
        stats.seq,
        mib(peak_rss_bytes())
    );

    let dir = unique_dir();
    let snapshot_dir = dir.join("snapshot");
    let snapshot = Instant::now();
    let snapshot_bytes =
        matchengine_ledger::store::state_machine::write_benchmark_snapshot(&snapshot_dir, &state)
            .expect("write benchmark snapshot");
    let snapshot_elapsed = snapshot.elapsed();
    println!(
        "snapshot: bytes={snapshot_bytes} mib={:.1} encode_write={snapshot_elapsed:?} peak_rss={:.1} MiB",
        mib(snapshot_bytes as u64),
        mib(peak_rss_bytes())
    );

    drop(state);

    let restart = Instant::now();
    let state_machine = LedgerStateMachine::open(&snapshot_dir).expect("reopen snapshot");
    let restart_elapsed = restart.elapsed();
    let restored = state_machine.stats().await;
    assert_eq!(restored.holds, users);
    assert!(restored.account_rows > users * 2);
    let first = state_machine.account_view(1, ASSET).await;
    let last = state_machine.account_view(users as u64, ASSET).await;
    assert_eq!(first.available, Fixed::from_units(STARTING - HELD));
    assert_eq!(first.held, Fixed::from_units(HELD));
    assert_eq!(last.available, Fixed::from_units(STARTING - HELD));
    assert_eq!(last.held, Fixed::from_units(HELD));
    println!(
        "restart: read_decode_validate={restart_elapsed:?} accounts={} holds={} seq={} peak_rss={:.1} MiB",
        restored.account_rows,
        restored.holds,
        restored.seq,
        mib(peak_rss_bytes())
    );

    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut read_latencies = Vec::with_capacity(reads);
    for _ in 0..reads {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let user = seed % users as u64 + 1;
        let started = Instant::now();
        let view = state_machine.account_view(user, ASSET).await;
        read_latencies.push(started.elapsed());
        assert_eq!(view.held, Fixed::from_units(HELD));
    }
    report("soak account_view", read_latencies);

    let mut write_latencies = Vec::with_capacity(write_pairs * 2);
    for pair in 0..write_pairs {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let user = seed % users as u64 + 1;
        // New hold ids avoid the fixture holds; each pair inserts then fully
        // releases its hold, so the hold count is unchanged at the end.
        let hold_id = users as u128 + pair as u128 + 1;

        let reserve = LedgerCommand::Reserve {
            hold_id,
            user,
            asset: ASSET,
            amount: Fixed::from_units(STEP),
        };
        let started = Instant::now();
        let responses = state_machine.apply_commands_for_bench(&[reserve]).await;
        write_latencies.push(started.elapsed());
        assert!(responses[0].is_ok(), "{}", responses[0]);

        let release = LedgerCommand::Release {
            hold_id,
            amount: Fixed::from_units(STEP),
        };
        let started = Instant::now();
        let responses = state_machine.apply_commands_for_bench(&[release]).await;
        write_latencies.push(started.elapsed());
        assert!(responses[0].is_ok(), "{}", responses[0]);
    }
    report("soak reserve/release", write_latencies);

    let soaked = state_machine.stats().await;
    assert_eq!(soaked.holds, users);
    let sample = state_machine.account_view(1, ASSET).await;
    assert_eq!(sample.available, Fixed::from_units(STARTING - HELD));
    assert_eq!(sample.held, Fixed::from_units(HELD));
    println!(
        "soak: reads={reads} write_pairs={write_pairs} holds={} accounts={} peak_rss={:.1} MiB",
        soaked.holds,
        soaked.account_rows,
        mib(peak_rss_bytes())
    );

    drop(state_machine);
    let _ = std::fs::remove_dir_all(&dir);
}
