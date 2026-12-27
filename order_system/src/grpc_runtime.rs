//! Dedicated Tokio runtime for the BFF's outbound gRPC transports.
//!
//! Actix Web gives each worker its own single-threaded Tokio runtime. Tonic's
//! lazy `Channel` spawns its HTTP/2 connection driver on the runtime current
//! when the channel is created, so building channels inside the first worker
//! that happens to need one pins every later gRPC call from all Actix workers
//! onto that one worker thread. Under write bursts that cross-worker bounce
//! dominates the BFF tail and adds a bottleneck on top of the engine's own
//! Raft/apply work.
//!
//! Channel construction is therefore wrapped by [`enter`] so the channel's
//! buffer/connection tasks are spawned on this process-wide multi-thread
//! runtime instead. Request futures still run on their Actix worker and only
//! exchange data with the transport tasks through bounded channels.

use std::sync::OnceLock;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Builds the process-wide gRPC transport runtime once.
///
/// Two workers are enough for loopback gRPC framing/encoding while keeping the
/// idle thread footprint small in a BFF pod; busy hosts can raise the floor
/// with `ORDER_SYSTEM_GRPC_WORKERS` without changing Actix worker counts.
fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        let configured = std::env::var("ORDER_SYSTEM_GRPC_WORKERS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|workers| *workers > 0);
        let workers = configured.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|count| count.get().clamp(2, 4))
                .unwrap_or(2)
        });
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .thread_name("order-grpc")
            .enable_all()
            .build()
            .expect("order-system gRPC runtime")
    })
}

/// Runs synchronous channel construction with the transport runtime entered,
/// so tonic/hyper spawn their worker and connection tasks there.
pub(crate) fn enter<T>(build: impl FnOnce() -> T) -> T {
    let _guard = runtime().handle().enter();
    build()
}
