//! Share one native SQLite library between the asynchronous trading engine and
//! the synchronous ledger auditor. Both use the upstream FFI types directly.
pub use sqlite_native::*;
