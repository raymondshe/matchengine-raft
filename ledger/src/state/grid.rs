//! Grid command handlers for the spot ledger state machine.
//!
//! All strategy money, holds, intents and outbox records live in the parent
//! user's ledger cell under [`AccountOwner::Strategy`]. Grid math is delegated
//! to the pure `grid-core` crate; this module only applies effects atomically
//! to the authoritative accounts/holds/orders/outbox.

use matchengine_grid_core as core;
use matchengine_grid_core::Fixed as CoreFixed;
use matchengine_grid_core::machine as core_machine;
use matchengine_grid_core::types as core_types;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineOrderSide;

use crate::grid::GridParams;
use crate::grid::GridRisk;
use crate::grid::GridStrategyRecord;
use crate::grid::GridTransferRecord;
use crate::grid::GridTrigger;
use crate::grid::OBS_RANGE_EXIT;
use crate::grid::OBS_START_TRIGGER;
use crate::grid::OBS_STOP_LOSS;
use crate::grid::OBS_TAKE_PROFIT;
use crate::grid::STATUS_ACTIVE;
use crate::grid::STATUS_ARMED;
use crate::grid::TRAFFIC_GRID_LADDER;
use crate::grid::TRAFFIC_RISK;
use crate::grid::TRANSFER_ADD;
use crate::grid::TRANSFER_TAKE;
use crate::grid::core_params;
use crate::grid::core_product;
use crate::grid::core_rules;
use crate::grid::fence_from;
use crate::grid::fx;
use crate::grid::order_side;
use crate::grid::raw;
use crate::grid::reason_code;
use crate::grid::reason_from;
use crate::grid::status_code;
use crate::grid::status_from;
use crate::types::AssetId;
use crate::types::ClientKey;
use crate::types::HoldId;
use crate::types::LedgerErrorCode;
use crate::types::LedgerOutcome;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderSide;
use crate::types::OrderState;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::TargetId;
use crate::types::UserId;

use super::AccountKey;
use super::AccountOwner;
use super::Bucket;
use super::Hold;
use super::LedgerState;

/// High namespace bit for deterministic grid child order ids.
const GRID_ORDER_NAMESPACE: u128 = 1u128 << 120;
const GRID_HOLD_NAMESPACE: u128 = 1u128 << 119;
/// Bounded audit log of strategy transfers.
const MAX_GRID_TRANSFERS: usize = 10_000;

fn grid_order_id(strategy_id: u64, level: u32, slice: u32) -> OrderId {
    GRID_ORDER_NAMESPACE | ((strategy_id as u128) << 80) | ((level as u128) << 40) | (slice as u128)
}

fn grid_hold_id(strategy_id: u64, level: u32, slice: u32) -> HoldId {
    grid_order_id(strategy_id, level, slice) ^ GRID_HOLD_NAMESPACE
}

fn transfer_hash(strategy_id: u64, client_transfer_id: &str) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&strategy_id.to_le_bytes());
    hasher.update(client_transfer_id.as_bytes());
    let bytes = hasher.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"))
}

fn core_error(error: core_types::GridError) -> LedgerErrorCode {
    match error {
        core_types::GridError::InvalidParams | core_types::GridError::InvalidPrecision => {
            LedgerErrorCode::GridInvalid
        }
        core_types::GridError::InsufficientFreeBalance => LedgerErrorCode::InsufficientFunds,
        core_types::GridError::InvalidTransferState | core_types::GridError::InvalidState => {
            LedgerErrorCode::GridState
        }
        core_types::GridError::StaleObservation | core_types::GridError::StaleRevision => {
            LedgerErrorCode::GridState
        }
        core_types::GridError::Overflow => LedgerErrorCode::InvalidAmount,
        _ => LedgerErrorCode::GridInvalid,
    }
}

impl LedgerState {
    /// Available balance of a strategy sub-account for one asset.
    pub(crate) fn strategy_available(
        &self,
        user: UserId,
        strategy_id: u64,
        asset: AssetId,
    ) -> Fixed {
        self.strategy_balance(user, strategy_id, asset, Bucket::Available)
    }

    pub(crate) fn strategy_balance(
        &self,
        user: UserId,
        strategy_id: u64,
        asset: AssetId,
        bucket: Bucket,
    ) -> Fixed {
        let key = AccountKey {
            owner: AccountOwner::Strategy { user, strategy_id },
            asset,
            bucket,
        };
        self.accounts.get(&key).copied().unwrap_or(Fixed::ZERO)
    }

    /// Resolves the authoritative account owner for an order's holds.
    pub(crate) fn order_owner(&self, order: impl std::borrow::Borrow<OrderIntent>) -> AccountOwner {
        let order = order.borrow();
        match self.strategy_holds.get(&order.hold_id) {
            Some(strategy_id) => AccountOwner::Strategy {
                user: order.user,
                strategy_id: *strategy_id,
            },
            None => AccountOwner::User(order.user),
        }
    }

    /// Resolves the authoritative account owner for a hold id.
    pub(crate) fn hold_owner(&self, hold_id: HoldId, user: UserId) -> AccountOwner {
        match self.strategy_holds.get(&hold_id) {
            Some(strategy_id) => AccountOwner::Strategy {
                user,
                strategy_id: *strategy_id,
            },
            None => AccountOwner::User(user),
        }
    }

    fn post_strategy(
        &mut self,
        user: UserId,
        strategy_id: u64,
        asset: AssetId,
        bucket: Bucket,
        delta: Fixed,
    ) -> Result<(), LedgerErrorCode> {
        self.post(
            AccountOwner::Strategy { user, strategy_id },
            asset,
            bucket,
            delta,
        )
    }

    /// Builds the pure `grid-core` state for an existing ledger record.
    /// Ladder levels and their sides are reconstructed deterministically from
    /// committed params and reference; authoritative orders/holds remain in the ledger maps.
    pub(crate) fn grid_core_state(
        &self,
        record: &GridStrategyRecord,
    ) -> Result<core_types::GridState, LedgerErrorCode> {
        let params = core_params(
            &record.params,
            &record.risk,
            record.reference,
            record.trigger,
        )
        .ok_or(LedgerErrorCode::GridInvalid)?;
        let rules = core_rules(&record.params);
        let status = status_from(record.status).ok_or(LedgerErrorCode::GridInvalid)?;
        let fence_target = fence_from(record.fence_target).ok_or(LedgerErrorCode::GridInvalid)?;
        let mut levels = Vec::new();
        if let Some(reference) = record.reference {
            let prices = core::levels::build_levels(&params, &rules).map_err(core_error)?;
            for price in prices {
                let side = core::levels::initial_side(price, fx(reference))
                    .ok_or(LedgerErrorCode::GridInvalid)?;
                levels.push(core_types::Level {
                    price,
                    side,
                    state: core_types::LevelState::Working,
                    filled_qty: CoreFixed::ZERO,
                    working_children: 0,
                });
            }
        }
        Ok(core_types::GridState {
            strategy_id: core_types::StrategyId(record.strategy_id),
            semantics_version: record.semantics_version,
            params,
            status,
            fence_target,
            halt_reason: record.halt_reason.and_then(reason_from),
            stop_reason: record.stop_reason.and_then(reason_from),
            revision: record.revision,
            levels,
            filled_qty: CoreFixed::ZERO,
            cancelled_qty: CoreFixed::ZERO,
            last_fill_seq: record.last_fill_seq,
            seen_fills: Vec::new(),
            pending_actions: Vec::new(),
            decision_watermark: record.decision_watermark,
            next_slice: record.next_slice,
            reference: record.reference.map(fx),
        })
    }

    /// Read-only projection of one user's grids plus the replicated policy.
    pub(crate) fn grid_views(&self, user: UserId) -> crate::grid::GridListView {
        let mut grids = Vec::new();
        let mut ids = self.grid_by_user.get(&user).cloned().unwrap_or_default();
        ids.sort_unstable();
        for id in ids {
            let Some(record) = self.grid_strategies.get(&id) else {
                continue;
            };
            let mut assets = vec![
                record.params.base_asset,
                record.params.quote_asset,
                record.params.margin_asset,
            ];
            assets.sort_unstable();
            assets.dedup();
            let funds = assets
                .into_iter()
                .map(|asset| {
                    let available = self.strategy_available(user, id, asset);
                    let held = self.strategy_balance(user, id, asset, Bucket::Held);
                    crate::grid::GridAssetFunds {
                        asset,
                        available: available.raw(),
                        held: held.raw(),
                        reserved: held.raw(),
                        takeable: available.raw(),
                    }
                })
                .collect();
            grids.push(crate::grid::GridView {
                strategy_id: record.strategy_id,
                owner_user_id: record.owner_user_id,
                target: record.target,
                client_strategy_id: record.client_strategy_id.clone(),
                semantics_version: record.semantics_version,
                status: record.status,
                fence_target: record.fence_target,
                stop_reason: record.stop_reason,
                revision: record.revision,
                params: record.params.clone(),
                risk: record.risk,
                trigger: record.trigger,
                reference: record.reference,
                decision_watermark: record.decision_watermark,
                last_fill_seq: record.last_fill_seq,
                working_children: record.working_children,
                next_slice: record.next_slice,
                created_ts_ms: record.created_ts_ms,
                updated_seq: record.updated_seq,
                terminal_seq: record.terminal_seq,
                funds,
            });
        }
        crate::grid::GridListView {
            policy: self.grid_policy.clone(),
            grids,
        }
    }

    fn grid_strategy_snapshot(&self, record: &GridStrategyRecord) -> core_types::StrategySnapshot {
        let assets = [
            record.params.base_asset,
            record.params.quote_asset,
            record.params.margin_asset,
        ];
        let mut seen = Vec::new();
        let mut balances = Vec::new();
        for asset in assets {
            if seen.contains(&asset) {
                continue;
            }
            seen.push(asset);
            let core_asset = core_types::AssetId(asset as u64);
            let held = self.strategy_balance(
                record.owner_user_id,
                record.strategy_id,
                asset,
                Bucket::Held,
            );
            let free = self.strategy_available(record.owner_user_id, record.strategy_id, asset);
            balances.push(core_types::AssetBalance {
                asset: core_asset,
                free: fx(free.raw()),
                held: fx(held.raw()),
                remaining_envelope: CoreFixed::ZERO,
                fee_reserve: CoreFixed::ZERO,
                position_margin: CoreFixed::ZERO,
                health_buffer: CoreFixed::ZERO,
            });
        }
        core_types::StrategySnapshot { assets: balances }
    }

    /// Applies `grid-core` transfer effects as atomic parent↔strategy postings.
    fn apply_grid_transfers(
        &mut self,
        effects: &[core_types::Effect],
        user: UserId,
        strategy_id: u64,
    ) -> Result<(), LedgerErrorCode> {
        for effect in effects {
            match effect {
                core_types::Effect::TransferFromOwner { asset, amount, .. } => {
                    let asset: AssetId = asset.0 as u32;
                    let amount = Fixed::from_raw(raw(*amount));
                    if self.available(user, asset) < amount {
                        return Err(LedgerErrorCode::InsufficientFunds);
                    }
                    self.post(AccountOwner::User(user), asset, Bucket::Available, -amount)?;
                    self.post_strategy(user, strategy_id, asset, Bucket::Available, amount)?;
                }
                core_types::Effect::TransferToOwner { asset, amount, .. } => {
                    let asset: AssetId = asset.0 as u32;
                    let amount = Fixed::from_raw(raw(*amount));
                    if self.strategy_available(user, strategy_id, asset) < amount {
                        return Err(LedgerErrorCode::InsufficientFunds);
                    }
                    self.post_strategy(user, strategy_id, asset, Bucket::Available, -amount)?;
                    self.post(AccountOwner::User(user), asset, Bucket::Available, amount)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Creates one deterministic post-only strategy child intent, hold and outbox record.
    #[allow(clippy::too_many_arguments)]
    fn place_strategy_child(
        &mut self,
        record: &GridStrategyRecord,
        level: u32,
        slice: u32,
        side: core_types::Side,
        qty: CoreFixed,
        price: CoreFixed,
        seq: u64,
    ) -> Result<(), LedgerErrorCode> {
        let user = record.owner_user_id;
        let strategy_id = record.strategy_id;
        let order_id = grid_order_id(strategy_id, level, slice);
        let hold_id = grid_hold_id(strategy_id, level, slice);
        if self.orders.contains_key(&order_id) || self.holds.contains_key(&hold_id) {
            return Ok(()); // deterministic idempotency
        }
        let side = order_side(side);
        let price = Fixed::from_raw(raw(price));
        let volume = Fixed::from_raw(raw(qty));
        let (base_asset, quote_asset) = (record.params.base_asset, record.params.quote_asset);
        let hold_asset = match side {
            OrderSide::Buy => quote_asset,
            OrderSide::Sell => base_asset,
        };
        let hold_amount = match side {
            OrderSide::Buy => {
                Fixed::notional(price, volume).ok_or(LedgerErrorCode::InvalidAmount)?
            }
            OrderSide::Sell => volume,
        };
        if self.strategy_available(user, strategy_id, hold_asset) < hold_amount {
            return Err(LedgerErrorCode::InsufficientFunds);
        }
        self.post_strategy(
            user,
            strategy_id,
            hold_asset,
            Bucket::Available,
            -hold_amount,
        )?;
        self.post_strategy(user, strategy_id, hold_asset, Bucket::Held, hold_amount)?;
        self.journal_hold(hold_id);
        self.holds.insert(
            hold_id,
            Hold {
                id: hold_id,
                user,
                asset: hold_asset,
                remaining: hold_amount,
                order_id: Some(order_id),
            },
        );
        self.strategy_holds.insert(hold_id, strategy_id);
        let engine_side = match side {
            OrderSide::Buy => EngineOrderSide::Buy,
            OrderSide::Sell => EngineOrderSide::Sell,
        };
        let mut engine_order = Order::new(engine_side, price, volume, seq);
        engine_order.symbol_id = self.grid_symbol_ids.get(&strategy_id).copied().unwrap_or(1);
        engine_order.post_only = true;
        engine_order.owner_id = Some(user);
        engine_order.id = order_id as u64;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id as ClientKey,
            user,
            target: record.target,
            side,
            base_asset,
            quote_asset,
            price,
            volume,
            filled_volume: Fixed::ZERO,
            placement_price: price,
            placement_volume: volume,
            placement_hold_amount: hold_amount,
            hold_id,
            hold_asset,
            hold_amount,
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            engine_id: None,
            engine_sequence: None,
            pending_amend: None,
            engine_order,
            created_seq: seq,
            updated_seq: seq,
        };
        self.journal_order(order_id);
        self.orders.insert(order_id, intent);
        self.client_orders
            .insert((user, record.target, order_id as ClientKey), order_id);
        let outbox_key = (order_id, OutboxKind::Submit);
        self.journal_outbox(outbox_key);
        self.outbox.insert(
            outbox_key,
            OutboxRecord {
                order_id,
                kind: OutboxKind::Submit,
                state: OutboxState::Pending,
                attempts: 0,
                seq,
            },
        );
        self.outbox_traffic_class
            .insert(outbox_key, TRAFFIC_GRID_LADDER);
        Ok(())
    }

    fn place_grid_children(
        &mut self,
        effects: &[core_types::Effect],
        record: &GridStrategyRecord,
        seq: u64,
    ) -> Result<u32, LedgerErrorCode> {
        let mut created = 0;
        for effect in effects {
            if let core_types::Effect::OpenChild {
                level,
                side,
                qty,
                price,
                ..
            } = effect
            {
                self.place_strategy_child(
                    record,
                    *level,
                    record.next_slice,
                    *side,
                    *qty,
                    *price,
                    seq,
                )?;
                created += 1;
            }
        }
        Ok(created)
    }

    fn apply_grid_status_effects(
        &mut self,
        effects: &[core_types::Effect],
        record: &mut GridStrategyRecord,
        seq: u64,
    ) {
        for effect in effects {
            match effect {
                core_types::Effect::SetStatus {
                    status,
                    reason,
                    revision,
                } => {
                    record.status = status_code(*status);
                    record.stop_reason = Some(reason_code(*reason));
                    record.revision = *revision;
                    record.updated_seq = seq;
                    if status.is_terminal() {
                        record.terminal_seq = Some(seq);
                    }
                }
                core_types::Effect::CancelChildren { revision } => {
                    record.revision = *revision;
                    record.fence_target = crate::grid::FENCE_PAUSE;
                    let children: Vec<OrderId> = self
                        .orders
                        .iter()
                        .filter(|(_, order)| {
                            self.strategy_holds.get(&order.hold_id) == Some(&record.strategy_id)
                                && !order.state.is_terminal()
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    for order_id in children {
                        let already_pending = self
                            .outbox
                            .get(&(order_id, OutboxKind::Cancel))
                            .is_some_and(|record| record.state == OutboxState::Pending);
                        if !already_pending {
                            self.journal_order(order_id);
                            if let Some(order) = self.orders.get_mut(&order_id) {
                                order.cancel_pending = true;
                            }
                            let key = (order_id, OutboxKind::Cancel);
                            self.journal_outbox(key);
                            self.outbox.insert(
                                key,
                                OutboxRecord {
                                    order_id,
                                    kind: OutboxKind::Cancel,
                                    state: OutboxState::Pending,
                                    attempts: 0,
                                    seq,
                                },
                            );
                            self.outbox_traffic_class.insert(key, TRAFFIC_RISK);
                        }
                    }
                }
                core_types::Effect::ScheduleClose { .. } => {
                    record.fence_target = crate::grid::FENCE_CLOSE;
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_create_grid(
        &mut self,
        client_strategy_id: &str,
        user: UserId,
        target: TargetId,
        symbol_id: u32,
        params: &GridParams,
        risk: &GridRisk,
        reference_price: Option<Fixed>,
        trigger: Option<GridTrigger>,
        created_ts_ms: u64,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if !self.grid_policy.enabled {
            return Err(LedgerErrorCode::GridDisabled);
        }
        if !matches!(
            core_product(params.product),
            Some(core_types::Product::Spot | core_types::Product::ForEx)
        ) {
            return Err(LedgerErrorCode::GridInvalid);
        }
        if let Some(strategy_id) = self.grid_by_client.get(client_strategy_id).copied() {
            let revision = self
                .grid_strategies
                .get(&strategy_id)
                .map(|r| r.revision)
                .unwrap_or(1);
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision,
            });
        }
        let user_grids = self
            .grid_by_user
            .get(&user)
            .map_or(0, |ids| ids.len() as u32);
        if user_grids >= self.grid_policy.max_grids_per_user
            || self.grid_strategies.len() as u32 >= self.grid_policy.max_active_grids
        {
            return Err(LedgerErrorCode::GridLimit);
        }
        if self.target_closed(target) {
            return Err(LedgerErrorCode::TargetClosed);
        }
        let core = core_params(params, risk, reference_price.map(|p| p.raw()), trigger)
            .ok_or(LedgerErrorCode::GridInvalid)?;
        core::levels::validate_params(&core, &core_rules(params)).map_err(core_error)?;

        let strategy_id = self.next_strategy_id.max(1);
        self.next_strategy_id = self.next_strategy_id.saturating_add(1);

        let mut record = GridStrategyRecord {
            strategy_id,
            owner_user_id: user,
            target,
            client_strategy_id: client_strategy_id.to_string(),
            semantics_version: core::types::GRID_SEMANTICS_VERSION,
            status: STATUS_ARMED,
            fence_target: crate::grid::FENCE_NONE,
            halt_reason: None,
            stop_reason: None,
            revision: 1,
            params: params.clone(),
            risk: *risk,
            trigger,
            reference: reference_price.map(|p| p.raw()),
            decision_watermark: created_ts_ms,
            last_fill_seq: created_ts_ms,
            working_children: 0,
            next_slice: 1,
            created_ts_ms,
            updated_seq: seq,
            terminal_seq: None,
        };

        self.grid_symbol_ids.insert(strategy_id, symbol_id);
        if let Some(reference) = reference_price {
            let plan = core_machine::plan(&core_types::PlanInput {
                strategy_id: core_types::StrategyId(strategy_id),
                revision: 1,
                params: core,
                rules: core_rules(params),
                reference: core_types::PriceObservation {
                    price: fx(reference.raw()),
                    epoch: created_ts_ms,
                    source: core_types::ObservationSource::LastTrade,
                },
            })
            .map_err(core_error)?;
            self.apply_grid_transfers(&plan.effects, user, strategy_id)?;
            let created = self.place_grid_children(&plan.effects, &record, seq)?;
            if created > self.grid_policy.max_children_per_grid {
                return Err(LedgerErrorCode::GridLimit);
            }
            record.working_children = created;
            record.status = STATUS_ACTIVE;
            record.stop_reason = Some(reason_code(core_types::StopReason::Triggered));
        }

        self.grid_strategies.insert(strategy_id, record);
        self.grid_by_client
            .insert(client_strategy_id.to_string(), strategy_id);
        self.grid_by_user.entry(user).or_default().push(strategy_id);
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: 1,
        })
    }

    fn owned_grid(
        &self,
        user: UserId,
        strategy_id: u64,
    ) -> Result<GridStrategyRecord, LedgerErrorCode> {
        let record = self
            .grid_strategies
            .get(&strategy_id)
            .cloned()
            .ok_or(LedgerErrorCode::GridInvalid)?;
        if record.owner_user_id != user {
            return Err(LedgerErrorCode::GridInvalid);
        }
        Ok(record)
    }

    pub(crate) fn apply_fence_grid(
        &mut self,
        user: UserId,
        strategy_id: u64,
        fence_target: u8,
        reason: u8,
        _client_command_id: &str,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let mut record = self.owned_grid(user, strategy_id)?;
        let state = self.grid_core_state(&record)?;
        let target = fence_from(fence_target).ok_or(LedgerErrorCode::GridInvalid)?;
        let reason = reason_from(reason).ok_or(LedgerErrorCode::GridInvalid)?;
        let effects = core_machine::fence(&state, target, reason).map_err(core_error)?;
        self.apply_grid_status_effects(&effects, &mut record, seq);
        self.grid_strategies.insert(strategy_id, record.clone());
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: record.revision,
        })
    }

    pub(crate) fn apply_resume_grid(
        &mut self,
        user: UserId,
        strategy_id: u64,
        _client_command_id: &str,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let mut record = self.owned_grid(user, strategy_id)?;
        let state = self.grid_core_state(&record)?;
        let effects = core_machine::resume(&state).map_err(core_error)?;
        self.apply_grid_status_effects(&effects, &mut record, seq);
        let created = self.place_grid_children(&effects, &record, seq)?;
        record.working_children = created;
        record.fence_target = crate::grid::FENCE_NONE;
        self.grid_strategies.insert(strategy_id, record.clone());
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: record.revision,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_grid_observation(
        &mut self,
        user: UserId,
        strategy_id: u64,
        decision_id: u64,
        epoch: u64,
        revision: u64,
        kind: u8,
        price: Fixed,
        source: u8,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let mut record = self.owned_grid(user, strategy_id)?;
        let state = self.grid_core_state(&record)?;
        let kind = match kind {
            OBS_START_TRIGGER => core_types::ObservationKind::StartTrigger,
            OBS_TAKE_PROFIT => core_types::ObservationKind::TakeProfit,
            OBS_STOP_LOSS => core_types::ObservationKind::StopLoss,
            OBS_RANGE_EXIT => core_types::ObservationKind::RangeExit,
            _ => return Err(LedgerErrorCode::GridInvalid),
        };
        let observation_source = match source {
            0 => core_types::ObservationSource::LastTrade,
            1 => core_types::ObservationSource::Mark,
            _ => return Err(LedgerErrorCode::GridInvalid),
        };
        let decision = core_types::ObservationDecision {
            decision_id: core_types::DecisionId(decision_id),
            epoch,
            revision,
            kind,
            price: fx(price.raw()),
            source: observation_source,
        };
        let effects = core_machine::on_observation(&state, decision, &core_rules(&record.params))
            .map_err(core_error)?;
        if kind == core_types::ObservationKind::StartTrigger {
            record.reference = Some(price.raw());
            record.trigger = None;
            record.decision_watermark = epoch;
            self.apply_grid_transfers(&effects, record.owner_user_id, strategy_id)?;
            let created = self.place_grid_children(&effects, &record, seq)?;
            record.working_children = created;
        }
        self.apply_grid_status_effects(&effects, &mut record, seq);
        self.grid_strategies.insert(strategy_id, record.clone());
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: record.revision,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_transfer_strategy_fund(
        &mut self,
        user: UserId,
        strategy_id: u64,
        direction: u8,
        asset: AssetId,
        amount: Fixed,
        client_transfer_id: &str,
        expected_revision: Option<u64>,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let record = self.owned_grid(user, strategy_id)?;
        let hash = transfer_hash(strategy_id, client_transfer_id);
        if self
            .grid_transfers
            .iter()
            .any(|t| t.strategy_id == strategy_id && t.client_transfer_id_hash == hash)
        {
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision: record.revision,
            });
        }
        let state = self.grid_core_state(&record)?;
        let direction = match direction {
            TRANSFER_ADD => core_types::TransferDirection::Add,
            TRANSFER_TAKE => core_types::TransferDirection::Take,
            _ => return Err(LedgerErrorCode::GridInvalid),
        };
        let snapshot = self.grid_strategy_snapshot(&record);
        let transfer = core_types::FundsTransfer {
            key: core::keys::transfer_key(core_types::StrategyId(strategy_id), seq),
            direction,
            asset: core_types::AssetId(asset as u64),
            amount: fx(amount.raw()),
            expected_revision,
        };
        let effects =
            core_machine::on_transfer(&state, transfer, &core_rules(&record.params), &snapshot)
                .map_err(core_error)?;
        self.apply_grid_transfers(&effects, record.owner_user_id, strategy_id)?;
        if self.grid_transfers.len() >= MAX_GRID_TRANSFERS {
            self.grid_transfers.remove(0);
        }
        self.grid_transfers.push(GridTransferRecord {
            strategy_id,
            owner_user_id: record.owner_user_id,
            direction: if direction == core_types::TransferDirection::Add {
                TRANSFER_ADD
            } else {
                TRANSFER_TAKE
            },
            asset,
            amount: amount.raw(),
            client_transfer_id_hash: hash,
            seq,
        });
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: record.revision,
        })
    }

    pub(crate) fn apply_set_grid_policy(
        &mut self,
        enabled: bool,
        max_grids_per_user: u32,
        max_children_per_grid: u32,
        max_active_grids: u32,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if max_grids_per_user == 0 || max_children_per_grid == 0 || max_active_grids == 0 {
            return Err(LedgerErrorCode::GridInvalid);
        }
        self.grid_policy.enabled = enabled;
        self.grid_policy.max_grids_per_user = max_grids_per_user;
        self.grid_policy.max_children_per_grid = max_children_per_grid;
        self.grid_policy.max_active_grids = max_active_grids;
        Ok(LedgerOutcome::Empty)
    }

    pub(crate) fn apply_pause_all_grids(
        &mut self,
        target: TargetId,
        fence: bool,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let ids: Vec<u64> = self
            .grid_strategies
            .values()
            .filter(|r| r.target == target && !status_from(r.status).unwrap().is_fenced())
            .map(|r| r.strategy_id)
            .collect();
        for strategy_id in ids {
            let mut record = self.grid_strategies.get(&strategy_id).cloned().unwrap();
            let state = self.grid_core_state(&record)?;
            let target_fence = if fence {
                core_types::FenceTarget::Pause
            } else {
                core_types::FenceTarget::Stop
            };
            let effects =
                core_machine::fence(&state, target_fence, core_types::StopReason::Operator)
                    .map_err(core_error)?;
            self.apply_grid_status_effects(&effects, &mut record, seq);
            self.grid_strategies.insert(strategy_id, record);
        }
        Ok(LedgerOutcome::Empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::GridPolicy;
    use crate::grid::STATUS_STOPPING;
    use crate::state::LedgerState;
    use crate::types::LedgerCommand;
    use matchengine_grid_core::SCALE;

    /// Existing-target fixture: GBP/USD spot, 0.00001 tick, 0.01 lot step, 2 bps fee buffer.
    fn gbpusd_params() -> GridParams {
        GridParams {
            product: 0,
            mode: 0,
            lower_price: SCALE * 129_800 / 100_000,
            upper_price: SCALE * 130_200 / 100_000,
            grid_count: 8,
            spacing: 0,
            quantity_per_grid: SCALE * 769 / 100,
            leverage: 1,
            initial_position: 0,
            base_asset: crate::types::asset_id("GBP"),
            quote_asset: crate::types::asset_id("USD"),
            margin_asset: crate::types::asset_id("USD"),
            price_tick: SCALE / 100_000,
            qty_step: SCALE / 100,
            transfer_step: SCALE / 100,
            min_qty: SCALE / 100,
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 2,
            initial_margin_rate_bps: 0,
            min_health_buffer: 0,
        }
    }

    fn gbpusd_reference() -> Fixed {
        Fixed::from_raw(SCALE * 130_000 / 100_000)
    }

    fn enabled_state() -> LedgerState {
        let mut state = LedgerState {
            grid_policy: GridPolicy {
                enabled: true,
                ..GridPolicy::default()
            },
            ..LedgerState::default()
        };
        state.apply(&LedgerCommand::Deposit {
            user: 7,
            asset: crate::types::asset_id("GBP"),
            amount: Fixed::from_units(100_000),
            external_ref: 1u128,
        });
        state.apply(&LedgerCommand::Deposit {
            user: 7,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(200_000),
            external_ref: 2u128,
        });
        state
    }

    fn create_command(reference: Option<Fixed>) -> LedgerCommand {
        LedgerCommand::CreateGrid {
            client_strategy_id: "gbpusd-grid-1".to_string(),
            user: 7,
            target: 42,
            symbol_id: 1,
            params: gbpusd_params(),
            risk: GridRisk::default(),
            reference_price: reference,
            trigger: None,
            created_ts_ms: 100,
        }
    }

    #[test]
    fn deterministic_child_ids_are_in_grid_namespace() {
        let a = grid_order_id(1, 2, 3);
        let h = grid_hold_id(1, 2, 3);
        assert_ne!(a, h);
        assert_eq!(a & GRID_ORDER_NAMESPACE, GRID_ORDER_NAMESPACE);
        assert_ne!(a, grid_order_id(1, 2, 4));
        assert_eq!(transfer_hash(1, "x"), transfer_hash(1, "x"));
        assert_ne!(transfer_hash(1, "x"), transfer_hash(1, "y"));
    }

    #[test]
    fn gbpusd_create_grid_funds_and_places_children_atomically() {
        let mut state = enabled_state();
        let response = state.apply(&create_command(Some(gbpusd_reference())));
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        assert_eq!(state.grid_strategies[&1].working_children, 8);
        assert_eq!(state.orders.len(), 8);
        assert_eq!(state.holds.len(), 8);
        assert_eq!(state.grid_strategies[&1].status, STATUS_ACTIVE);
        assert!(state.strategy_available(7, 1, crate::types::asset_id("GBP")) > Fixed::ZERO);
        assert!(state.strategy_available(7, 1, crate::types::asset_id("USD")) > Fixed::ZERO);
        assert_eq!(state.validate(), Ok(()));
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
    }

    #[test]
    fn gbpusd_armed_create_moves_no_funds_then_activates_on_observation() {
        let mut state = enabled_state();
        let response = state.apply(&match create_command(None) {
            LedgerCommand::CreateGrid {
                client_strategy_id,
                user,
                target,
                params,
                risk,
                reference_price,
                created_ts_ms,
                ..
            } => LedgerCommand::CreateGrid {
                client_strategy_id,
                user,
                target,
                symbol_id: 1,
                params,
                risk,
                reference_price,
                trigger: Some(GridTrigger {
                    price: SCALE * 129_500 / 100_000,
                    direction: crate::grid::TRIGGER_ABOVE,
                }),
                created_ts_ms,
            },
            _ => unreachable!(),
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_ARMED);
        assert_eq!(state.orders.len(), 0);
        assert_eq!(
            state.strategy_available(7, 1, crate::types::asset_id("GBP")),
            Fixed::ZERO
        );

        let activated = state.apply(&LedgerCommand::ApplyGridObservation {
            user: 7,
            strategy_id: 1,
            decision_id: 9,
            epoch: 200,
            revision: 1,
            kind: OBS_START_TRIGGER,
            price: gbpusd_reference(),
            source: 0,
        });
        assert_eq!(
            activated.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_ACTIVE);
        assert_eq!(state.orders.len(), 8);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn gbpusd_live_add_and_take_respect_reserve_and_idempotency() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let add = LedgerCommand::TransferStrategyFund {
            user: 7,
            strategy_id: 1,
            direction: TRANSFER_ADD,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(10),
            client_transfer_id: "eurusd-add-1".to_string(),
            expected_revision: Some(1),
        };
        assert_eq!(
            state.apply(&add).outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        assert_eq!(state.grid_transfers.len(), 1);
        state.apply(&add);
        assert_eq!(state.grid_transfers.len(), 1);
        let usd = crate::types::asset_id("USD");
        let before = state.available(7, usd);
        let take = LedgerCommand::TransferStrategyFund {
            user: 7,
            strategy_id: 1,
            direction: TRANSFER_TAKE,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(10),
            client_transfer_id: "eurusd-take-1".to_string(),
            expected_revision: Some(1),
        };
        state.apply(&take);
        assert_eq!(state.available(7, usd), before + Fixed::from_units(10));
        assert_eq!(state.grid_transfers.len(), 2);
        let too_much = LedgerCommand::TransferStrategyFund {
            user: 7,
            strategy_id: 1,
            direction: TRANSFER_TAKE,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(1_000_000),
            client_transfer_id: "eurusd-take-2".to_string(),
            expected_revision: Some(1),
        };
        let reject = state.apply(&too_much);
        assert!(matches!(
            reject.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::InsufficientFunds
            }
        ));
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn gbpusd_tp_fence_resume_and_pause_all_grids() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let fenced = state.apply(&LedgerCommand::ApplyGridObservation {
            user: 7,
            strategy_id: 1,
            decision_id: 10,
            epoch: 300,
            revision: 1,
            kind: OBS_TAKE_PROFIT,
            price: Fixed::from_raw(SCALE * 130_200 / 100_000),
            source: 0,
        });
        assert_eq!(
            fenced.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_STOPPING);
        assert_eq!(
            state.grid_strategies[&1].fence_target,
            crate::grid::FENCE_CLOSE
        );
        assert!(state.outbox.iter().any(|(k, _)| k.1 == OutboxKind::Cancel));

        let ids: Vec<_> = state.orders.keys().copied().collect();
        for id in ids {
            state.apply(&LedgerCommand::CancelIntent { order_id: id });
            state.apply(&LedgerCommand::CancelOrder { order_id: id });
        }
        let record = state.grid_strategies.get_mut(&1).unwrap();
        record.status = crate::grid::STATUS_PAUSED;
        record.fence_target = crate::grid::FENCE_NONE;
        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "eurusd-resume-1".to_string(),
        });
        assert_eq!(
            resumed.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 3
            }
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_ACTIVE);
        assert_eq!(state.grid_strategies[&1].working_children, 8);

        let paused_all = state.apply(&LedgerCommand::PauseAllGrids {
            target: 42,
            fence: true,
        });
        assert_eq!(paused_all.outcome, LedgerOutcome::Empty);
        assert_eq!(state.grid_strategies[&1].status, STATUS_STOPPING);
        assert_eq!(
            state.grid_strategies[&1].fence_target,
            crate::grid::FENCE_PAUSE
        );
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_commands_require_the_strategy_owner() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let reject = state.apply(&LedgerCommand::FenceGrid {
            user: 8,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_PAUSE,
            reason: reason_code(core_types::StopReason::UserPause),
            client_command_id: "other-user".to_string(),
        });
        assert!(matches!(
            reject.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridInvalid
            }
        ));
        assert_eq!(state.grid_strategies[&1].revision, 1);
    }

    #[test]
    fn policy_gates_spot_create_and_rejects_unknown_strategy() {
        let mut state = enabled_state();
        assert_eq!(
            state
                .apply(&LedgerCommand::SetGridPolicy {
                    enabled: false,
                    max_grids_per_user: 1,
                    max_children_per_grid: 8,
                    max_active_grids: 10,
                })
                .outcome,
            LedgerOutcome::Empty
        );
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridDisabled
            }
        );
        state.apply(&LedgerCommand::SetGridPolicy {
            enabled: true,
            max_grids_per_user: 1,
            max_children_per_grid: 8,
            max_active_grids: 10,
        });
        state.apply(&create_command(Some(gbpusd_reference())));
        let duplicate = match create_command(Some(gbpusd_reference())) {
            LedgerCommand::CreateGrid {
                params,
                risk,
                reference_price,
                trigger,
                created_ts_ms,
                user,
                target,
                ..
            } => LedgerCommand::CreateGrid {
                client_strategy_id: "gbpusd-grid-2".to_string(),
                user,
                target,
                symbol_id: 1,
                params,
                risk,
                reference_price,
                trigger,
                created_ts_ms,
            },
            _ => unreachable!(),
        };
        assert_eq!(
            state.apply(&duplicate).outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridLimit
            }
        );
        assert_eq!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 999,
                    fence_target: crate::grid::FENCE_STOP,
                    reason: reason_code(core_types::StopReason::UserStop),
                    client_command_id: "x".to_string(),
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridInvalid
            }
        );
        assert_eq!(state.validate(), Ok(()));
    }
}
