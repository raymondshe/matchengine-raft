//! Per-cell read admission and weighted read budget for the delivery ledger.
//!
//! The delivery ledger serves user pollers, the risk/trigger workers, the router,
//! bridge reconciliation and operator reads from one state machine. A read
//! storm must not pile up gRPC tasks behind the single state lock or consume a
//! cell's whole apply window, so every read RPC acquires a read permit charged
//! by the bounded page it asks for. Each limit is set to `0` to disable
//! rejection for that dimension:
//!
//! * concurrent read requests (`max_inflight_reads`, default 256);
//! * weighted in-flight query units (`max_inflight_units`, default 4096);
//! * read units per one-second window (`units_per_sec`, default 100,000).
//!
//! A bounded page costs `1 + ceil(limit / 64)` units: a point read costs one,
//! a 256-row `GetUserState` costs nine, and a 4096-row risk page costs 65.
//! The budget belongs to one delivery cell (one ledger process), and its snapshot
//! is exposed on the status `/metrics` and console summary.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;
use serde::Serialize;

/// Default concurrent read-request limit for one delivery cell.
pub const DEFAULT_MAX_INFLIGHT_READS: usize = 256;
/// Default weighted in-flight read-unit budget for one delivery cell.
pub const DEFAULT_MAX_INFLIGHT_READ_UNITS: usize = 4_096;
/// Default sustained read budget per cell, in query units per second.
pub const DEFAULT_READ_UNITS_PER_SEC: usize = 100_000;
/// Bounded rows represented by one read unit.
pub const READ_UNIT_ROWS: usize = 64;

/// Per-cell read budget knobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBudgetConfig {
    /// Maximum concurrent read requests; `0` disables this rejection check.
    pub max_inflight_reads: usize,
    /// Maximum weighted in-flight query units; `0` disables this check.
    pub max_inflight_units: usize,
    /// Sustained read units per one-second window; `0` disables this check.
    pub units_per_sec: usize,
}

impl Default for ReadBudgetConfig {
    fn default() -> Self {
        Self {
            max_inflight_reads: DEFAULT_MAX_INFLIGHT_READS,
            max_inflight_units: DEFAULT_MAX_INFLIGHT_READ_UNITS,
            units_per_sec: DEFAULT_READ_UNITS_PER_SEC,
        }
    }
}

impl ReadBudgetConfig {
    /// Reads the optional per-cell tuning environment variables:
    /// `DELIVERY_MAX_INFLIGHT_READS`, `DELIVERY_MAX_INFLIGHT_READ_UNITS` and
    /// `DELIVERY_READ_UNITS_PER_SEC`.
    pub fn from_env() -> Self {
        let default = Self::default();
        Self {
            max_inflight_reads: env_limit(
                "DELIVERY_MAX_INFLIGHT_READS",
                default.max_inflight_reads,
            ),
            max_inflight_units: env_limit(
                "DELIVERY_MAX_INFLIGHT_READ_UNITS",
                default.max_inflight_units,
            ),
            units_per_sec: env_limit("DELIVERY_READ_UNITS_PER_SEC", default.units_per_sec),
        }
    }
}

fn env_limit(name: &str, default: usize) -> usize {
    match std::env::var(name) {
        Ok(value) => match value.parse::<usize>() {
            Ok(parsed) => parsed,
            Err(_) => {
                tracing::warn!(
                    variable = name,
                    value = %value,
                    default,
                    "ignoring invalid delivery read budget value"
                );
                default
            }
        },
        Err(_) => default,
    }
}

#[derive(Debug, Clone, Copy)]
struct ReadWindow {
    started: Instant,
    units: u64,
}

/// A point-in-time snapshot of one cell's read budget counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBudgetSnapshot {
    pub max_inflight_reads: usize,
    pub max_inflight_units: usize,
    pub units_per_sec: usize,
    pub inflight_reads: usize,
    pub peak_reads: usize,
    pub inflight_units: usize,
    pub peak_units: usize,
    /// Read units consumed in the current one-second window.
    pub window_units: u64,
    pub admitted: u64,
    pub rejected: u64,
}

/// Why a read query was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadBudgetRejectionKind {
    InflightReads,
    InflightUnits,
    Rate,
}

impl ReadBudgetRejectionKind {
    pub const fn metric_label(self) -> &'static str {
        match self {
            Self::InflightReads => "inflight_reads",
            Self::InflightUnits => "inflight_units",
            Self::Rate => "rate",
        }
    }
}

/// A rejected read query with the budget snapshot observed at rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudgetRejection {
    pub kind: ReadBudgetRejectionKind,
    pub requested_units: usize,
    pub snapshot: ReadBudgetSnapshot,
}

impl ReadBudgetRejection {
    /// Suggested client retry delay.
    pub const fn retry_after_ms(&self) -> u64 {
        match self.kind {
            ReadBudgetRejectionKind::Rate => 1_000,
            ReadBudgetRejectionKind::InflightReads | ReadBudgetRejectionKind::InflightUnits => 10,
        }
    }

    pub fn message(&self) -> String {
        let snapshot = &self.snapshot;
        match self.kind {
            ReadBudgetRejectionKind::InflightReads => format!(
                "delivery ledger read budget exhausted: in-flight reads {}/{}",
                snapshot.inflight_reads, snapshot.max_inflight_reads
            ),
            ReadBudgetRejectionKind::InflightUnits => format!(
                "delivery ledger read budget exhausted: in-flight read units {}/{} (request {} units)",
                snapshot.inflight_units, snapshot.max_inflight_units, self.requested_units
            ),
            ReadBudgetRejectionKind::Rate => format!(
                "delivery ledger read budget exhausted: {}/{} read units in the current second",
                snapshot.window_units, snapshot.units_per_sec
            ),
        }
    }
}

/// Per-cell read admission controller with request, weighted-unit and
/// per-second budgets. Cheap enough for the read hot path: one atomic request
/// reservation, one atomic unit reservation and (when configured) a small
/// mutex-protected window update.
#[derive(Debug)]
pub struct ReadBudget {
    config: ReadBudgetConfig,
    inflight_reads: AtomicUsize,
    peak_reads: AtomicUsize,
    inflight_units: AtomicUsize,
    peak_units: AtomicUsize,
    admitted: AtomicU64,
    rejected: AtomicU64,
    window: Mutex<ReadWindow>,
}

impl ReadBudget {
    pub fn new(config: ReadBudgetConfig) -> Self {
        Self {
            config,
            inflight_reads: AtomicUsize::new(0),
            peak_reads: AtomicUsize::new(0),
            inflight_units: AtomicUsize::new(0),
            peak_units: AtomicUsize::new(0),
            admitted: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            window: Mutex::new(ReadWindow {
                started: Instant::now(),
                units: 0,
            }),
        }
    }

    pub fn from_env() -> Self {
        Self::new(ReadBudgetConfig::from_env())
    }

    pub fn config(&self) -> ReadBudgetConfig {
        self.config
    }

    fn window(&self) -> MutexGuard<'_, ReadWindow> {
        self.window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Point-in-time counters for `/metrics` and status surfaces.
    pub fn status(&self) -> ReadBudgetSnapshot {
        let window_units = self.window_units_at(Instant::now());
        ReadBudgetSnapshot {
            max_inflight_reads: self.config.max_inflight_reads,
            max_inflight_units: self.config.max_inflight_units,
            units_per_sec: self.config.units_per_sec,
            inflight_reads: self.inflight_reads.load(Ordering::Acquire),
            peak_reads: self.peak_reads.load(Ordering::Acquire),
            inflight_units: self.inflight_units.load(Ordering::Acquire),
            peak_units: self.peak_units.load(Ordering::Acquire),
            window_units,
            admitted: self.admitted.load(Ordering::Acquire),
            rejected: self.rejected.load(Ordering::Acquire),
        }
    }

    /// Tries to reserve read capacity for one query costing `units`. The
    /// returned permit releases every reservation on drop, including errors
    /// and cancelled futures.
    pub fn try_acquire(self: &Arc<Self>, units: usize) -> Result<ReadPermit, ReadBudgetRejection> {
        self.try_acquire_at(units, Instant::now())
    }

    fn window_units_at(&self, now: Instant) -> u64 {
        let mut window = self.window();
        if now.saturating_duration_since(window.started) >= Duration::from_secs(1) {
            window.started = now;
            window.units = 0;
        }
        window.units
    }

    fn try_acquire_at(
        self: &Arc<Self>,
        units: usize,
        now: Instant,
    ) -> Result<ReadPermit, ReadBudgetRejection> {
        let units = units.max(1);
        // 1. Bound the number of read tasks waiting on the state lock.
        let mut reads = self.inflight_reads.load(Ordering::Acquire);
        loop {
            if self.config.max_inflight_reads != 0 && reads >= self.config.max_inflight_reads {
                return Err(self.reject(ReadBudgetRejectionKind::InflightReads, units, now));
            }
            match self.inflight_reads.compare_exchange_weak(
                reads,
                reads.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.peak_reads
                        .fetch_max(reads.saturating_add(1), Ordering::Relaxed);
                    break;
                }
                Err(observed) => reads = observed,
            }
        }

        // 2. Bound the weighted page work in flight. A request larger than the
        // whole unit budget is rejected rather than quietly admitted.
        let mut current_units = self.inflight_units.load(Ordering::Acquire);
        loop {
            let next = current_units.saturating_add(units);
            if self.config.max_inflight_units != 0 && next > self.config.max_inflight_units {
                self.inflight_reads.fetch_sub(1, Ordering::AcqRel);
                return Err(self.reject(ReadBudgetRejectionKind::InflightUnits, units, now));
            }
            match self.inflight_units.compare_exchange_weak(
                current_units,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.peak_units.fetch_max(next, Ordering::Relaxed);
                    break;
                }
                Err(observed) => current_units = observed,
            }
        }

        // 3. Bound sustained query rate per one-second window.
        if self.config.units_per_sec != 0 {
            let mut window = self.window();
            if now.saturating_duration_since(window.started) >= Duration::from_secs(1) {
                window.started = now;
                window.units = 0;
            }
            if window.units.saturating_add(units as u64) > self.config.units_per_sec as u64 {
                drop(window);
                self.inflight_units.fetch_sub(units, Ordering::AcqRel);
                self.inflight_reads.fetch_sub(1, Ordering::AcqRel);
                return Err(self.reject(ReadBudgetRejectionKind::Rate, units, now));
            }
            window.units += units as u64;
        }

        self.admitted.fetch_add(1, Ordering::Relaxed);
        Ok(ReadPermit {
            budget: Arc::clone(self),
            units,
        })
    }

    fn reject(
        &self,
        kind: ReadBudgetRejectionKind,
        requested_units: usize,
        now: Instant,
    ) -> ReadBudgetRejection {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        let window_units = self.window_units_at(now);
        ReadBudgetRejection {
            kind,
            requested_units,
            snapshot: ReadBudgetSnapshot {
                max_inflight_reads: self.config.max_inflight_reads,
                max_inflight_units: self.config.max_inflight_units,
                units_per_sec: self.config.units_per_sec,
                inflight_reads: self.inflight_reads.load(Ordering::Acquire),
                peak_reads: self.peak_reads.load(Ordering::Acquire),
                inflight_units: self.inflight_units.load(Ordering::Acquire),
                peak_units: self.peak_units.load(Ordering::Acquire),
                window_units,
                admitted: self.admitted.load(Ordering::Acquire),
                rejected: self.rejected.load(Ordering::Acquire),
            },
        }
    }
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self::new(ReadBudgetConfig::default())
    }
}

/// Holds one admitted read query's request slot and weighted unit budget.
#[derive(Debug)]
pub struct ReadPermit {
    budget: Arc<ReadBudget>,
    units: usize,
}

impl ReadPermit {
    pub const fn units(&self) -> usize {
        self.units
    }
}

impl Drop for ReadPermit {
    fn drop(&mut self) {
        self.budget
            .inflight_units
            .fetch_sub(self.units, Ordering::AcqRel);
        self.budget.inflight_reads.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cost of a bounded page of `limit` rows.
pub fn page_cost(limit: usize) -> usize {
    1 + limit.max(1).div_ceil(READ_UNIT_ROWS)
}

/// Cost of one coherent `GetUserState` call.
pub fn user_state_cost(conditional_limit: usize, transfer_limit: usize) -> usize {
    1 + conditional_limit.max(1).div_ceil(READ_UNIT_ROWS)
        + transfer_limit.max(1).div_ceil(READ_UNIT_ROWS)
}

/// Cost of one `Read` JSON query. Invalid/unknown keys cost the point-read
/// floor and fail normally after admission.
pub fn read_key_cost(key: &str) -> usize {
    let parts: Vec<&str> = key.split(':').collect();
    let page_limit = |value: &str, max: usize| -> usize {
        value
            .parse::<usize>()
            .map(|limit| limit.clamp(1, max))
            .unwrap_or(1)
    };
    match parts.as_slice() {
        ["liquidations", _, _, limit] => page_cost(page_limit(limit, 4_096)),
        ["open_orders_by_contract", _, limit] => page_cost(page_limit(limit, 4_096)),
        ["risk_orders", _, limit] => page_cost(page_limit(limit, 4_096)),
        ["conditionals", _, limit] => page_cost(page_limit(limit, 256)),
        ["triggerable", _, _, limit] => page_cost(page_limit(limit, 4_096)),
        ["triggerable", _, _, _, limit] => page_cost(page_limit(limit, 4_096)),
        ["bindings", _, limit] | ["bindings_page", _, limit] => page_cost(page_limit(limit, 8_192)),
        ["bridges", "user", _, limit] => page_cost(page_limit(limit, 4_096)),
        ["bridges", _, limit] => page_cost(page_limit(limit, 4_096)),
        ["outbox", limit] => page_cost(page_limit(limit, 4_096)),
        // Aggregate/full-map operator reads cost more than a point lookup.
        ["stats"] | ["bridge_stats"] | ["bridge_liability", _] => 8,
        ["state_hash"] | ["state_digest"] => 16,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(
        max_inflight_reads: usize,
        max_inflight_units: usize,
        units_per_sec: usize,
    ) -> Arc<ReadBudget> {
        Arc::new(ReadBudget::new(ReadBudgetConfig {
            max_inflight_reads,
            max_inflight_units,
            units_per_sec,
        }))
    }

    #[test]
    fn page_costs_scale_with_the_bounded_page_size() {
        assert_eq!(page_cost(0), 2);
        assert_eq!(page_cost(1), 2);
        assert_eq!(page_cost(64), 2);
        assert_eq!(page_cost(65), 3);
        assert_eq!(page_cost(4_096), 65);
        assert_eq!(user_state_cost(256, 256), 9);
        assert_eq!(read_key_cost("account:7:2"), 1);
        assert_eq!(read_key_cost("liquidations:1:60000:4096"), 65);
        assert_eq!(read_key_cost("liquidations:1:60000:99999"), 65);
        assert_eq!(read_key_cost("bindings_page:0:8192"), 129);
        assert_eq!(read_key_cost("bridges:user:7:100"), page_cost(100));
        assert_eq!(read_key_cost("bridge_stats"), 8);
        assert_eq!(read_key_cost("state_digest"), 16);
    }

    #[test]
    fn request_limit_rejects_and_permit_drop_releases() {
        let budget = config(2, 1_000, 0);
        let first = budget.try_acquire(1).expect("first read");
        let second = budget.try_acquire(9).expect("second read");
        let error = budget.try_acquire(1).expect_err("limit reached");
        assert_eq!(error.kind, ReadBudgetRejectionKind::InflightReads);
        assert_eq!(error.snapshot.inflight_reads, 2);
        assert_eq!(error.snapshot.max_inflight_reads, 2);
        assert_eq!(error.snapshot.admitted, 2);
        assert_eq!(error.snapshot.rejected, 1);
        drop(first);
        let third = budget.try_acquire(1).expect("released slot");
        assert_eq!(third.units(), 1);
        drop(second);
        drop(third);
        let status = budget.status();
        assert_eq!(status.inflight_reads, 0);
        assert_eq!(status.inflight_units, 0);
        assert_eq!(status.peak_reads, 2);
        assert_eq!(status.admitted, 3);
        assert_eq!(status.rejected, 1);
    }

    #[test]
    fn unit_budget_rejects_oversized_or_cumulative_work() {
        let budget = config(100, 16, 0);
        let _first = budget.try_acquire(9).expect("user state");
        let error = budget.try_acquire(8).expect_err("units exhausted");
        assert_eq!(error.kind, ReadBudgetRejectionKind::InflightUnits);
        assert_eq!(error.snapshot.inflight_reads, 1);
        assert_eq!(error.snapshot.inflight_units, 9);
        let error = budget.try_acquire(17).expect_err("single oversized read");
        assert_eq!(error.kind, ReadBudgetRejectionKind::InflightUnits);
        assert_eq!(budget.status().inflight_units, 9);
        drop(_first);
        assert_eq!(budget.status().inflight_units, 0);
        let _second = budget.try_acquire(16).expect("exact budget");
    }

    #[test]
    fn rate_window_refills_after_one_second() {
        let budget = config(100, 1_000, 10);
        let now = Instant::now();
        let first = budget.try_acquire_at(6, now).expect("within rate window");
        let error = budget.try_acquire_at(5, now).expect_err("window exhausted");
        assert_eq!(error.kind, ReadBudgetRejectionKind::Rate);
        assert_eq!(error.snapshot.window_units, 6);
        assert_eq!(error.snapshot.units_per_sec, 10);
        drop(first);
        let second = budget
            .try_acquire_at(4, now)
            .expect("remaining window units");
        drop(second);
        let later = now + Duration::from_secs(1);
        let third = budget.try_acquire_at(10, later).expect("window refilled");
        assert_eq!(third.units(), 10);
        assert_eq!(budget.status().window_units, 10);
    }

    #[test]
    fn zero_limits_track_without_rejecting() {
        let budget = config(0, 0, 0);
        let first = budget.try_acquire(1).expect("unlimited");
        let second = budget.try_acquire(10_000).expect("unlimited");
        let status = budget.status();
        assert_eq!(status.inflight_reads, 2);
        assert_eq!(status.inflight_units, 10_001);
        assert_eq!(status.rejected, 0);
        drop(first);
        drop(second);
        assert_eq!(budget.status().inflight_units, 0);
    }

    #[test]
    fn snapshot_serializes_for_status_surfaces() {
        let snapshot = ReadBudget::new(ReadBudgetConfig {
            max_inflight_reads: 256,
            max_inflight_units: 4096,
            units_per_sec: 100_000,
        })
        .status();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains("\"max_inflight_reads\":256"), "{json}");
        assert!(json.contains("\"inflight_units\":0"), "{json}");
        assert!(json.contains("\"rejected\":0"), "{json}");
    }
}
