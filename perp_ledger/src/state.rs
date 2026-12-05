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
use crate::types::HoldId;
use crate::types::InstrumentId;
use crate::types::InstrumentSpec;
use crate::types::MarkPoint;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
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
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buckets {
    pub available: Fixed,
    pub held: Fixed,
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
    pub mark_epoch: u64,
    pub outbox_seq: u64,
    pub seq: u64,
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
    seen_transfers: FxHashMap<TransferId, TransferRecord>,
    seen_fills: FxHashSet<FillKey>,
    engine_cursors: FxHashMap<(TargetId, u64), EventId>,
    mark_checkpoint: FxHashMap<InstrumentId, MarkPoint>,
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
            positions: self.positions.len() as u64,
            orders: self.orders.len() as u64,
            pending_outbox: self
                .outbox
                .values()
                .filter(|record| record.state == OutboxState::Pending)
                .count() as u64,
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

    /// The first slice has no replicated dispatcher leases; the page is the
    /// ordinary pending page. A later dispatcher slice adds `ClaimOutbox`.
    pub fn claimable_outbox(&self, limit: usize, _targets: &[TargetId]) -> Vec<OutboxRecord> {
        self.pending_outbox(limit)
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
            PerpCommand::Batch { .. } => unreachable!("batch is handled by apply"),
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
        let notional = price * volume;
        let Some(required) = spec.initial_margin(notional, leverage) else {
            return Err(PerpErrorCode::InvalidOrder);
        };
        if hold_amount < required {
            return Err(PerpErrorCode::InsufficientCollateral);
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
                PerpEventKind::Cancelled | PerpEventKind::Rejected | PerpEventKind::Expired => {
                    let order_id = self.sequence_orders[&(target, event.order_sequence)];
                    let state = match event.kind {
                        PerpEventKind::Cancelled => OrderState::Cancelled,
                        PerpEventKind::Rejected => OrderState::Rejected,
                        _ => OrderState::Expired,
                    };
                    self.terminate_order(order_id, state, seq)?;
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
        let (user, instrument, side, quote_asset) = {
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
            (order.user, order.instrument, order.side, spec.quote_asset)
        };

        let mut realized = Fixed::ZERO;
        {
            let position = self
                .positions
                .entry((user, instrument))
                .or_insert_with(|| Position::empty(user, instrument));
            let signed = Fixed::from_raw(volume.raw() * side.sign());
            if position.size == Fixed::ZERO || (position.size.raw() > 0) == (signed.raw() > 0) {
                let old_abs = position.size.abs();
                let new_abs = old_abs + volume;
                if new_abs > Fixed::ZERO {
                    position.entry_price =
                        (position.entry_price * old_abs + price * volume) / new_abs;
                }
                position.size += signed;
            } else {
                let close = position.size.abs().min(volume);
                let pnl = if position.size.raw() > 0 {
                    (price - position.entry_price) * close
                } else {
                    (position.entry_price - price) * close
                };
                realized = pnl;
                position.realized_pnl += pnl;
                let was_long = position.size.raw() > 0;
                position.size += signed;
                if position.size == Fixed::ZERO {
                    position.entry_price = Fixed::ZERO;
                } else if was_long != (position.size.raw() > 0) {
                    position.entry_price = price;
                }
            }
            position.updated_seq = seq;
            position.state = if position.size == Fixed::ZERO {
                PositionState::Closed
            } else {
                PositionState::Open
            };
        }
        if realized != Fixed::ZERO {
            self.settle_pnl(user, quote_asset, realized);
        }
        if fee != Fixed::ZERO {
            self.charge(user, quote_asset, fee);
        }
        Ok(())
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

    fn charge(&mut self, user: UserId, asset: AssetId, amount: Fixed) {
        if amount <= Fixed::ZERO {
            return;
        }
        self.user_available(user, asset).available -= amount;
        self.accounts
            .entry(AccountKey::fee(asset))
            .or_default()
            .available += amount;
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
            mark_epoch: self.mark_epoch,
            outbox_seq: self.outbox_seq,
            seq: self.seq,
        }
    }

    pub fn from_canonical(state: CanonicalState) -> Self {
        Self {
            accounts: state.accounts.into_iter().collect(),
            holds: state.holds.into_iter().collect(),
            instruments: state.instruments.into_iter().collect(),
            positions: state.positions.into_iter().collect(),
            orders: state.orders.into_iter().collect(),
            client_keys: state.client_keys.into_iter().collect(),
            sequence_orders: state.sequence_orders.into_iter().collect(),
            outbox: state.outbox.into_iter().collect(),
            seen_transfers: state.seen_transfers.into_iter().collect(),
            seen_fills: state.seen_fills.into_iter().collect(),
            engine_cursors: state.engine_cursors.into_iter().collect(),
            mark_checkpoint: state.mark_checkpoint.into_iter().collect(),
            mark_epoch: state.mark_epoch,
            outbox_seq: state.outbox_seq,
            seq: state.seq,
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
}
