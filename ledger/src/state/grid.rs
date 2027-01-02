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
use matchengine_raft::order_book::OrderType;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Bound;

use super::add_fixed;
use super::neg;
use super::sub_fixed;
use crate::grid::GridDecisionCandidate;
use crate::grid::GridParams;
use crate::grid::GridPendingAction;
use crate::grid::GridPolicy;
use crate::grid::GridRisk;
use crate::grid::GridStrategyRecord;
use crate::grid::GridTransferRecord;
use crate::grid::GridTrigger;
use crate::grid::OBS_RANGE_EXIT;
use crate::grid::OBS_START_TRIGGER;
use crate::grid::OBS_STOP_LOSS;
use crate::grid::OBS_TAKE_PROFIT;
use crate::grid::PENDING_CHILD_MISSING;
use crate::grid::PENDING_CLOSE;
use crate::grid::PENDING_REPLENISHMENT;
use crate::grid::STATUS_ACTIVE;
use crate::grid::STATUS_ARMED;
use crate::grid::STATUS_COMPLETED;
use crate::grid::STATUS_PAUSED;
use crate::grid::STATUS_STOPPED;
use crate::grid::STATUS_STOPPING;
use crate::grid::TRAFFIC_GRID_LADDER;
use crate::grid::TRAFFIC_RISK;
use crate::grid::TRANSFER_ADD;
use crate::grid::TRANSFER_TAKE;
use crate::grid::config_fingerprint;
use crate::grid::core_params;
use crate::grid::core_product;
use crate::grid::core_rules;
use crate::grid::decode_grid_order_id;
use crate::grid::fence_from;
use crate::grid::fx;
use crate::grid::grid_close_hold_id;
use crate::grid::grid_close_order_id;
use crate::grid::grid_hold_id;
use crate::grid::grid_order_id;
use crate::grid::is_grid_close_order;
use crate::grid::order_side;
use crate::grid::raw;
use crate::grid::reason_code;
use crate::grid::reason_from;
use crate::grid::status_code;
use crate::grid::status_from;
use crate::types::AssetId;
use crate::types::ClientKey;
use crate::types::FillKey;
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

/// Bounded audit log of strategy transfers.
const MAX_GRID_TRANSFERS: usize = 10_000;
/// Bounded terminal-grid metadata retained per parent user. Grids with
/// residual strategy balances are kept so funds cannot become inaccessible.
const MAX_TERMINAL_GRIDS_PER_USER: usize = 256;

struct ReplenishmentFailure {
    level: u32,
    side: u8,
    qty: i128,
    price: i128,
}

/// Stable pending-action side encoding: `1 = buy`, `0 = sell`.
fn pending_side_code(side: OrderSide) -> u8 {
    match side {
        OrderSide::Buy => 1,
        OrderSide::Sell => 0,
    }
}

/// The replenished child is on the opposite side of the filled order.
fn replenished_side_code(filled: OrderSide) -> u8 {
    match filled {
        OrderSide::Buy => 0,
        OrderSide::Sell => 1,
    }
}

impl ReplenishmentFailure {
    fn from_order(order: &OrderIntent, level: u32, qty: i128, price: i128) -> Self {
        Self {
            level,
            side: replenished_side_code(order.side),
            qty,
            price,
        }
    }
}

fn transfer_hash(strategy_id: u64, client_transfer_id: &str) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&strategy_id.to_le_bytes());
    hasher.update(client_transfer_id.as_bytes());
    let bytes = hasher.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("8 bytes"))
}

fn floor_to_step(value: Fixed, step: Fixed) -> Fixed {
    if value <= Fixed::ZERO || step.raw() <= 0 {
        return Fixed::ZERO;
    }
    Fixed::from_raw((value.raw() / step.raw()) * step.raw())
}

fn is_live_grid_status(code: u8) -> bool {
    matches!(
        code,
        STATUS_ARMED | STATUS_ACTIVE | STATUS_PAUSED | STATUS_STOPPING
    )
}

fn is_halt_reason(code: u8) -> bool {
    code == reason_code(core_types::StopReason::RiskReplenishBlocked)
        || code == reason_code(core_types::StopReason::OrderLimitBacklog)
        || code == reason_code(core_types::StopReason::ChildMissing)
        || code == reason_code(core_types::StopReason::MarketHours)
}

fn grid_price_bucket(price: i128, tick: i128, bucket_ticks: u32) -> i128 {
    let width = tick.saturating_mul(i128::from(bucket_ticks.max(1)));
    if width <= 0 {
        0
    } else {
        price.div_euclid(width)
    }
}

fn grid_trigger_bucket(record: &GridStrategyRecord, bucket_ticks: u32) -> Option<i128> {
    record
        .trigger
        .map(|trigger| grid_price_bucket(trigger.price, record.params.price_tick, bucket_ticks))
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
            // Build the per-level child counts with one pass over the order
            // map. The previous implementation scanned every order once per
            // level, making a fill O(levels * retained_orders).
            let working_by_level = self.grid_level_working_child_counts(record.strategy_id);
            for (index, price) in prices.into_iter().enumerate() {
                let side = core::levels::initial_side(price, fx(reference))
                    .ok_or(LedgerErrorCode::GridInvalid)?;
                let dormant = record.dormant_levels.contains(&(index as u32));
                let working_children = if dormant {
                    0
                } else {
                    working_by_level.get(&(index as u32)).copied().unwrap_or(0)
                };
                levels.push(core_types::Level {
                    price,
                    side,
                    state: if dormant {
                        core_types::LevelState::Dormant
                    } else {
                        core_types::LevelState::Working
                    },
                    filled_qty: CoreFixed::ZERO,
                    working_children,
                });
            }
        }
        let pending_actions = record
            .pending_action
            .map(|action| {
                vec![core_types::PendingAction {
                    key: action.key,
                    kind: match action.kind {
                        PENDING_CHILD_MISSING => core_types::PendingKind::ChildMissing,
                        PENDING_CLOSE => core_types::PendingKind::Close,
                        1 => core_types::PendingKind::Activation,
                        _ => core_types::PendingKind::Replenishment,
                    },
                    reason: reason_from(action.reason)
                        .unwrap_or(core_types::StopReason::RiskReplenishBlocked),
                    revision: action.revision,
                }]
            })
            .unwrap_or_default();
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
            filled_qty: fx(record.filled_qty),
            cancelled_qty: fx(record.cancelled_qty),
            last_fill_seq: record.last_fill_seq,
            seen_fills: Vec::new(),
            pending_actions,
            decision_watermark: record.decision_watermark,
            next_slice: record.next_slice,
            reference: record.reference.map(fx),
        })
    }

    fn grid_level_working_child_counts(&self, strategy_id: u64) -> HashMap<u32, u32> {
        let mut counts = HashMap::new();
        for (id, order) in &self.orders {
            if order.state.is_terminal()
                || self.strategy_holds.get(&order.hold_id) != Some(&strategy_id)
            {
                continue;
            }
            if let Some((_, level, _)) = decode_grid_order_id(*id) {
                *counts.entry(level).or_insert(0u32) += 1;
            }
        }
        counts
    }

    /// Whether an order belongs to a grid strategy child.
    pub(crate) fn is_grid_child(&self, order: &OrderIntent) -> bool {
        self.strategy_holds.contains_key(&order.hold_id)
    }

    pub(crate) fn grid_strategy_for_order(&self, order: &OrderIntent) -> Option<u64> {
        self.strategy_holds.get(&order.hold_id).copied()
    }

    fn grid_working_children_for_user(&self, user: UserId) -> u32 {
        self.grid_by_user
            .get(&user)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| self.grid_strategies.get(id))
                    .map(|record| record.working_children)
                    .sum()
            })
            .unwrap_or(0)
    }

    fn grid_working_children_for_target(&self, target: TargetId) -> u32 {
        self.grid_strategies
            .values()
            .filter(|record| record.target == target)
            .map(|record| record.working_children)
            .sum()
    }

    /// First child slice above every retained child intent of this strategy.
    ///
    /// Pre-#69b snapshots could persist `next_slice = 1` while all existing
    /// children also used slice 1. A resume or replenishment must skip those
    /// deterministic ids instead of silently treating them as duplicates.
    fn next_grid_child_slice(&self, strategy_id: u64, current: u32) -> u32 {
        let mut next = current.max(1);
        for order in self.orders.values() {
            if self.strategy_holds.get(&order.hold_id) != Some(&strategy_id) {
                continue;
            }
            if let Some((_, _, slice)) = decode_grid_order_id(order.id) {
                next = next.max(slice.saturating_add(1));
            }
        }
        next
    }

    /// Drops legacy dormant-level marks that came from rejecting a managed
    /// pre-submit child during a fence or a child built with the wrong engine
    /// symbol id. A genuine post-only rejection has no cancel outbox and its
    /// symbol matches the strategy's configured engine symbol.
    fn reconciled_grid_dormant_levels(&self, strategy_id: u64, dormant_levels: &[u32]) -> Vec<u32> {
        let configured_symbol = self.grid_symbol_ids.get(&strategy_id).copied();
        let mut rejected_by_level: HashMap<u32, (u32, u32)> = HashMap::new();
        let mut working_levels = HashSet::new();
        for order in self.orders.values() {
            if self.strategy_holds.get(&order.hold_id) != Some(&strategy_id) {
                continue;
            }
            let Some((_, level, _)) = decode_grid_order_id(order.id) else {
                continue;
            };
            if !order.state.is_terminal() {
                working_levels.insert(level);
                continue;
            }
            if order.state != OrderState::Rejected {
                continue;
            }
            let entry = rejected_by_level.entry(level).or_insert((0, 0));
            entry.0 += 1;
            if self.outbox.contains_key(&(order.id, OutboxKind::Cancel))
                || configured_symbol
                    .is_some_and(|configured| order.engine_order.symbol_id != configured)
            {
                entry.1 += 1;
            }
        }
        dormant_levels
            .iter()
            .copied()
            .filter(|level| {
                if working_levels.contains(level) {
                    return true;
                }
                rejected_by_level
                    .get(level)
                    .is_none_or(|(rejected, cancellations)| cancellations < rejected)
            })
            .collect()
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
                filled_qty: record.filled_qty,
                cancelled_qty: record.cancelled_qty,
                dormant_levels: record.dormant_levels.clone(),
                pending_action: record.pending_action,
                last_decision_id: record.last_decision_id,
                config_fingerprint: record.config_fingerprint,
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

    /// Chronological parent↔strategy transfer audit rows for one owned grid.
    pub(crate) fn grid_transfers_for(
        &self,
        user: UserId,
        strategy_id: u64,
    ) -> Vec<crate::grid::GridTransferRecord> {
        let mut rows: Vec<_> = self
            .grid_transfers
            .iter()
            .filter(|row| row.owner_user_id == user && row.strategy_id == strategy_id)
            .copied()
            .collect();
        rows.sort_unstable_by_key(|row| (row.seq, row.client_transfer_id_hash));
        rows
    }

    /// Drops the oldest empty terminal grids beyond the per-user audit cap.
    /// A grid with live children, a pending action, or any residual strategy
    /// balance is retained until it is drained and its funds returned.
    fn prune_terminal_grids_for_user(&mut self, user: UserId) {
        self.prune_terminal_grids_for_user_to(user, MAX_TERMINAL_GRIDS_PER_USER);
    }

    fn prune_terminal_grids_for_user_to(&mut self, user: UserId, limit: usize) {
        let Some(ids) = self.grid_by_user.get(&user).cloned() else {
            return;
        };
        let mut terminal: Vec<(u64, u64)> = ids
            .iter()
            .filter_map(|strategy_id| {
                let record = self.grid_strategies.get(strategy_id)?;
                let status = status_from(record.status)?;
                if !status.is_terminal() || record.pending_action.is_some() {
                    return None;
                }
                if record.working_children > 0 {
                    return None;
                }
                Some((
                    record.terminal_seq.unwrap_or(record.updated_seq),
                    record.strategy_id,
                ))
            })
            .collect();
        if terminal.len() <= limit {
            return;
        }
        terminal.sort_unstable();
        let remove = terminal.len() - limit;
        for (_, strategy_id) in terminal.into_iter().take(remove) {
            let Some(record) = self.grid_strategies.get(&strategy_id).cloned() else {
                continue;
            };
            if self.grid_has_residual_funds(&record) {
                continue;
            }
            self.grid_strategies.remove(&strategy_id);
            self.grid_symbol_ids.remove(&strategy_id);
            self.grid_by_client.retain(|_, id| *id != strategy_id);
            if let Some(ids) = self.grid_by_user.get_mut(&user) {
                ids.retain(|id| *id != strategy_id);
            }
        }
    }

    fn grid_has_residual_funds(&self, record: &GridStrategyRecord) -> bool {
        let mut assets = vec![
            record.params.base_asset,
            record.params.quote_asset,
            record.params.margin_asset,
        ];
        assets.sort_unstable();
        assets.dedup();
        assets.iter().any(|asset| {
            [Bucket::Available, Bucket::Held].into_iter().any(|bucket| {
                self.strategy_balance(record.owner_user_id, record.strategy_id, *asset, bucket)
                    != Fixed::ZERO
            })
        })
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
    /// Validates the aggregate per asset before moving anything so a failure
    /// cannot leave the parent/strategy half-transferred.
    fn apply_grid_transfers(
        &mut self,
        effects: &[core_types::Effect],
        user: UserId,
        strategy_id: u64,
    ) -> Result<(), LedgerErrorCode> {
        let mut from_owner: Vec<(AssetId, Fixed)> = Vec::new();
        let mut to_owner: Vec<(AssetId, Fixed)> = Vec::new();
        for effect in effects {
            match effect {
                core_types::Effect::TransferFromOwner { asset, amount, .. } => {
                    let asset: AssetId = asset.0 as u32;
                    let amount = Fixed::from_raw(raw(*amount));
                    if let Some(existing) = from_owner.iter_mut().find(|(a, _)| *a == asset) {
                        existing.1 = add_fixed(existing.1, amount)?;
                    } else {
                        from_owner.push((asset, amount));
                    }
                }
                core_types::Effect::TransferToOwner { asset, amount, .. } => {
                    let asset: AssetId = asset.0 as u32;
                    let amount = Fixed::from_raw(raw(*amount));
                    if let Some(existing) = to_owner.iter_mut().find(|(a, _)| *a == asset) {
                        existing.1 = add_fixed(existing.1, amount)?;
                    } else {
                        to_owner.push((asset, amount));
                    }
                }
                _ => {}
            }
        }
        for (asset, amount) in &from_owner {
            if self.available(user, *asset) < *amount {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
        }
        for (asset, amount) in &to_owner {
            if self.strategy_available(user, strategy_id, *asset) < *amount {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
        }
        for (asset, amount) in from_owner {
            self.post(AccountOwner::User(user), asset, Bucket::Available, -amount)?;
            self.post_strategy(user, strategy_id, asset, Bucket::Available, amount)?;
        }
        for (asset, amount) in to_owner {
            self.post_strategy(user, strategy_id, asset, Bucket::Available, -amount)?;
            self.post(AccountOwner::User(user), asset, Bucket::Available, amount)?;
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
    ) -> Result<bool, LedgerErrorCode> {
        if !self.grid_policy.entries_enabled {
            return Err(LedgerErrorCode::GridDisabled);
        }
        if status_from(record.status).is_none_or(|status| status.is_fenced()) {
            return Err(LedgerErrorCode::GridState);
        }
        if record.dormant_levels.contains(&level) {
            return Err(LedgerErrorCode::GridState);
        }
        let user = record.owner_user_id;
        let strategy_id = record.strategy_id;
        let order_id = grid_order_id(strategy_id, level, slice);
        let hold_id = grid_hold_id(strategy_id, level, slice);
        if self.orders.contains_key(&order_id) || self.holds.contains_key(&hold_id) {
            return Ok(false); // deterministic idempotency
        }
        if record.working_children >= self.grid_policy.max_children_per_grid {
            return Err(LedgerErrorCode::GridLimit);
        }
        if self.grid_working_children_for_user(user) >= self.grid_policy.max_grid_children_per_user
        {
            return Err(LedgerErrorCode::GridLimit);
        }
        if self.grid_working_children_for_target(record.target)
            >= self.grid_policy.max_grid_children_per_symbol
        {
            return Err(LedgerErrorCode::GridCrowding);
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
        self.journal_strategy_hold(hold_id);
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
        self.journal_client_order((user, record.target, order_id as ClientKey));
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
        Ok(true)
    }

    /// Pre-validates all child effects for a grid so activation/resume either
    /// creates every child or none.
    fn preflight_grid_children(
        &self,
        effects: &[core_types::Effect],
        record: &GridStrategyRecord,
    ) -> Result<u32, LedgerErrorCode> {
        let mut requested = 0u32;
        let mut holds: Vec<(AssetId, Fixed)> = Vec::new();
        let mut incoming: Vec<(AssetId, Fixed)> = Vec::new();
        for effect in effects {
            if let core_types::Effect::TransferFromOwner { asset, amount, .. } = effect {
                let asset: AssetId = asset.0 as u32;
                let amount = Fixed::from_raw(raw(*amount));
                if let Some(existing) = incoming.iter_mut().find(|(a, _)| *a == asset) {
                    existing.1 = add_fixed(existing.1, amount)?;
                } else {
                    incoming.push((asset, amount));
                }
                continue;
            }
            let core_types::Effect::OpenChild {
                level,
                side,
                qty,
                price,
                ..
            } = effect
            else {
                continue;
            };
            if record.dormant_levels.contains(level) {
                continue;
            }
            requested = requested.saturating_add(1);
            let side = order_side(*side);
            let price = Fixed::from_raw(raw(*price));
            let volume = Fixed::from_raw(raw(*qty));
            let asset = match side {
                OrderSide::Buy => record.params.quote_asset,
                OrderSide::Sell => record.params.base_asset,
            };
            let amount = match side {
                OrderSide::Buy => {
                    Fixed::notional(price, volume).ok_or(LedgerErrorCode::InvalidAmount)?
                }
                OrderSide::Sell => volume,
            };
            if let Some(existing) = holds.iter_mut().find(|(a, _)| *a == asset) {
                existing.1 = add_fixed(existing.1, amount)?;
            } else {
                holds.push((asset, amount));
            }
        }
        for (asset, amount) in &incoming {
            if self.available(record.owner_user_id, *asset) < *amount {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
        }
        if requested == 0 {
            return Ok(0);
        }
        if !self.grid_policy.entries_enabled {
            return Err(LedgerErrorCode::GridDisabled);
        }
        if record.working_children + requested > self.grid_policy.max_children_per_grid {
            return Err(LedgerErrorCode::GridLimit);
        }
        if self.grid_working_children_for_user(record.owner_user_id) + requested
            > self.grid_policy.max_grid_children_per_user
        {
            return Err(LedgerErrorCode::GridLimit);
        }
        if self.grid_working_children_for_target(record.target) + requested
            > self.grid_policy.max_grid_children_per_symbol
        {
            return Err(LedgerErrorCode::GridCrowding);
        }
        for (asset, required) in holds {
            let available =
                self.strategy_available(record.owner_user_id, record.strategy_id, asset)
                    + incoming
                        .iter()
                        .find(|(a, _)| *a == asset)
                        .map_or(Fixed::ZERO, |(_, amount)| *amount);
            if available < required {
                return Err(LedgerErrorCode::InsufficientFunds);
            }
        }
        Ok(requested)
    }

    fn place_grid_children(
        &mut self,
        effects: &[core_types::Effect],
        record: &mut GridStrategyRecord,
        seq: u64,
    ) -> Result<u32, LedgerErrorCode> {
        self.preflight_grid_children(effects, record)?;
        record.next_slice = self.next_grid_child_slice(record.strategy_id, record.next_slice);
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
                if record.dormant_levels.contains(level) {
                    continue;
                }
                let slice = record.next_slice;
                if self.place_strategy_child(record, *level, slice, *side, *qty, *price, seq)? {
                    record.next_slice = record.next_slice.saturating_add(1);
                    created += 1;
                }
            }
        }
        Ok(created)
    }

    fn apply_grid_status_effects(
        &mut self,
        effects: &[core_types::Effect],
        record: &mut GridStrategyRecord,
        seq: u64,
        fence_hint: Option<u8>,
    ) {
        for effect in effects {
            match effect {
                core_types::Effect::SetStatus {
                    status,
                    reason,
                    revision,
                } => {
                    record.status = status_code(*status);
                    let reason_code = reason_code(*reason);
                    record.stop_reason = Some(reason_code);
                    if is_halt_reason(reason_code) {
                        record.halt_reason = Some(reason_code);
                    } else if !status.is_terminal() && *status != core_types::GridStatus::Paused {
                        record.halt_reason = None;
                    }
                    record.revision = *revision;
                    record.updated_seq = seq;
                    if status.is_fenced() && !status.is_terminal() {
                        record.fence_target = fence_hint.unwrap_or(record.fence_target);
                    } else if *status == core_types::GridStatus::Active
                        || *status == core_types::GridStatus::Paused
                        || status.is_terminal()
                    {
                        record.fence_target = crate::grid::FENCE_NONE;
                    }
                    if status.is_terminal() {
                        record.terminal_seq = Some(seq);
                    }
                }
                core_types::Effect::RecordPending { action } => {
                    if record.pending_action.is_none() {
                        let reason_code = reason_code(action.reason);
                        record.pending_action = Some(GridPendingAction {
                            key: action.key,
                            kind: match action.kind {
                                core_types::PendingKind::ChildMissing => PENDING_CHILD_MISSING,
                                core_types::PendingKind::Close => PENDING_CLOSE,
                                core_types::PendingKind::Activation => 1,
                                core_types::PendingKind::Replenishment => PENDING_REPLENISHMENT,
                            },
                            reason: reason_code,
                            revision: action.revision,
                            level: None,
                            side: None,
                            qty: 0,
                            price: 0,
                            fill_seq: 0,
                        });
                        if is_halt_reason(reason_code) {
                            record.halt_reason = Some(reason_code);
                        }
                    }
                }
                core_types::Effect::CancelChildren { revision } => {
                    record.revision = *revision;
                    let children: Vec<OrderId> = self
                        .orders
                        .iter()
                        .filter(|(_, order)| {
                            !order.state.is_terminal()
                                && self.strategy_holds.get(&order.hold_id)
                                    == Some(&record.strategy_id)
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    for order_id in children {
                        let already_pending = self
                            .outbox
                            .get(&(order_id, OutboxKind::Cancel))
                            .is_some_and(|record| record.state == OutboxState::Pending);
                        if already_pending {
                            continue;
                        }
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
                core_types::Effect::ScheduleClose { key } => {
                    record.fence_target = crate::grid::FENCE_CLOSE;
                    if record.pending_action.is_none() {
                        record.pending_action = Some(GridPendingAction {
                            key: key.0,
                            kind: PENDING_CLOSE,
                            reason: record
                                .stop_reason
                                .unwrap_or(reason_code(core_types::StopReason::UserClose)),
                            revision: record.revision,
                            level: None,
                            side: None,
                            qty: 0,
                            price: 0,
                            fill_seq: 0,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    /// Sets a durable replenishment failure and fences the grid. The fill has
    /// already settled in the same apply entry; this records why no child was
    /// created and cancels remaining children instead of silently dropping it.
    fn fence_grid_after_replenishment_failure(
        &mut self,
        record: &mut GridStrategyRecord,
        pending: ReplenishmentFailure,
        reason: core_types::StopReason,
        seq: u64,
    ) {
        let reason_code_value = reason_code(reason);
        let pending_revision = record.revision;
        let action_key = core::keys::pending_key(
            core_types::StrategyId(record.strategy_id),
            pending_revision,
            core_types::PendingKind::Replenishment,
        );
        self.journal_grid_strategy(record.strategy_id);
        if let Ok(state) = self.grid_core_state(record)
            && let Ok(effects) = core_machine::fence(&state, core_types::FenceTarget::Pause, reason)
        {
            self.apply_grid_status_effects(&effects, record, seq, Some(crate::grid::FENCE_PAUSE));
        }
        record.halt_reason = Some(reason_code_value);
        record.pending_action = Some(GridPendingAction {
            key: action_key,
            kind: PENDING_REPLENISHMENT,
            reason: reason_code_value,
            revision: pending_revision,
            level: Some(pending.level),
            side: Some(pending.side),
            qty: pending.qty,
            price: pending.price,
            fill_seq: record.last_fill_seq,
        });
        record.updated_seq = seq;
    }

    /// Updates working-child counts and drains a stopping fence once every
    /// child is terminal. Also marks post-only rejects dormant and fences on
    /// an externally missing/cancelled child.
    pub(crate) fn grid_note_child_terminal(
        &mut self,
        order: &OrderIntent,
        previous_state: OrderState,
        terminal_state: OrderState,
        seq: u64,
    ) {
        let Some(strategy_id) = self.grid_strategy_for_order(order) else {
            return;
        };
        self.prune_terminal_grids_for_user(order.user);
        let Some(mut record) = self.grid_strategies.get(&strategy_id).cloned() else {
            return;
        };
        if is_grid_close_order(order.id) {
            self.journal_grid_strategy(strategy_id);
            record.updated_seq = seq;
            // A close order is not a ladder child: its terminal event only
            // decides whether the drain is flat or needs an explicit retry.
            self.maybe_complete_grid_drain(&mut record, seq, false);
            self.grid_strategies.insert(strategy_id, record);
            return;
        }
        let level = decode_grid_order_id(order.id).map(|(_, level, _)| level);
        let was_fenced = status_from(record.status).is_some_and(|status| status.is_fenced());
        let externally_missing =
            matches!(terminal_state, OrderState::Cancelled | OrderState::Expired)
                && !order.cancel_pending
                && !was_fenced
                && record.status == STATUS_ACTIVE;
        self.journal_grid_strategy(strategy_id);
        record.working_children = record.working_children.saturating_sub(1);
        record.updated_seq = seq;
        if matches!(
            terminal_state,
            OrderState::Cancelled | OrderState::Expired | OrderState::Rejected
        ) && let Ok(unfilled) = sub_fixed(order.volume, order.filled_volume)
            && let Ok(cancelled) = add_fixed(Fixed::from_raw(record.cancelled_qty), unfilled)
        {
            record.cancelled_qty = cancelled.raw();
        }
        let symbol_matches = self
            .grid_symbol_ids
            .get(&strategy_id)
            .is_none_or(|configured| order.engine_order.symbol_id == *configured);
        if terminal_state == OrderState::Rejected
            && !order.cancel_pending
            && !self.outbox.contains_key(&(order.id, OutboxKind::Cancel))
            && symbol_matches
            && matches!(
                previous_state,
                OrderState::PendingSubmit | OrderState::Unknown
            )
        {
            if let Some(level) = level
                && !record.dormant_levels.contains(&level)
            {
                record.dormant_levels.push(level);
                record.dormant_levels.sort_unstable();
            }
        } else if externally_missing {
            let reason = core_types::StopReason::ChildMissing;
            let reason_code_value = reason_code(reason);
            let pending_revision = record.revision;
            let key = core::keys::pending_key(
                core_types::StrategyId(strategy_id),
                pending_revision,
                core_types::PendingKind::ChildMissing,
            );
            let side = pending_side_code(order.side);
            if let Ok(state) = self.grid_core_state(&record) {
                let child_key = core_types::ChildKey(order.id as u64);
                if let Ok(effects) = core_machine::on_external_child_missing(&state, child_key) {
                    self.apply_grid_status_effects(
                        &effects,
                        &mut record,
                        seq,
                        Some(crate::grid::FENCE_PAUSE),
                    );
                }
            }
            record.halt_reason = Some(reason_code_value);
            record.pending_action = Some(GridPendingAction {
                key,
                kind: PENDING_CHILD_MISSING,
                reason: reason_code_value,
                revision: pending_revision,
                level,
                side: Some(side),
                qty: order.volume.raw(),
                price: order.price.raw(),
                fill_seq: record.last_fill_seq,
            });
        }
        self.maybe_complete_grid_drain(&mut record, seq, true);
        self.grid_strategies.insert(strategy_id, record);
    }

    fn has_live_grid_close_order(&self, strategy_id: u64) -> bool {
        self.orders.values().any(|order| {
            is_grid_close_order(order.id)
                && !order.state.is_terminal()
                && self.strategy_holds.get(&order.hold_id) == Some(&strategy_id)
        })
    }

    fn place_grid_close_order(
        &mut self,
        record: &GridStrategyRecord,
        volume: Fixed,
        seq: u64,
    ) -> Result<(), LedgerErrorCode> {
        let user = record.owner_user_id;
        let strategy_id = record.strategy_id;
        let attempts = self
            .orders
            .values()
            .filter(|order| {
                is_grid_close_order(order.id)
                    && self.strategy_holds.get(&order.hold_id) == Some(&strategy_id)
            })
            .count() as u64;
        let order_id = grid_close_order_id(strategy_id, attempts.saturating_add(1));
        let hold_id = grid_close_hold_id(order_id);
        if self.orders.contains_key(&order_id) || self.holds.contains_key(&hold_id) {
            return Ok(());
        }
        let base_asset = record.params.base_asset;
        if self.strategy_available(user, strategy_id, base_asset) < volume {
            return Err(LedgerErrorCode::InsufficientFunds);
        }
        self.post_strategy(
            user,
            strategy_id,
            base_asset,
            Bucket::Available,
            neg(volume),
        )?;
        self.post_strategy(user, strategy_id, base_asset, Bucket::Held, volume)?;
        self.journal_hold(hold_id);
        self.holds.insert(
            hold_id,
            Hold {
                id: hold_id,
                user,
                asset: base_asset,
                remaining: volume,
                order_id: Some(order_id),
            },
        );
        self.journal_strategy_hold(hold_id);
        self.strategy_holds.insert(hold_id, strategy_id);
        let mut engine_order = Order::new(EngineOrderSide::Sell, Fixed::ZERO, volume, seq);
        engine_order.live = OrderType::Market;
        engine_order.symbol_id = self.grid_symbol_ids.get(&strategy_id).copied().unwrap_or(1);
        engine_order.owner_id = Some(user);
        engine_order.id = order_id as u64;
        let intent = OrderIntent {
            id: order_id,
            client_key: order_id as ClientKey,
            user,
            target: record.target,
            side: OrderSide::Sell,
            base_asset,
            quote_asset: record.params.quote_asset,
            price: Fixed::ZERO,
            volume,
            filled_volume: Fixed::ZERO,
            placement_price: Fixed::ZERO,
            placement_volume: volume,
            placement_hold_amount: volume,
            hold_id,
            hold_asset: base_asset,
            hold_amount: volume,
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
        self.journal_client_order((user, record.target, order_id as ClientKey));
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
        self.outbox_traffic_class.insert(outbox_key, TRAFFIC_RISK);
        Ok(())
    }

    fn maybe_complete_grid_drain(
        &mut self,
        record: &mut GridStrategyRecord,
        seq: u64,
        allow_new_close: bool,
    ) {
        if record.status != STATUS_STOPPING {
            return;
        }
        if record.working_children > 0 {
            return;
        }
        match record.fence_target {
            crate::grid::FENCE_PAUSE => {
                record.status = STATUS_PAUSED;
                record.fence_target = crate::grid::FENCE_NONE;
                record.updated_seq = seq;
            }
            crate::grid::FENCE_STOP => {
                record.status = STATUS_STOPPED;
                record.fence_target = crate::grid::FENCE_NONE;
                record.pending_action = None;
                record.terminal_seq = Some(seq);
                record.updated_seq = seq;
            }
            crate::grid::FENCE_CLOSE => {
                let base = record.params.base_asset;
                let user = record.owner_user_id;
                let strategy_id = record.strategy_id;
                let available = self.strategy_available(user, strategy_id, base);
                let held = self.strategy_balance(user, strategy_id, base, Bucket::Held);
                let remaining = add_fixed(available, held).unwrap_or(Fixed::ZERO);
                if remaining <= Fixed::ZERO {
                    record.status = STATUS_COMPLETED;
                    record.fence_target = crate::grid::FENCE_NONE;
                    record.pending_action = None;
                    record.terminal_seq = Some(seq);
                    record.updated_seq = seq;
                    return;
                }
                if self.has_live_grid_close_order(strategy_id) {
                    return;
                }
                let step = Fixed::from_raw(record.params.qty_step);
                let min_qty = Fixed::from_raw(record.params.min_qty);
                let sellable = floor_to_step(available, step);
                if sellable >= min_qty && sellable > Fixed::ZERO {
                    if !allow_new_close {
                        return;
                    }
                    self.journal_grid_strategy(strategy_id);
                    if let Err(error) = self.place_grid_close_order(record, sellable, seq) {
                        tracing::warn!(
                            ?error,
                            strategy_id,
                            "grid close order placement failed; drain stays pending"
                        );
                        return;
                    }
                    if record.pending_action.is_none() {
                        record.pending_action = Some(GridPendingAction {
                            key: core::keys::close_key(
                                core_types::StrategyId(strategy_id),
                                record.revision,
                            )
                            .0,
                            kind: PENDING_CLOSE,
                            reason: record
                                .stop_reason
                                .unwrap_or(reason_code(core_types::StopReason::UserClose)),
                            revision: record.revision,
                            level: None,
                            side: None,
                            qty: sellable.raw(),
                            price: 0,
                            fill_seq: record.last_fill_seq,
                        });
                    }
                    record.updated_seq = seq;
                    return;
                }
                // The entire remaining base balance is below one tradable lot
                // (rounding dust). Sweep it back to the parent so the closed
                // strategy account is actually flat.
                if held == Fixed::ZERO && available > Fixed::ZERO {
                    self.journal_grid_strategy(strategy_id);
                    if let Err(error) = self
                        .post_strategy(user, strategy_id, base, Bucket::Available, neg(available))
                        .and_then(|()| {
                            self.post(AccountOwner::User(user), base, Bucket::Available, available)
                        })
                    {
                        tracing::warn!(
                            ?error,
                            strategy_id,
                            "grid close dust sweep failed; drain stays pending"
                        );
                        return;
                    }
                    record.status = STATUS_COMPLETED;
                    record.fence_target = crate::grid::FENCE_NONE;
                    record.pending_action = None;
                    record.terminal_seq = Some(seq);
                    record.updated_seq = seq;
                }
            }
            _ => {}
        }
    }

    /// Called before claiming outbox rows: drops never-dispatched submits that
    /// a fence has made obsolete so the dispatcher cannot resurrect them.
    pub(crate) fn retire_fenced_grid_submits(&mut self) {
        let seq = self.seq;
        let candidates: Vec<OrderId> = self
            .orders
            .iter()
            .filter(|(_, order)| {
                if order.state.is_terminal() || is_grid_close_order(order.id) {
                    return false;
                }
                let Some(strategy_id) = self.grid_strategy_for_order(order) else {
                    return false;
                };
                let Some(record) = self.grid_strategies.get(&strategy_id) else {
                    return false;
                };
                let fenced = status_from(record.status).is_some_and(|status| status.is_fenced());
                let submit = self.outbox.get(&(order.id, OutboxKind::Submit));
                fenced
                    && order.engine_sequence.is_none()
                    && submit.is_some_and(|record| {
                        record.state == OutboxState::Pending && record.attempts == 0
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        for order_id in candidates {
            let _ = self.finish_order(order_id, OrderState::Cancelled, seq);
        }
    }

    /// Atomic fill hook for a strategy child. Accounting/fill settlement has
    /// already committed; this updates grid inventory and, unless fenced,
    /// creates at most one opposite child at the adjacent level.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn grid_apply_child_fill(
        &mut self,
        order: &OrderIntent,
        volume: Fixed,
        fee: Fixed,
        fee_asset: AssetId,
        event: FillKey,
        seq: u64,
    ) {
        let Some(strategy_id) = self.grid_strategy_for_order(order) else {
            return;
        };
        self.prune_terminal_grids_for_user(order.user);
        let Some(mut record) = self.grid_strategies.get(&strategy_id).cloned() else {
            return;
        };
        if is_grid_close_order(order.id) {
            let base_fee = if fee_asset == order.base_asset {
                fee
            } else {
                Fixed::ZERO
            };
            let filled_delta = add_fixed(volume, base_fee).unwrap_or(volume);
            self.journal_grid_strategy(strategy_id);
            if let Ok(next) = add_fixed(Fixed::from_raw(record.filled_qty), neg(filled_delta)) {
                record.filled_qty = next.raw().max(0);
            }
            record.updated_seq = seq;
            self.grid_strategies.insert(strategy_id, record);
            return;
        }
        let Some(level) = decode_grid_order_id(order.id).map(|(_, level, _)| level) else {
            return;
        };
        let Some(core_side) = (match order.side {
            OrderSide::Buy => Some(core_types::Side::Buy),
            OrderSide::Sell => Some(core_types::Side::Sell),
        }) else {
            return;
        };
        self.journal_grid_strategy(strategy_id);
        let base_fee = if fee_asset == order.base_asset {
            fee
        } else {
            Fixed::ZERO
        };
        let filled_delta = match order.side {
            OrderSide::Buy => sub_fixed(volume, base_fee).unwrap_or(volume),
            OrderSide::Sell => add_fixed(volume, base_fee).unwrap_or(volume),
        };
        let signed_delta = match order.side {
            OrderSide::Buy => filled_delta,
            OrderSide::Sell => neg(filled_delta),
        };
        let state = match self.grid_core_state(&record) {
            Ok(state) => state,
            Err(_) => {
                if let Ok(next) = add_fixed(Fixed::from_raw(record.filled_qty), signed_delta) {
                    record.filled_qty = next.raw();
                }
                self.fence_grid_after_replenishment_failure(
                    &mut record,
                    ReplenishmentFailure::from_order(order, level, volume.raw(), order.price.raw()),
                    core_types::StopReason::RiskReplenishBlocked,
                    seq,
                );
                self.grid_strategies.insert(strategy_id, record);
                return;
            }
        };
        let fill_seq = record.last_fill_seq.saturating_add(1);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"grid-fill-v1");
        hasher.update(&order.id.to_le_bytes());
        hasher.update(&event.0.to_le_bytes());
        hasher.update(&event.1.to_le_bytes());
        hasher.update(&event.2.to_le_bytes());
        hasher.update(&event.3.to_le_bytes());
        let key_bytes = hasher.finalize();
        let fill_key = core_types::FillKey(u64::from_le_bytes(
            key_bytes.as_bytes()[..8].try_into().expect("8 bytes"),
        ));
        let fill = core_types::GridFill {
            key: fill_key,
            seq: fill_seq,
            level,
            side: core_side,
            qty: fx(volume.raw()),
        };
        let rules = core_rules(&record.params);
        let effects = match core_machine::on_fill(&state, fill, &rules) {
            Ok(effects) => effects,
            Err(_) => {
                if let Ok(next) = add_fixed(Fixed::from_raw(record.filled_qty), signed_delta) {
                    record.filled_qty = next.raw();
                }
                record.last_fill_seq = fill_seq;
                self.fence_grid_after_replenishment_failure(
                    &mut record,
                    ReplenishmentFailure::from_order(order, level, volume.raw(), order.price.raw()),
                    core_types::StopReason::RiskReplenishBlocked,
                    seq,
                );
                self.grid_strategies.insert(strategy_id, record);
                return;
            }
        };
        if let Ok(next) = add_fixed(Fixed::from_raw(record.filled_qty), signed_delta) {
            record.filled_qty = next.raw();
        }
        record.last_fill_seq = fill_seq;
        let mut open_child = None;
        let mut core_pending = None;
        for effect in &effects {
            match effect {
                core_types::Effect::OpenChild {
                    level,
                    side,
                    qty,
                    price,
                    ..
                } => open_child = Some((*level, *side, *qty, *price)),
                core_types::Effect::RecordPending { action } => core_pending = Some(action.clone()),
                _ => {}
            }
        }
        if let Some(action) = core_pending {
            self.journal_grid_strategy(strategy_id);
            if record.pending_action.is_none() {
                record.pending_action = Some(GridPendingAction {
                    key: action.key,
                    kind: PENDING_REPLENISHMENT,
                    reason: reason_code(action.reason),
                    revision: action.revision,
                    level: Some(level),
                    side: Some(replenished_side_code(order.side)),
                    qty: volume.raw(),
                    price: order.price.raw(),
                    fill_seq,
                });
            }
            self.apply_grid_status_effects(
                &effects,
                &mut record,
                seq,
                Some(crate::grid::FENCE_PAUSE),
            );
            record.halt_reason = Some(reason_code(action.reason));
            self.grid_strategies.insert(strategy_id, record);
            return;
        }
        if let Some((target_level, child_side, effect_qty, target_price)) = open_child {
            let mut child_qty = effect_qty;
            if order.side == OrderSide::Buy && child_side == core_types::Side::Sell {
                child_qty = fx(sub_fixed(volume, base_fee).unwrap_or(volume).raw());
            }
            let step = Fixed::from_raw(record.params.qty_step);
            let rounded = floor_to_step(Fixed::from_raw(raw(child_qty)), step);
            let min_qty = Fixed::from_raw(record.params.min_qty);
            if rounded < min_qty || rounded <= Fixed::ZERO {
                self.fence_grid_after_replenishment_failure(
                    &mut record,
                    ReplenishmentFailure::from_order(
                        order,
                        target_level,
                        rounded.raw(),
                        raw(target_price),
                    ),
                    core_types::StopReason::RiskReplenishBlocked,
                    seq,
                );
                self.grid_strategies.insert(strategy_id, record);
                return;
            }
            // A post-only rejection only means this rung could not rest at
            // the prior market price. A fill on the adjacent rung is a fresh
            // re-evaluation: clear the stale mark and let the engine accept or
            // reject the replacement post-only child instead of fencing the
            // whole grid with risk_replenish_blocked.
            if record.dormant_levels.contains(&target_level) {
                record.dormant_levels.retain(|level| *level != target_level);
            }
            let slice = self.next_grid_child_slice(strategy_id, record.next_slice);
            record.next_slice = slice;
            match self.place_strategy_child(
                &record,
                target_level,
                slice,
                child_side,
                fx(rounded.raw()),
                target_price,
                seq,
            ) {
                Ok(true) => {
                    record.next_slice = record.next_slice.saturating_add(1);
                    record.working_children = record.working_children.saturating_add(1);
                    record.updated_seq = seq;
                }
                Ok(false) => {
                    record.updated_seq = seq;
                }
                Err(code) => {
                    let reason = match code {
                        LedgerErrorCode::GridLimit | LedgerErrorCode::GridCrowding => {
                            core_types::StopReason::OrderLimitBacklog
                        }
                        _ => core_types::StopReason::RiskReplenishBlocked,
                    };
                    self.fence_grid_after_replenishment_failure(
                        &mut record,
                        ReplenishmentFailure::from_order(
                            order,
                            target_level,
                            rounded.raw(),
                            raw(target_price),
                        ),
                        reason,
                        seq,
                    );
                }
            }
        }
        self.grid_strategies.insert(strategy_id, record);
    }

    /// Paged observer candidate query for one target, ordered by strategy id.
    pub(crate) fn grid_candidates_page(
        &self,
        target: TargetId,
        after_strategy_id: u64,
        limit: usize,
    ) -> crate::grid::GridCandidatePage {
        let limit = limit.clamp(1, 4096);
        // `grid_strategies` is ordered by strategy id, so paging is a range
        // scan that stops as soon as this page is full. The previous version
        // cloned and sorted every strategy in the cell on every page.
        let mut rows = Vec::with_capacity(limit);
        for record in self
            .grid_strategies
            .range((Bound::Excluded(after_strategy_id), Bound::Unbounded))
            .map(|(_, record)| record)
            .filter(|record| {
                record.target == target
                    && matches!(record.status, STATUS_ARMED | STATUS_ACTIVE | STATUS_PAUSED)
            })
        {
            rows.push(GridDecisionCandidate {
                strategy_id: record.strategy_id,
                owner_user_id: record.owner_user_id,
                target: record.target,
                symbol_id: self
                    .grid_symbol_ids
                    .get(&record.strategy_id)
                    .copied()
                    .unwrap_or(1),
                status: record.status,
                revision: record.revision,
                params: record.params.clone(),
                risk: record.risk,
                trigger: record.trigger,
                reference: record.reference,
                decision_watermark: record.decision_watermark,
                last_decision_id: record.last_decision_id,
                pending_action: record.pending_action,
            });
            if rows.len() == limit {
                break;
            }
        }
        let next = rows.last().map(|row| row.strategy_id);
        crate::grid::GridCandidatePage {
            policy: self.grid_policy.clone(),
            candidates: rows,
            next_after_strategy_id: next,
        }
    }

    fn grid_check_create_admission(
        &self,
        user: UserId,
        target: TargetId,
        params: &GridParams,
        risk: &GridRisk,
        trigger: Option<GridTrigger>,
    ) -> Result<(), LedgerErrorCode> {
        let fingerprint = config_fingerprint(params, risk);
        let bucket_ticks = self.grid_policy.price_bucket_ticks;
        let live = self
            .grid_strategies
            .values()
            .filter(|record| is_live_grid_status(record.status))
            .collect::<Vec<_>>();
        let user_live = live
            .iter()
            .filter(|record| record.owner_user_id == user)
            .count() as u32;
        if user_live >= self.grid_policy.max_grids_per_user
            || live.len() as u32 >= self.grid_policy.max_active_grids
        {
            return Err(LedgerErrorCode::GridLimit);
        }
        let symbol_live = live
            .iter()
            .filter(|record| record.target == target)
            .collect::<Vec<_>>();
        if symbol_live.len() as u32 >= self.grid_policy.max_grids_per_symbol {
            return Err(LedgerErrorCode::GridLimit);
        }
        if symbol_live
            .iter()
            .filter(|record| record.config_fingerprint == fingerprint)
            .count() as u32
            >= self.grid_policy.max_same_fingerprint
        {
            return Err(LedgerErrorCode::GridCrowding);
        }
        if let Some(trigger) = trigger {
            let bucket = grid_price_bucket(trigger.price, params.price_tick, bucket_ticks);
            if symbol_live
                .iter()
                .filter(|record| grid_trigger_bucket(record, bucket_ticks) == Some(bucket))
                .count() as u32
                >= self.grid_policy.max_trigger_bucket
            {
                return Err(LedgerErrorCode::GridCrowding);
            }
        }
        if let Some(price) = risk.take_profit {
            let bucket = grid_price_bucket(price, params.price_tick, bucket_ticks);
            let count = symbol_live
                .iter()
                .filter(|record| {
                    record.risk.take_profit.is_some_and(|existing| {
                        grid_price_bucket(existing, record.params.price_tick, bucket_ticks)
                            == bucket
                    })
                })
                .count() as u32;
            if count >= self.grid_policy.max_tp_sl_bucket {
                return Err(LedgerErrorCode::GridCrowding);
            }
        }
        if let Some(price) = risk.stop_loss {
            let bucket = grid_price_bucket(price, params.price_tick, bucket_ticks);
            let count = symbol_live
                .iter()
                .filter(|record| {
                    record.risk.stop_loss.is_some_and(|existing| {
                        grid_price_bucket(existing, record.params.price_tick, bucket_ticks)
                            == bucket
                    })
                })
                .count() as u32;
            if count >= self.grid_policy.max_tp_sl_bucket {
                return Err(LedgerErrorCode::GridCrowding);
            }
        }
        Ok(())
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
        if !self.grid_policy.entries_enabled {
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
        self.prune_terminal_grids_for_user(user);
        self.grid_check_create_admission(user, target, params, risk, trigger)?;
        if self.target_closed(target) {
            return Err(LedgerErrorCode::TargetClosed);
        }
        let core = core_params(params, risk, reference_price.map(|p| p.raw()), trigger)
            .ok_or(LedgerErrorCode::GridInvalid)?;
        core::levels::validate_params(&core, &core_rules(params)).map_err(core_error)?;
        if reference_price.is_none() && trigger.is_none() {
            return Err(LedgerErrorCode::GridInvalid);
        }
        if reference_price.is_some() && trigger.is_some() {
            return Err(LedgerErrorCode::GridInvalid);
        }

        let strategy_id = self.next_strategy_id.max(1);
        self.next_strategy_id = strategy_id.saturating_add(1);
        let fingerprint = config_fingerprint(params, risk);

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
            filled_qty: params.initial_position,
            cancelled_qty: 0,
            dormant_levels: Vec::new(),
            pending_action: None,
            last_decision_id: None,
            config_fingerprint: fingerprint,
        };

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
            self.preflight_grid_children(&plan.effects, &record)?;
            // The symbol mapping must exist before placement, otherwise the
            // initial ladder silently falls back to symbol id 1 and the engine
            // rejects every child for a multi-symbol ledger target.
            self.grid_symbol_ids.insert(strategy_id, symbol_id);
            self.apply_grid_transfers(&plan.effects, user, strategy_id)?;
            let created = self.place_grid_children(&plan.effects, &mut record, seq)?;
            record.working_children = created;
            record.filled_qty = plan.state.filled_qty.raw();
            record.status = STATUS_ACTIVE;
            record.stop_reason = Some(reason_code(core_types::StopReason::Triggered));
        } else {
            self.grid_symbol_ids.insert(strategy_id, symbol_id);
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
        self.prune_terminal_grids_for_user(user);
        let state = self.grid_core_state(&record)?;
        let target = fence_from(fence_target).ok_or(LedgerErrorCode::GridInvalid)?;
        let reason = reason_from(reason).ok_or(LedgerErrorCode::GridInvalid)?;
        let effects = core_machine::fence(&state, target, reason).map_err(core_error)?;
        if !effects.is_empty() {
            self.journal_grid_strategy(strategy_id);
            let hint = (target != core_types::FenceTarget::None).then_some(fence_target);
            self.apply_grid_status_effects(&effects, &mut record, seq, hint);
            self.maybe_complete_grid_drain(&mut record, seq, true);
            self.grid_strategies.insert(strategy_id, record.clone());
        }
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
        // Resume re-evaluates every configured rung against current market
        // conditions. Post-only rejections during placement will mark any
        // still-unmarketable rung dormant again; stale dormant marks from a
        // previous market state must not keep the rung missing forever.
        record.dormant_levels.clear();
        let state = self.grid_core_state(&record)?;
        let effects = core_machine::resume(&state).map_err(core_error)?;
        self.preflight_grid_children(&effects, &record)?;
        self.journal_grid_strategy(strategy_id);
        self.apply_grid_status_effects(&effects, &mut record, seq, None);
        let created = self.place_grid_children(&effects, &mut record, seq)?;
        record.working_children = created;
        record.fence_target = crate::grid::FENCE_NONE;
        record.halt_reason = None;
        record.pending_action = None;
        record.updated_seq = seq;
        self.grid_strategies.insert(strategy_id, record.clone());
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision: record.revision,
        })
    }

    /// Updates mutable TP/SL/range-exit fields under a revision CAS. The
    /// reassignment must also fit the replicated concentration caps, since
    /// fingerprint and TP/SL buckets are admission-controlled while live.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_update_grid_risk(
        &mut self,
        user: UserId,
        strategy_id: u64,
        take_profit: Option<Option<i128>>,
        stop_loss: Option<Option<i128>>,
        range_action: Option<Option<u8>>,
        expected_revision: u64,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let mut record = self.owned_grid(user, strategy_id)?;
        if record.revision != expected_revision
            || !matches!(record.status, STATUS_ARMED | STATUS_ACTIVE)
        {
            return Err(LedgerErrorCode::GridState);
        }
        if take_profit.is_none() && stop_loss.is_none() && range_action.is_none() {
            return Err(LedgerErrorCode::GridInvalid);
        }
        let mut risk = record.risk;
        if let Some(price) = take_profit {
            risk.take_profit = price;
        }
        if let Some(price) = stop_loss {
            risk.stop_loss = price;
        }
        if let Some(action) = range_action {
            if action.is_some_and(|code| code > crate::grid::RANGE_ACTION_CLOSE) {
                return Err(LedgerErrorCode::GridInvalid);
            }
            risk.range_action = action;
        }
        if risk.take_profit.is_some_and(|price| price <= 0)
            || risk.stop_loss.is_some_and(|price| price <= 0)
        {
            return Err(LedgerErrorCode::GridInvalid);
        }
        let tick = record.params.price_tick;
        if tick <= 0
            || risk.take_profit.is_some_and(|price| price % tick != 0)
            || risk.stop_loss.is_some_and(|price| price % tick != 0)
        {
            return Err(LedgerErrorCode::GridInvalid);
        }
        if let Some(reference) = record
            .reference
            .or(record.trigger.map(|trigger| trigger.price))
        {
            let short = record.params.mode == 1;
            if risk.take_profit.is_some_and(|price| {
                if short {
                    price >= reference
                } else {
                    price <= reference
                }
            }) || risk.stop_loss.is_some_and(|price| {
                if short {
                    price <= reference
                } else {
                    price >= reference
                }
            }) {
                return Err(LedgerErrorCode::GridInvalid);
            }
        }
        if risk == record.risk {
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision: record.revision,
            });
        }
        let fingerprint = config_fingerprint(&record.params, &risk);
        let live: Vec<&GridStrategyRecord> = self
            .grid_strategies
            .values()
            .filter(|other| {
                other.strategy_id != strategy_id
                    && other.target == record.target
                    && is_live_grid_status(other.status)
            })
            .collect();
        let bucket_ticks = self.grid_policy.price_bucket_ticks;
        if fingerprint != record.config_fingerprint
            && live
                .iter()
                .filter(|other| other.config_fingerprint == fingerprint)
                .count() as u32
                >= self.grid_policy.max_same_fingerprint
        {
            return Err(LedgerErrorCode::GridCrowding);
        }
        if risk.take_profit != record.risk.take_profit
            && let Some(price) = risk.take_profit
        {
            let bucket = grid_price_bucket(price, tick, bucket_ticks);
            if live
                .iter()
                .filter(|other| {
                    other.risk.take_profit.is_some_and(|existing| {
                        grid_price_bucket(existing, tick, bucket_ticks) == bucket
                    })
                })
                .count() as u32
                >= self.grid_policy.max_tp_sl_bucket
            {
                return Err(LedgerErrorCode::GridCrowding);
            }
        }
        if risk.stop_loss != record.risk.stop_loss
            && let Some(price) = risk.stop_loss
        {
            let bucket = grid_price_bucket(price, tick, bucket_ticks);
            if live
                .iter()
                .filter(|other| {
                    other.risk.stop_loss.is_some_and(|existing| {
                        grid_price_bucket(existing, tick, bucket_ticks) == bucket
                    })
                })
                .count() as u32
                >= self.grid_policy.max_tp_sl_bucket
            {
                return Err(LedgerErrorCode::GridCrowding);
            }
        }
        self.journal_grid_strategy(strategy_id);
        record.risk = risk;
        record.config_fingerprint = fingerprint;
        record.revision = record.revision.saturating_add(1);
        record.updated_seq = seq;
        let revision = record.revision;
        self.grid_strategies.insert(strategy_id, record);
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision,
        })
    }

    /// Rebuilds child-order bookkeeping from the retained order intents.
    ///
    /// Missing terminal events can leave `working_children` (and the
    /// cancelled-quantity lower bound) stale after an older ledger binary is
    /// upgraded. This command repairs those counters deterministically:
    /// an active grid with missing children is fenced to pause, an existing
    /// drain completes when its last child is reconciled, and a paused
    /// child-missing block is acknowledged once no live children remain so
    /// the user can resume through the normal command path.
    pub(crate) fn apply_reconcile_grid_children(
        &mut self,
        user: UserId,
        strategy_id: u64,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        let mut record = self.owned_grid(user, strategy_id)?;
        let (working_children, cancelled_qty, missing_child) =
            self.reconcile_grid_child_orders(strategy_id, record.cancelled_qty)?;
        let next_slice = self.next_grid_child_slice(strategy_id, record.next_slice);
        let next_slice_changed = next_slice > record.next_slice;
        let mut dormant_levels =
            self.reconciled_grid_dormant_levels(strategy_id, &record.dormant_levels);
        // A live grid whose every level is dormant and that has no working
        // children is wedged: opposite sides of a valid ladder cannot both
        // cross the same market price. This happens when a snapshot/log
        // replay recreates a child with the corrected symbol id but replays a
        // rejection produced by the old wrong-symbol child. Clear the false
        // marks so active-deficit fencing and a normal resume can recover it.
        if working_children == 0 && dormant_levels.len() as u32 == record.params.grid_count {
            dormant_levels.clear();
        }
        let dormant_changed = dormant_levels != record.dormant_levels;
        let expected_children = record
            .params
            .grid_count
            .saturating_sub(dormant_levels.len() as u32);
        let active_deficit = record.status == STATUS_ACTIVE
            && (working_children < record.working_children || working_children < expected_children);
        let count_changed = record.working_children != working_children;
        let cancelled_changed = cancelled_qty > record.cancelled_qty;
        let pending_child_missing = record
            .pending_action
            .as_ref()
            .is_some_and(|pending| pending.kind == PENDING_CHILD_MISSING);
        let halted_child_missing =
            record.halt_reason == Some(reason_code(core_types::StopReason::ChildMissing));
        let acknowledgement_ready = record.status == STATUS_PAUSED
            && record.fence_target == crate::grid::FENCE_NONE
            && working_children == 0
            && (pending_child_missing || halted_child_missing);
        let close_retry_due = record.status == STATUS_STOPPING
            && record.fence_target == crate::grid::FENCE_CLOSE
            && working_children == 0
            && !self.has_live_grid_close_order(strategy_id);
        if !count_changed
            && !cancelled_changed
            && !next_slice_changed
            && !dormant_changed
            && !active_deficit
            && !acknowledgement_ready
            && !close_retry_due
        {
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision: record.revision,
            });
        }

        let fence_effects = if active_deficit {
            let state = self.grid_core_state(&record)?;
            let child_key = missing_child.map_or(core_types::ChildKey(0), |order| {
                core_types::ChildKey(order.id as u64)
            });
            Some((
                core_machine::on_external_child_missing(&state, child_key).map_err(core_error)?,
                missing_child,
            ))
        } else {
            None
        };
        let pending_revision = record.revision;
        self.journal_grid_strategy(strategy_id);
        if let Some((effects, missing)) = fence_effects {
            self.apply_grid_status_effects(
                &effects,
                &mut record,
                seq,
                Some(crate::grid::FENCE_PAUSE),
            );
            record.halt_reason = Some(reason_code(core_types::StopReason::ChildMissing));
            let (level, side, qty, price) = match missing {
                Some(order) => (
                    decode_grid_order_id(order.id).map(|(_, level, _)| level),
                    Some(pending_side_code(order.side)),
                    order.volume.raw(),
                    order.price.raw(),
                ),
                None => (None, None, 0, 0),
            };
            record.pending_action = Some(GridPendingAction {
                key: core::keys::pending_key(
                    core_types::StrategyId(strategy_id),
                    pending_revision,
                    core_types::PendingKind::ChildMissing,
                ),
                kind: PENDING_CHILD_MISSING,
                reason: reason_code(core_types::StopReason::ChildMissing),
                revision: pending_revision,
                level,
                side,
                qty,
                price,
                fill_seq: record.last_fill_seq,
            });
        }

        record.working_children = working_children;
        record.next_slice = next_slice;
        record.dormant_levels = dormant_levels;
        if cancelled_changed {
            record.cancelled_qty = cancelled_qty;
        }
        record.updated_seq = seq;
        self.maybe_complete_grid_drain(&mut record, seq, true);

        // Reconciliation is the explicit acknowledgement of a child-missing
        // halt. Clearing here only happens after the drain check above has
        // proved the grid is paused with no live children, which is exactly
        // the resume precondition in grid-core.
        let pending_child_missing = record
            .pending_action
            .as_ref()
            .is_some_and(|pending| pending.kind == PENDING_CHILD_MISSING);
        let halted_child_missing =
            record.halt_reason == Some(reason_code(core_types::StopReason::ChildMissing));
        if record.status == STATUS_PAUSED
            && record.fence_target == crate::grid::FENCE_NONE
            && record.working_children == 0
            && (pending_child_missing || halted_child_missing)
        {
            if pending_child_missing {
                record.pending_action = None;
            }
            if halted_child_missing {
                record.halt_reason = None;
            }
            record.updated_seq = seq;
        }

        let revision = record.revision;
        self.grid_strategies.insert(strategy_id, record);
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision,
        })
    }

    fn reconcile_grid_child_orders(
        &self,
        strategy_id: u64,
        current_cancelled_qty: i128,
    ) -> Result<(u32, i128, Option<OrderIntent>), LedgerErrorCode> {
        let mut working_children = 0u32;
        let mut retained_cancelled_qty = Fixed::ZERO;
        let mut first_missing: Option<OrderIntent> = None;
        for order in self.orders.values() {
            if self.strategy_holds.get(&order.hold_id) != Some(&strategy_id)
                || is_grid_close_order(order.id)
            {
                continue;
            }
            if !order.state.is_terminal() {
                working_children = working_children.saturating_add(1);
                continue;
            }
            if matches!(
                order.state,
                OrderState::Cancelled | OrderState::Expired | OrderState::Rejected
            ) {
                retained_cancelled_qty = add_fixed(
                    retained_cancelled_qty,
                    sub_fixed(order.volume, order.filled_volume)?,
                )?;
            }
            if matches!(order.state, OrderState::Cancelled | OrderState::Expired)
                && first_missing.as_ref().is_none_or(|first| {
                    (order.updated_seq, order.id) < (first.updated_seq, first.id)
                })
            {
                first_missing = Some(*order);
            }
        }
        Ok((
            working_children,
            retained_cancelled_qty.raw().max(current_cancelled_qty),
            first_missing,
        ))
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
        self.apply_grid_observation_with_evidence(
            user,
            strategy_id,
            decision_id,
            epoch,
            revision,
            kind,
            price,
            source,
            None,
            seq,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_grid_observation_with_evidence(
        &mut self,
        user: UserId,
        strategy_id: u64,
        decision_id: u64,
        epoch: u64,
        revision: u64,
        kind: u8,
        price: Fixed,
        source: u8,
        evidence: Option<&str>,
        seq: u64,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if !self.grid_policy.enabled {
            return Err(LedgerErrorCode::GridDisabled);
        }
        if let Some(evidence) = evidence
            && (evidence.is_empty() || evidence.len() > 256)
        {
            return Err(LedgerErrorCode::GridInvalid);
        }
        let mut record = self.owned_grid(user, strategy_id)?;
        if record.last_decision_id == Some(decision_id) {
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision: record.revision,
            });
        }
        self.prune_terminal_grids_for_user(user);
        if epoch <= record.decision_watermark {
            return Err(LedgerErrorCode::GridState);
        }
        if revision != record.revision {
            return Err(LedgerErrorCode::GridState);
        }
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
        let spot_product = matches!(
            core_product(record.params.product),
            Some(core_types::Product::Spot | core_types::Product::ForEx)
        );
        if spot_product != (observation_source == core_types::ObservationSource::LastTrade) {
            return Err(LedgerErrorCode::GridInvalid);
        }
        if kind == core_types::ObservationKind::StartTrigger && !self.grid_policy.entries_enabled {
            return Err(LedgerErrorCode::GridDisabled);
        }
        let decision = core_types::ObservationDecision {
            decision_id: core_types::DecisionId(decision_id),
            epoch,
            revision,
            kind,
            price: fx(price.raw()),
            source: observation_source,
        };
        let effects_result =
            core_machine::on_observation(&state, decision, &core_rules(&record.params));
        let effects = match effects_result {
            Ok(effects) => effects,
            Err(error)
                if kind == core_types::ObservationKind::StartTrigger
                    && matches!(
                        error,
                        core_types::GridError::ReferenceOnLevel
                            | core_types::GridError::InvalidReference
                            | core_types::GridError::InvalidParams
                            | core_types::GridError::Overflow
                    ) =>
            {
                self.journal_grid_strategy(strategy_id);
                let reason = core_types::StopReason::ReferenceOutOfRange;
                record.status = crate::grid::STATUS_FAILED;
                record.stop_reason = Some(reason_code(reason));
                record.halt_reason = Some(reason_code(reason));
                record.revision = record.revision.saturating_add(1);
                record.reference = Some(price.raw());
                record.trigger = None;
                record.decision_watermark = epoch;
                record.last_decision_id = Some(decision_id);
                record.updated_seq = seq;
                record.terminal_seq = Some(seq);
                record.pending_action = Some(GridPendingAction {
                    key: core::keys::pending_key(
                        core_types::StrategyId(strategy_id),
                        record.revision,
                        core_types::PendingKind::Activation,
                    ),
                    kind: 1,
                    reason: reason_code(reason),
                    revision: record.revision,
                    level: None,
                    side: None,
                    qty: 0,
                    price: price.raw(),
                    fill_seq: record.last_fill_seq,
                });
                let revision = record.revision;
                self.grid_strategies.insert(strategy_id, record);
                return Ok(LedgerOutcome::Grid {
                    strategy_id,
                    revision,
                });
            }
            Err(error) => return Err(core_error(error)),
        };
        self.journal_grid_strategy(strategy_id);
        if kind == core_types::ObservationKind::StartTrigger {
            if let Err(code) = self.preflight_grid_children(&effects, &record) {
                let reason = match code {
                    LedgerErrorCode::InsufficientFunds => core_types::StopReason::InsufficientFunds,
                    LedgerErrorCode::GridLimit | LedgerErrorCode::GridCrowding => {
                        core_types::StopReason::OrderLimitBacklog
                    }
                    _ => core_types::StopReason::RiskReplenishBlocked,
                };
                record.status = crate::grid::STATUS_FAILED;
                record.stop_reason = Some(reason_code(reason));
                record.halt_reason = Some(reason_code(reason));
                record.revision = record.revision.saturating_add(1);
                record.reference = Some(price.raw());
                record.trigger = None;
                record.decision_watermark = epoch;
                record.last_decision_id = Some(decision_id);
                record.updated_seq = seq;
                record.terminal_seq = Some(seq);
                record.pending_action = Some(GridPendingAction {
                    key: core::keys::pending_key(
                        core_types::StrategyId(strategy_id),
                        record.revision,
                        core_types::PendingKind::Activation,
                    ),
                    kind: 1,
                    reason: reason_code(reason),
                    revision: record.revision,
                    level: None,
                    side: None,
                    qty: 0,
                    price: price.raw(),
                    fill_seq: record.last_fill_seq,
                });
                let revision = record.revision;
                self.grid_strategies.insert(strategy_id, record);
                return Ok(LedgerOutcome::Grid {
                    strategy_id,
                    revision,
                });
            }
            let sell_levels = effects
                .iter()
                .filter(|effect| {
                    matches!(
                        effect,
                        core_types::Effect::OpenChild {
                            side: core_types::Side::Sell,
                            ..
                        }
                    )
                })
                .count() as i128;
            let initial_inventory = if spot_product {
                let qty = Fixed::from_raw(record.params.quantity_per_grid);
                let count = Fixed::from_units(sell_levels.max(0));
                qty.checked_mul(count).unwrap_or(Fixed::ZERO)
            } else {
                Fixed::ZERO
            };
            record.reference = Some(price.raw());
            record.trigger = None;
            record.filled_qty = add_fixed(
                Fixed::from_raw(record.params.initial_position),
                initial_inventory,
            )
            .map_or(record.filled_qty, |value| value.raw());
            self.apply_grid_transfers(&effects, record.owner_user_id, strategy_id)?;
            let created = self.place_grid_children(&effects, &mut record, seq)?;
            record.working_children = created;
        }
        let fence_hint = match kind {
            core_types::ObservationKind::TakeProfit | core_types::ObservationKind::StopLoss => {
                Some(crate::grid::FENCE_CLOSE)
            }
            core_types::ObservationKind::RangeExit => Some(match record.risk.range_action {
                Some(1) => crate::grid::FENCE_CLOSE,
                _ => crate::grid::FENCE_PAUSE,
            }),
            core_types::ObservationKind::StartTrigger => None,
        };
        self.apply_grid_status_effects(&effects, &mut record, seq, fence_hint);
        record.decision_watermark = epoch;
        record.last_decision_id = Some(decision_id);
        record.updated_seq = seq;
        self.maybe_complete_grid_drain(&mut record, seq, true);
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
        if let Some(revision) = self.grid_transfer_receipts.get(&(strategy_id, hash)) {
            return Ok(LedgerOutcome::Grid {
                strategy_id,
                revision: *revision,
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
        self.grid_transfer_receipts
            .insert((strategy_id, hash), record.revision);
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
        let revision = record.revision;
        let replenish_blocked = record.halt_reason
            == Some(reason_code(core_types::StopReason::RiskReplenishBlocked))
            || record.pending_action.is_some_and(|action| {
                action.kind == PENDING_REPLENISHMENT
                    && action.reason == reason_code(core_types::StopReason::RiskReplenishBlocked)
            });
        if direction == core_types::TransferDirection::Add && replenish_blocked {
            let mut updated = record;
            self.journal_grid_strategy(strategy_id);
            updated.halt_reason = None;
            updated.pending_action = None;
            updated.updated_seq = seq;
            self.grid_strategies.insert(strategy_id, updated);
        }
        Ok(LedgerOutcome::Grid {
            strategy_id,
            revision,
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

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_set_grid_admission_policy(
        &mut self,
        enabled: bool,
        max_grids_per_user: u32,
        max_children_per_grid: u32,
        max_active_grids: u32,
        max_grids_per_symbol: u32,
        max_same_fingerprint: u32,
        max_trigger_bucket: u32,
        max_tp_sl_bucket: u32,
        price_bucket_ticks: u32,
        max_grid_children_per_user: u32,
        max_grid_children_per_symbol: u32,
        reserved_risk_slots: u32,
        entries_enabled: bool,
    ) -> Result<LedgerOutcome, LedgerErrorCode> {
        if max_grids_per_user == 0
            || max_children_per_grid == 0
            || max_active_grids == 0
            || max_grids_per_symbol == 0
            || max_same_fingerprint == 0
            || max_trigger_bucket == 0
            || max_tp_sl_bucket == 0
            || price_bucket_ticks == 0
            || max_grid_children_per_user == 0
            || max_grid_children_per_symbol == 0
        {
            return Err(LedgerErrorCode::GridInvalid);
        }
        self.grid_policy = GridPolicy {
            enabled,
            max_grids_per_user,
            max_children_per_grid,
            max_active_grids,
            max_grids_per_symbol,
            max_same_fingerprint,
            max_trigger_bucket,
            max_tp_sl_bucket,
            price_bucket_ticks,
            max_grid_children_per_user,
            max_grid_children_per_symbol,
            reserved_risk_slots,
            entries_enabled,
        };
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
            .filter(|r| {
                r.target == target
                    && status_from(r.status).is_some_and(|status| !status.is_fenced())
            })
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
            if !effects.is_empty() {
                self.journal_grid_strategy(strategy_id);
                let hint = if fence {
                    crate::grid::FENCE_PAUSE
                } else {
                    crate::grid::FENCE_STOP
                };
                self.apply_grid_status_effects(&effects, &mut record, seq, Some(hint));
                self.maybe_complete_grid_drain(&mut record, seq, true);
                self.grid_strategies.insert(strategy_id, record);
            }
        }
        let users: std::collections::HashSet<UserId> = self
            .grid_strategies
            .values()
            .filter(|record| record.target == target)
            .map(|record| record.owner_user_id)
            .collect();
        for user in users {
            self.prune_terminal_grids_for_user(user);
        }
        Ok(LedgerOutcome::Empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::GRID_ORDER_NAMESPACE;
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
            risk: GridRisk {
                take_profit: Some(SCALE * 130_200 / 100_000),
                stop_loss: Some(SCALE * 129_800 / 100_000),
                range_action: Some(crate::grid::RANGE_ACTION_PAUSE),
                exit_slippage_bps: 50,
            },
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
    fn immediate_create_uses_configured_symbol_id_for_initial_children() {
        let mut state = enabled_state();
        let mut command = create_command(Some(gbpusd_reference()));
        if let LedgerCommand::CreateGrid { symbol_id, .. } = &mut command {
            *symbol_id = 26;
        }
        let response = state.apply(&command);
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        assert_eq!(state.grid_symbol_ids.get(&1).copied(), Some(26));
        let children: Vec<_> = state
            .orders
            .values()
            .filter(|order| state.strategy_holds.get(&order.hold_id) == Some(&1))
            .copied()
            .collect();
        assert_eq!(children.len(), 8);
        assert!(
            children
                .iter()
                .all(|order| order.engine_order.symbol_id == 26),
            "initial ladder must carry the configured engine symbol id"
        );
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn mismatched_symbol_rejection_is_not_dormant_and_legacy_marks_are_repaired() {
        let mut state = enabled_state();
        let mut command = create_command(Some(gbpusd_reference()));
        if let LedgerCommand::CreateGrid { symbol_id, .. } = &mut command {
            *symbol_id = 26;
        }
        assert!(state.apply(&command).is_ok());
        let children: Vec<OrderId> = state
            .orders
            .values()
            .filter(|order| state.strategy_holds.get(&order.hold_id) == Some(&1))
            .map(|order| order.id)
            .collect();
        assert_eq!(children.len(), 8);
        // Simulate the legacy bug: the ladder was built before the symbol map
        // was populated and therefore carried the fallback symbol id 1.
        for order_id in &children {
            state
                .orders
                .get_mut(order_id)
                .unwrap()
                .engine_order
                .symbol_id = 1;
        }
        for order_id in &children {
            let response = state.apply(&LedgerCommand::RejectOrder {
                order_id: *order_id,
            });
            assert!(response.is_ok(), "{response:?}");
        }
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.working_children, 0);
        assert!(
            record.dormant_levels.is_empty(),
            "a wrong-symbol rejection must not look like post-only dormancy: {:?}",
            record.dormant_levels
        );

        // Legacy binaries recorded all levels dormant. Reconcile must clear
        // those marks, fence the empty active grid and allow a fresh resume.
        state.grid_strategies.get_mut(&1).unwrap().dormant_levels = (0..8).collect();
        let reconciled = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert!(
            matches!(
                reconciled.outcome,
                LedgerOutcome::Grid { strategy_id: 1, .. }
            ),
            "{:?}",
            reconciled.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert!(record.dormant_levels.is_empty());
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.working_children, 0);

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-after-symbol-repair".to_string(),
        });
        assert!(
            matches!(resumed.outcome, LedgerOutcome::Grid { strategy_id: 1, .. }),
            "{:?}",
            resumed.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.working_children, 8);
        assert!(record.dormant_levels.is_empty());
        let live: Vec<_> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .copied()
            .collect();
        assert_eq!(live.len(), 8);
        assert!(live.iter().all(|order| order.engine_order.symbol_id == 26));
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn close_fence_places_market_sell_and_completes_with_dust_sweep() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                    external_ref: 9,
                })
                .is_ok()
        );
        let mut command = create_command(Some(gbpusd_reference()));
        if let LedgerCommand::CreateGrid { symbol_id, .. } = &mut command {
            *symbol_id = 26;
        }
        assert!(state.apply(&command).is_ok());
        let base = crate::types::asset_id("GBP");
        let user_before = state.available(7, base);
        let total_base =
            state.strategy_available(7, 1, base) + state.strategy_balance(7, 1, base, Bucket::Held);
        let step = Fixed::from_raw(gbpusd_params().qty_step);
        let sellable = floor_to_step(total_base, step);
        let dust = total_base - sellable;
        assert!(sellable > Fixed::ZERO);
        assert!(
            dust > Fixed::ZERO && dust < step,
            "the fee-buffer remainder is below one lot: {dust}"
        );

        let fence = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_CLOSE,
            reason: reason_code(core_types::StopReason::UserClose),
            client_command_id: "close-1".to_string(),
        });
        assert!(matches!(fence.outcome, LedgerOutcome::Grid { .. }));
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_CLOSE);

        cancel_grid_children(&mut state, 1, 8, 1);
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.working_children, 0);
        assert_eq!(
            record.pending_action.as_ref().map(|pending| pending.kind),
            Some(PENDING_CLOSE)
        );
        let close_orders: Vec<OrderIntent> = state
            .orders
            .values()
            .filter(|order| {
                is_grid_close_order(order.id)
                    && state.strategy_holds.get(&order.hold_id) == Some(&1)
            })
            .copied()
            .collect();
        assert_eq!(close_orders.len(), 1);
        let close = close_orders[0];
        assert_eq!(close.state, OrderState::PendingSubmit);
        assert_eq!(close.side, OrderSide::Sell);
        assert_eq!(close.volume, sellable);
        assert_eq!(close.engine_order.live, OrderType::Market);
        assert_eq!(close.engine_order.side, EngineOrderSide::Sell);
        assert_eq!(close.engine_order.symbol_id, 26);
        assert_eq!(state.strategy_available(7, 1, base), dust);
        assert_eq!(state.strategy_balance(7, 1, base, Bucket::Held), sellable);
        assert_eq!(
            state
                .outbox_traffic_class
                .get(&(close.id, OutboxKind::Submit)),
            Some(&TRAFFIC_RISK)
        );
        assert_eq!(state.validate(), Ok(()));

        let price = gbpusd_reference();
        place_manual(&mut state, 8, 9_000, OrderSide::Buy, price, sellable);
        state.apply(&LedgerCommand::BindOrder {
            order_id: close.id,
            engine_id: 1,
            engine_sequence: 100,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_000,
            engine_id: 1,
            engine_sequence: 101,
        });
        let response = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![crate::types::EngineEvent {
                event_id: matchengine_raft::match_result::EventId {
                    log_index: 200,
                    ordinal: 0,
                },
                kind: crate::types::EngineEventKind::Fill,
                order_sequence: 100,
                counterparty_sequence: Some(101),
                previous_sequence: None,
                side: OrderSide::Sell,
                price,
                volume: sellable,
                notional: Fixed::notional(price, sellable).unwrap(),
                taker_fee: Fixed::ZERO,
                taker_fee_leg: crate::types::FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: crate::types::FeeLeg::Quote,
            }],
        });
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_COMPLETED);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.pending_action, None);
        assert_eq!(record.terminal_seq, Some(state.seq));
        assert_eq!(record.filled_qty, 0);
        // The sub-lot dust was swept back to the parent, leaving the strategy
        // account flat and the ledger balanced.
        assert_eq!(state.strategy_available(7, 1, base), Fixed::ZERO);
        assert_eq!(
            state.strategy_balance(7, 1, base, Bucket::Held),
            Fixed::ZERO
        );
        assert_eq!(state.available(7, base), user_before + dust);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn reconcile_retries_a_stuck_close_drain() {
        let mut state = enabled_state();
        let mut command = create_command(Some(gbpusd_reference()));
        if let LedgerCommand::CreateGrid { symbol_id, .. } = &mut command {
            *symbol_id = 26;
        }
        assert!(state.apply(&command).is_ok());
        let fence = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_CLOSE,
            reason: reason_code(core_types::StopReason::UserClose),
            client_command_id: "close-retry".to_string(),
        });
        assert!(matches!(fence.outcome, LedgerOutcome::Grid { .. }));
        cancel_grid_children(&mut state, 1, 8, 1);
        let close_id = state
            .orders
            .values()
            .find(|order| is_grid_close_order(order.id))
            .map(|order| order.id)
            .expect("close order placed");
        // Model an unfilled market close: bind it and let the engine cancel
        // the remainder, leaving the strategy base balance still unclosed.
        state.apply(&LedgerCommand::BindOrder {
            order_id: close_id,
            engine_id: 1,
            engine_sequence: 100,
        });
        let cancelled = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![crate::types::EngineEvent {
                event_id: matchengine_raft::match_result::EventId {
                    log_index: 200,
                    ordinal: 0,
                },
                kind: crate::types::EngineEventKind::Cancelled,
                order_sequence: 100,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Sell,
                price: Fixed::ZERO,
                volume: Fixed::ZERO,
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: crate::types::FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: crate::types::FeeLeg::Quote,
            }],
        });
        assert!(
            matches!(
                cancelled.outcome,
                LedgerOutcome::Ingested { applied: 1, .. }
            ),
            "{:?}",
            cancelled.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_CLOSE);
        assert_eq!(
            record.pending_action.as_ref().map(|pending| pending.kind),
            Some(PENDING_CLOSE)
        );
        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert!(
            matches!(response.outcome, LedgerOutcome::Grid { strategy_id: 1, .. }),
            "{:?}",
            response.outcome
        );
        assert_eq!(
            state
                .orders
                .values()
                .filter(|order| {
                    is_grid_close_order(order.id)
                        && !order.state.is_terminal()
                        && state.strategy_holds.get(&order.hold_id) == Some(&1)
                })
                .count(),
            1
        );
        assert!(state.grid_strategies[&1].pending_action.is_some());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn reconcile_repairs_an_all_dormant_empty_active_grid() {
        let mut state = enabled_state();
        let mut command = create_command(Some(gbpusd_reference()));
        if let LedgerCommand::CreateGrid { symbol_id, .. } = &mut command {
            *symbol_id = 26;
        }
        assert!(state.apply(&command).is_ok());
        let children: Vec<OrderId> = state
            .orders
            .values()
            .filter(|order| state.strategy_holds.get(&order.hold_id) == Some(&1))
            .map(|order| order.id)
            .collect();
        for order_id in &children {
            let response = state.apply(&LedgerCommand::RejectOrder {
                order_id: *order_id,
            });
            assert!(response.is_ok(), "{response:?}");
        }
        // Simulate the pre-fix snapshot/log replay where these rejections
        // looked like matching-symbol post-only dormancy on every level.
        {
            let record = state.grid_strategies.get_mut(&1).unwrap();
            record.status = STATUS_ACTIVE;
            record.dormant_levels = (0..8).collect();
            record.working_children = 0;
        }
        let reconciled = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert!(
            matches!(
                reconciled.outcome,
                LedgerOutcome::Grid { strategy_id: 1, .. }
            ),
            "{:?}",
            reconciled.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert!(record.dormant_levels.is_empty());
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.working_children, 0);

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-after-all-dormant-repair".to_string(),
        });
        assert!(
            matches!(resumed.outcome, LedgerOutcome::Grid { strategy_id: 1, .. }),
            "{:?}",
            resumed.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.working_children, 8);
        assert!(record.dormant_levels.is_empty());
        assert_eq!(state.validate(), Ok(()));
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
        let history = state.grid_transfers_for(7, 1);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].direction, TRANSFER_ADD);
        assert_eq!(history[1].direction, TRANSFER_TAKE);
        assert!(state.grid_transfers_for(8, 1).is_empty());
        assert!(state.grid_transfers_for(7, 2).is_empty());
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

        let mut ids: Vec<_> = state.orders.keys().copied().collect();
        for id in ids {
            state.apply(&LedgerCommand::CancelIntent { order_id: id });
            state.apply(&LedgerCommand::CancelOrder { order_id: id });
        }
        // Cancelling the last ladder child schedules a market close order for
        // the strategy inventory; cancel that managed close too so this test
        // can exercise the explicit manual pause/resume path.
        ids = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1)
                    && !order.state.is_terminal()
                    && is_grid_close_order(order.id)
            })
            .map(|order| order.id)
            .collect();
        for id in ids {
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

    fn custom_create(
        client_id: &str,
        params: GridParams,
        risk: GridRisk,
        reference: Option<Fixed>,
        trigger: Option<GridTrigger>,
    ) -> LedgerCommand {
        LedgerCommand::CreateGrid {
            client_strategy_id: client_id.to_string(),
            user: 7,
            target: 42,
            symbol_id: 1,
            params,
            risk,
            reference_price: reference,
            trigger,
            created_ts_ms: 100,
        }
    }

    fn admission_policy_command(max_tp_sl_bucket: u32, price_bucket_ticks: u32) -> LedgerCommand {
        LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 10,
            max_same_fingerprint: 10,
            max_trigger_bucket: 10,
            max_tp_sl_bucket,
            price_bucket_ticks,
            max_grid_children_per_user: 100,
            max_grid_children_per_symbol: 100,
            reserved_risk_slots: 2,
            entries_enabled: true,
        }
    }

    fn default_risk() -> GridRisk {
        GridRisk {
            take_profit: Some(SCALE * 130_200 / 100_000),
            stop_loss: Some(SCALE * 129_800 / 100_000),
            range_action: Some(crate::grid::RANGE_ACTION_PAUSE),
            exit_slippage_bps: 50,
        }
    }

    fn place_manual(
        state: &mut LedgerState,
        user: UserId,
        order_id: OrderId,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
    ) {
        let (base, quote) = (crate::types::asset_id("GBP"), crate::types::asset_id("USD"));
        let (hold_asset, hold_amount) = match side {
            OrderSide::Buy => (quote, Fixed::notional(price, volume).unwrap()),
            OrderSide::Sell => (base, volume),
        };
        let mut engine_order = Order::new(
            match side {
                OrderSide::Buy => EngineOrderSide::Buy,
                OrderSide::Sell => EngineOrderSide::Sell,
            },
            price,
            volume,
            0,
        );
        engine_order.symbol_id = 1;
        let response = state.apply(&LedgerCommand::PlaceIntent {
            order_id,
            client_key: order_id,
            user,
            target: 42,
            side,
            base_asset: base,
            quote_asset: quote,
            price,
            volume,
            hold_id: order_id,
            hold_asset,
            hold_amount,
            engine_order,
        });
        assert!(response.is_ok(), "{response:?}");
    }

    fn grid_child_at(
        state: &LedgerState,
        strategy_id: u64,
        side: OrderSide,
        level: u32,
    ) -> OrderIntent {
        state
            .orders
            .values()
            .find(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&strategy_id)
                    && order.side == side
                    && decode_grid_order_id(order.id)
                        .is_some_and(|(_, order_level, _)| order_level == level)
                    && !order.state.is_terminal()
            })
            .copied()
            .expect("grid child at level")
    }

    fn apply_grid_fill_event(
        state: &mut LedgerState,
        sequence: u64,
        counterparty: u64,
        side: OrderSide,
        price: Fixed,
        volume: Fixed,
        fee: Fixed,
    ) -> crate::types::LedgerResponse {
        let event = crate::types::EngineEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: crate::types::EngineEventKind::Fill,
            order_sequence: sequence,
            counterparty_sequence: Some(counterparty),
            previous_sequence: None,
            side,
            price,
            volume,
            notional: Fixed::notional(price, volume).unwrap(),
            taker_fee: fee,
            taker_fee_leg: crate::types::FeeLeg::Base,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: crate::types::FeeLeg::Quote,
        };
        state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![event],
        })
    }

    fn cancel_grid_children(
        state: &mut LedgerState,
        strategy_id: u64,
        count: usize,
        first_sequence: u64,
    ) -> Vec<OrderIntent> {
        let mut children: Vec<OrderIntent> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&strategy_id)
                    && !order.state.is_terminal()
            })
            .copied()
            .collect();
        children.sort_by_key(|order| order.id);
        assert!(children.len() >= count);
        children.truncate(count);
        for (index, child) in children.iter().enumerate() {
            let engine_sequence = first_sequence + index as u64;
            let bound = state.apply(&LedgerCommand::BindOrder {
                order_id: child.id,
                engine_id: 1,
                engine_sequence,
            });
            assert!(matches!(
                bound.outcome,
                LedgerOutcome::Applied { .. } | LedgerOutcome::Intent { .. }
            ));
            let response = state.apply(&LedgerCommand::ApplyEngineEvents {
                target: 42,
                engine_id: 1,
                events: vec![crate::types::EngineEvent {
                    event_id: matchengine_raft::match_result::EventId {
                        log_index: engine_sequence,
                        ordinal: 0,
                    },
                    kind: crate::types::EngineEventKind::Cancelled,
                    order_sequence: engine_sequence,
                    counterparty_sequence: None,
                    previous_sequence: None,
                    side: OrderSide::Buy,
                    price: Fixed::ZERO,
                    volume: Fixed::ZERO,
                    notional: Fixed::ZERO,
                    taker_fee: Fixed::ZERO,
                    taker_fee_leg: crate::types::FeeLeg::Quote,
                    maker_fee: Fixed::ZERO,
                    maker_fee_leg: crate::types::FeeLeg::Quote,
                }],
            });
            assert!(
                matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
                "{response:?}"
            );
        }
        children
    }

    #[test]
    fn fill_settlement_replenishes_opposite_child_with_fee_lot_rounding() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("GBP"),
                    amount: Fixed::from_units(100),
                    external_ref: 9,
                })
                .is_ok()
        );
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        let buy = grid_child_at(&state, 1, OrderSide::Buy, 3);
        let initial_ids: Vec<OrderId> = state.orders.keys().copied().collect();
        let parent_gbp = state.available(7, crate::types::asset_id("GBP"));
        let parent_usd = state.available(7, crate::types::asset_id("USD"));
        let strategy_gbp_before = state.strategy_available(7, 1, crate::types::asset_id("GBP"));
        let sell_price = buy.price;
        place_manual(
            &mut state,
            8,
            9_000,
            OrderSide::Sell,
            sell_price,
            Fixed::from_units(10),
        );
        state.apply(&LedgerCommand::BindOrder {
            order_id: buy.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_000,
            engine_id: 1,
            engine_sequence: 2,
        });
        // Model a legacy snapshot whose persisted allocator lagged behind the
        // retained children. The replenishment must skip their slices instead
        // of reusing slice 1.
        state.grid_strategies.get_mut(&1).unwrap().next_slice = 1;
        let fee = "0.003".parse::<Fixed>().unwrap();
        let response = apply_grid_fill_event(
            &mut state,
            1,
            2,
            OrderSide::Buy,
            sell_price,
            Fixed::from_units(1),
            fee,
        );
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        assert_eq!(
            state.order(buy.id).unwrap().state,
            OrderState::PartiallyFilled
        );
        // One filled slice creates one opposite child at the next level even
        // while the source child keeps its unfilled remainder working.
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.working_children, 9);
        let created: Vec<OrderIntent> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1)
                    && !initial_ids.contains(&order.id)
            })
            .copied()
            .collect();
        assert_eq!(created.len(), 1, "{created:?}");
        let child = created[0];
        assert_eq!(child.side, OrderSide::Sell);
        let (_, child_level, child_slice) = decode_grid_order_id(child.id).unwrap();
        assert_eq!(child_level, 4);
        assert_eq!(child_slice, 9);
        assert_eq!(record.next_slice, 10);
        assert_eq!(child.volume, "0.99".parse::<Fixed>().unwrap());
        let target_price = state.grid_core_state(&record).unwrap().levels[4].price;
        assert_eq!(child.price, Fixed::from_raw(target_price.raw()));
        assert_eq!(
            state.strategy_available(7, 1, crate::types::asset_id("GBP")),
            strategy_gbp_before + "0.997".parse::<Fixed>().unwrap()
                - "0.99".parse::<Fixed>().unwrap()
        );
        assert_eq!(
            state.balance(
                AccountOwner::Strategy {
                    user: 7,
                    strategy_id: 1
                },
                crate::types::asset_id("GBP"),
                Bucket::Held
            ),
            "31.75".parse::<Fixed>().unwrap()
        );
        assert_eq!(
            state.available(7, crate::types::asset_id("GBP")),
            parent_gbp
        );
        assert_eq!(
            state.available(7, crate::types::asset_id("USD")),
            parent_usd
        );
        assert_eq!(state.validate(), Ok(()));
        let restored = LedgerState::from_canonical(state.canonical());
        assert_eq!(restored.state_hash().unwrap(), state.state_hash().unwrap());
        restored.validate().unwrap();

        // Replaying the same engine event is a no-op and never duplicates the
        // opposite child.
        let orders_before = state.orders.len();
        let replay = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![crate::types::EngineEvent {
                event_id: matchengine_raft::match_result::EventId {
                    log_index: 1,
                    ordinal: 0,
                },
                kind: crate::types::EngineEventKind::Fill,
                order_sequence: 1,
                counterparty_sequence: Some(2),
                previous_sequence: None,
                side: OrderSide::Buy,
                price: sell_price,
                volume: Fixed::from_units(1),
                notional: Fixed::notional(sell_price, Fixed::from_units(1)).unwrap(),
                taker_fee: fee,
                taker_fee_leg: crate::types::FeeLeg::Base,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: crate::types::FeeLeg::Quote,
            }],
        });
        assert!(matches!(
            replay.outcome,
            LedgerOutcome::Ingested { skipped: 1, .. }
        ));
        assert_eq!(state.orders.len(), orders_before);
    }

    #[test]
    fn post_only_rejection_marks_level_dormant_and_managed_cancel_amend_are_refused() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let buy = grid_child_at(&state, 1, OrderSide::Buy, 0);
        let response = state.apply(&LedgerCommand::RejectOrder { order_id: buy.id });
        assert!(response.is_ok(), "{response:?}");
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.working_children, 7);
        assert_eq!(record.dormant_levels, vec![0]);
        assert!(state.order(buy.id).unwrap().state == OrderState::Rejected);
        assert!(!state.holds.contains_key(&buy.hold_id));

        let other = grid_child_at(&state, 1, OrderSide::Sell, 7);
        assert_eq!(
            state
                .apply(&LedgerCommand::CancelIntent { order_id: other.id })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridManagedOrder
            }
        );
        assert_eq!(
            state
                .apply(&LedgerCommand::AmendIntent {
                    order_id: other.id,
                    new_price: other.price,
                    new_volume: other.volume,
                    new_hold_amount: other.hold_amount,
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridManagedOrder
            }
        );
        assert!(matches!(
            state
                .apply(&LedgerCommand::ReconcileGridChildren {
                    user: 7,
                    strategy_id: 1,
                })
                .outcome,
            LedgerOutcome::Grid { strategy_id: 1, .. }
        ));
        assert_eq!(
            state.grid_strategies.get(&1).unwrap().dormant_levels,
            vec![0]
        );
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn external_child_cancel_fences_and_drains_to_paused_after_terminal_reconciliation() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let child = grid_child_at(&state, 1, OrderSide::Buy, 2);
        state.apply(&LedgerCommand::BindOrder {
            order_id: child.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        let response = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![crate::types::EngineEvent {
                event_id: matchengine_raft::match_result::EventId {
                    log_index: 1,
                    ordinal: 0,
                },
                kind: crate::types::EngineEventKind::Cancelled,
                order_sequence: 1,
                counterparty_sequence: None,
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::ZERO,
                volume: Fixed::ZERO,
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                taker_fee_leg: crate::types::FeeLeg::Quote,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: crate::types::FeeLeg::Quote,
            }],
        });
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_PAUSE);
        assert_eq!(record.working_children, 7);
        assert_eq!(
            record.pending_action.unwrap().kind,
            crate::grid::PENDING_CHILD_MISSING
        );
        assert_eq!(
            record.halt_reason,
            Some(reason_code(core_types::StopReason::ChildMissing))
        );
        let cancels: Vec<_> = state
            .outbox
            .iter()
            .filter(|((order_id, kind), record)| {
                *kind == OutboxKind::Cancel
                    && record.state == OutboxState::Pending
                    && state
                        .order(*order_id)
                        .is_some_and(|order| !order.state.is_terminal())
            })
            .collect();
        assert_eq!(cancels.len(), 7);
        assert!(cancels.iter().all(|(key, _)| {
            state.outbox_traffic_class.get(key) == Some(&crate::grid::TRAFFIC_RISK)
        }));
        let remaining: Vec<OrderId> = state
            .orders
            .iter()
            .filter(|(_, order)| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .map(|(id, _)| *id)
            .collect();
        for order_id in remaining {
            assert!(
                state
                    .apply(&LedgerCommand::CancelOrder { order_id })
                    .is_ok()
            );
        }
        let drained = state.grid_strategies.get(&1).unwrap();
        assert_eq!(drained.status, STATUS_PAUSED);
        assert_eq!(drained.working_children, 0);
        assert_eq!(drained.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(drained.cancelled_qty, SCALE * 769 / 100 * 8);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_reconcile_repairs_fully_cancelled_children_and_is_idempotent() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let baseline = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(baseline.working_children, 8);
        let cancelled = cancel_grid_children(&mut state, 1, 8, 1);
        let expected_cancelled_qty = state.grid_strategies.get(&1).unwrap().cancelled_qty;
        // Recreate the pre-reconciliation record: the orders are terminal,
        // but the grid still carries its activation counters and no fence.
        state.grid_strategies.insert(1, baseline.clone());

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: baseline.revision + 1
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.working_children, 0);
        assert_eq!(record.cancelled_qty, expected_cancelled_qty);
        assert_eq!(record.pending_action, None);
        assert_eq!(record.halt_reason, None);
        assert_eq!(
            record.stop_reason,
            Some(reason_code(core_types::StopReason::ChildMissing))
        );
        assert_eq!(record.updated_seq, state.seq);
        assert!(cancelled.iter().all(|child| {
            state
                .orders
                .get(&child.id)
                .is_some_and(|order| order.state == OrderState::Cancelled)
        }));
        assert_eq!(state.orders.len(), 8);
        assert_eq!(state.validate(), Ok(()));

        let revision = record.revision;
        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision
            }
        );
        assert_eq!(state.grid_strategies.get(&1).unwrap(), &record);
        assert_eq!(
            state
                .apply(&LedgerCommand::ReconcileGridChildren {
                    user: 8,
                    strategy_id: 1,
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridInvalid
            }
        );

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-after-reconcile".to_string(),
        });
        assert_eq!(
            resumed.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: baseline.revision + 2
            }
        );
        let resumed = state.grid_strategies.get(&1).unwrap();
        assert_eq!(resumed.status, STATUS_ACTIVE);
        assert_eq!(resumed.working_children, 8);
        assert_eq!(resumed.pending_action, None);
        assert_eq!(resumed.halt_reason, None);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_reconcile_fences_partial_loss_and_acknowledges_after_drain() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let baseline = state.grid_strategies.get(&1).unwrap().clone();
        let cancelled = cancel_grid_children(&mut state, 1, 3, 1);
        state.grid_strategies.insert(1, baseline.clone());

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: baseline.revision + 1
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_PAUSE);
        assert_eq!(record.working_children, 5);
        let pending = record.pending_action.expect("child-missing pending");
        assert_eq!(pending.kind, PENDING_CHILD_MISSING);
        assert_eq!(pending.revision, baseline.revision);
        assert_eq!(
            pending.level,
            decode_grid_order_id(cancelled[0].id).map(|(_, level, _)| level)
        );
        assert_eq!(pending.side, Some(pending_side_code(cancelled[0].side)));
        assert_eq!(pending.qty, cancelled[0].volume.raw());
        assert_eq!(pending.price, cancelled[0].price.raw());
        let queued_cancels = state
            .outbox
            .iter()
            .filter(|((order_id, kind), outbox)| {
                *kind == OutboxKind::Cancel
                    && outbox.state == OutboxState::Pending
                    && state
                        .orders
                        .get(order_id)
                        .is_some_and(|order| !order.state.is_terminal())
            })
            .count();
        assert_eq!(queued_cancels, 5);

        let remaining = cancel_grid_children(&mut state, 1, 5, 4);
        assert_eq!(remaining.len(), 5);
        let drained = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(drained.status, STATUS_PAUSED);
        assert_eq!(drained.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(drained.working_children, 0);
        assert_eq!(
            drained.pending_action.as_ref().map(|pending| pending.kind),
            Some(PENDING_CHILD_MISSING)
        );
        assert_eq!(
            drained.halt_reason,
            Some(reason_code(core_types::StopReason::ChildMissing))
        );

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: drained.revision
            }
        );
        let acknowledged = state.grid_strategies.get(&1).unwrap();
        assert_eq!(acknowledged.status, STATUS_PAUSED);
        assert_eq!(acknowledged.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(acknowledged.working_children, 0);
        assert_eq!(acknowledged.pending_action, None);
        assert_eq!(acknowledged.halt_reason, None);
        assert_eq!(acknowledged.revision, drained.revision);
        assert_eq!(acknowledged.updated_seq, state.seq);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_reconcile_repairs_undercount_without_fencing() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let baseline = state.grid_strategies.get(&1).unwrap().clone();
        state.grid_strategies.get_mut(&1).unwrap().working_children = 0;

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: baseline.revision
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.working_children, baseline.working_children);
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.pending_action, None);
        assert_eq!(record.revision, baseline.revision);
        assert!(
            state
                .outbox
                .keys()
                .all(|(_, kind)| *kind != OutboxKind::Cancel)
        );
        assert_eq!(state.validate(), Ok(()));

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: baseline.revision
            }
        );
        assert_eq!(state.grid_strategies.get(&1).unwrap(), &record);
    }

    #[test]
    fn grid_child_reconcile_completes_legacy_stopping_drain() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let fence = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_STOP,
            reason: reason_code(core_types::StopReason::UserStop),
            client_command_id: "stop-stale-drain".to_string(),
        });
        assert!(matches!(fence.outcome, LedgerOutcome::Grid { .. }));
        let stopping = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(stopping.status, STATUS_STOPPING);
        assert_eq!(stopping.working_children, 8);
        let cancelled = cancel_grid_children(&mut state, 1, 8, 1);
        let expected_cancelled_qty = state.grid_strategies.get(&1).unwrap().cancelled_qty;
        // The current event path would already have stopped this grid. Put
        // back the post-fence record while keeping the terminal children.
        state.grid_strategies.insert(1, stopping.clone());

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: stopping.revision
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPED);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.working_children, 0);
        assert_eq!(record.cancelled_qty, expected_cancelled_qty);
        assert_eq!(record.pending_action, None);
        assert_eq!(record.halt_reason, None);
        assert_eq!(record.terminal_seq, Some(state.seq));
        assert!(cancelled.iter().all(|child| {
            state
                .orders
                .get(&child.id)
                .is_some_and(|order| order.state == OrderState::Cancelled)
        }));
        assert_eq!(state.validate(), Ok(()));

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: stopping.revision
            }
        );
        assert_eq!(state.grid_strategies.get(&1).unwrap(), &record);
    }

    #[test]
    fn grid_child_reconcile_repairs_failed_legacy_resume_and_advances_next_slice() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let baseline = state.grid_strategies.get(&1).unwrap().clone();
        cancel_grid_children(&mut state, 1, 8, 1);
        let expected_cancelled_qty = state.grid_strategies.get(&1).unwrap().cancelled_qty;
        let mut stale = baseline.clone();
        stale.status = STATUS_ACTIVE;
        stale.fence_target = crate::grid::FENCE_NONE;
        stale.stop_reason = Some(reason_code(core_types::StopReason::Resumed));
        stale.halt_reason = None;
        stale.pending_action = None;
        stale.revision = baseline.revision + 5;
        stale.working_children = 0;
        stale.next_slice = 1;
        stale.cancelled_qty = expected_cancelled_qty;
        stale.updated_seq = state.seq;
        state.grid_strategies.insert(1, stale.clone());
        assert_eq!(state.next_grid_child_slice(1, 1), 9);

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: stale.revision + 1
            }
        );
        let repaired = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(repaired.status, STATUS_PAUSED);
        assert_eq!(repaired.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(repaired.working_children, 0);
        assert_eq!(repaired.next_slice, 9);
        assert_eq!(repaired.cancelled_qty, expected_cancelled_qty);
        assert_eq!(repaired.pending_action, None);
        assert_eq!(repaired.halt_reason, None);

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-after-slice-repair".to_string(),
        });
        assert_eq!(
            resumed.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: stale.revision + 2
            }
        );
        let resumed = state.grid_strategies.get(&1).unwrap();
        assert_eq!(resumed.status, STATUS_ACTIVE);
        assert_eq!(resumed.working_children, 8);
        assert_eq!(resumed.next_slice, 17);
        let mut working_slices: Vec<u32> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .filter_map(|order| decode_grid_order_id(order.id).map(|(_, _, slice)| slice))
            .collect();
        working_slices.sort_unstable();
        assert_eq!(working_slices, (9..=16).collect::<Vec<_>>());
        assert_eq!(state.orders.len(), 16);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_reconcile_detects_missing_child_when_counts_match() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let baseline = state.grid_strategies.get(&1).unwrap().clone();
        let cancelled = cancel_grid_children(&mut state, 1, 1, 1);
        let current_revision = state.grid_strategies.get(&1).unwrap().revision;
        let mut stale = baseline.clone();
        stale.status = STATUS_ACTIVE;
        stale.fence_target = crate::grid::FENCE_NONE;
        stale.pending_action = None;
        stale.halt_reason = None;
        stale.revision = current_revision;
        stale.working_children = 7;
        stale.updated_seq = state.seq;
        state.grid_strategies.insert(1, stale.clone());
        let remaining_ids: Vec<OrderId> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .map(|order| order.id)
            .collect();
        for order_id in remaining_ids {
            state.orders.get_mut(&order_id).unwrap().cancel_pending = false;
        }
        state
            .outbox
            .retain(|(_, kind), _| *kind != OutboxKind::Cancel);
        state
            .outbox_traffic_class
            .retain(|(_, kind), _| *kind != OutboxKind::Cancel);

        let response = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: stale.revision + 1
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_PAUSE);
        assert_eq!(record.working_children, 7);
        let pending = record.pending_action.expect("child-missing pending");
        assert_eq!(pending.kind, PENDING_CHILD_MISSING);
        assert_eq!(
            pending.level,
            decode_grid_order_id(cancelled[0].id).map(|(_, level, _)| level)
        );
        let queued_cancels = state
            .outbox
            .iter()
            .filter(|((order_id, kind), outbox)| {
                *kind == OutboxKind::Cancel
                    && outbox.state == OutboxState::Pending
                    && state
                        .orders
                        .get(order_id)
                        .is_some_and(|order| !order.state.is_terminal())
            })
            .count();
        assert_eq!(queued_cancels, 7);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_slice_scan_skips_legacy_duplicate_slices() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let children: Vec<OrderIntent> = state
            .orders
            .values()
            .filter(|order| state.strategy_holds.get(&order.hold_id) == Some(&1))
            .copied()
            .collect();
        assert_eq!(children.len(), 8);
        for child in &children {
            state.orders.remove(&child.id);
        }
        for child in children {
            let (_, level, _) = decode_grid_order_id(child.id).expect("grid child id");
            let order_id = grid_order_id(1, level, 1);
            let hold_id = grid_hold_id(1, level, 1);
            state.strategy_holds.remove(&child.hold_id);
            let mut legacy = child;
            legacy.id = order_id;
            legacy.hold_id = hold_id;
            legacy.engine_order.id = order_id as u64;
            state.orders.insert(order_id, legacy);
            state.strategy_holds.insert(hold_id, 1);
        }
        assert_eq!(state.next_grid_child_slice(1, 1), 2);
    }

    #[test]
    fn grid_managed_cancel_of_pending_child_does_not_mark_level_dormant() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let child = grid_child_at(&state, 1, OrderSide::Buy, 0);
        let fence = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_PAUSE,
            reason: reason_code(core_types::StopReason::UserPause),
            client_command_id: "pause-pending-child".to_string(),
        });
        assert!(matches!(fence.outcome, LedgerOutcome::Grid { .. }));
        assert!(state.order(child.id).unwrap().cancel_pending);

        let rejected = state.apply(&LedgerCommand::RejectOrder { order_id: child.id });
        assert!(rejected.is_ok(), "{rejected:?}");
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.working_children, 7);
        assert!(!record.dormant_levels.contains(&0));
        assert!(state.outbox.contains_key(&(child.id, OutboxKind::Cancel)));
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_child_reconcile_clears_managed_cancel_dormancy() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let fence = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_PAUSE,
            reason: reason_code(core_types::StopReason::UserPause),
            client_command_id: "pause-before-dormant-repair".to_string(),
        });
        assert!(matches!(fence.outcome, LedgerOutcome::Grid { .. }));
        let children: Vec<OrderIntent> = state
            .orders
            .values()
            .filter(|order| state.strategy_holds.get(&order.hold_id) == Some(&1))
            .copied()
            .collect();
        for child in children {
            assert!(state.order(child.id).unwrap().cancel_pending);
            let rejected = state.apply(&LedgerCommand::RejectOrder { order_id: child.id });
            assert!(rejected.is_ok(), "{rejected:?}");
        }
        let mut paused = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(paused.status, STATUS_PAUSED);
        assert_eq!(paused.working_children, 0);
        assert!(paused.dormant_levels.is_empty());
        // Recreate the legacy marks produced before managed cancellations were
        // excluded from the post-only dormancy rule.
        paused.dormant_levels = vec![4, 5, 6, 7];
        state.grid_strategies.insert(1, paused.clone());

        let repaired = state.apply(&LedgerCommand::ReconcileGridChildren {
            user: 7,
            strategy_id: 1,
        });
        assert_eq!(
            repaired.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: paused.revision
            }
        );
        let repaired_record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(repaired_record.status, STATUS_PAUSED);
        assert!(repaired_record.dormant_levels.is_empty());

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-after-dormant-repair".to_string(),
        });
        assert_eq!(
            resumed.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: paused.revision + 1
            }
        );
        let resumed = state.grid_strategies.get(&1).unwrap();
        assert_eq!(resumed.status, STATUS_ACTIVE);
        assert_eq!(resumed.working_children, 8);
        assert!(resumed.dormant_levels.is_empty());
        let mut working_slices: Vec<u32> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .filter_map(|order| decode_grid_order_id(order.id).map(|(_, _, slice)| slice))
            .collect();
        working_slices.sort_unstable();
        assert_eq!(working_slices, (9..=16).collect::<Vec<_>>());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn replenishment_over_order_budget_records_pending_action_and_fences() {
        let mut state = enabled_state();
        state.apply(&LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 100,
            max_same_fingerprint: 32,
            max_trigger_bucket: 64,
            max_tp_sl_bucket: 64,
            price_bucket_ticks: 100,
            max_grid_children_per_user: 8,
            max_grid_children_per_symbol: 100,
            reserved_risk_slots: 8,
            entries_enabled: true,
        });
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("GBP"),
                    amount: Fixed::from_units(100),
                    external_ref: 9,
                })
                .is_ok()
        );
        state.apply(&create_command(Some(gbpusd_reference())));
        let buy = grid_child_at(&state, 1, OrderSide::Buy, 3);
        let price = buy.price;
        place_manual(
            &mut state,
            8,
            9_000,
            OrderSide::Sell,
            price,
            Fixed::from_units(10),
        );
        state.apply(&LedgerCommand::BindOrder {
            order_id: buy.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_000,
            engine_id: 1,
            engine_sequence: 2,
        });
        let response = apply_grid_fill_event(
            &mut state,
            1,
            2,
            OrderSide::Buy,
            price,
            Fixed::from_units(1),
            Fixed::ZERO,
        );
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_PAUSE);
        let pending = record.pending_action.unwrap();
        assert_eq!(pending.kind, crate::grid::PENDING_REPLENISHMENT);
        assert_eq!(
            pending.reason,
            reason_code(core_types::StopReason::OrderLimitBacklog)
        );
        assert_eq!(record.halt_reason, Some(pending.reason));
        assert_eq!(pending.level, Some(4));
        assert_eq!(pending.side, Some(0));
        assert_eq!(pending.qty, Fixed::from_units(1).raw());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn opposite_side_replenishment_fill_stays_active_and_replenishes() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("GBP"),
                    amount: Fixed::from_units(100),
                    external_ref: 60,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("USD"),
                    amount: Fixed::from_units(100),
                    external_ref: 61,
                })
                .is_ok()
        );
        state.apply(&create_command(Some(gbpusd_reference())));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        let core = state.grid_core_state(&record).unwrap();
        assert_eq!(core.levels[2].side, core_types::Side::Buy);
        // Fill a level-2 buy child; this creates a sell at level 3 even though
        // level 3's initial side is buy.
        let buy = grid_child_at(&state, 1, OrderSide::Buy, 2);
        place_manual(
            &mut state,
            8,
            9_100,
            OrderSide::Sell,
            buy.price,
            Fixed::from_units(2),
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: buy.id,
                    engine_id: 1,
                    engine_sequence: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: 9_100,
                    engine_id: 1,
                    engine_sequence: 2,
                })
                .is_ok()
        );
        let first = apply_grid_fill_event(
            &mut state,
            1,
            2,
            OrderSide::Buy,
            buy.price,
            Fixed::from_units(1),
            Fixed::ZERO,
        );
        assert!(matches!(
            first.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        let core = state.grid_core_state(&record).unwrap();
        assert_eq!(core.levels[3].side, core_types::Side::Buy);
        let sell = grid_child_at(&state, 1, OrderSide::Sell, 3);
        assert_eq!(sell.volume, Fixed::from_units(1));
        let order_count = state.orders.len();

        place_manual(
            &mut state,
            8,
            9_101,
            OrderSide::Buy,
            sell.price,
            Fixed::from_units(1),
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: sell.id,
                    engine_id: 1,
                    engine_sequence: 3,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: 9_101,
                    engine_id: 1,
                    engine_sequence: 4,
                })
                .is_ok()
        );
        let second = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![crate::types::EngineEvent {
                event_id: matchengine_raft::match_result::EventId {
                    log_index: 2,
                    ordinal: 0,
                },
                kind: crate::types::EngineEventKind::Fill,
                order_sequence: 3,
                counterparty_sequence: Some(4),
                previous_sequence: None,
                side: OrderSide::Sell,
                price: sell.price,
                volume: Fixed::from_units(1),
                notional: Fixed::notional(sell.price, Fixed::from_units(1)).unwrap(),
                taker_fee: Fixed::ZERO,
                taker_fee_leg: crate::types::FeeLeg::Base,
                maker_fee: Fixed::ZERO,
                maker_fee_leg: crate::types::FeeLeg::Quote,
            }],
        });
        assert!(matches!(
            second.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert!(record.pending_action.is_none());
        assert!(record.dormant_levels.is_empty());
        // One manual counterparty order plus one replenished child.
        assert_eq!(state.orders.len(), order_count + 2);
        assert_eq!(state.order(sell.id).unwrap().state, OrderState::Filled);
        assert!(state.orders.values().any(|order| {
            !order.state.is_terminal()
                && state.strategy_holds.get(&order.hold_id) == Some(&1)
                && order.side == OrderSide::Buy
                && order.volume == Fixed::from_units(1)
                && decode_grid_order_id(order.id).is_some_and(|(_, level, _)| level == 2)
        }));
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn replenishment_at_dormant_level_clears_mark_and_places_child() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let dormant = grid_child_at(&state, 1, OrderSide::Buy, 3);
        let rejected = state.apply(&LedgerCommand::RejectOrder {
            order_id: dormant.id,
        });
        assert!(rejected.is_ok(), "{rejected:?}");
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.dormant_levels, vec![3]);
        assert_eq!(record.working_children, 7);

        let sell = grid_child_at(&state, 1, OrderSide::Sell, 4);
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("USD"),
                    amount: Fixed::from_units(100),
                    external_ref: 50,
                })
                .is_ok()
        );
        place_manual(
            &mut state,
            8,
            9_001,
            OrderSide::Buy,
            sell.price,
            Fixed::from_units(1),
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: sell.id,
                    engine_id: 1,
                    engine_sequence: 1,
                })
                .is_ok()
        );
        assert!(
            state
                .apply(&LedgerCommand::BindOrder {
                    order_id: 9_001,
                    engine_id: 1,
                    engine_sequence: 2,
                })
                .is_ok()
        );
        let response = apply_grid_fill_event(
            &mut state,
            1,
            2,
            OrderSide::Sell,
            sell.price,
            Fixed::from_units(1),
            Fixed::ZERO,
        );
        assert!(matches!(
            response.outcome,
            LedgerOutcome::Ingested { applied: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert!(record.pending_action.is_none());
        assert!(record.dormant_levels.is_empty());
        assert!(state.orders.values().any(|order| {
            !order.state.is_terminal()
                && state.strategy_holds.get(&order.hold_id) == Some(&1)
                && order.side == OrderSide::Buy
                && decode_grid_order_id(order.id).is_some_and(|(_, level, _)| level == 3)
        }));
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn resume_clears_stale_dormant_mark_and_rebuilds_full_ladder() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let dormant = grid_child_at(&state, 1, OrderSide::Buy, 0);
        assert!(
            state
                .apply(&LedgerCommand::RejectOrder {
                    order_id: dormant.id,
                })
                .is_ok()
        );
        assert_eq!(
            state.grid_strategies.get(&1).unwrap().dormant_levels,
            vec![0]
        );

        assert!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 1,
                    fence_target: crate::grid::FENCE_PAUSE,
                    reason: reason_code(core_types::StopReason::UserPause),
                    client_command_id: "pause-before-dormant-resume".to_string(),
                })
                .is_ok()
        );
        let claim = state.apply(&LedgerCommand::ClaimOutbox {
            worker: 1,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 100,
            targets: Vec::new(),
        });
        assert!(claim.records.is_empty());
        let paused = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(paused.status, STATUS_PAUSED);
        assert_eq!(paused.working_children, 0);
        assert_eq!(paused.dormant_levels, vec![0]);

        let resumed = state.apply(&LedgerCommand::ResumeGrid {
            user: 7,
            strategy_id: 1,
            client_command_id: "resume-clears-dormant".to_string(),
        });
        assert!(matches!(
            resumed.outcome,
            LedgerOutcome::Grid { strategy_id: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_ACTIVE);
        assert_eq!(record.working_children, 8);
        assert!(record.dormant_levels.is_empty());
        assert!(record.pending_action.is_none());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn add_funds_and_stop_clear_pending_replenishment_after_halt_overwrite() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        assert!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 1,
                    fence_target: crate::grid::FENCE_PAUSE,
                    reason: reason_code(core_types::StopReason::UserPause),
                    client_command_id: "pause-before-pending-cleanup".to_string(),
                })
                .is_ok()
        );
        let claim = state.apply(&LedgerCommand::ClaimOutbox {
            worker: 1,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 100,
            targets: Vec::new(),
        });
        assert!(claim.records.is_empty());

        let make_pending = |state: &mut LedgerState| {
            let mut record = state.grid_strategies.get(&1).unwrap().clone();
            record.halt_reason = None;
            record.pending_action = Some(GridPendingAction {
                key: 1,
                kind: PENDING_REPLENISHMENT,
                reason: reason_code(core_types::StopReason::RiskReplenishBlocked),
                revision: record.revision,
                level: Some(3),
                side: Some(1),
                qty: Fixed::from_units(1).raw(),
                price: 1,
                fill_seq: 1,
            });
            state.grid_strategies.insert(1, record);
        };

        make_pending(&mut state);
        let add = state.apply(&LedgerCommand::TransferStrategyFund {
            user: 7,
            strategy_id: 1,
            direction: TRANSFER_ADD,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(10),
            client_transfer_id: "funds-clear-pending".to_string(),
            expected_revision: None,
        });
        assert!(matches!(
            add.outcome,
            LedgerOutcome::Grid { strategy_id: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.halt_reason, None);
        assert!(record.pending_action.is_none());

        make_pending(&mut state);
        let stopped = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_STOP,
            reason: reason_code(core_types::StopReason::UserStop),
            client_command_id: "stop-clears-pending".to_string(),
        });
        assert!(matches!(
            stopped.outcome,
            LedgerOutcome::Grid { strategy_id: 1, .. }
        ));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPED);
        assert!(record.pending_action.is_none());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn fenced_unbound_submits_retire_on_claim_and_drain_to_paused() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        assert!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 1,
                    fence_target: crate::grid::FENCE_PAUSE,
                    reason: reason_code(core_types::StopReason::UserPause),
                    client_command_id: "pause-1".to_string(),
                })
                .is_ok()
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_STOPPING);
        assert_eq!(state.grid_strategies[&1].working_children, 8);
        let claim = state.apply(&LedgerCommand::ClaimOutbox {
            worker: 1,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 100,
            targets: Vec::new(),
        });
        assert!(claim.records.is_empty());
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.working_children, 0);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert!(
            state
                .strategy_holds
                .keys()
                .all(|hold_id| !state.holds.contains_key(hold_id))
        );
        state.validate().unwrap();
    }

    #[test]
    fn grid_fill_and_replenishment_roll_back_with_an_invalid_engine_page() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("GBP"),
                    amount: Fixed::from_units(100),
                    external_ref: 9,
                })
                .is_ok()
        );
        state.apply(&create_command(Some(gbpusd_reference())));
        let buy = grid_child_at(&state, 1, OrderSide::Buy, 3);
        place_manual(
            &mut state,
            8,
            9_000,
            OrderSide::Sell,
            buy.price,
            Fixed::from_units(10),
        );
        state.apply(&LedgerCommand::BindOrder {
            order_id: buy.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_000,
            engine_id: 1,
            engine_sequence: 2,
        });
        let before_canonical = state.canonical();
        let orders_before = state.orders.len();
        let record_before = state.grid_strategies.get(&1).unwrap().clone();
        let fee = "0.003".parse::<Fixed>().unwrap();
        let valid = crate::types::EngineEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: crate::types::EngineEventKind::Fill,
            order_sequence: 1,
            counterparty_sequence: Some(2),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: buy.price,
            volume: Fixed::from_units(1),
            notional: Fixed::notional(buy.price, Fixed::from_units(1)).unwrap(),
            taker_fee: fee,
            taker_fee_leg: crate::types::FeeLeg::Base,
            maker_fee: Fixed::ZERO,
            maker_fee_leg: crate::types::FeeLeg::Quote,
        };
        let invalid = crate::types::EngineEvent {
            event_id: matchengine_raft::match_result::EventId {
                log_index: 2,
                ordinal: 0,
            },
            order_sequence: 999,
            ..valid
        };
        let response = state.apply(&LedgerCommand::ApplyEngineEvents {
            target: 42,
            engine_id: 1,
            events: vec![valid, invalid],
        });
        assert_eq!(
            response.outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::UnknownSequence
            }
        );
        let mut after_canonical = state.canonical();
        assert_eq!(after_canonical.seq, before_canonical.seq + 1);
        after_canonical.seq = before_canonical.seq;
        assert_eq!(
            postcard::to_allocvec(&after_canonical).unwrap(),
            postcard::to_allocvec(&before_canonical).unwrap()
        );
        assert_eq!(state.orders.len(), orders_before);
        let record_after = state.grid_strategies.get(&1).unwrap();
        assert_eq!(
            record_after.working_children,
            record_before.working_children
        );
        assert_eq!(record_after.filled_qty, record_before.filled_qty);
        assert_eq!(record_after.next_slice, record_before.next_slice);
        state.validate().unwrap();
    }

    #[test]
    fn admission_caps_budget_and_traffic_classes_are_replicated() {
        let mut state = enabled_state();
        state.apply(&LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 10,
            max_same_fingerprint: 1,
            max_trigger_bucket: 1,
            max_tp_sl_bucket: 10,
            price_bucket_ticks: 1_000,
            max_grid_children_per_user: 20,
            max_grid_children_per_symbol: 20,
            reserved_risk_slots: 2,
            entries_enabled: true,
        });
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        // Same config fingerprint exceeds max_same_fingerprint=1.
        assert_eq!(
            state
                .apply(&custom_create(
                    "grid-same",
                    gbpusd_params(),
                    default_risk(),
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );
        // A different config still fits the fingerprint cap, but the first
        // symbol cap and order-count budget are enforced.
        let mut other = gbpusd_params();
        other.grid_count = 6;
        assert!(
            state
                .apply(&LedgerCommand::SetGridAdmissionPolicy {
                    enabled: true,
                    max_grids_per_user: 10,
                    max_children_per_grid: 8,
                    max_active_grids: 100,
                    max_grids_per_symbol: 10,
                    max_same_fingerprint: 10,
                    max_trigger_bucket: 10,
                    max_tp_sl_bucket: 10,
                    price_bucket_ticks: 1_000,
                    max_grid_children_per_user: 8,
                    max_grid_children_per_symbol: 20,
                    reserved_risk_slots: 2,
                    entries_enabled: true,
                })
                .is_ok()
        );
        assert_eq!(
            state
                .apply(&custom_create(
                    "grid-budget",
                    other,
                    default_risk(),
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridLimit
            }
        );

        // Outbox claim reserves slots for non-grid traffic and prioritizes it.
        place_manual(
            &mut state,
            7,
            9_500,
            OrderSide::Sell,
            gbpusd_reference(),
            "0.10".parse::<Fixed>().unwrap(),
        );
        let claim = state.apply(&LedgerCommand::ClaimOutbox {
            worker: 1,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 4,
            targets: Vec::new(),
        });
        assert_eq!(claim.records.len(), 3);
        assert_eq!(claim.records[0].order_id, 9_500);
        assert!(claim.records[1..].iter().all(|record| {
            state
                .outbox_traffic_class
                .get(&(record.order_id, record.kind))
                == Some(&crate::grid::TRAFFIC_GRID_LADDER)
        }));

        // Armed-trigger bucket cap.
        let mut armed_params = gbpusd_params();
        armed_params.grid_count = 5;
        let trigger = GridTrigger {
            price: SCALE * 129_500 / 100_000,
            direction: crate::grid::TRIGGER_ABOVE,
        };
        state.apply(&LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 10,
            max_same_fingerprint: 10,
            max_trigger_bucket: 1,
            max_tp_sl_bucket: 10,
            price_bucket_ticks: 1_000,
            max_grid_children_per_user: 20,
            max_grid_children_per_symbol: 20,
            reserved_risk_slots: 2,
            entries_enabled: true,
        });
        assert!(
            state
                .apply(&custom_create(
                    "armed-a",
                    armed_params.clone(),
                    default_risk(),
                    None,
                    Some(trigger),
                ))
                .is_ok()
        );
        let mut armed_params_b = armed_params;
        armed_params_b.grid_count = 4;
        assert_eq!(
            state
                .apply(&custom_create(
                    "armed-b",
                    armed_params_b,
                    default_risk(),
                    None,
                    Some(trigger),
                ))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );
    }

    #[test]
    fn fencing_drained_paused_grid_stops_immediately() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        assert!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 1,
                    fence_target: crate::grid::FENCE_PAUSE,
                    reason: reason_code(core_types::StopReason::UserPause),
                    client_command_id: "pause-1".to_string(),
                })
                .is_ok()
        );
        let children: Vec<OrderId> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1) && !order.state.is_terminal()
            })
            .map(|order| order.id)
            .collect();
        for order_id in children {
            state.apply(&LedgerCommand::CancelOrder { order_id });
        }
        assert_eq!(state.grid_strategies[&1].status, STATUS_PAUSED);
        assert_eq!(state.grid_strategies[&1].working_children, 0);
        let stopped = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_STOP,
            reason: reason_code(core_types::StopReason::UserStop),
            client_command_id: "stop-1".to_string(),
        });
        assert_eq!(
            stopped.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 3
            }
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPED);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.working_children, 0);
        assert!(record.terminal_seq.is_some());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn trigger_activation_out_of_range_and_over_budget_record_pending_failures() {
        let mut state = enabled_state();
        let trigger = GridTrigger {
            price: SCALE * 129_500 / 100_000,
            direction: crate::grid::TRIGGER_ABOVE,
        };
        let armed = match create_command(None) {
            LedgerCommand::CreateGrid {
                client_strategy_id,
                user,
                target,
                params,
                risk,
                created_ts_ms,
                ..
            } => LedgerCommand::CreateGrid {
                client_strategy_id,
                user,
                target,
                symbol_id: 1,
                params,
                risk,
                reference_price: None,
                trigger: Some(trigger),
                created_ts_ms,
            },
            _ => unreachable!(),
        };
        state.apply(&armed);
        let out_of_range = state.apply(&LedgerCommand::ApplyGridObservationWithEvidence {
            user: 7,
            strategy_id: 1,
            decision_id: 11,
            epoch: 200,
            revision: 1,
            kind: OBS_START_TRIGGER,
            price: Fixed::from_raw(SCALE * 131_000 / 100_000),
            source: 0,
            evidence: "kind=start_trigger;price=1.31;epoch=200".to_string(),
        });
        assert_eq!(
            out_of_range.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, crate::grid::STATUS_FAILED);
        assert_eq!(
            record.pending_action.unwrap().kind,
            crate::grid::PENDING_ACTIVATION
        );
        assert_eq!(
            record.pending_action.unwrap().reason,
            reason_code(core_types::StopReason::ReferenceOutOfRange)
        );
        assert_eq!(state.orders.len(), 0);
        assert_eq!(
            state.strategy_available(7, 1, crate::types::asset_id("GBP")),
            Fixed::ZERO
        );

        // A second armed grid with a larger ladder trips the replicated
        // per-grid child budget at activation and records a durable failure.
        assert!(
            state
                .apply(&LedgerCommand::SetGridAdmissionPolicy {
                    enabled: true,
                    max_grids_per_user: 10,
                    max_children_per_grid: 4,
                    max_active_grids: 100,
                    max_grids_per_symbol: 10,
                    max_same_fingerprint: 10,
                    max_trigger_bucket: 10,
                    max_tp_sl_bucket: 10,
                    price_bucket_ticks: 100,
                    max_grid_children_per_user: 100,
                    max_grid_children_per_symbol: 100,
                    reserved_risk_slots: 2,
                    entries_enabled: true,
                })
                .is_ok()
        );
        let mut armed_b = gbpusd_params();
        armed_b.grid_count = 6;
        let armed_b = custom_create(
            "armed-over-budget",
            armed_b,
            default_risk(),
            None,
            Some(trigger),
        );
        assert!(state.apply(&armed_b).is_ok());
        let activated = state.apply(&LedgerCommand::ApplyGridObservationWithEvidence {
            user: 7,
            strategy_id: 2,
            decision_id: 12,
            epoch: 201,
            revision: 1,
            kind: OBS_START_TRIGGER,
            price: gbpusd_reference(),
            source: 0,
            evidence: "kind=start_trigger;price=1.3;epoch=201".to_string(),
        });
        assert_eq!(
            activated.outcome,
            LedgerOutcome::Grid {
                strategy_id: 2,
                revision: 2
            }
        );
        let pending = state.grid_strategies[&2].pending_action.unwrap();
        assert_eq!(pending.kind, crate::grid::PENDING_ACTIVATION);
        assert_eq!(
            pending.reason,
            reason_code(core_types::StopReason::OrderLimitBacklog)
        );
        assert_eq!(state.grid_strategies[&2].status, crate::grid::STATUS_FAILED);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn tp_and_sl_buckets_cap_independently_and_reject_zero_caps() {
        let mut zero_policy = admission_policy_command(1, 1_000);
        if let LedgerCommand::SetGridAdmissionPolicy {
            max_grids_per_user, ..
        } = &mut zero_policy
        {
            *max_grids_per_user = 0;
        }

        // TP bucket cap: same TP bucket with a different SL bucket still trips.
        let mut state = enabled_state();
        assert_eq!(
            state.apply(&admission_policy_command(1, 1_000)).outcome,
            LedgerOutcome::Empty
        );
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        let mut same_tp = gbpusd_params();
        same_tp.grid_count = 6;
        let same_tp_risk = GridRisk {
            take_profit: Some(SCALE * 130_250 / 100_000),
            stop_loss: Some(SCALE * 128_900 / 100_000),
            ..default_risk()
        };
        assert_eq!(
            state
                .apply(&custom_create(
                    "same-tp-bucket",
                    same_tp,
                    same_tp_risk,
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );

        // SL bucket cap: a different TP bucket with the same SL bucket trips.
        let mut sl_state = enabled_state();
        assert_eq!(
            sl_state.apply(&admission_policy_command(1, 1_000)).outcome,
            LedgerOutcome::Empty
        );
        assert_eq!(
            sl_state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        let mut same_sl = gbpusd_params();
        same_sl.grid_count = 6;
        let same_sl_risk = GridRisk {
            take_profit: Some(SCALE * 131_200 / 100_000),
            stop_loss: Some(SCALE * 129_850 / 100_000),
            ..default_risk()
        };
        assert_eq!(
            sl_state
                .apply(&custom_create(
                    "same-sl-bucket",
                    same_sl,
                    same_sl_risk,
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );

        // Zero admission caps are rejected rather than silently clamped.
        assert_eq!(
            sl_state.apply(&zero_policy).outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridInvalid
            }
        );
    }

    #[test]
    fn fill_of_last_draining_child_does_not_replenish_paused_grid() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("GBP"),
                    amount: Fixed::from_units(100),
                    external_ref: 9,
                })
                .is_ok()
        );
        state.apply(&create_command(Some(gbpusd_reference())));
        assert!(
            state
                .apply(&LedgerCommand::FenceGrid {
                    user: 7,
                    strategy_id: 1,
                    fence_target: crate::grid::FENCE_PAUSE,
                    reason: reason_code(core_types::StopReason::UserPause),
                    client_command_id: "pause-1".to_string(),
                })
                .is_ok()
        );
        assert_eq!(state.grid_strategies[&1].status, STATUS_STOPPING);
        let remaining = grid_child_at(&state, 1, OrderSide::Buy, 3);
        let other_ids: Vec<OrderId> = state
            .orders
            .values()
            .filter(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1)
                    && order.id != remaining.id
                    && !order.state.is_terminal()
            })
            .map(|order| order.id)
            .collect();
        for order_id in other_ids {
            state.apply(&LedgerCommand::CancelOrder { order_id });
        }
        assert_eq!(state.grid_strategies[&1].working_children, 1);
        assert_eq!(state.grid_strategies[&1].status, STATUS_STOPPING);
        place_manual(
            &mut state,
            8,
            9_000,
            OrderSide::Sell,
            remaining.price,
            Fixed::from_units(10),
        );
        state.apply(&LedgerCommand::BindOrder {
            order_id: remaining.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_000,
            engine_id: 1,
            engine_sequence: 2,
        });
        let orders_before = state.orders.len();
        let filled_before = state.grid_strategies[&1].filled_qty;
        let response = apply_grid_fill_event(
            &mut state,
            1,
            2,
            OrderSide::Buy,
            remaining.price,
            remaining.volume,
            Fixed::ZERO,
        );
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_PAUSED);
        assert_eq!(record.fence_target, crate::grid::FENCE_NONE);
        assert_eq!(record.working_children, 0);
        assert_eq!(state.orders.len(), orders_before);
        assert_eq!(record.filled_qty, filled_before + remaining.volume.raw());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn sell_fill_bound_violation_records_opposite_side_pending_and_fences() {
        let mut state = enabled_state();
        assert!(
            state
                .apply(&LedgerCommand::Deposit {
                    user: 8,
                    asset: crate::types::asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                    external_ref: 9,
                })
                .is_ok()
        );
        state.apply(&create_command(Some(gbpusd_reference())));
        let sell = state
            .orders
            .values()
            .find(|order| {
                state.strategy_holds.get(&order.hold_id) == Some(&1)
                    && order.side == OrderSide::Sell
                    && !order.state.is_terminal()
            })
            .copied()
            .expect("grid sell child");
        let level = decode_grid_order_id(sell.id).unwrap().1;
        place_manual(
            &mut state,
            8,
            9_100,
            OrderSide::Buy,
            sell.price,
            Fixed::from_units(10),
        );
        state.apply(&LedgerCommand::BindOrder {
            order_id: sell.id,
            engine_id: 1,
            engine_sequence: 1,
        });
        state.apply(&LedgerCommand::BindOrder {
            order_id: 9_100,
            engine_id: 1,
            engine_sequence: 2,
        });
        // Force the Long-mode bound to trip on a sell fill.
        state.grid_strategies.get_mut(&1).unwrap().filled_qty = 0;
        let response = apply_grid_fill_event(
            &mut state,
            2,
            1,
            OrderSide::Buy,
            sell.price,
            Fixed::from_units(1),
            Fixed::ZERO,
        );
        assert!(
            matches!(response.outcome, LedgerOutcome::Ingested { applied: 1, .. }),
            "{:?}",
            response.outcome
        );
        let record = state.grid_strategies.get(&1).unwrap();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.fence_target, crate::grid::FENCE_PAUSE);
        let pending = record.pending_action.unwrap();
        assert_eq!(pending.kind, crate::grid::PENDING_REPLENISHMENT);
        assert_eq!(
            pending.reason,
            reason_code(core_types::StopReason::RiskReplenishBlocked)
        );
        assert_eq!(
            pending.key,
            core::keys::pending_key(
                core_types::StrategyId(1),
                1,
                core_types::PendingKind::Replenishment,
            )
        );
        assert_eq!(pending.revision, 1);
        assert_eq!(pending.level, Some(level));
        assert_eq!(pending.side, Some(1)); // missing opposite buy child
        assert_eq!(pending.qty, Fixed::from_units(1).raw());
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn evidence_observations_validate_epoch_source_revision_and_duplicate_replay() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let valid = LedgerCommand::ApplyGridObservationWithEvidence {
            user: 7,
            strategy_id: 1,
            decision_id: 77,
            epoch: 200,
            revision: 1,
            kind: OBS_TAKE_PROFIT,
            price: Fixed::from_raw(SCALE * 130_200 / 100_000),
            source: 0,
            evidence: "kind=take_profit;price=1.302;epoch=200".to_string(),
        };
        let expect_rejected = |state: &mut LedgerState, command: LedgerCommand, code| {
            assert_eq!(
                state.apply(&command).outcome,
                LedgerOutcome::Rejected { code }
            );
        };
        let mut invalid_evidence = valid.clone();
        if let LedgerCommand::ApplyGridObservationWithEvidence { evidence, .. } =
            &mut invalid_evidence
        {
            evidence.clear();
        }
        expect_rejected(&mut state, invalid_evidence, LedgerErrorCode::GridInvalid);
        let mut long_evidence = valid.clone();
        if let LedgerCommand::ApplyGridObservationWithEvidence { evidence, .. } = &mut long_evidence
        {
            *evidence = "x".repeat(257);
        }
        expect_rejected(&mut state, long_evidence, LedgerErrorCode::GridInvalid);
        let mut wrong_source = valid.clone();
        if let LedgerCommand::ApplyGridObservationWithEvidence { source, .. } = &mut wrong_source {
            *source = 1;
        }
        expect_rejected(&mut state, wrong_source, LedgerErrorCode::GridInvalid);
        let mut stale_epoch = valid.clone();
        if let LedgerCommand::ApplyGridObservationWithEvidence { epoch, .. } = &mut stale_epoch {
            *epoch = 100;
        }
        expect_rejected(&mut state, stale_epoch, LedgerErrorCode::GridState);
        let mut wrong_revision = valid.clone();
        if let LedgerCommand::ApplyGridObservationWithEvidence { revision, .. } =
            &mut wrong_revision
        {
            *revision = 2;
        }
        expect_rejected(&mut state, wrong_revision, LedgerErrorCode::GridState);

        assert_eq!(
            state.apply(&valid).outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        let record = state.grid_strategies.get(&1).unwrap().clone();
        assert_eq!(record.status, STATUS_STOPPING);
        assert_eq!(record.last_decision_id, Some(77));
        assert_eq!(record.decision_watermark, 200);
        assert_eq!(
            record.pending_action.unwrap().kind,
            crate::grid::PENDING_CLOSE
        );

        let mut restored = LedgerState::from_canonical(state.canonical());
        restored.validate().unwrap();
        let before = restored.grid_strategies.get(&1).unwrap().clone();
        let orders = restored.orders.len();
        assert_eq!(
            restored.apply(&valid).outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        assert_eq!(restored.grid_strategies.get(&1).unwrap(), &before);
        assert_eq!(restored.orders.len(), orders);
        assert_eq!(restored.validate(), Ok(()));
    }

    #[test]
    fn grid_child_level_counts_are_derived_once_per_shape() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let record = state.grid_strategies.get(&1).unwrap().clone();
        let counts = state.grid_level_working_child_counts(1);
        let shape = state.grid_core_state(&record).unwrap();
        assert_eq!(shape.levels.len(), 8);
        assert!(counts.values().all(|count| *count == 1));
        assert_eq!(
            shape
                .levels
                .iter()
                .map(|level| level.working_children)
                .sum::<u32>(),
            8
        );
    }

    #[test]
    fn terminal_grid_retention_keeps_funded_records_and_drops_old_empty_ones() {
        let mut state = enabled_state();
        let user = 7;
        let asset = crate::types::asset_id("USD");
        let make = |strategy_id: u64, terminal_seq: u64| GridStrategyRecord {
            strategy_id,
            owner_user_id: user,
            target: 42,
            client_strategy_id: format!("retired-{strategy_id}"),
            semantics_version: 1,
            status: STATUS_STOPPED,
            fence_target: crate::grid::FENCE_NONE,
            halt_reason: None,
            stop_reason: None,
            revision: 1,
            params: gbpusd_params(),
            risk: default_risk(),
            trigger: None,
            reference: Some(gbpusd_reference().raw()),
            decision_watermark: 0,
            last_fill_seq: 0,
            working_children: 0,
            next_slice: 1,
            created_ts_ms: 1,
            updated_seq: terminal_seq,
            terminal_seq: Some(terminal_seq),
            filled_qty: 0,
            cancelled_qty: 0,
            dormant_levels: Vec::new(),
            pending_action: None,
            last_decision_id: None,
            config_fingerprint: 0,
        };
        for (id, seq) in [(10, 10), (11, 11), (12, 12)] {
            state.grid_strategies.insert(id, make(id, seq));
            state.grid_by_user.entry(user).or_default().push(id);
        }
        state.accounts.insert(
            AccountKey {
                owner: AccountOwner::Strategy {
                    user,
                    strategy_id: 10,
                },
                asset,
                bucket: Bucket::Available,
            },
            Fixed::from_units(5),
        );
        state.prune_terminal_grids_for_user_to(user, 1);
        assert!(state.grid_strategies.contains_key(&10));
        assert!(state.grid_strategies.contains_key(&12));
        assert!(!state.grid_strategies.contains_key(&11));
    }

    #[test]
    fn grid_transfer_receipt_is_idempotent_after_audit_rows_are_gone() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let command = LedgerCommand::TransferStrategyFund {
            user: 7,
            strategy_id: 1,
            direction: TRANSFER_ADD,
            asset: crate::types::asset_id("USD"),
            amount: Fixed::from_units(10),
            client_transfer_id: "durable-idempotency-key".to_string(),
            expected_revision: Some(1),
        };
        let original = state.apply(&command);
        let before = state.available(7, crate::types::asset_id("USD"));
        state.grid_transfers.clear();
        let retry = state.apply(&command);
        assert_eq!(retry.outcome, original.outcome);
        assert_eq!(state.available(7, crate::types::asset_id("USD")), before);
        assert!(state.grid_transfers.is_empty());
        assert_eq!(
            state
                .grid_transfer_receipts
                .get(&(1, transfer_hash(1, "durable-idempotency-key"))),
            Some(&1)
        );
    }

    #[test]
    fn grid_risk_update_is_revisioned_clears_fields_and_is_idempotent() {
        let mut state = enabled_state();
        assert_eq!(
            state
                .apply(&create_command(Some(gbpusd_reference())))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 1
            }
        );
        let before = state.grid_strategies[&1].config_fingerprint;
        let new_take_profit = SCALE * 130_300 / 100_000;
        let update = LedgerCommand::UpdateGridRisk {
            user: 7,
            strategy_id: 1,
            take_profit: Some(Some(new_take_profit)),
            stop_loss: Some(None),
            range_action: Some(Some(crate::grid::RANGE_ACTION_CLOSE)),
            expected_revision: 1,
        };
        let response = state.apply(&update);
        assert_eq!(
            response.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        let record = &state.grid_strategies[&1];
        assert_eq!(record.risk.take_profit, Some(new_take_profit));
        assert_eq!(record.risk.stop_loss, None);
        assert_eq!(
            record.risk.range_action,
            Some(crate::grid::RANGE_ACTION_CLOSE)
        );
        assert_eq!(record.revision, 2);
        assert_eq!(record.updated_seq, response.seq);
        assert_ne!(record.config_fingerprint, before);
        assert_eq!(state.validate(), Ok(()));

        // Repeating the same values at the committed revision is a no-op and
        // does not allocate another revision.
        let noop = state.apply(&LedgerCommand::UpdateGridRisk {
            user: 7,
            strategy_id: 1,
            take_profit: Some(Some(new_take_profit)),
            stop_loss: Some(None),
            range_action: Some(Some(crate::grid::RANGE_ACTION_CLOSE)),
            expected_revision: 2,
        });
        assert_eq!(
            noop.outcome,
            LedgerOutcome::Grid {
                strategy_id: 1,
                revision: 2
            }
        );
        assert_eq!(state.grid_strategies[&1].revision, 2);
        assert_eq!(state.validate(), Ok(()));
    }

    #[test]
    fn grid_risk_update_requires_current_revision_live_state_and_valid_levels() {
        let mut state = enabled_state();
        state.apply(&create_command(Some(gbpusd_reference())));
        let revision = state.grid_strategies[&1].revision;
        let risk = state.grid_strategies[&1].risk;
        assert_eq!(
            state
                .apply(&LedgerCommand::UpdateGridRisk {
                    user: 7,
                    strategy_id: 1,
                    take_profit: Some(Some(SCALE * 130_300 / 100_000)),
                    stop_loss: None,
                    range_action: None,
                    expected_revision: revision + 1,
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridState
            }
        );
        assert_eq!(state.grid_strategies[&1].revision, revision);
        assert_eq!(state.grid_strategies[&1].risk, risk);
        // Non-tick TP, wrong-side TP, an unknown range action and an empty
        // update are rejected without changing the strategy.
        for command in [
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 1,
                take_profit: Some(Some(SCALE * 130_200 / 100_000 + 1)),
                stop_loss: None,
                range_action: None,
                expected_revision: revision,
            },
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 1,
                take_profit: Some(Some(SCALE * 129_900 / 100_000)),
                stop_loss: None,
                range_action: None,
                expected_revision: revision,
            },
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 1,
                take_profit: None,
                stop_loss: None,
                range_action: Some(Some(9)),
                expected_revision: revision,
            },
            LedgerCommand::UpdateGridRisk {
                user: 7,
                strategy_id: 1,
                take_profit: None,
                stop_loss: None,
                range_action: None,
                expected_revision: revision,
            },
        ] {
            assert_eq!(
                state.apply(&command).outcome,
                LedgerOutcome::Rejected {
                    code: LedgerErrorCode::GridInvalid
                }
            );
        }
        assert_eq!(state.grid_strategies[&1].revision, revision);
        assert_eq!(state.grid_strategies[&1].risk, risk);

        // A fenced, non-live strategy cannot change risk until it is paused/
        // resumed through the normal lifecycle.
        let fenced = state.apply(&LedgerCommand::FenceGrid {
            user: 7,
            strategy_id: 1,
            fence_target: crate::grid::FENCE_CLOSE,
            reason: reason_code(core_types::StopReason::UserClose),
            client_command_id: "close-before-risk-edit".to_string(),
        });
        let revision = state.grid_strategies[&1].revision;
        assert!(matches!(fenced.outcome, LedgerOutcome::Grid { .. }));
        assert_eq!(
            state
                .apply(&LedgerCommand::UpdateGridRisk {
                    user: 7,
                    strategy_id: 1,
                    take_profit: Some(Some(SCALE * 130_300 / 100_000)),
                    stop_loss: None,
                    range_action: None,
                    expected_revision: revision,
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridState
            }
        );
    }

    #[test]
    fn grid_risk_update_enforces_fingerprint_and_tp_bucket_caps() {
        let risk = GridRisk {
            take_profit: Some(SCALE * 131_200 / 100_000),
            stop_loss: Some(SCALE * 128_800 / 100_000),
            range_action: Some(crate::grid::RANGE_ACTION_PAUSE),
            exit_slippage_bps: 50,
        };
        let params = gbpusd_params();

        // TP bucket cap: both grids are admitted in separate buckets, then
        // editing the first into the second's bucket is rejected.
        let mut state = enabled_state();
        state.apply(&admission_policy_command(1, 1_000));
        state.apply(&create_command(Some(gbpusd_reference())));
        assert_eq!(
            state
                .apply(&custom_create(
                    "second-tp-bucket",
                    params.clone(),
                    risk,
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 2,
                revision: 1
            }
        );
        let revision = state.grid_strategies[&1].revision;
        assert_eq!(
            state
                .apply(&LedgerCommand::UpdateGridRisk {
                    user: 7,
                    strategy_id: 1,
                    take_profit: Some(Some(SCALE * 131_250 / 100_000)),
                    stop_loss: None,
                    range_action: None,
                    expected_revision: revision,
                })
                .outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );
        assert_eq!(state.grid_strategies[&1].revision, revision);
        assert_eq!(state.grid_strategies[&1].risk, default_risk());

        // Fingerprint cap: with a larger TP/SL bucket budget, the same edit is
        // rejected because it would duplicate the second grid's full config.
        let mut state = enabled_state();
        state.apply(&LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 10,
            max_same_fingerprint: 1,
            max_trigger_bucket: 10,
            max_tp_sl_bucket: 10,
            price_bucket_ticks: 1_000,
            max_grid_children_per_user: 100,
            max_grid_children_per_symbol: 100,
            reserved_risk_slots: 2,
            entries_enabled: true,
        });
        state.apply(&create_command(Some(gbpusd_reference())));
        assert_eq!(
            state
                .apply(&custom_create(
                    "second-fingerprint",
                    params,
                    risk,
                    Some(gbpusd_reference()),
                    None,
                ))
                .outcome,
            LedgerOutcome::Grid {
                strategy_id: 2,
                revision: 1
            }
        );
        let revision = state.grid_strategies[&1].revision;
        let duplicate = LedgerCommand::UpdateGridRisk {
            user: 7,
            strategy_id: 1,
            take_profit: Some(Some(risk.take_profit.unwrap())),
            stop_loss: Some(Some(risk.stop_loss.unwrap())),
            range_action: Some(Some(crate::grid::RANGE_ACTION_PAUSE)),
            expected_revision: revision,
        };
        assert_eq!(
            state.apply(&duplicate).outcome,
            LedgerOutcome::Rejected {
                code: LedgerErrorCode::GridCrowding
            }
        );
        assert_eq!(state.grid_strategies[&1].revision, revision);
        assert_eq!(state.validate(), Ok(()));
    }
}
