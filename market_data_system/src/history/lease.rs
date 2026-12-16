//! Kubernetes `Lease` coordination for the historical-bars writer.
//!
//! The Lease client and per-symbol manager live in `matchengine-service` so
//! the market-data history writer and the ledger ingestor share one renew,
//! expiry and takeover implementation. This module keeps the established
//! `history::lease` import path.

pub use matchengine_service::lease::*;
