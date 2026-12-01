//! Deterministic in-memory ledger state.
//!
//! The state is a double-entry chart of accounts: every deposit, withdrawal,
//! reserve, release and transfer posts equal and opposite deltas, so each
//! asset's accounts sum to zero. User available/held buckets may never go
//! negative. The ledger's Raft log is the durable source of this state.
//!
//! Hot apply uses `FxHashMap`; snapshots and the state hash use a canonical,
//! sorted representation so every replica produces the same bytes/hash.

use std::collections::BTreeMap;

use matchengine_raft::order_book::Fixed;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use serde::Deserialize;
use serde::Serialize;

use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::ExternalRef;
use crate::types::HoldId;
use crate::types::LedgerCommand;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;
use crate::types::LedgerResponse;
use crate::types::UserId;

/// Who owns an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountOwner {
    User(UserId),
    External,
    Suspense,
    Fee,
}

/// The two user buckets. Internal accounts use `Available`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Bucket {
    Available,
    Held,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountKey {
    pub owner: AccountOwner,
    pub asset: AssetId,
    pub bucket: Bucket,
}

impl AccountKey {
    pub const fn user(user: UserId, asset: AssetId, bucket: Bucket) -> Self {
        Self {
            owner: AccountOwner::User(user),
            asset,
            bucket,
        }
    }

    pub const fn external(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::External,
            asset,
            bucket: Bucket::Available,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub user: UserId,
    pub asset: AssetId,
    pub remaining: Fixed,
}

/// Canonical snapshot/hash representation. `Vec` order is sorted by key so it
/// is independent of the hash map's iteration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Fixed)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub seen_external: Vec<(u8, ExternalRef)>,
    pub seq: u64,
}

/// All replicated ledger state.
#[derive(Debug, Clone, Default)]
pub struct LedgerState {
    accounts: FxHashMap<AccountKey, Fixed>,
    holds: FxHashMap<HoldId, Hold>,
    seen_external: FxHashSet<(u8, ExternalRef)>,
    seq: u64,
}

impl LedgerState {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn accounts(&self) -> &FxHashMap<AccountKey, Fixed> {
        &self.accounts
    }

    pub fn holds(&self) -> &FxHashMap<HoldId, Hold> {
        &self.holds
    }

    pub fn available(&self, user: UserId, asset: AssetId) -> Fixed {
        self.balance(AccountOwner::User(user), asset, Bucket::Available)
    }

    pub fn held(&self, user: UserId, asset: AssetId) -> Fixed {
        self.balance(AccountOwner::User(user), asset, Bucket::Held)
    }

    pub fn balance(&self, owner: AccountOwner, asset: AssetId, bucket: Bucket) -> Fixed {
        self.accounts
            .get(&AccountKey {
                owner,
                asset,
                bucket,
            })
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    pub fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        AccountView {
            available: self.available(user, asset),
            held: self.held(user, asset),
            seq: self.seq,
        }
    }

    /// Applies one command and returns its response. `seq` is consumed for
    /// every command, including a rejected one, so the ledger has a total
    /// order independent of success.
    pub fn apply(&mut self, command: &LedgerCommand) -> LedgerResponse {
        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);

        match self.apply_inner(command) {
            Ok((user, asset)) => LedgerResponse {
                seq,
                outcome: LedgerOutcome::Applied {
                    available: self.available(user, asset),
                    held: self.held(user, asset),
                },
            },
            Err(code) => LedgerResponse {
                seq,
                outcome: LedgerOutcome::Rejected { code },
            },
        }
    }

    fn apply_inner(
        &mut self,
        command: &LedgerCommand,
    ) -> Result<(UserId, AssetId), LedgerErrorCode> {
        match command {
            LedgerCommand::Noop => Ok((0, 0)),
            LedgerCommand::Deposit {
                user,
                asset,
                amount,
                external_ref,
            } => {
                positive(*amount)?;
                if !self.seen_external.insert((0, *external_ref)) {
                    return Err(LedgerErrorCode::DuplicateExternalRef);
                }
                self.post(
                    AccountOwner::External,
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    *amount,
                )?;
                Ok((*user, *asset))
            }
            LedgerCommand::Withdraw {
                user,
                asset,
                amount,
                external_ref,
            } => {
                positive(*amount)?;
                if !self.seen_external.insert((1, *external_ref)) {
                    return Err(LedgerErrorCode::DuplicateExternalRef);
                }
                let available = self.available(*user, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::External, *asset, Bucket::Available, *amount)?;
                Ok((*user, *asset))
            }
            LedgerCommand::Reserve {
                hold_id,
                user,
                asset,
                amount,
            } => {
                positive(*amount)?;
                if self.holds.contains_key(hold_id) {
                    return Err(LedgerErrorCode::HoldAlreadyExists);
                }
                let available = self.available(*user, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*user),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::User(*user), *asset, Bucket::Held, *amount)?;
                self.holds.insert(
                    *hold_id,
                    Hold {
                        id: *hold_id,
                        user: *user,
                        asset: *asset,
                        remaining: *amount,
                    },
                );
                Ok((*user, *asset))
            }
            LedgerCommand::Release { hold_id, amount } => {
                positive(*amount)?;
                let hold = self
                    .holds
                    .get(hold_id)
                    .copied()
                    .ok_or(LedgerErrorCode::HoldNotFound)?;
                if hold.remaining < *amount {
                    return Err(LedgerErrorCode::InsufficientHold);
                }
                self.post(
                    AccountOwner::User(hold.user),
                    hold.asset,
                    Bucket::Held,
                    neg(*amount),
                )?;
                self.post(
                    AccountOwner::User(hold.user),
                    hold.asset,
                    Bucket::Available,
                    *amount,
                )?;
                let remaining = hold
                    .remaining
                    .checked_sub(*amount)
                    .ok_or(LedgerErrorCode::InsufficientHold)?;
                if remaining == Fixed::ZERO {
                    self.holds.remove(hold_id);
                } else if let Some(entry) = self.holds.get_mut(hold_id) {
                    entry.remaining = remaining;
                }
                Ok((hold.user, hold.asset))
            }
            LedgerCommand::Transfer {
                from,
                to,
                asset,
                amount,
            } => {
                positive(*amount)?;
                if from == to {
                    return Err(LedgerErrorCode::SameAccount);
                }
                let available = self.available(*from, *asset);
                if available < *amount {
                    return Err(LedgerErrorCode::InsufficientFunds);
                }
                self.post(
                    AccountOwner::User(*from),
                    *asset,
                    Bucket::Available,
                    neg(*amount),
                )?;
                self.post(AccountOwner::User(*to), *asset, Bucket::Available, *amount)?;
                Ok((*from, *asset))
            }
        }
    }

    fn post(
        &mut self,
        owner: AccountOwner,
        asset: AssetId,
        bucket: Bucket,
        delta: Fixed,
    ) -> Result<(), LedgerErrorCode> {
        let key = AccountKey {
            owner,
            asset,
            bucket,
        };
        let current = self.accounts.get(&key).copied().unwrap_or(Fixed::ZERO);
        let raw = current
            .raw()
            .checked_add(delta.raw())
            .ok_or(LedgerErrorCode::InvalidAmount)?;
        if raw == 0 {
            self.accounts.remove(&key);
        } else {
            self.accounts.insert(key, Fixed::from_raw(raw));
        }
        Ok(())
    }

    /// Structural checks used after recovery and by tests.
    pub fn validate(&self) -> Result<(), String> {
        let mut totals: BTreeMap<AssetId, i128> = BTreeMap::new();
        for (key, amount) in &self.accounts {
            *totals.entry(key.asset).or_default() += amount.raw();
            if matches!(key.owner, AccountOwner::User(_)) && amount.raw() < 0 {
                return Err(format!("negative user balance: {key:?}"));
            }
        }
        for (asset, total) in totals {
            if total != 0 {
                return Err(format!("asset {asset} does not sum to zero: {total}"));
            }
        }

        let mut held: BTreeMap<(UserId, AssetId), i128> = BTreeMap::new();
        for hold in self.holds.values() {
            if hold.remaining.raw() <= 0 {
                return Err(format!("non-positive hold: {}", hold.id));
            }
            *held.entry((hold.user, hold.asset)).or_default() += hold.remaining.raw();
        }
        for ((user, asset), expected) in held {
            let actual = self.held(user, asset).raw();
            if actual != expected {
                return Err(format!(
                    "holds for user {user} asset {asset} sum to {expected}, bucket holds {actual}"
                ));
            }
        }
        Ok(())
    }

    /// Sorted snapshot/hash view. Cost is O(n log n) and only paid on snapshot
    /// or recovery, not on every apply.
    pub fn canonical(&self) -> CanonicalState {
        let mut accounts = self
            .accounts
            .iter()
            .map(|(key, amount)| (*key, *amount))
            .collect::<Vec<_>>();
        accounts.sort_unstable_by_key(|(key, _)| *key);

        let mut holds = self
            .holds
            .iter()
            .map(|(id, hold)| (*id, *hold))
            .collect::<Vec<_>>();
        holds.sort_unstable_by_key(|(id, _)| *id);

        let mut seen_external = self.seen_external.iter().copied().collect::<Vec<_>>();
        seen_external.sort_unstable();

        CanonicalState {
            accounts,
            holds,
            seen_external,
            seq: self.seq,
        }
    }

    pub fn from_canonical(canonical: CanonicalState) -> Self {
        let mut state = Self {
            accounts: FxHashMap::with_capacity_and_hasher(
                canonical.accounts.len(),
                Default::default(),
            ),
            holds: FxHashMap::with_capacity_and_hasher(canonical.holds.len(), Default::default()),
            seen_external: FxHashSet::with_capacity_and_hasher(
                canonical.seen_external.len(),
                Default::default(),
            ),
            seq: canonical.seq,
        };
        state.accounts.extend(canonical.accounts);
        state.holds.extend(canonical.holds);
        state.seen_external.extend(canonical.seen_external);
        state
    }

    pub fn state_hash(&self) -> Result<[u8; 32], postcard::Error> {
        let bytes = postcard::to_allocvec(&self.canonical())?;
        Ok(*blake3::hash(&bytes).as_bytes())
    }
}

fn positive(amount: Fixed) -> Result<(), LedgerErrorCode> {
    if amount.raw() <= 0 {
        Err(LedgerErrorCode::InvalidAmount)
    } else {
        Ok(())
    }
}

fn neg(amount: Fixed) -> Fixed {
    Fixed::from_raw(-amount.raw())
}
