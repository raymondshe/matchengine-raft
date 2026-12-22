//! Debug-only Raft transport partition control for edge-case tests.
//!
//! A partitioned node swaps no wire messages with peers while its HTTP admin
//! and read endpoints stay reachable. The flag is shared by the node's gRPC
//! Raft client factory and server service so traffic is dropped symmetrically.
//! This module is compiled out of release builds.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

/// Shared isolation flag for one node's Raft transport.
#[derive(Debug, Default)]
pub struct PartitionControl {
    isolated: AtomicBool,
}

impl PartitionControl {
    /// Creates a control handle shared by one node's client factory and server.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Whether this node's Raft transport is currently isolated from peers.
    pub fn is_isolated(&self) -> bool {
        self.isolated.load(Ordering::Acquire)
    }

    /// Isolates or heals this node's Raft transport.
    pub fn set_isolated(&self, isolated: bool) {
        self.isolated.store(isolated, Ordering::Release);
    }

    /// Error text reported by both the client and server hooks.
    pub const fn rejected_message() -> &'static str {
        "Raft transport partitioned for edge-case test"
    }
}
