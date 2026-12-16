//! Kubernetes Lease coordination for the per-target ledger ingestor.
//!
//! The Lease client, acquire/renew/release handling and the RFC3339 helpers
//! live in `matchengine-service` so the ledger ingestor and the market-data
//! history writer share one implementation. This module keeps the spot
//! ledger's [`LeasedLedger`] sink wrapper, which gates writes on the shared
//! lease flag.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use matchengine_raft::match_result::EventId;

pub use matchengine_service::lease::LeaseClient;
pub use matchengine_service::lease::LeaseConfig;
pub use matchengine_service::lease::LeaseHandle;
pub use matchengine_service::lease::LeaseManager;
pub use matchengine_service::lease::LeaseMeta;
pub use matchengine_service::lease::LeaseProfile;
pub use matchengine_service::lease::LeaseResource;
pub use matchengine_service::lease::LeaseSpec;
pub use matchengine_service::lease::can_take_over;
pub use matchengine_service::lease::lease_symbol;
pub use matchengine_service::lease::now_ms;

use crate::ingest::IngestError;
use crate::ingest::LedgerSink;
use crate::types::LedgerCommand;
use crate::types::LedgerResponse;

/// A `LedgerSink` that refuses writes unless the Kubernetes Lease is held.
/// Read-only cursor restoration is still allowed so a standby pod can report
/// its position; `owns_lease` gates the page fetch.
pub struct LeasedLedger<L> {
    inner: L,
    owned: Arc<AtomicBool>,
}

impl<L> LeasedLedger<L> {
    pub fn new(inner: L, owned: Arc<AtomicBool>) -> Self {
        Self { inner, owned }
    }
}

#[async_trait]
impl<L: LedgerSink> LedgerSink for LeasedLedger<L> {
    async fn submit(&mut self, command: LedgerCommand) -> Result<LedgerResponse, IngestError> {
        if !self.owned.load(Ordering::Acquire) {
            return Err(IngestError::LeaseLost);
        }
        self.inner.submit(command).await
    }

    async fn cursor(
        &mut self,
        target: u64,
        engine_id: u64,
    ) -> Result<Option<EventId>, IngestError> {
        self.inner.cursor(target, engine_id).await
    }

    async fn set_close_only(&mut self, target: u64, reason: &str) -> Result<(), IngestError> {
        if !self.owned.load(Ordering::Acquire) {
            return Err(IngestError::LeaseLost);
        }
        self.inner.set_close_only(target, reason).await
    }

    fn owns_lease(&self) -> bool {
        self.owned.load(Ordering::Acquire)
    }
}
