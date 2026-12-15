//! Per-cell read budget admission overhead.
//!
//! Run with `cargo bench --bench read_budget`. The benchmark measures the
//! hot-path cost of acquiring/releasing a permit for a point read and a
//! 256-row `GetUserState` read with the default in-flight limits, plus the
//! rejection path once the weighted unit budget is exceeded. The one-second
//! rate window is disabled for the tight loop; its check is covered by the
//! deterministic unit tests.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use matchengine_perp_ledger::read_budget::DEFAULT_MAX_INFLIGHT_READ_UNITS;
use matchengine_perp_ledger::read_budget::DEFAULT_MAX_INFLIGHT_READS;
use matchengine_perp_ledger::read_budget::ReadBudget;
use matchengine_perp_ledger::read_budget::ReadBudgetConfig;
use matchengine_perp_ledger::read_budget::page_cost;
use matchengine_perp_ledger::read_budget::user_state_cost;

const OPS: usize = 200_000;

fn bench_point(budget: &Arc<ReadBudget>) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        for _ in 0..OPS {
            let permit = budget.try_acquire(1).expect("point permit");
            std::hint::black_box(permit.units());
        }
        best = best.min(started.elapsed());
    }
    best
}

fn bench_user_state(budget: &Arc<ReadBudget>) -> Duration {
    let cost = user_state_cost(256, 256);
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        for _ in 0..OPS {
            let permit = budget.try_acquire(cost).expect("user state permit");
            std::hint::black_box(permit.units());
        }
        best = best.min(started.elapsed());
    }
    best
}

fn bench_rejection(budget: &Arc<ReadBudget>, cost: usize) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        for _ in 0..OPS {
            let rejected = budget
                .try_acquire(cost)
                .expect_err("over-budget page must reject");
            std::hint::black_box(rejected.kind);
        }
        best = best.min(started.elapsed());
    }
    best
}

fn main() {
    let budget = Arc::new(ReadBudget::new(ReadBudgetConfig {
        max_inflight_reads: DEFAULT_MAX_INFLIGHT_READS,
        max_inflight_units: DEFAULT_MAX_INFLIGHT_READ_UNITS,
        units_per_sec: 0,
    }));
    let point = bench_point(&budget);
    let user_state = bench_user_state(&budget);
    let page_4096 = page_cost(4_096);
    let tight = Arc::new(ReadBudget::new(ReadBudgetConfig {
        max_inflight_reads: DEFAULT_MAX_INFLIGHT_READS,
        max_inflight_units: 64,
        units_per_sec: 0,
    }));
    let rejection = bench_rejection(&tight, page_4096);
    println!(
        "read budget admission (ops={OPS}, limits={}/{}): point={point:?} ({:.1} ns/op) \
         user_state(cost=9)={user_state:?} ({:.1} ns/op) reject(page_4096 cost={page_4096})={rejection:?} ({:.1} ns/op)",
        DEFAULT_MAX_INFLIGHT_READS,
        DEFAULT_MAX_INFLIGHT_READ_UNITS,
        point.as_secs_f64() * 1e9 / OPS as f64,
        user_state.as_secs_f64() * 1e9 / OPS as f64,
        rejection.as_secs_f64() * 1e9 / OPS as f64,
    );
}
