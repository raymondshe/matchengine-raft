//! Deterministic in-memory perpetual-ledger state.
//!
//! The perp ledger is a double-entry collateral ledger plus the authoritative
//! position/order/outbox state. A user's available/held USDT buckets live here;
//! spot balances stay in the spot ledger and move only through the idempotent
//! collateral bridge.
//!
//! Hot apply uses `FxHashMap`; snapshots use a sorted canonical representation.
//! Mark ticks are not part of this state: a mark is an observation. Only a
//! `SetMarkCheckpoint` (read/backstop) or an accepted risk decision belongs in
//! the log; normal placements/fills carry no mark.

use std::collections::BTreeMap;

use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use serde::Deserialize;
use serde::Serialize;

use crate::types::AccountView;
use crate::types::AssetId;
use crate::types::ClientKey;
use crate::types::FillKey;
use crate::types::FundingState;
use crate::types::FundingSweep;
use crate::types::HoldId;
use crate::types::InstrumentId;
use crate::types::InstrumentSpec;
use crate::types::InsuranceFund;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxLease;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::PerpCommand;
use crate::types::PerpErrorCode;
use crate::types::PerpEvent;
use crate::types::PerpEventKind;
use crate::types::PerpOutcome;
use crate::types::PerpResponse;
use crate::types::PerpStats;
use crate::types::Position;
use crate::types::PositionRisk;
use crate::types::PositionState;
use crate::types::PositionView;
use crate::types::TargetId;
use crate::types::TransferId;
use crate::types::TransferRecord;
use crate::types::UserId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountOwner {
    User(UserId),
    External,
    Insurance(u32),
    Fee,
    Clearing,
    Funding,
}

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

    pub const fn fee(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Fee,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn clearing(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Clearing,
            asset,
            bucket: Bucket::Available,
        }
    }

    pub const fn funding(asset: AssetId) -> Self {
        Self {
            owner: AccountOwner::Funding,
            asset,
            bucket: Bucket::Available,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buckets {
    pub available: Fixed,
    pub held: Fixed,
}

/// Per-instrument liquidation index. Longs and shorts are separate price
/// maps so a mark-crossing scan never walks the other side.
#[derive(Debug, Clone, Default)]
pub struct RiskIndex {
    pub longs: BTreeMap<(Fixed, UserId), ()>,
    pub shorts: BTreeMap<(Fixed, UserId), ()>,
}

impl RiskIndex {
    fn insert(&mut self, price: Fixed, size: Fixed, user: UserId) {
        if size.raw() > 0 {
            self.longs.insert((price, user), ());
        } else if size.raw() < 0 {
            self.shorts.insert((price, user), ());
        }
    }

    fn remove(&mut self, price: Fixed, size: Fixed, user: UserId) {
        if size.raw() > 0 {
            self.longs.remove(&(price, user));
        } else if size.raw() < 0 {
            self.shorts.remove(&(price, user));
        }
    }

    fn is_empty(&self) -> bool {
        self.longs.is_empty() && self.shorts.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: HoldId,
    pub user: UserId,
    pub asset: AssetId,
    pub remaining: Fixed,
    pub order_id: Option<OrderId>,
}

/// Sorted canonical snapshot representation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalState {
    pub accounts: Vec<(AccountKey, Buckets)>,
    pub holds: Vec<(HoldId, Hold)>,
    pub instruments: Vec<(InstrumentId, InstrumentSpec)>,
    pub positions: Vec<((UserId, InstrumentId), Position)>,
    pub orders: Vec<(OrderId, OrderIntent)>,
    pub client_keys: Vec<((UserId, ClientKey), OrderId)>,
    pub sequence_orders: Vec<((TargetId, u64), OrderId)>,
    pub outbox: Vec<((OrderId, OutboxKind), OutboxRecord)>,
    pub seen_transfers: Vec<(TransferId, TransferRecord)>,
    pub seen_fills: Vec<FillKey>,
    pub engine_cursors: Vec<((TargetId, u64), EventId)>,
    pub mark_checkpoint: Vec<(InstrumentId, MarkPoint)>,
    pub funding: Vec<(InstrumentId, FundingState)>,
    pub funding_sweeps: Vec<((InstrumentId, u64), FundingSweep)>,
    pub insurance_pools: Vec<(u32, InsuranceFund)>,
    pub mark_epoch: u64,
    pub outbox_seq: u64,
    pub seq: u64,
    /// Replicated dispatcher leases (snapshot v3). Appended after `seq` so a
    /// future schema can accept a trailing defaulted field.
    pub outbox_leases: Vec<((OrderId, OutboxKind), OutboxLease)>,
}

#[derive(Debug, Clone, Default)]
pub struct PerpState {
    accounts: FxHashMap<AccountKey, Buckets>,
    holds: FxHashMap<HoldId, Hold>,
    instruments: FxHashMap<InstrumentId, InstrumentSpec>,
    positions: FxHashMap<(UserId, InstrumentId), Position>,
    orders: FxHashMap<OrderId, OrderIntent>,
    client_keys: FxHashMap<(UserId, ClientKey), OrderId>,
    sequence_orders: FxHashMap<(TargetId, u64), OrderId>,
    outbox: FxHashMap<(OrderId, OutboxKind), OutboxRecord>,
    outbox_leases: FxHashMap<(OrderId, OutboxKind), OutboxLease>,
    seen_transfers: FxHashMap<TransferId, TransferRecord>,
    seen_fills: FxHashSet<FillKey>,
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    mark_checkpoint: FxHashMap<InstrumentId, MarkPoint>,
    funding: FxHashMap<InstrumentId, FundingState>,
    funding_sweeps: FxHashMap<(InstrumentId, u64), FundingSweep>,
    insurance_pools: FxHashMap<u32, InsuranceFund>,
    open_interest: FxHashMap<InstrumentId, Fixed>,
    position_counts: FxHashMap<InstrumentId, u64>,
    instrument_positions: FxHashMap<InstrumentId, std::collections::BTreeSet<UserId>>,
    risk_index: FxHashMap<InstrumentId, RiskIndex>,
    mark_epoch: u64,
    outbox_seq: u64,
    seq: u64,
}

impl PerpState {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn stats(&self) -> PerpStats {
        PerpStats {
            accounts: self.accounts.len() as u64,
            holds: self.holds.len() as u64,
            instruments: self.instruments.len() as u64,
            positions: self.position_counts.values().sum(),
            orders: self.orders.len() as u64,
            pending_outbox: self
                .outbox
                .values()
                .filter(|record| record.state == OutboxState::Pending)
                .count() as u64,
            outbox_leases: self.outbox_leases.len() as u64,
            funding_sweeps: self.funding_sweeps.len() as u64,
            insurance_pools: self.insurance_pools.len() as u64,
            seq: self.seq,
        }
    }

    pub fn account_view(&self, user: UserId, asset: AssetId) -> AccountView {
        let available = self
            .accounts
            .get(&AccountKey::user(user, asset, Bucket::Available))
            .copied()
            .unwrap_or_default()
            .available;
        let held = self
            .accounts
            .get(&AccountKey::user(user, asset, Bucket::Held))
            .copied()
            .unwrap_or_default()
            .held;
        AccountView {
            available,
            held,
            seq: self.seq,
        }
    }

    pub fn available(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset, Bucket::Available))
            .map_or(Fixed::ZERO, |buckets| buckets.available)
    }

    pub fn held(&self, user: UserId, asset: AssetId) -> Fixed {
        self.accounts
            .get(&AccountKey::user(user, asset, Bucket::Held))
            .map_or(Fixed::ZERO, |buckets| buckets.held)
    }

    pub fn instrument(&self, instrument: InstrumentId) -> Option<InstrumentSpec> {
        self.instruments.get(&instrument).cloned()
    }

    pub fn position_view(&self, user: UserId, instrument: InstrumentId) -> Option<PositionView> {
        let position = self.positions.get(&(user, instrument)).copied()?;
        Some(PositionView {
            position,
            mark: self.mark_checkpoint.get(&instrument).copied(),
        })
    }

    pub fn positions_view(&self, user: UserId) -> Vec<PositionView> {
        let mut positions: Vec<_> = self
            .positions
            .iter()
            .filter(|((owner, _), _)| *owner == user)
            .map(|((_, instrument), position)| PositionView {
                position: *position,
                mark: self.mark_checkpoint.get(instrument).copied(),
            })
            .collect();
        positions.sort_by_key(|view| view.position.instrument);
        positions
    }

    pub fn mark_view(&self, instrument: InstrumentId) -> Option<MarkPoint> {
        self.mark_checkpoint.get(&instrument).copied()
    }

    pub fn funding_view(&self, instrument: InstrumentId) -> Option<FundingState> {
        self.funding.get(&instrument).copied()
    }

    pub fn funding_sweep_view(&self, instrument: InstrumentId, epoch: u64) -> Option<FundingSweep> {
        self.funding_sweeps.get(&(instrument, epoch)).copied()
    }

    pub fn insurance_view(&self, pool: u32) -> Option<InsuranceFund> {
        self.insurance_pools.get(&pool).copied()
    }

    pub fn instrument_risk(
        &self,
        instrument: InstrumentId,
    ) -> Option<crate::types::InstrumentRiskView> {
        let spec = self.instruments.get(&instrument)?;
        Some(crate::types::InstrumentRiskView {
            instrument,
            mark: self.mark_checkpoint.get(&instrument).copied(),
            funding: self.funding.get(&instrument).copied(),
            insurance: self.insurance_pools.get(&spec.insurance_pool).copied(),
            open_interest: self
                .open_interest
                .get(&instrument)
                .copied()
                .unwrap_or(Fixed::ZERO),
            positions: self.position_counts.get(&instrument).copied().unwrap_or(0),
            seq: self.seq,
        })
    }

    pub fn order_view(&self, order_id: OrderId) -> Option<OrderView> {
        let order = *self.orders.get(&order_id)?;
        Some(OrderView {
            order,
            submit: self
                .outbox
                .get(&(order_id, OutboxKind::Submit))
                .map_or(OutboxState::Pending, |record| record.state),
            cancel: self
                .outbox
                .get(&(order_id, OutboxKind::Cancel))
                .map(|record| record.state),
        })
    }

    pub fn order_by_sequence(&self, target: TargetId, sequence: u64) -> Option<OrderView> {
        let order_id = *self.sequence_orders.get(&(target, sequence))?;
        self.order_view(order_id)
    }

    pub fn order(&self, order_id: OrderId) -> Option<OrderIntent> {
        self.orders.get(&order_id).copied()
    }

    pub fn outbox(&self) -> &FxHashMap<(OrderId, OutboxKind), OutboxRecord> {
        &self.outbox
    }

    pub fn engine_cursor(&self, target: TargetId, engine_id: u64) -> Option<EventId> {
        self.engine_cursors.get(&(target, engine_id)).copied()
    }

    pub fn pending_outbox(&self, limit: usize) -> Vec<OutboxRecord> {
        let mut records: Vec<_> = self
            .outbox
            .values()
            .filter(|record| record.state == OutboxState::Pending)
            .copied()
            .collect();
        records.sort_by_key(|record| record.seq);
        records.truncate(limit);
        records
    }

    /// Read-only preview of the records `claim_outbox` would take for this
    /// worker at `now_ms`. `AwaitPending` uses it as its wakeup condition so a
    /// dispatcher waiting on another worker's unexpired lease does not spin.
    pub fn claimable_outbox(
        &self,
        worker: u64,
        now_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let mut records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        records
    }

    fn record_claimable(
        &self,
        record: &OutboxRecord,
        worker: u64,
        now_ms: u64,
        targets: &[TargetId],
    ) -> bool {
        record.state == OutboxState::Pending
            && (targets.is_empty()
                || self.orders.get(&record.order_id).is_some_and(|order| {
                    self.instruments
                        .get(&order.instrument)
                        .is_some_and(|spec| targets.contains(&spec.target))
                }))
            && self
                .outbox_leases
                .get(&(record.order_id, record.kind))
                .is_none_or(|lease| lease.owner == worker || lease.expires_at_ms <= now_ms)
    }

    /// Claims up to `limit` pending records for `worker`. A record is
    /// claimable when it has no lease, its lease belongs to the same worker
    /// (renewal), or its lease expired at `now_ms`. The returned `attempts`
    /// count is the value before this claim, so a first-ever claim reads as
    /// zero even though it is recorded.
    pub fn claim_outbox(
        &mut self,
        worker: u64,
        now_ms: u64,
        lease_ms: u64,
        limit: usize,
        targets: &[TargetId],
    ) -> Vec<OutboxRecord> {
        let expires_at_ms = now_ms.saturating_add(lease_ms);
        let mut records = self
            .outbox
            .values()
            .copied()
            .filter(|record| self.record_claimable(record, worker, now_ms, targets))
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| (record.seq, record.order_id, record.kind));
        records.truncate(limit);
        for record in &records {
            self.outbox_leases.insert(
                (record.order_id, record.kind),
                OutboxLease {
                    owner: worker,
                    expires_at_ms,
                },
            );
        }
        records
            .into_iter()
            .inspect(|record| {
                if let Some(stored) = self.outbox.get_mut(&(record.order_id, record.kind)) {
                    stored.attempts = stored.attempts.saturating_add(1);
                }
            })
            .collect()
    }

    pub fn outbox_lease(&self, order_id: OrderId, kind: OutboxKind) -> Option<OutboxLease> {
        self.outbox_leases.get(&(order_id, kind)).copied()
    }

    pub fn apply(&mut self, command: &PerpCommand) -> PerpResponse {
        if let PerpCommand::Batch { commands } = command {
            let batch: Vec<PerpResponse> =
                commands.iter().map(|command| self.apply(command)).collect();
            return PerpResponse {
                seq: self.seq,
                outcome: PerpOutcome::Batch {
                    applied: batch.len() as u32,
                },
                records: Vec::new(),
                batch,
            };
        }

        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);

        if let PerpCommand::ClaimOutbox {
            worker,
            now_ms,
            lease_ms,
            limit,
            targets,
        } = command
        {
            let records = self.claim_outbox(*worker, *now_ms, *lease_ms, *limit as usize, targets);
            return PerpResponse {
                seq,
                outcome: PerpOutcome::OutboxClaimed,
                records,
                batch: Vec::new(),
            };
        }

        match self.apply_inner(command, seq) {
            Ok(outcome) => PerpResponse {
                seq,
                outcome,
                records: Vec::new(),
                batch: Vec::new(),
            },
            Err(code) => PerpResponse {
                seq,
                outcome: PerpOutcome::Rejected { code },
                records: Vec::new(),
                batch: Vec::new(),
            },
        }
    }

    fn apply_inner(
        &mut self,
        command: &PerpCommand,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        match command {
            PerpCommand::Noop => Ok(PerpOutcome::Empty),
            PerpCommand::ConfigureInstrument { spec } => self.configure_instrument(spec),
            PerpCommand::CreditCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, true),
            PerpCommand::DebitCollateral {
                transfer_id,
                user,
                asset,
                amount,
            } => self.transfer(*transfer_id, *user, *asset, *amount, false),
            PerpCommand::PlacePerpIntent {
                order_id,
                client_key,
                user,
                instrument,
                side,
                price,
                volume,
                leverage,
                reduce_only,
                hold_id,
                hold_amount,
                engine_order,
            } => self.place_intent(
                *order_id,
                *client_key,
                *user,
                *instrument,
                *side,
                *price,
                *volume,
                *leverage,
                *reduce_only,
                *hold_id,
                *hold_amount,
                *engine_order,
                seq,
            ),
            PerpCommand::CancelPerpIntent { order_id } => self.cancel_intent(*order_id, seq),
            PerpCommand::BindPerpOrder {
                order_id,
                engine_id,
                engine_sequence,
            } => self.bind_order(*order_id, *engine_id, *engine_sequence, seq),
            PerpCommand::RejectPerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Rejected, seq)
            }
            PerpCommand::CancelPerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Cancelled, seq)
            }
            PerpCommand::ExpirePerpOrder { order_id } => {
                self.terminate_order(*order_id, OrderState::Expired, seq)
            }
            PerpCommand::ApplyPerpEvents {
                target,
                engine_id,
                events,
            } => self.apply_events(*target, *engine_id, events, seq),
            PerpCommand::SetMarkCheckpoint { epoch, marks } => {
                self.set_mark_checkpoint(*epoch, marks)
            }
            PerpCommand::BeginFundingSweep {
                instrument,
                funding_epoch,
                funding_index,
                timestamp_ms,
            } => {
                self.begin_funding_sweep(*instrument, *funding_epoch, *funding_index, *timestamp_ms)
            }
            PerpCommand::SettleFundingChunk {
                instrument,
                funding_epoch,
                chunk_id,
                funding_index,
                max_positions,
            } => self.settle_funding_chunk(
                *instrument,
                *funding_epoch,
                *chunk_id,
                *funding_index,
                *max_positions,
            ),
            PerpCommand::EndFundingSweep {
                instrument,
                funding_epoch,
            } => self.end_funding_sweep(*instrument, *funding_epoch),
            PerpCommand::Batch { .. } => unreachable!("batch is handled by apply"),
            PerpCommand::ClaimOutbox { .. } => unreachable!("claim is handled by apply"),
        }
    }

    fn configure_instrument(
        &mut self,
        spec: &InstrumentSpec,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if spec.instrument_id == 0
            || spec.price_tick <= Fixed::ZERO
            || spec.qty_step <= Fixed::ZERO
            || spec.max_leverage == 0
            || spec.max_order <= Fixed::ZERO
            || spec.max_position <= Fixed::ZERO
        {
            return Err(PerpErrorCode::InvalidInstrument);
        }
        if self.instruments.contains_key(&spec.instrument_id) {
            return Err(PerpErrorCode::InstrumentExists);
        }
        self.instruments.insert(spec.instrument_id, spec.clone());
        self.funding
            .entry(spec.instrument_id)
            .or_insert(FundingState::new(
                spec.funding_interval_ms,
                spec.funding_rate_cap,
            ));
        self.insurance_pools
            .entry(spec.insurance_pool)
            .or_insert(InsuranceFund {
                pool: spec.insurance_pool,
                balance: Fixed::ZERO,
            });
        Ok(PerpOutcome::Configured {
            instrument: spec.instrument_id,
        })
    }

    fn transfer(
        &mut self,
        transfer_id: TransferId,
        user: UserId,
        asset: AssetId,
        amount: Fixed,
        credit: bool,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let record = TransferRecord {
            user,
            asset,
            amount,
            credit,
        };
        if let Some(existing) = self.seen_transfers.get(&transfer_id) {
            if *existing != record {
                return Err(PerpErrorCode::TransferConflict);
            }
            let view = self.account_view(user, asset);
            return Ok(PerpOutcome::Applied {
                available: view.available,
                held: view.held,
            });
        }
        if amount <= Fixed::ZERO {
            return Err(PerpErrorCode::InvalidOrder);
        }

        if credit {
            self.external(asset).available -= amount;
            self.user_available(user, asset).available += amount;
        } else {
            if self.available(user, asset) < amount {
                return Err(PerpErrorCode::InsufficientCollateral);
            }
            self.user_available(user, asset).available -= amount;
            self.external(asset).available += amount;
        }
        self.seen_transfers.insert(transfer_id, record);
        let view = self.account_view(user, asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn place_intent(
        &mut self,
        order_id: OrderId,
        client_key: ClientKey,
        user: UserId,
        instrument: InstrumentId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        leverage: u32,
        reduce_only: bool,
        hold_id: HoldId,
        hold_amount: Fixed,
        engine_order: matchengine_raft::order_book::Order,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if price <= Fixed::ZERO
            || volume <= Fixed::ZERO
            || volume > spec.max_order
            || hold_amount <= Fixed::ZERO
            || leverage == 0
            || leverage > spec.max_leverage
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        // The client key is the idempotency key. A retry with the same terms
        // returns the existing intent; a different order under the same key is
        // a conflict. This mirrors the spot ledger's PlaceIntent behavior.
        if let Some(existing_id) = self.client_keys.get(&(user, client_key)).copied() {
            let existing = self
                .orders
                .get(&existing_id)
                .copied()
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if existing.instrument != instrument
                || existing.side != side
                || existing.price != price
                || existing.volume != volume
            {
                return Err(PerpErrorCode::DuplicateClientKey);
            }
            let view = self.account_view(user, existing.hold_asset);
            return Ok(PerpOutcome::Intent {
                order_id: existing.id,
                hold_id: existing.hold_id,
                state: existing.state,
                available: view.available,
                held: view.held,
            });
        }
        if self.orders.contains_key(&order_id) {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if self.available(user, spec.quote_asset) < hold_amount {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        // A reduce-only order cannot increase exposure, so it posts no
        // initial margin; any positive hold is a fee reserve and is released
        // when the order terminates.
        let required = if reduce_only {
            Fixed::ZERO
        } else {
            let notional = price * volume;
            let Some(required) = spec.initial_margin(notional, leverage) else {
                return Err(PerpErrorCode::InvalidOrder);
            };
            required
        };
        if hold_amount < required {
            return Err(PerpErrorCode::InsufficientCollateral);
        }
        let current = self
            .positions
            .get(&(user, instrument))
            .map_or(Fixed::ZERO, |position| position.size);
        if reduce_only
            && (current == Fixed::ZERO
                || current.raw().signum() == side.sign()
                || volume > current.abs())
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        let projected = current + Fixed::from_raw(volume.raw() * side.sign());
        if projected.abs() > spec.max_position {
            return Err(PerpErrorCode::PositionLimit);
        }

        self.user_available(user, spec.quote_asset).available -= hold_amount;
        self.user_held(user, spec.quote_asset).held += hold_amount;
        self.holds.insert(
            hold_id,
            Hold {
                id: hold_id,
                user,
                asset: spec.quote_asset,
                remaining: hold_amount,
                order_id: Some(order_id),
            },
        );
        let order = OrderIntent {
            id: order_id,
            client_key,
            user,
            instrument,
            side,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            reduce_only,
            leverage,
            hold_id,
            hold_asset: spec.quote_asset,
            hold_amount,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            engine_id: None,
            engine_sequence: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.orders.insert(order_id, order);
        self.client_keys.insert((user, client_key), order_id);
        self.push_outbox(order_id, OutboxKind::Submit, OutboxState::Pending, seq);
        let view = self.account_view(user, spec.quote_asset);
        Ok(PerpOutcome::Intent {
            order_id,
            hold_id,
            state: OrderState::PendingSubmit,
            available: view.available,
            held: view.held,
        })
    }

    fn cancel_intent(&mut self, order_id: OrderId, seq: u64) -> Result<PerpOutcome, PerpErrorCode> {
        let (user, hold_asset) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if order.state.is_terminal() {
                return Err(PerpErrorCode::InvalidOrder);
            }
            if !order.cancel_pending {
                order.cancel_pending = true;
                order.updated_seq = seq;
            }
            (order.user, order.hold_asset)
        };
        if !self.outbox.contains_key(&(order_id, OutboxKind::Cancel)) {
            self.push_outbox(order_id, OutboxKind::Cancel, OutboxState::Pending, seq);
        }
        let view = self.account_view(user, hold_asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn bind_order(
        &mut self,
        order_id: OrderId,
        engine_id: u64,
        engine_sequence: u64,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let instrument = self
            .orders
            .get(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?
            .instrument;
        let target = self
            .instruments
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?
            .target;
        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(PerpErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(PerpErrorCode::InvalidOrder);
        }
        if let Some(existing) = self.sequence_orders.get(&(target, engine_sequence))
            && *existing != order_id
        {
            return Err(PerpErrorCode::InvalidOrder);
        }
        order.engine_id = Some(engine_id);
        order.engine_sequence = Some(engine_sequence);
        order.state = OrderState::Open;
        order.updated_seq = seq;
        self.sequence_orders
            .insert((target, engine_sequence), order_id);
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        Ok(PerpOutcome::Bound {
            order_id,
            engine_sequence,
        })
    }

    fn terminate_order(
        &mut self,
        order_id: OrderId,
        state: OrderState,
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let order = self
            .orders
            .get(&order_id)
            .copied()
            .ok_or(PerpErrorCode::UnknownOrder)?;
        if order.state.is_terminal() {
            return Err(PerpErrorCode::InvalidOrder);
        }
        self.release_hold(&order);
        if let Some(sequence) = order.engine_sequence {
            let target = self
                .instruments
                .get(&order.instrument)
                .map_or(order.instrument as TargetId, |spec| spec.target);
            self.sequence_orders.remove(&(target, sequence));
        }
        {
            let order = self.orders.get_mut(&order_id).expect("checked");
            order.state = state;
            order.cancel_pending = false;
            order.updated_seq = seq;
        }
        self.mark_outbox(order_id, OutboxKind::Submit, OutboxState::Done);
        self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Done);
        let view = self.account_view(order.user, order.hold_asset);
        Ok(PerpOutcome::Applied {
            available: view.available,
            held: view.held,
        })
    }

    fn apply_events(
        &mut self,
        target: TargetId,
        _engine_id: u64,
        events: &[PerpEvent],
        seq: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        // Validate the page before mutating anything. A page is one Raft entry;
        // a partial apply would leave the cursor ambiguous.
        let mut skipped = 0u32;
        for event in events {
            let key = (target, event.event_id.log_index, event.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                skipped += 1;
                continue;
            }
            match event.kind {
                PerpEventKind::Fill => {
                    let taker = *self
                        .sequence_orders
                        .get(&(target, event.order_sequence))
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    let maker_sequence = event
                        .counterparty_sequence
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    let maker = *self
                        .sequence_orders
                        .get(&(target, maker_sequence))
                        .ok_or(PerpErrorCode::UnknownSequence)?;
                    if self.orders[&taker].side != event.side {
                        return Err(PerpErrorCode::InvalidOrder);
                    }
                    if event.price <= Fixed::ZERO
                        || event.volume <= Fixed::ZERO
                        || event.volume > self.orders[&taker].open_volume()
                        || event.volume > self.orders[&maker].open_volume()
                    {
                        return Err(PerpErrorCode::InvalidOrder);
                    }
                }
                PerpEventKind::Cancelled
                | PerpEventKind::Rejected
                | PerpEventKind::Expired
                | PerpEventKind::Rested
                | PerpEventKind::Triggered
                | PerpEventKind::Amended => {
                    if !self
                        .sequence_orders
                        .contains_key(&(target, event.order_sequence))
                    {
                        return Err(PerpErrorCode::UnknownSequence);
                    }
                }
            }
        }

        let mut applied = 0u32;
        let mut cursor = self.engine_cursors.get(&(target, _engine_id)).copied();
        for event in events {
            let key = (target, event.event_id.log_index, event.event_id.ordinal);
            if self.seen_fills.contains(&key) {
                continue;
            }
            applied += 1;
            match event.kind {
                PerpEventKind::Fill => {
                    let taker = self.sequence_orders[&(target, event.order_sequence)];
                    let maker_sequence = event.counterparty_sequence.expect("validated");
                    let maker = self.sequence_orders[&(target, maker_sequence)];
                    self.apply_fill_to_order(
                        taker,
                        event.price,
                        event.volume,
                        event.taker_fee,
                        seq,
                    )?;
                    self.apply_fill_to_order(
                        maker,
                        event.price,
                        event.volume,
                        event.maker_fee,
                        seq,
                    )?;
                }
                PerpEventKind::Rested => {
                    let order_id = self.sequence_orders[&(target, event.order_sequence)];
                    if let Some(order) = self.orders.get_mut(&order_id)
                        && !order.state.is_terminal()
                    {
                        order.state = OrderState::Open;
                        order.updated_seq = seq;
                    }
                }
                PerpEventKind::Cancelled | PerpEventKind::Expired => {
                    let order_id = self.sequence_orders[&(target, event.order_sequence)];
                    let state = match event.kind {
                        PerpEventKind::Cancelled => OrderState::Cancelled,
                        _ => OrderState::Expired,
                    };
                    self.terminate_order(order_id, state, seq)?;
                }
                PerpEventKind::Rejected => {
                    let order_id = self.sequence_orders[&(target, event.order_sequence)];
                    let order = *self
                        .orders
                        .get(&order_id)
                        .ok_or(PerpErrorCode::UnknownOrder)?;
                    if order.state.is_terminal() {
                        // A stale cancel/amend rejection after the order
                        // already settled has no postings.
                    } else if matches!(order.state, OrderState::PendingSubmit | OrderState::Unknown)
                    {
                        self.terminate_order(order_id, OrderState::Rejected, seq)?;
                    } else {
                        // The order was already live, so this rejection
                        // belongs to a refused cancel; the resting order stays
                        // open and the cancel outbox record is retired.
                        if order.cancel_pending {
                            if let Some(current) = self.orders.get_mut(&order_id) {
                                current.cancel_pending = false;
                                current.updated_seq = seq;
                            }
                            self.mark_outbox(order_id, OutboxKind::Cancel, OutboxState::Dead);
                        }
                    }
                }
                PerpEventKind::Triggered | PerpEventKind::Amended => {}
            }
            self.seen_fills.insert(key);
            cursor = Some(event.event_id);
        }
        if let Some(cursor) = cursor {
            self.engine_cursors.insert((target, _engine_id), cursor);
        }
        Ok(PerpOutcome::Ingested {
            applied,
            skipped,
            cursor: cursor.unwrap_or(EventId {
                log_index: 0,
                ordinal: 0,
            }),
        })
    }

    fn apply_fill_to_order(
        &mut self,
        order_id: OrderId,
        price: Fixed,
        volume: Fixed,
        fee: Fixed,
        seq: u64,
    ) -> Result<(), PerpErrorCode> {
        let (user, instrument, side, quote_asset, leverage, hold_id, order_full) = {
            let order = self
                .orders
                .get_mut(&order_id)
                .ok_or(PerpErrorCode::UnknownOrder)?;
            if order.filled_volume + volume > order.volume {
                return Err(PerpErrorCode::InvalidOrder);
            }
            order.filled_volume += volume;
            order.state = if order.filled_volume >= order.volume {
                OrderState::Filled
            } else {
                OrderState::PartiallyFilled
            };
            order.updated_seq = seq;
            let spec = self
                .instruments
                .get(&order.instrument)
                .ok_or(PerpErrorCode::UnknownInstrument)?;
            (
                order.user,
                order.instrument,
                order.side,
                spec.quote_asset,
                order.leverage,
                order.hold_id,
                order.state == OrderState::Filled,
            )
        };

        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        let old = self
            .positions
            .get(&(user, instrument))
            .copied()
            .unwrap_or_else(|| Position::empty(user, instrument));
        let old_abs = old.size.abs();
        let signed = Fixed::from_raw(volume.raw() * side.sign());
        let close_qty = if old.size != Fixed::ZERO && (old.size.raw() > 0) != (signed.raw() > 0) {
            old_abs.min(volume)
        } else {
            Fixed::ZERO
        };
        let open_qty = volume - close_qty;
        let new_size = old.size + signed;
        let new_abs = new_size.abs();
        let current_funding = self
            .funding
            .get(&instrument)
            .map_or(Fixed::ZERO, |funding| funding.index);
        // A fill settles the position's accrued funding before changing its
        // size, so a close cannot escape the epoch and the remaining quantity
        // carries a current funding basis.
        let accrued_funding = if old.size != Fixed::ZERO {
            old.size * (current_funding - old.funding_index)
        } else {
            Fixed::ZERO
        };
        let realized = if close_qty > Fixed::ZERO {
            if old.size.raw() > 0 {
                (price - old.entry_price) * close_qty
            } else {
                (old.entry_price - price) * close_qty
            }
        } else {
            Fixed::ZERO
        };
        let entry_price = if new_size == Fixed::ZERO {
            Fixed::ZERO
        } else if close_qty == old_abs && open_qty > Fixed::ZERO {
            price
        } else if close_qty == Fixed::ZERO && open_qty > Fixed::ZERO {
            let old_notional = old.entry_price * old_abs;
            (old_notional + price * open_qty) / new_abs
        } else {
            old.entry_price
        };
        let margin_after_funding = if accrued_funding != Fixed::ZERO {
            self.settle_funding_margin(user, instrument, current_funding, accrued_funding)
        } else {
            old.margin
        };
        let released_margin = if close_qty > Fixed::ZERO && old_abs > Fixed::ZERO {
            margin_after_funding * close_qty / old_abs
        } else {
            Fixed::ZERO
        };
        let margin_target = if open_qty > Fixed::ZERO {
            let denom = Fixed::from_units(i128::from(leverage.max(1)));
            price * open_qty / denom
        } else {
            Fixed::ZERO
        };
        let mut new_margin = margin_after_funding - released_margin;
        if new_size == Fixed::ZERO {
            new_margin = Fixed::ZERO;
        }

        {
            let position = self
                .positions
                .entry((user, instrument))
                .or_insert_with(|| Position::empty(user, instrument));
            position.size = new_size;
            position.entry_price = entry_price;
            position.realized_pnl += realized;
            position.margin = new_margin;
            position.funding_index = current_funding;
            position.updated_seq = seq;
            position.state = if new_size == Fixed::ZERO {
                PositionState::Closed
            } else {
                PositionState::Open
            };
        }

        if released_margin > Fixed::ZERO {
            self.release_position_margin(user, quote_asset, released_margin);
        }
        if realized != Fixed::ZERO {
            self.settle_pnl(user, quote_asset, realized);
        }
        if fee != Fixed::ZERO {
            self.charge_fee_from_hold(user, quote_asset, hold_id, fee);
        }
        if margin_target > Fixed::ZERO {
            let taken = self.take_margin(user, quote_asset, hold_id, margin_target);
            if taken > Fixed::ZERO
                && let Some(position) = self.positions.get_mut(&(user, instrument))
            {
                position.margin += taken;
            }
        }

        let new_margin = self
            .positions
            .get(&(user, instrument))
            .map_or(Fixed::ZERO, |position| position.margin);
        let liq = liquidation_price(entry_price, new_size, new_margin, &spec);
        if let Some(position) = self.positions.get_mut(&(user, instrument)) {
            position.liquidation_price = liq;
        }

        if old.size != Fixed::ZERO
            && old.liquidation_price > Fixed::ZERO
            && let Some(index) = self.risk_index.get_mut(&instrument)
        {
            index.remove(old.liquidation_price, old.size, user);
            if index.is_empty() {
                self.risk_index.remove(&instrument);
            }
        }
        if new_size != Fixed::ZERO && liq > Fixed::ZERO {
            self.risk_index
                .entry(instrument)
                .or_default()
                .insert(liq, new_size, user);
        }

        let old_abs_i = old_abs;
        let new_abs_i = new_abs;
        *self.open_interest.entry(instrument).or_insert(Fixed::ZERO) += new_abs_i - old_abs_i;
        if self
            .open_interest
            .get(&instrument)
            .is_some_and(|value| *value <= Fixed::ZERO)
        {
            self.open_interest.remove(&instrument);
        }
        match (old_abs_i == Fixed::ZERO, new_abs_i == Fixed::ZERO) {
            (true, false) => {
                *self.position_counts.entry(instrument).or_insert(0) += 1;
            }
            (false, true) => {
                if let Some(count) = self.position_counts.get_mut(&instrument) {
                    *count = count.saturating_sub(1);
                }
            }
            _ => {}
        }
        if new_abs_i == Fixed::ZERO {
            if let Some(users) = self.instrument_positions.get_mut(&instrument) {
                users.remove(&user);
            }
        } else {
            self.instrument_positions
                .entry(instrument)
                .or_default()
                .insert(user);
        }

        if order_full && let Some(order) = self.orders.get(&order_id).copied() {
            self.release_hold(&order);
        }
        Ok(())
    }

    /// Consume `amount` from an order hold. The remaining hold claim is
    /// removed, but the user's held bucket is left untouched: funds consumed
    /// here are transferred to a position margin claim and remain held until
    /// that claim is released. Fee callers move the consumed amount out of
    /// `held` themselves.
    fn take_hold(&mut self, hold_id: HoldId, amount: Fixed) -> Fixed {
        let Some(hold) = self.holds.get(&hold_id) else {
            return Fixed::ZERO;
        };
        let take = hold.remaining.min(amount);
        if take <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        if let Some(hold) = self.holds.get_mut(&hold_id) {
            hold.remaining -= take;
        }
        if self
            .holds
            .get(&hold_id)
            .is_some_and(|hold| hold.remaining <= Fixed::ZERO)
        {
            self.holds.remove(&hold_id);
        }
        take
    }

    /// Move fill margin out of the order hold and, if a price improvement
    /// makes the fill notional exceed the hold (a marketable sell above its
    /// limit), top up from available collateral. The top-up moves available
    /// into the user's held bucket so the asset still sums to zero.
    fn take_margin(
        &mut self,
        user: UserId,
        asset: AssetId,
        hold_id: HoldId,
        amount: Fixed,
    ) -> Fixed {
        let from_hold = self.take_hold(hold_id, amount);
        let rest = amount - from_hold;
        if rest <= Fixed::ZERO {
            return from_hold;
        }
        let take = rest.min(self.available(user, asset).max(Fixed::ZERO));
        if take > Fixed::ZERO {
            self.user_available(user, asset).available -= take;
            self.user_held(user, asset).held += take;
        }
        from_hold + take
    }

    fn charge_fee_from_hold(
        &mut self,
        user: UserId,
        asset: AssetId,
        hold_id: HoldId,
        amount: Fixed,
    ) {
        if amount <= Fixed::ZERO {
            return;
        }
        let from_hold = self.take_hold(hold_id, amount);
        if from_hold > Fixed::ZERO {
            self.user_held(user, asset).held -= from_hold;
        }
        let rest = amount - from_hold;
        if rest > Fixed::ZERO {
            self.user_available(user, asset).available -= rest;
        }
        self.accounts
            .entry(AccountKey::fee(asset))
            .or_default()
            .available += amount;
    }

    fn release_position_margin(&mut self, user: UserId, asset: AssetId, amount: Fixed) {
        if amount <= Fixed::ZERO {
            return;
        }
        self.user_available(user, asset).available += amount;
        self.user_held(user, asset).held -= amount;
    }

    pub fn position_risk(
        &self,
        user: UserId,
        instrument: InstrumentId,
        mark: Fixed,
    ) -> Option<PositionRisk> {
        let position = *self.positions.get(&(user, instrument))?;
        if position.size == Fixed::ZERO {
            return None;
        }
        let spec = self.instruments.get(&instrument)?;
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            self.mark_checkpoint
                .get(&instrument)
                .map_or(position.entry_price, |point| point.mark)
        };
        let unrealized_pnl = if position.size.raw() > 0 {
            (mark - position.entry_price) * position.size
        } else {
            (position.entry_price - mark) * position.size.abs()
        };
        let accrued_funding = self
            .funding
            .get(&instrument)
            .map_or(Fixed::ZERO, |funding| {
                position.size * (funding.index - position.funding_index)
            });
        let equity = position.margin + unrealized_pnl - accrued_funding;
        let maintenance_margin =
            mark * position.size.abs() * spec.maintenance_margin_rate(mark * position.size.abs());
        let health = if maintenance_margin > Fixed::ZERO {
            equity / maintenance_margin
        } else {
            Fixed::ZERO
        };
        let adl_rank = if position.margin > Fixed::ZERO {
            unrealized_pnl.abs() / position.margin
        } else {
            Fixed::ZERO
        };
        Some(PositionRisk {
            user,
            instrument,
            size: position.size,
            entry_price: position.entry_price,
            margin: position.margin,
            mark,
            equity,
            unrealized_pnl,
            maintenance_margin,
            health,
            liquidation_price: position.liquidation_price,
            adl_rank,
        })
    }

    /// Positions whose liquidation price the supplied mark has crossed,
    /// nearest to the mark first. Longs are liquidatable at or below their
    /// liquidation price; shorts at or above it. `mark == 0` uses the last
    /// replicated checkpoint.
    pub fn liquidation_candidates(
        &self,
        instrument: InstrumentId,
        mark: Fixed,
        limit: usize,
    ) -> Vec<PositionRisk> {
        let Some(index) = self.risk_index.get(&instrument) else {
            return Vec::new();
        };
        let mark = if mark > Fixed::ZERO {
            mark
        } else {
            match self.mark_checkpoint.get(&instrument) {
                Some(point) => point.mark,
                None => return Vec::new(),
            }
        };
        if mark <= Fixed::ZERO {
            return Vec::new();
        }
        let limit = limit.clamp(1, 4096);
        let mut longs = Vec::new();
        for (&(_price, user), ()) in index.longs.range((mark, UserId::MIN)..) {
            if longs.len() >= limit {
                break;
            }
            if let Some(risk) = self.position_risk(user, instrument, mark) {
                longs.push(risk);
            }
        }
        let mut shorts = Vec::new();
        for (&(_price, user), ()) in index.shorts.range(..=(mark, UserId::MAX)).rev() {
            if shorts.len() >= limit {
                break;
            }
            if let Some(risk) = self.position_risk(user, instrument, mark) {
                shorts.push(risk);
            }
        }

        let mut out = Vec::with_capacity(limit);
        let (mut long, mut short) = (0usize, 0usize);
        while out.len() < limit {
            let take_long = match (longs.get(long), shorts.get(short)) {
                (Some(left), Some(right)) => {
                    let left_gap = (left.liquidation_price - mark).abs();
                    let right_gap = (right.liquidation_price - mark).abs();
                    left_gap < right_gap || (left_gap == right_gap && left.user <= right.user)
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_long {
                out.push(longs[long]);
                long += 1;
            } else {
                out.push(shorts[short]);
                short += 1;
            }
        }
        out
    }

    fn begin_funding_sweep(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
        index: Fixed,
        _timestamp_ms: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let spec = self
            .instruments
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        let interval = spec.funding_interval_ms;
        let cap = spec.funding_rate_cap;
        if index < Fixed::ZERO {
            return Err(PerpErrorCode::InvalidOrder);
        }
        // A new epoch cannot start while an earlier sweep still has positions
        // to settle; otherwise the abandoned epoch would be unpayable.
        if self
            .funding_sweeps
            .iter()
            .any(|((swept, _), sweep)| *swept == instrument && !sweep.done)
        {
            return Err(PerpErrorCode::StaleFunding);
        }
        let funding = self
            .funding
            .entry(instrument)
            .or_insert_with(|| FundingState::new(interval, cap));
        if epoch <= funding.epoch {
            return Err(PerpErrorCode::StaleFunding);
        }
        funding.epoch = epoch;
        funding.index = index;
        self.funding_sweeps.insert(
            (instrument, epoch),
            FundingSweep {
                instrument,
                epoch,
                index,
                cursor: None,
                last_chunk: 0,
                settled: 0,
                done: false,
            },
        );
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled: 0,
            done: false,
        })
    }

    fn settle_funding_chunk(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
        chunk_id: u64,
        index: Fixed,
        max_positions: u32,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let current = self
            .funding
            .get(&instrument)
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        if current.epoch != epoch {
            return Err(PerpErrorCode::StaleFunding);
        }
        let sweep_key = (instrument, epoch);
        let mut sweep = *self
            .funding_sweeps
            .get(&sweep_key)
            .ok_or(PerpErrorCode::StaleFunding)?;
        if sweep.done {
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: true,
            });
        }
        if sweep.index != index {
            return Err(PerpErrorCode::StaleFunding);
        }
        if chunk_id <= sweep.last_chunk {
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: false,
            });
        }
        let max_positions = max_positions.clamp(1, 10_000) as usize;
        let users: Vec<UserId> = self
            .instrument_positions
            .get(&instrument)
            .map(|set| {
                let lower = sweep
                    .cursor
                    .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded);
                set.range((lower, std::ops::Bound::Unbounded))
                    .take(max_positions)
                    .copied()
                    .collect()
            })
            .unwrap_or_default();
        if users.is_empty() {
            sweep.done = true;
            self.funding_sweeps.insert(sweep_key, sweep);
            return Ok(PerpOutcome::Funding {
                instrument,
                epoch,
                settled: sweep.settled,
                done: true,
            });
        }
        let spec = self
            .instruments
            .get(&instrument)
            .cloned()
            .ok_or(PerpErrorCode::UnknownInstrument)?;
        for user in &users {
            let Some(position) = self.positions.get(&(*user, instrument)).copied() else {
                continue;
            };
            let accrued = position.size * (index - position.funding_index);
            if accrued != Fixed::ZERO {
                if position.liquidation_price > Fixed::ZERO
                    && let Some(risk) = self.risk_index.get_mut(&instrument)
                {
                    risk.remove(position.liquidation_price, position.size, *user);
                }
                let margin = self.settle_funding_margin(*user, instrument, index, accrued);
                let liquidation =
                    liquidation_price(position.entry_price, position.size, margin, &spec);
                if let Some(updated) = self.positions.get_mut(&(*user, instrument)) {
                    updated.liquidation_price = liquidation;
                }
                if liquidation > Fixed::ZERO {
                    self.risk_index.entry(instrument).or_default().insert(
                        liquidation,
                        position.size,
                        *user,
                    );
                }
                sweep.settled += 1;
            }
            sweep.cursor = Some(*user);
        }
        sweep.last_chunk = chunk_id;
        // A short page means the ordered user set is exhausted; save the
        // caller one empty round trip.
        sweep.done = users.len() < max_positions;
        self.funding_sweeps.insert(sweep_key, sweep);
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled: sweep.settled,
            done: sweep.done,
        })
    }

    fn end_funding_sweep(
        &mut self,
        instrument: InstrumentId,
        epoch: u64,
    ) -> Result<PerpOutcome, PerpErrorCode> {
        let Some(sweep) = self.funding_sweeps.get_mut(&(instrument, epoch)) else {
            return Err(PerpErrorCode::StaleFunding);
        };
        sweep.done = true;
        Ok(PerpOutcome::Funding {
            instrument,
            epoch,
            settled: sweep.settled,
            done: true,
        })
    }

    fn set_mark_checkpoint(
        &mut self,
        epoch: u64,
        marks: &[(InstrumentId, MarkPoint)],
    ) -> Result<PerpOutcome, PerpErrorCode> {
        if epoch <= self.mark_epoch {
            return Err(PerpErrorCode::StaleMark);
        }
        if marks
            .iter()
            .any(|(instrument, _)| !self.instruments.contains_key(instrument))
        {
            return Err(PerpErrorCode::UnknownInstrument);
        }
        for (instrument, mark) in marks {
            self.mark_checkpoint.insert(*instrument, *mark);
        }
        self.mark_epoch = epoch;
        Ok(PerpOutcome::MarkCheckpoint {
            epoch,
            instruments: marks.len() as u32,
        })
    }

    fn release_hold(&mut self, order: &OrderIntent) {
        let Some(hold) = self.holds.remove(&order.hold_id) else {
            return;
        };
        if hold.remaining > Fixed::ZERO {
            self.user_available(order.user, order.hold_asset).available += hold.remaining;
            self.user_held(order.user, order.hold_asset).held -= hold.remaining;
        }
    }

    /// Settle funding against the position's isolated margin. A positive
    /// `accrued` is paid from margin (and the held bucket); a negative value is
    /// credited to margin. The funding account is the zero-sum counterparty.
    /// Returns the position margin after settlement. An unpayable excess is
    /// dropped from margin and remains a funding-account shortfall for the
    /// liquidation/insurance slice (#46f).
    fn settle_funding_margin(
        &mut self,
        user: UserId,
        instrument: InstrumentId,
        funding_index: Fixed,
        accrued: Fixed,
    ) -> Fixed {
        let Some(spec) = self.instruments.get(&instrument).cloned() else {
            return Fixed::ZERO;
        };
        let quote = spec.quote_asset;
        let Some(position) = self.positions.get(&(user, instrument)).copied() else {
            return Fixed::ZERO;
        };
        let old_margin = position.margin;
        let paid = if accrued > Fixed::ZERO {
            accrued.min(old_margin)
        } else {
            Fixed::ZERO
        };
        let receive = if accrued < Fixed::ZERO {
            -accrued
        } else {
            Fixed::ZERO
        };
        if paid > Fixed::ZERO {
            self.user_held(user, quote).held -= paid;
            self.accounts
                .entry(AccountKey::funding(quote))
                .or_default()
                .available += paid;
        }
        if receive > Fixed::ZERO {
            self.user_held(user, quote).held += receive;
            self.accounts
                .entry(AccountKey::funding(quote))
                .or_default()
                .available -= receive;
        }
        let new_margin = (old_margin - paid + receive).max(Fixed::ZERO);
        if let Some(position) = self.positions.get_mut(&(user, instrument)) {
            position.margin = new_margin;
            position.funding_index = funding_index;
        }
        new_margin
    }

    fn settle_pnl(&mut self, user: UserId, asset: AssetId, pnl: Fixed) {
        if pnl == Fixed::ZERO {
            return;
        }
        self.user_available(user, asset).available += pnl;
        self.accounts
            .entry(AccountKey::clearing(asset))
            .or_default()
            .available -= pnl;
    }

    fn push_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState, seq: u64) {
        self.outbox_leases.remove(&(order_id, kind));
        self.outbox_seq = self.outbox_seq.saturating_add(1);
        self.outbox.insert(
            (order_id, kind),
            OutboxRecord {
                order_id,
                kind,
                state,
                attempts: 0,
                seq: self.outbox_seq.max(seq),
            },
        );
    }

    fn mark_outbox(&mut self, order_id: OrderId, kind: OutboxKind, state: OutboxState) {
        if let Some(record) = self.outbox.get_mut(&(order_id, kind)) {
            record.state = state;
        }
        if state != OutboxState::Pending {
            self.outbox_leases.remove(&(order_id, kind));
        }
    }

    fn user_available(&mut self, user: UserId, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::user(user, asset, Bucket::Available))
            .or_default()
    }

    fn user_held(&mut self, user: UserId, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::user(user, asset, Bucket::Held))
            .or_default()
    }

    fn external(&mut self, asset: AssetId) -> &mut Buckets {
        self.accounts
            .entry(AccountKey::external(asset))
            .or_default()
    }

    pub fn canonical(&self) -> CanonicalState {
        let mut accounts: Vec<_> = self.accounts.iter().map(|(k, v)| (*k, *v)).collect();
        accounts.sort_by_key(|(key, _)| *key);
        let mut holds: Vec<_> = self.holds.iter().map(|(k, v)| (*k, *v)).collect();
        holds.sort_by_key(|(key, _)| *key);
        let mut instruments: Vec<_> = self
            .instruments
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        instruments.sort_by_key(|(key, _)| *key);
        let mut positions: Vec<_> = self.positions.iter().map(|(k, v)| (*k, *v)).collect();
        positions.sort_by_key(|(key, _)| *key);
        let mut orders: Vec<_> = self.orders.iter().map(|(k, v)| (*k, *v)).collect();
        orders.sort_by_key(|(key, _)| *key);
        let mut client_keys: Vec<_> = self.client_keys.iter().map(|(k, v)| (*k, *v)).collect();
        client_keys.sort_by_key(|(key, _)| *key);
        let mut sequence_orders: Vec<_> =
            self.sequence_orders.iter().map(|(k, v)| (*k, *v)).collect();
        sequence_orders.sort_by_key(|(key, _)| *key);
        let mut outbox: Vec<_> = self.outbox.iter().map(|(k, v)| (*k, *v)).collect();
        outbox.sort_by_key(|(key, _)| *key);
        let mut seen_transfers: Vec<_> =
            self.seen_transfers.iter().map(|(k, v)| (*k, *v)).collect();
        seen_transfers.sort_by_key(|(key, _)| *key);
        let mut seen_fills: Vec<_> = self.seen_fills.iter().copied().collect();
        seen_fills.sort();
        let mut engine_cursors: Vec<_> =
            self.engine_cursors.iter().map(|(k, v)| (*k, *v)).collect();
        engine_cursors.sort_by_key(|(key, _)| *key);
        let mut mark_checkpoint: Vec<_> =
            self.mark_checkpoint.iter().map(|(k, v)| (*k, *v)).collect();
        mark_checkpoint.sort_by_key(|(key, _)| *key);
        let mut funding: Vec<_> = self.funding.iter().map(|(k, v)| (*k, *v)).collect();
        funding.sort_by_key(|(key, _)| *key);
        let mut funding_sweeps: Vec<_> =
            self.funding_sweeps.iter().map(|(k, v)| (*k, *v)).collect();
        funding_sweeps.sort_by_key(|(key, _)| *key);
        let mut insurance_pools: Vec<_> =
            self.insurance_pools.iter().map(|(k, v)| (*k, *v)).collect();
        insurance_pools.sort_by_key(|(key, _)| *key);
        let mut outbox_leases: Vec<_> = self.outbox_leases.iter().map(|(k, v)| (*k, *v)).collect();
        outbox_leases.sort_by_key(|(key, _)| *key);
        CanonicalState {
            accounts,
            holds,
            instruments,
            positions,
            orders,
            client_keys,
            sequence_orders,
            outbox,
            seen_transfers,
            seen_fills,
            engine_cursors,
            mark_checkpoint,
            funding,
            funding_sweeps,
            insurance_pools,
            mark_epoch: self.mark_epoch,
            outbox_seq: self.outbox_seq,
            seq: self.seq,
            outbox_leases,
        }
    }

    pub fn from_canonical(state: CanonicalState) -> Self {
        let mut state = Self {
            accounts: state.accounts.into_iter().collect(),
            holds: state.holds.into_iter().collect(),
            instruments: state.instruments.into_iter().collect(),
            positions: state.positions.into_iter().collect(),
            orders: state.orders.into_iter().collect(),
            client_keys: state.client_keys.into_iter().collect(),
            sequence_orders: state.sequence_orders.into_iter().collect(),
            outbox: state.outbox.into_iter().collect(),
            outbox_leases: state.outbox_leases.into_iter().collect(),
            seen_transfers: state.seen_transfers.into_iter().collect(),
            seen_fills: state.seen_fills.into_iter().collect(),
            engine_cursors: state.engine_cursors.into_iter().collect(),
            mark_checkpoint: state.mark_checkpoint.into_iter().collect(),
            funding: state.funding.into_iter().collect(),
            funding_sweeps: state.funding_sweeps.into_iter().collect(),
            insurance_pools: state.insurance_pools.into_iter().collect(),
            open_interest: FxHashMap::default(),
            position_counts: FxHashMap::default(),
            instrument_positions: FxHashMap::default(),
            risk_index: FxHashMap::default(),
            mark_epoch: state.mark_epoch,
            outbox_seq: state.outbox_seq,
            seq: state.seq,
        };
        state.rebuild_derived();
        state
    }

    fn rebuild_derived(&mut self) {
        self.open_interest.clear();
        self.position_counts.clear();
        self.instrument_positions.clear();
        self.risk_index.clear();
        for ((user, instrument), position) in &self.positions {
            if position.size == Fixed::ZERO {
                continue;
            }
            *self.open_interest.entry(*instrument).or_insert(Fixed::ZERO) += position.size.abs();
            *self.position_counts.entry(*instrument).or_insert(0) += 1;
            self.instrument_positions
                .entry(*instrument)
                .or_default()
                .insert(*user);
            if position.liquidation_price > Fixed::ZERO {
                self.risk_index.entry(*instrument).or_default().insert(
                    position.liquidation_price,
                    position.size,
                    *user,
                );
            }
        }
    }

    pub fn state_hash(&self) -> [u8; 32] {
        let bytes = postcard::to_allocvec(&self.canonical()).expect("canonical state encodes");
        *blake3::hash(&bytes).as_bytes()
    }

    pub fn validate(&self) -> Result<(), String> {
        // Every asset's accounts must sum to zero. The external account is the
        // normal negative offset for collateral credited into the perp ledger.
        let mut asset_totals: BTreeMap<AssetId, Fixed> = BTreeMap::new();
        for (key, buckets) in &self.accounts {
            if buckets.held < Fixed::ZERO {
                return Err(format!("negative held balance for {key:?}"));
            }
            *asset_totals.entry(key.asset).or_insert(Fixed::ZERO) +=
                buckets.available + buckets.held;
        }
        for (asset, total) in asset_totals {
            if total != Fixed::ZERO {
                return Err(format!("asset {asset} does not sum to zero: {total}"));
            }
        }
        for key in self.outbox_leases.keys() {
            if self
                .outbox
                .get(key)
                .is_none_or(|record| record.state != OutboxState::Pending)
            {
                return Err(format!("outbox lease {key:?} is not on a pending record"));
            }
        }
        for (hold_id, hold) in &self.holds {
            if hold.remaining <= Fixed::ZERO {
                return Err(format!("hold {hold_id} has non-positive remainder"));
            }
            if let Some(order_id) = hold.order_id
                && !self.orders.contains_key(&order_id)
            {
                return Err(format!("hold {hold_id} points at missing order {order_id}"));
            }
        }
        // Every held balance must be claimed by exactly one live order hold or
        // position margin. This catches a margin release/take that forgot one
        // side of the user available↔held move.
        let mut claims: BTreeMap<(UserId, AssetId), Fixed> = BTreeMap::new();
        for hold in self.holds.values() {
            *claims.entry((hold.user, hold.asset)).or_insert(Fixed::ZERO) += hold.remaining;
        }
        for ((user, instrument), position) in &self.positions {
            if position.margin < Fixed::ZERO {
                return Err(format!("negative position margin for user {user}"));
            }
            if position.margin == Fixed::ZERO {
                continue;
            }
            let Some(spec) = self.instruments.get(instrument) else {
                return Err(format!("position for missing instrument {instrument}"));
            };
            *claims
                .entry((*user, spec.quote_asset))
                .or_insert(Fixed::ZERO) += position.margin;
        }
        for ((user, asset), claimed) in claims {
            let held = self.held(user, asset);
            if held != claimed {
                return Err(format!(
                    "user {user} asset {asset} holds+margin {claimed} does not match held {held}"
                ));
            }
        }
        for ((target, sequence), order_id) in &self.sequence_orders {
            let Some(order) = self.orders.get(order_id) else {
                return Err(format!(
                    "sequence ({target},{sequence}) points at missing order"
                ));
            };
            if order.engine_sequence != Some(*sequence) {
                return Err(format!(
                    "sequence ({target},{sequence}) disagrees with order"
                ));
            }
        }
        for (order_id, order) in &self.orders {
            if order.filled_volume > order.volume {
                return Err(format!("order {order_id} overfilled"));
            }
            if order.open_volume() > Fixed::ZERO
                && order.state.is_terminal()
                && order.hold_amount > Fixed::ZERO
            {
                // The hold may be released on terminal; not an error.
            }
        }
        Ok(())
    }
}

fn liquidation_price(entry: Fixed, size: Fixed, margin: Fixed, spec: &InstrumentSpec) -> Fixed {
    let abs = size.abs();
    if abs <= Fixed::ZERO || entry <= Fixed::ZERO {
        return Fixed::ZERO;
    }
    if margin <= Fixed::ZERO {
        // A fully funding-depleted position is liquidatable at the entry
        // price; keeping it in the index is safer than dropping it.
        return entry;
    }
    let mmr = spec.maintenance_margin_rate(entry * abs);
    if size.raw() > 0 {
        let numerator = entry * abs - margin;
        let denominator = abs * (Fixed::from_units(1) - mmr);
        if numerator <= Fixed::ZERO || denominator <= Fixed::ZERO {
            Fixed::ZERO
        } else {
            numerator / denominator
        }
    } else {
        let numerator = entry * abs + margin;
        let denominator = abs * (Fixed::from_units(1) + mmr);
        if denominator <= Fixed::ZERO {
            Fixed::ZERO
        } else {
            numerator / denominator
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MarginTier;

    fn spec() -> InstrumentSpec {
        InstrumentSpec {
            instrument_id: 1,
            target: 1,
            symbol_id: 1,
            base_asset: 1,
            quote_asset: 2,
            settlement_asset: 2,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            max_leverage: 20,
            margin_tiers: vec![MarginTier {
                max_notional: Fixed::from_units(1_000_000),
                max_leverage: 20,
                maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
            }],
            funding_interval_ms: 8 * 60 * 60 * 1000,
            funding_notional: crate::types::FundingNotional::Mark,
            funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
            interest_rate: Fixed::ZERO,
            liquidation_fee_rate: Fixed::ZERO,
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            max_position: Fixed::from_units(1_000),
            max_order: Fixed::from_units(1_000),
            price_band_bps: 500,
            insurance_pool: 1,
            max_mark_age_ms: 5_000,
            max_mark_deviation_bps: 500,
        }
    }

    fn engine_order(
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
    ) -> matchengine_raft::order_book::Order {
        matchengine_raft::order_book::Order::new(
            match side {
                OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
            },
            price,
            volume,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn place(
        order_id: OrderId,
        user: UserId,
        side: OrderSide,
        price: u64,
        volume: u64,
        leverage: u32,
        reduce_only: bool,
        hold_id: HoldId,
        hold_amount: u64,
    ) -> PerpCommand {
        let price = Fixed::from_units(i128::from(price));
        let volume = Fixed::from_units(i128::from(volume));
        PerpCommand::PlacePerpIntent {
            order_id,
            client_key: order_id,
            user,
            instrument: 1,
            side,
            price,
            volume,
            leverage,
            reduce_only,
            hold_id,
            hold_amount: Fixed::from_units(i128::from(hold_amount)),
            engine_order: engine_order(side, price, volume),
        }
    }

    fn bind(order_id: OrderId, engine_sequence: u64) -> PerpCommand {
        PerpCommand::BindPerpOrder {
            order_id,
            engine_id: 1,
            engine_sequence,
        }
    }

    fn fill(
        log_index: u64,
        order_sequence: u64,
        counterparty_sequence: u64,
        side: OrderSide,
        price: u64,
        volume: u64,
    ) -> PerpEvent {
        PerpEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: PerpEventKind::Fill,
            order_sequence,
            counterparty_sequence: Some(counterparty_sequence),
            side,
            price: Fixed::from_units(i128::from(price)),
            volume: Fixed::from_units(i128::from(volume)),
            notional: Fixed::from_units(i128::from(price) * i128::from(volume)),
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }
    }

    fn two_user_state() -> PerpState {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        for (index, user) in [7u64, 8u64].into_iter().enumerate() {
            assert!(
                state
                    .apply(&PerpCommand::CreditCollateral {
                        transfer_id: index as u128 + 1,
                        user,
                        asset: 2,
                        amount: Fixed::from_units(1_000),
                    })
                    .is_ok()
            );
        }
        state
    }

    fn position(user: UserId, size: i128, entry: i128, margin: i128, liq: i128) -> Position {
        Position {
            user,
            instrument: 1,
            size: Fixed::from_units(size),
            entry_price: Fixed::from_units(entry),
            margin: Fixed::from_units(margin),
            realized_pnl: Fixed::ZERO,
            funding_index: Fixed::ZERO,
            liquidation_price: Fixed::from_units(liq),
            state: PositionState::Open,
            opened_seq: 1,
            updated_seq: 1,
        }
    }

    fn canonical(
        positions: Vec<Position>,
        mut accounts: Vec<(AccountKey, Buckets)>,
    ) -> CanonicalState {
        let mut external_margin = Fixed::ZERO;
        for position in &positions {
            if position.margin <= Fixed::ZERO {
                continue;
            }
            accounts.push((
                AccountKey::user(position.user, 2, Bucket::Held),
                Buckets {
                    available: Fixed::ZERO,
                    held: position.margin,
                },
            ));
            external_margin += position.margin;
        }
        if external_margin > Fixed::ZERO {
            let external = AccountKey::external(2);
            if let Some((_, buckets)) = accounts.iter_mut().find(|(key, _)| *key == external) {
                buckets.available -= external_margin;
            } else {
                accounts.push((
                    external,
                    Buckets {
                        available: -external_margin,
                        held: Fixed::ZERO,
                    },
                ));
            }
        }
        CanonicalState {
            accounts,
            holds: Vec::new(),
            instruments: vec![(1, spec())],
            positions: positions
                .into_iter()
                .map(|position| ((position.user, 1), position))
                .collect(),
            orders: Vec::new(),
            client_keys: Vec::new(),
            sequence_orders: Vec::new(),
            outbox: Vec::new(),
            seen_transfers: Vec::new(),
            seen_fills: Vec::new(),
            engine_cursors: Vec::new(),
            mark_checkpoint: Vec::new(),
            funding: vec![(
                1,
                FundingState::new(spec().funding_interval_ms, spec().funding_rate_cap),
            )],
            funding_sweeps: Vec::new(),
            insurance_pools: vec![(
                1,
                InsuranceFund {
                    pool: 1,
                    balance: Fixed::ZERO,
                },
            )],
            mark_epoch: 0,
            outbox_seq: 0,
            seq: 0,
            outbox_leases: Vec::new(),
        }
    }

    fn credit_accounts(users: &[UserId], amount: i128) -> Vec<(AccountKey, Buckets)> {
        let mut accounts = Vec::new();
        for user in users {
            accounts.push((
                AccountKey::user(*user, 2, Bucket::Available),
                Buckets {
                    available: Fixed::from_units(amount),
                    held: Fixed::ZERO,
                },
            ));
        }
        accounts.push((
            AccountKey::external(2),
            Buckets {
                available: Fixed::from_units(-amount * users.len() as i128),
                held: Fixed::ZERO,
            },
        ));
        accounts
    }

    #[test]
    fn collateral_transfers_are_idempotent_and_conflict_aware() {
        let mut state = PerpState::default();
        let credit = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1_000),
        };
        assert!(state.apply(&credit).is_ok());
        assert!(state.apply(&credit).is_ok());
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));

        let conflict = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1),
        };
        assert!(matches!(
            state.apply(&conflict).outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::TransferConflict
            }
        ));

        let debit = PerpCommand::DebitCollateral {
            transfer_id: 2,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
        };
        assert!(state.apply(&debit).is_ok());
        assert!(state.apply(&debit).is_ok());
        assert_eq!(state.available(7, 2), Fixed::from_units(900));
        state.validate().unwrap();
    }

    #[test]
    fn batch_applies_each_command_with_its_own_response() {
        let mut state = PerpState::default();
        let response = state.apply(&PerpCommand::Batch {
            commands: vec![
                PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(100),
                },
                PerpCommand::CreditCollateral {
                    transfer_id: 2,
                    user: 8,
                    asset: 2,
                    amount: Fixed::from_units(200),
                },
            ],
        });
        assert_eq!(response.batch.len(), 2);
        assert!(response.batch.iter().all(PerpResponse::is_ok));
        assert_eq!(state.available(7, 2), Fixed::from_units(100));
        assert_eq!(state.available(8, 2), Fixed::from_units(200));
        state.validate().unwrap();
    }

    #[test]
    fn intent_hold_is_reserved_and_released_on_reject() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::PlacePerpIntent {
                    order_id: 10,
                    client_key: 11,
                    user: 7,
                    instrument: 1,
                    side: OrderSide::Buy,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    leverage: 10,
                    reduce_only: false,
                    hold_id: 12,
                    hold_amount: Fixed::from_units(10),
                    engine_order: matchengine_raft::order_book::Order::new(
                        matchengine_raft::order_book::OrderSide::Buy,
                        Fixed::from_units(100),
                        Fixed::from_units(1),
                        0,
                    ),
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(990));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        assert!(
            state
                .apply(&PerpCommand::RejectPerpOrder { order_id: 10 })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn rejected_cancel_keeps_the_resting_order_open() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(100, 1)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::CancelPerpIntent { order_id: 100 })
                .is_ok()
        );
        let rejected = PerpEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: PerpEventKind::Rejected,
            order_sequence: 1,
            counterparty_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        };
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![rejected],
                })
                .is_ok()
        );
        let view = state.order_view(100).unwrap();
        assert_eq!(view.order.state, OrderState::Open);
        assert!(!view.order.cancel_pending);
        assert_eq!(view.cancel, Some(OutboxState::Dead));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));
        state.validate().unwrap();
    }

    #[test]
    fn outbox_claims_lease_renew_expire_and_filter_by_target() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(200, 7, OrderSide::Buy, 100, 1, 10, false, 201, 10))
                .is_ok()
        );
        let first = state.claim_outbox(11, 1_000, 100, 10, &[]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].order_id, 200);
        assert_eq!(first[0].attempts, 0);
        let lease = state.outbox_lease(200, OutboxKind::Submit).unwrap();
        assert_eq!(lease.owner, 11);
        assert_eq!(lease.expires_at_ms, 1_100);
        assert_eq!(state.stats().outbox_leases, 1);

        // Another worker cannot take an unexpired lease.
        assert!(state.claim_outbox(22, 1_050, 100, 10, &[]).is_empty());
        // The owner renews and sees the claim already recorded.
        let renewed = state.claim_outbox(11, 1_050, 100, 10, &[]);
        assert_eq!(renewed.len(), 1);
        assert_eq!(renewed[0].attempts, 1);
        // At expiry another worker takes it and sees two prior claims.
        let expired = state.claim_outbox(22, 1_150, 100, 10, &[]);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].attempts, 2);
        assert_eq!(
            state.outbox_lease(200, OutboxKind::Submit).unwrap().owner,
            22
        );

        // A target filter that does not match the instrument yields nothing.
        assert!(state.claimable_outbox(33, 2_000, 10, &[2]).is_empty());
        assert_eq!(state.claimable_outbox(33, 2_000, 10, &[1]).len(), 1);

        // Binding finishes the record and releases the lease.
        assert!(state.apply(&bind(200, 1)).is_ok());
        assert!(state.outbox_lease(200, OutboxKind::Submit).is_none());
        assert!(state.claim_outbox(33, 2_000, 100, 10, &[]).is_empty());
        assert_eq!(state.stats().outbox_leases, 0);
        state.validate().unwrap();
    }

    #[test]
    fn outbox_lease_survives_a_canonical_round_trip() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::CreditCollateral {
                    transfer_id: 1,
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(1_000),
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
                .is_ok()
        );
        assert_eq!(state.claim_outbox(11, 1_000, 100, 10, &[]).len(), 1);
        let hash = state.state_hash();
        let reloaded = PerpState::from_canonical(state.canonical());
        assert_eq!(reloaded.state_hash(), hash);
        assert_eq!(
            reloaded
                .outbox_lease(100, OutboxKind::Submit)
                .unwrap()
                .owner,
            11
        );
        reloaded.validate().unwrap();
    }

    #[test]
    fn margin_lifecycle_moves_hold_to_position_and_releases_on_close() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        let response = state.apply(&PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
        });
        assert!(response.is_ok(), "{response:?}");

        for user in [7u64, 8u64] {
            let view = state.position_view(user, 1).unwrap();
            assert_eq!(view.position.margin, Fixed::from_units(10));
            assert_eq!(state.held(user, 2), Fixed::from_units(10));
            assert_eq!(state.available(user, 2), Fixed::from_units(990));
        }
        assert_eq!(state.stats().positions, 2);
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(2)
        );
        let candidates = state.liquidation_candidates(1, Fixed::from_units(80), 10);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].user, 7);
        assert!(candidates[0].health < Fixed::from_units(1));

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );

        assert_eq!(
            state.position_view(7, 1).unwrap().position.size,
            Fixed::ZERO
        );
        assert_eq!(
            state.position_view(8, 1).unwrap().position.size,
            Fixed::ZERO
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.margin,
            Fixed::ZERO
        );
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        assert_eq!(state.held(8, 2), Fixed::ZERO);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_010));
        assert_eq!(state.available(8, 2), Fixed::from_units(990));
        assert_eq!(state.stats().positions, 0);
        assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
        assert!(
            state
                .liquidation_candidates(1, Fixed::from_units(100), 10)
                .is_empty()
        );
        state.validate().unwrap();
    }

    #[test]
    fn partial_close_releases_proportional_margin_and_realizes_pnl() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 2, 10, false, 22, 20))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)],
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(7, 1).unwrap().position.margin,
            Fixed::from_units(20)
        );

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );
        let partial = state.position_view(7, 1).unwrap().position;
        assert_eq!(partial.size, Fixed::from_units(1));
        assert_eq!(partial.margin, Fixed::from_units(10));
        assert_eq!(partial.entry_price, Fixed::from_units(100));
        assert_eq!(partial.realized_pnl, Fixed::from_units(10));
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::from_units(10));

        assert!(
            state
                .apply(&place(50, 7, OrderSide::Sell, 90, 1, 10, true, 52, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(60, 8, OrderSide::Buy, 90, 1, 10, true, 62, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(50, 5)).is_ok());
        assert!(state.apply(&bind(60, 6)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(3, 5, 6, OrderSide::Sell, 90, 1)],
                })
                .is_ok()
        );
        let closed = state.position_view(7, 1).unwrap().position;
        assert_eq!(closed.size, Fixed::ZERO);
        assert_eq!(closed.margin, Fixed::ZERO);
        assert_eq!(closed.realized_pnl, Fixed::ZERO);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
        assert_eq!(state.held(7, 2), Fixed::ZERO);
        state.validate().unwrap();
    }

    #[test]
    fn flip_replaces_entry_margin_and_funding_basis() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );

        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 110, 2, 10, false, 32, 22))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 110, 2, 10, false, 42, 22))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 110, 2)],
                })
                .is_ok()
        );

        let flipped = state.position_view(7, 1).unwrap().position;
        assert_eq!(flipped.size, Fixed::from_units(-1));
        assert_eq!(flipped.entry_price, Fixed::from_units(110));
        assert_eq!(flipped.margin, Fixed::from_units(11));
        assert_eq!(flipped.realized_pnl, Fixed::from_units(10));
        assert_eq!(flipped.funding_index, Fixed::from_units(2));
        // The flip also settles the long's accrued 2.0 funding before it
        // reopens the short at the current index.
        assert_eq!(state.available(7, 2), Fixed::from_units(997));
        assert_eq!(state.held(7, 2), Fixed::from_units(11));
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(2)
        );
        assert_eq!(state.stats().positions, 2);
        state.validate().unwrap();
    }

    #[test]
    fn price_improvement_tops_up_margin_from_available() {
        let mut state = two_user_state();
        // A resting buy at 110 is the maker; a marketable sell at 100 is the
        // taker. It fills at 110, so the taker needs 11 margin although its
        // hold was posted for 10.
        assert!(
            state
                .apply(&place(10, 8, OrderSide::Buy, 110, 1, 10, false, 12, 11))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 7, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 2, 1, OrderSide::Sell, 110, 1)],
                })
                .is_ok()
        );
        let short = state.position_view(7, 1).unwrap().position;
        assert_eq!(short.size, Fixed::from_units(-1));
        assert_eq!(short.entry_price, Fixed::from_units(110));
        assert_eq!(short.margin, Fixed::from_units(11));
        assert_eq!(state.available(7, 2), Fixed::from_units(989));
        assert_eq!(state.held(7, 2), Fixed::from_units(11));
        let long = state.position_view(8, 1).unwrap().position;
        assert_eq!(long.entry_price, Fixed::from_units(110));
        assert_eq!(long.margin, Fixed::from_units(11));
        assert_eq!(state.available(8, 2), Fixed::from_units(989));
        state.validate().unwrap();
    }

    #[test]
    fn liquidation_index_returns_crossed_positions_nearest_first() {
        let state = PerpState::from_canonical(canonical(
            vec![
                position(1, 1, 100, 10, 95),
                position(2, 1, 100, 10, 90),
                position(3, -1, 100, 10, 105),
                position(4, -1, 100, 10, 110),
                position(5, 1, 100, 10, 92),
            ],
            Vec::new(),
        ));
        let users = |mark: u64, limit: usize| -> Vec<UserId> {
            state
                .liquidation_candidates(1, Fixed::from_units(i128::from(mark)), limit)
                .into_iter()
                .map(|risk| risk.user)
                .collect()
        };
        assert_eq!(users(89, 10), vec![2, 5, 1]);
        assert_eq!(users(89, 2), vec![2, 5]);
        assert_eq!(users(91, 10), vec![5, 1]);
        assert_eq!(users(94, 10), vec![1]);
        assert_eq!(users(96, 10), Vec::<UserId>::new());
        assert_eq!(users(106, 10), vec![3]);
        assert_eq!(users(111, 10), vec![4, 3]);
        assert_eq!(users(100, 10), Vec::<UserId>::new());
        assert_eq!(
            state.instrument_risk(1).unwrap().open_interest,
            Fixed::from_units(5)
        );
        state.validate().unwrap();
    }

    #[test]
    fn funding_sweep_accrues_the_index_in_bounded_idempotent_chunks() {
        let mut state = PerpState::from_canonical(canonical(
            vec![
                position(1, 2, 100, 10, 90),
                position(2, -1, 100, 10, 110),
                position(3, 3, 100, 10, 90),
            ],
            credit_accounts(&[1, 2, 3], 1_000),
        ));
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 2);
        assert!(!sweep.done);
        assert_eq!(state.available(1, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(2, 2), Fixed::from_units(1_000));
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(6)
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            state.held(1, 2)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            Fixed::from_units(12)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            state.held(2, 2)
        );
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(2)
        );
        // A new epoch is rejected until the current sweep completes.
        assert!(matches!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(3),
                    timestamp_ms: 2,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));

        // A duplicate chunk id is a no-op.
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(6)
        );

        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 2,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .is_ok()
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 3);
        assert!(sweep.done);
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            Fixed::from_units(4)
        );
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            state.held(3, 2)
        );
        for user in [1u64, 2, 3] {
            assert_eq!(
                state.position_view(user, 1).unwrap().position.funding_index,
                Fixed::from_units(2)
            );
        }
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(8)
        );

        // A later epoch accrues only the delta.
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(3),
                    timestamp_ms: 2,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 2,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(3),
                    max_positions: 10,
                })
                .is_ok()
        );
        assert_eq!(
            state.position_view(1, 1).unwrap().position.margin,
            Fixed::from_units(4)
        );
        assert_eq!(
            state.position_view(2, 1).unwrap().position.margin,
            Fixed::from_units(13)
        );
        assert_eq!(
            state.position_view(3, 1).unwrap().position.margin,
            Fixed::from_units(1)
        );
        assert_eq!(state.available(1, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(2, 2), Fixed::from_units(1_000));
        assert_eq!(state.available(3, 2), Fixed::from_units(1_000));
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::from_units(12)
        );
        assert_eq!(state.funding_view(1).unwrap().epoch, 2);
        assert_eq!(state.funding_view(1).unwrap().index, Fixed::from_units(3));

        // Stale epoch and stale funding index are rejected.
        assert!(matches!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 3,
                    funding_index: Fixed::from_units(2),
                    max_positions: 2,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));
        assert!(matches!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                    funding_index: Fixed::from_units(4),
                    timestamp_ms: 3,
                })
                .outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::StaleFunding
            }
        ));
        assert!(
            state
                .apply(&PerpCommand::EndFundingSweep {
                    instrument: 1,
                    funding_epoch: 2,
                })
                .is_ok()
        );
        state.validate().unwrap();
    }

    #[test]
    fn canonical_round_trip_restores_funding_marks_and_risk_index() {
        let mut state = PerpState::from_canonical(canonical(
            vec![position(1, 1, 100, 10, 90), position(2, -1, 100, 10, 110)],
            Vec::new(),
        ));
        assert!(
            state
                .apply(&PerpCommand::SetMarkCheckpoint {
                    epoch: 1,
                    marks: vec![(
                        1,
                        MarkPoint {
                            index: Fixed::from_units(99),
                            mark: Fixed::from_units(98),
                            timestamp_ms: 7,
                        }
                    )],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(1),
                    timestamp_ms: 8,
                })
                .is_ok()
        );
        let hash = state.state_hash();
        let reloaded = PerpState::from_canonical(state.canonical());
        assert_eq!(reloaded.state_hash(), hash);
        assert_eq!(reloaded.mark_view(1).unwrap().mark, Fixed::from_units(98));
        assert_eq!(
            reloaded.funding_view(1).unwrap().index,
            Fixed::from_units(1)
        );
        assert_eq!(
            reloaded.funding_sweep_view(1, 1).unwrap().index,
            Fixed::from_units(1)
        );
        assert_eq!(reloaded.insurance_view(1).unwrap().balance, Fixed::ZERO);
        let risk = reloaded.instrument_risk(1).unwrap();
        assert_eq!(risk.open_interest, Fixed::from_units(2));
        assert_eq!(risk.positions, 2);
        assert_eq!(risk.mark.unwrap().index, Fixed::from_units(99));
        assert_eq!(
            reloaded
                .liquidation_candidates(1, Fixed::from_units(89), 10)
                .len(),
            1
        );
        assert_eq!(
            reloaded
                .liquidation_candidates(1, Fixed::from_units(111), 10)
                .len(),
            1
        );
        reloaded.validate().unwrap();
    }

    #[test]
    fn closing_between_sweeps_settles_accrued_funding_on_the_closed_quantity() {
        let mut state = two_user_state();
        assert!(
            state
                .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(10, 1)).is_ok());
        assert!(state.apply(&bind(20, 2)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)],
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&PerpCommand::BeginFundingSweep {
                    instrument: 1,
                    funding_epoch: 1,
                    funding_index: Fixed::from_units(2),
                    timestamp_ms: 1,
                })
                .is_ok()
        );
        // Close both sides before any chunk settles: the long pays 2 and the
        // short receives 2 from the funding account.
        assert!(
            state
                .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 32, 10))
                .is_ok()
        );
        assert!(
            state
                .apply(&place(40, 8, OrderSide::Buy, 100, 1, 10, true, 42, 10))
                .is_ok()
        );
        assert!(state.apply(&bind(30, 3)).is_ok());
        assert!(state.apply(&bind(40, 4)).is_ok());
        assert!(
            state
                .apply(&PerpCommand::ApplyPerpEvents {
                    target: 1,
                    engine_id: 1,
                    events: vec![fill(2, 3, 4, OrderSide::Sell, 100, 1)],
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(998));
        assert_eq!(state.available(8, 2), Fixed::from_units(1_002));
        // Long pays 2 and short receives 2, so the funding account nets to 0.
        assert_eq!(
            state
                .accounts
                .get(&AccountKey::funding(2))
                .map_or(Fixed::ZERO, |buckets| buckets.available),
            Fixed::ZERO
        );
        let sweep = state.funding_sweep_view(1, 1).unwrap();
        assert_eq!(sweep.settled, 0);
        assert!(!sweep.done);
        assert!(
            state
                .apply(&PerpCommand::SettleFundingChunk {
                    instrument: 1,
                    funding_epoch: 1,
                    chunk_id: 1,
                    funding_index: Fixed::from_units(2),
                    max_positions: 10,
                })
                .is_ok()
        );
        assert_eq!(state.available(7, 2), Fixed::from_units(998));
        assert_eq!(state.available(8, 2), Fixed::from_units(1_002));
        state.validate().unwrap();
    }

    #[test]
    fn insurance_pool_is_registered_once_per_spec_pool() {
        let mut state = PerpState::default();
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: spec() })
                .is_ok()
        );
        let mut second = spec();
        second.instrument_id = 2;
        assert!(
            state
                .apply(&PerpCommand::ConfigureInstrument { spec: second })
                .is_ok()
        );
        assert_eq!(state.stats().insurance_pools, 1);
        assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
        assert!(state.insurance_view(9).is_none());
    }

    #[test]
    fn deterministic_replay_reproduces_the_state_hash() {
        let run = || {
            let mut state = two_user_state();
            assert!(
                state
                    .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
                    .is_ok()
            );
            assert!(
                state
                    .apply(&place(20, 8, OrderSide::Sell, 100, 2, 10, false, 22, 20))
                    .is_ok()
            );
            assert!(state.apply(&bind(10, 1)).is_ok());
            assert!(state.apply(&bind(20, 2)).is_ok());
            assert!(
                state
                    .apply(&PerpCommand::ApplyPerpEvents {
                        target: 1,
                        engine_id: 1,
                        events: vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)],
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::SetMarkCheckpoint {
                        epoch: 1,
                        marks: vec![(
                            1,
                            MarkPoint {
                                index: Fixed::from_units(100),
                                mark: Fixed::from_units(99),
                                timestamp_ms: 5,
                            }
                        )],
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::BeginFundingSweep {
                        instrument: 1,
                        funding_epoch: 1,
                        funding_index: Fixed::from_units(1),
                        timestamp_ms: 6,
                    })
                    .is_ok()
            );
            assert!(
                state
                    .apply(&PerpCommand::SettleFundingChunk {
                        instrument: 1,
                        funding_epoch: 1,
                        chunk_id: 1,
                        funding_index: Fixed::from_units(1),
                        max_positions: 1,
                    })
                    .is_ok()
            );
            state.state_hash()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn open_risk_checks_fail_before_a_position_can_exceed_its_cap() {
        let state = PerpState::from_canonical(canonical(
            vec![position(7, 8, 100, 80, 90)],
            credit_accounts(&[7], 1_000),
        ));
        let mut small = spec();
        small.max_position = Fixed::from_units(10);
        let mut state = {
            // Rebuild with the tighter cap so the intent check sees it.
            let mut canonical = state.canonical();
            canonical.instruments = vec![(1, small)];
            PerpState::from_canonical(canonical)
        };
        let opened = state.apply(&place(10, 7, OrderSide::Buy, 100, 3, 10, false, 12, 30));
        assert!(matches!(
            opened.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::PositionLimit
            }
        ));
        let reduce = state.apply(&place(11, 7, OrderSide::Sell, 100, 1, 10, true, 13, 10));
        assert!(reduce.is_ok(), "{reduce:?}");
        let oversized_reduce =
            state.apply(&place(12, 7, OrderSide::Sell, 100, 9, 10, true, 14, 10));
        assert!(matches!(
            oversized_reduce.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ));
        // A flip may exceed the remaining room on the old side as long as the
        // new position stays within the cap.
        let flip = state.apply(&place(15, 7, OrderSide::Sell, 100, 10, 10, false, 16, 100));
        assert!(flip.is_ok(), "{flip:?}");
    }
}
