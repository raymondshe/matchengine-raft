//! Small, dependency-light service helpers shared by the standalone binaries.
//!
//! This crate deliberately has no dependency on the matching engine, the
//! ledgers, their protobuf schemas or any HTTP server framework. It carries:
//!
//! - [`lease`]: the Kubernetes `Lease` client and per-symbol manager used by
//!   the ledger ingestor and the market-data history writer;
//! - [`lifecycle`]: wall-clock milliseconds and the SIGINT/SIGTERM drain
//!   signal used by processes that run as PID 1 in a container;
//! - [`action_guard`]: the Origin/Host + action-header check used by the
//!   browser-facing console and order-desk mutation routes;
//! - [`retry`]: bounded exponential reconnect backoff and rate-limited
//!   failure warning helpers shared by worker loops.

pub mod action_guard;
pub mod heap;
pub mod latency;
pub mod lease;
pub mod lifecycle;
pub mod retry;

pub use action_guard::action_headers_ok;
pub use action_guard::action_headers_ok_optional_host;
pub use action_guard::origin_matches_host;
pub use heap::spawn_glibc_heap_trimmer;
pub use latency::BUCKET_COUNT;
pub use latency::Hop;
pub use latency::HopSnapshot;
pub use latency::HopSummary;
pub use latency::LatencyMetrics;
pub use latency::LatencySnapshot;
pub use latency::LatencySummary;
pub use latency::bucket_index;
pub use latency::bucket_upper_ns;
pub use lease::LeaseClient;
pub use lease::LeaseConfig;
pub use lease::LeaseHandle;
pub use lease::LeaseManager;
pub use lease::LeaseMeta;
pub use lease::LeaseProfile;
pub use lease::LeaseResource;
pub use lease::LeaseSpec;
pub use lease::can_take_over;
pub use lease::lease_symbol;
pub use lifecycle::now_ms;
pub use lifecycle::shutdown_signal;
pub use lifecycle::shutdown_signal_io;
pub use retry::Backoff;
pub use retry::FailureLog;
pub use retry::FailureNotice;
pub use retry::RecoveryNotice;
