//! Linux glibc heap trimming for long-running stateful processes.
//!
//! Snapshot builds clone and serialize the replicated state, so the process
//! heap grows to the snapshot high-water mark. After the temporary buffers and
//! clones are dropped, glibc can keep those pages mapped in its arenas for the
//! lifetime of the process. Repeating snapshots then step the resident set up
//! until packed pods hit their cgroup limits or the node hits global OOM.
//!
//! `malloc_trim(0)` asks glibc to advise free pages back to the kernel. A
//! periodic call is cheap relative to snapshot cadence and bounds the retained
//! heap. Non-glibc targets (for example macOS developer builds) make this a
//! no-op.

use std::time::Duration;

/// Starts one background glibc heap-trim thread per process.
///
/// The caller typically invokes this once from `main` before entering the
/// service runtime. Subsequent calls are ignored.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn spawn_glibc_heap_trimmer(interval: Duration) {
    use std::sync::Once;

    static STARTED: Once = Once::new();
    let interval = interval.max(Duration::from_secs(1));
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("glibc-heap-trim".to_string())
            .spawn(move || {
                // SAFETY: malloc_trim is thread-safe in glibc and tunes only
                // the calling process's allocator state. It returns whether
                // any memory was released, which we intentionally ignore.
                unsafe extern "C" {
                    fn malloc_trim(pad: usize) -> i32;
                }
                loop {
                    std::thread::sleep(interval);
                    unsafe {
                        malloc_trim(0);
                    }
                }
            });
    });
}

/// Starts one background heap-trim thread per process (no-op off glibc).
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn spawn_glibc_heap_trimmer(_interval: Duration) {}
