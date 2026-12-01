//! Replicated ledger commands and responses.
//!
//! The internal hot path uses compact fixed-width identifiers and a binary
//! postcard payload. There are no `String` fields on the success path: asset
//! codes are interned to `AssetId`, hold/intent ids are `u128`, and errors use
//! a compact enum. This keeps the Raft entry, snapshot and gRPC payload small
//! and allocation-free for ordinary commands.

use matchengine_raft::order_book::Fixed;
use serde::Deserialize;
use serde::Serialize;

pub type UserId = u64;
pub type AssetId = u32;
pub type HoldId = u128;
pub type ExternalRef = u128;

/// A command applied by the ledger Raft state machine.
///
/// This is the replicated value; HTTP/gRPC request types are separate and are
/// validated before a command is proposed. `Copy` is intentional: a command is
/// a few fixed-width fields and can be queued/retried without heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerCommand {
    /// A no-op used by tests and administrative barriers.
    Noop,
    /// Credit a user from the external boundary.
    Deposit {
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    },
    /// Debit a user into the external boundary.
    Withdraw {
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        external_ref: ExternalRef,
    },
    /// Move spendable funds into a hold for an order or withdrawal.
    Reserve {
        hold_id: HoldId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
    },
    /// Release part or all of a hold back to spendable funds.
    Release { hold_id: HoldId, amount: Fixed },
    /// Move spendable funds between two users (settlement primitive).
    Transfer {
        from: UserId,
        to: UserId,
        asset: AssetId,
        amount: Fixed,
    },
}

/// Compact error code. The message is intentionally not in the replicated
/// response; operators/logs can map the code without paying for a `String` on
/// every command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerErrorCode {
    InvalidAmount,
    InsufficientFunds,
    HoldAlreadyExists,
    HoldNotFound,
    InsufficientHold,
    SameAccount,
    DuplicateExternalRef,
}

impl LedgerErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidAmount => "invalid_amount",
            Self::InsufficientFunds => "insufficient_funds",
            Self::HoldAlreadyExists => "hold_already_exists",
            Self::HoldNotFound => "hold_not_found",
            Self::InsufficientHold => "insufficient_hold",
            Self::SameAccount => "same_account",
            Self::DuplicateExternalRef => "duplicate_external_ref",
        }
    }
}

/// A successful state-machine result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerResponse {
    pub seq: u64,
    pub outcome: LedgerOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerOutcome {
    Applied { available: Fixed, held: Fixed },
    Rejected { code: LedgerErrorCode },
    Empty,
}

impl LedgerResponse {
    pub const fn none() -> Self {
        Self {
            seq: 0,
            outcome: LedgerOutcome::Empty,
        }
    }

    pub const fn is_ok(&self) -> bool {
        matches!(self.outcome, LedgerOutcome::Applied { .. })
    }
}

impl std::fmt::Display for LedgerCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Noop => f.write_str("noop"),
            Self::Deposit { user, asset, .. } => {
                write!(f, "deposit(user={user},asset={asset})")
            }
            Self::Withdraw { user, asset, .. } => {
                write!(f, "withdraw(user={user},asset={asset})")
            }
            Self::Reserve {
                hold_id,
                user,
                asset,
                ..
            } => {
                write!(f, "reserve(hold={hold_id},user={user},asset={asset})")
            }
            Self::Release { hold_id, .. } => write!(f, "release(hold={hold_id})"),
            Self::Transfer {
                from, to, asset, ..
            } => {
                write!(f, "transfer(from={from},to={to},asset={asset})")
            }
        }
    }
}

impl std::fmt::Display for LedgerResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.outcome {
            LedgerOutcome::Applied { available, held } => {
                write!(
                    f,
                    "applied(seq={},available={available:?},held={held:?})",
                    self.seq
                )
            }
            LedgerOutcome::Rejected { code } => {
                write!(f, "rejected(seq={},code={})", self.seq, code.as_str())
            }
            LedgerOutcome::Empty => write!(f, "empty(seq={})", self.seq),
        }
    }
}

/// Account view returned by the internal query API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountView {
    pub available: Fixed,
    pub held: Fixed,
    pub seq: u64,
}
