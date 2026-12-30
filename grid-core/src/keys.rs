//! Deterministic key derivation. No RNG, clock or hash-map iteration order is used.

use crate::types::{ChildKey, CloseKey, DecisionId, PendingKind, StrategyId, TransferKey};

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn domain(tag: u64, strategy: StrategyId, a: u64, b: u64) -> u64 {
    let mut x = mix64(tag ^ strategy.0);
    x = mix64(x ^ a);
    mix64(x ^ b)
}

/// Deterministic child key for `(strategy, level, slice)`.
pub fn child_key(strategy: StrategyId, level: u32, slice: u32) -> ChildKey {
    ChildKey(domain(1, strategy, level as u64, slice as u64))
}

/// Deterministic parent↔strategy transfer key for `(strategy, transfer sequence)`.
pub fn transfer_key(strategy: StrategyId, transfer_seq: u64) -> TransferKey {
    TransferKey(domain(2, strategy, transfer_seq, 0))
}

/// Deterministic observation decision key for `(strategy, epoch, kind tag)`.
pub fn decision_key(strategy: StrategyId, epoch: u64, kind: u8) -> DecisionId {
    DecisionId(domain(3, strategy, epoch, kind as u64))
}

/// Deterministic close key for a fenced strategy revision.
pub fn close_key(strategy: StrategyId, revision: u64) -> CloseKey {
    CloseKey(domain(4, strategy, revision, 0))
}

/// Deterministic pending-action key.
pub fn pending_key(strategy: StrategyId, revision: u64, kind: PendingKind) -> u64 {
    let tag = match kind {
        PendingKind::Replenishment => 1,
        PendingKind::Activation => 2,
        PendingKind::Close => 3,
        PendingKind::ChildMissing => 4,
    };
    domain(5, strategy, revision, tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_deterministic_and_domain_separated() {
        let s = StrategyId(42);
        assert_eq!(child_key(s, 3, 1), child_key(s, 3, 1));
        assert_ne!(child_key(s, 3, 1), child_key(s, 3, 2));
        assert_ne!(child_key(s, 3, 1), child_key(s, 4, 1));
        assert_ne!(transfer_key(s, 1).0, decision_key(s, 1, 1).0);
        assert_ne!(transfer_key(s, 1), transfer_key(s, 2));
        assert_ne!(decision_key(s, 1, 1), decision_key(s, 1, 2));
        assert_ne!(close_key(s, 1), close_key(s, 2));
        assert_ne!(
            pending_key(s, 1, PendingKind::Replenishment),
            pending_key(s, 1, PendingKind::Close)
        );
        assert_eq!(
            pending_key(s, 1, PendingKind::Activation),
            pending_key(s, 1, PendingKind::Activation)
        );
    }
}
