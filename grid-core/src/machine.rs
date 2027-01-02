//! Pure deterministic grid state transitions and effects.
//!
//! The owning product ledger persists `GridState`, supplies authoritative `StrategySnapshot`
//! balances and applies the returned `Effect`s in the same Raft entry as fills/commands. `apply`
//! never reads a clock, RNG, filesystem or network.

use crate::fixed::Fixed;
use crate::keys;
use crate::levels::{build_levels, initial_side, validate_params};
use crate::types::{
    AssetBalance, AssetId, ChildOutcome, Effect, FenceTarget, FundsTransfer, GridError, GridEvent,
    GridFill, GridParams, GridState, GridStatus, Level, LevelState, Mode, ObservationDecision,
    ObservationKind, PendingAction, PendingKind, Plan, PlanInput, PriceObservation, Product,
    ProductRules, ReserveByAsset, StopReason, StrategyId, StrategySnapshot, TransferDirection,
};

const BPS_DENOMINATOR: u64 = 10_000;

/// Whether no new child orders may be created.
pub fn is_fenced(state: &GridState) -> bool {
    state.status.is_fenced()
}

fn params_qty(count: u64, quantity: Fixed) -> Result<Fixed, GridError> {
    quantity.checked_mul_u64(count).ok_or(GridError::Overflow)
}

fn bps(amount: Fixed, rate_bps: u64) -> Option<Fixed> {
    amount.checked_mul_u64_div_u64(rate_bps, BPS_DENOMINATOR)
}

fn add_amount(
    transfers: &mut Vec<(AssetId, Fixed)>,
    asset: AssetId,
    amount: Fixed,
) -> Result<(), GridError> {
    if amount.raw() <= 0 {
        return Ok(());
    }
    if let Some(existing) = transfers.iter_mut().find(|(id, _)| *id == asset) {
        existing.1 = existing.1.checked_add(amount).ok_or(GridError::Overflow)?;
    } else {
        transfers.push((asset, amount));
    }
    Ok(())
}

fn make_levels(
    strategy: StrategyId,
    params: &GridParams,
    rules: &ProductRules,
    reference: Fixed,
) -> Result<(Vec<Level>, Vec<Effect>, u64, u64), GridError> {
    let prices = build_levels(params, rules)?;
    if prices.contains(&reference) {
        return Err(GridError::ReferenceOnLevel);
    }
    let mut levels = Vec::with_capacity(prices.len());
    let mut effects = Vec::with_capacity(prices.len());
    let mut buy_count = 0u64;
    let mut sell_count = 0u64;
    for (index, price) in prices.iter().enumerate() {
        let side = initial_side(*price, reference).ok_or(GridError::ReferenceOnLevel)?;
        let key = keys::child_key(strategy, index as u32, 0);
        match side {
            crate::types::Side::Buy => buy_count += 1,
            crate::types::Side::Sell => sell_count += 1,
        }
        effects.push(Effect::OpenChild {
            key,
            level: index as u32,
            side,
            qty: params.quantity_per_grid,
            price: *price,
            source_fill: None,
        });
        levels.push(Level {
            price: *price,
            side,
            state: LevelState::Working,
            filled_qty: Fixed::ZERO,
            working_children: 1,
        });
    }
    Ok((levels, effects, buy_count, sell_count))
}

fn required_transfers(
    strategy: StrategyId,
    params: &GridParams,
    rules: &ProductRules,
    levels: &[Level],
    buy_count: u64,
    sell_count: u64,
) -> Result<Vec<Effect>, GridError> {
    let qty = params.quantity_per_grid;
    let mut amounts: Vec<(AssetId, Fixed)> = Vec::new();
    match params.product {
        Product::Spot | Product::ForEx => {
            let base_needed = qty.checked_mul_u64(sell_count).ok_or(GridError::Overflow)?;
            let mut quote_needed = Fixed::ZERO;
            for level in levels {
                if level.side == crate::types::Side::Buy {
                    quote_needed = quote_needed
                        .checked_add(level.price.checked_mul(qty).ok_or(GridError::Overflow)?)
                        .ok_or(GridError::Overflow)?;
                }
            }
            let base_with_fee = base_needed
                .checked_add(bps(base_needed, rules.fee_buffer_bps).ok_or(GridError::Overflow)?)
                .ok_or(GridError::Overflow)?;
            let quote_with_fee = quote_needed
                .checked_add(bps(quote_needed, rules.fee_buffer_bps).ok_or(GridError::Overflow)?)
                .ok_or(GridError::Overflow)?;
            add_amount(&mut amounts, rules.base_asset, base_with_fee)?;
            add_amount(&mut amounts, rules.quote_asset, quote_with_fee)?;
        }
        Product::Perpetual | Product::Delivery => {
            let buy_qty = qty.checked_mul_u64(buy_count).ok_or(GridError::Overflow)?;
            let sell_qty = qty.checked_mul_u64(sell_count).ok_or(GridError::Overflow)?;
            let long_position = params
                .initial_position
                .checked_add(buy_qty)
                .ok_or(GridError::Overflow)?;
            let short_position = params
                .initial_position
                .checked_sub(sell_qty)
                .ok_or(GridError::Overflow)?;
            let max_position = long_position
                .checked_abs()
                .ok_or(GridError::Overflow)?
                .max(short_position.checked_abs().ok_or(GridError::Overflow)?);
            let margin =
                bps(max_position, rules.initial_margin_rate_bps).ok_or(GridError::Overflow)?;
            let gross = buy_qty.checked_add(sell_qty).ok_or(GridError::Overflow)?;
            let fees = bps(gross, rules.fee_buffer_bps).ok_or(GridError::Overflow)?;
            let collateral = margin
                .checked_add(fees)
                .ok_or(GridError::Overflow)?
                .checked_add(rules.min_health_buffer)
                .ok_or(GridError::Overflow)?;
            add_amount(&mut amounts, rules.margin_asset, collateral)?;
        }
    }
    Ok(amounts
        .into_iter()
        .enumerate()
        .map(|(index, (asset, amount))| Effect::TransferFromOwner {
            asset,
            amount,
            key: keys::transfer_key(strategy, index as u64 + 1),
        })
        .collect())
}

/// Validates take-profit/stop-loss orientation against the activation reference.
fn validate_risk_levels(params: &GridParams, reference: Fixed) -> Result<(), GridError> {
    let short = params.mode == Mode::Short;
    if let Some(take_profit) = params.take_profit {
        let valid = if short {
            take_profit.raw() < reference.raw()
        } else {
            take_profit.raw() > reference.raw()
        };
        if !valid {
            return Err(GridError::InvalidParams);
        }
    }
    if let Some(stop_loss) = params.stop_loss {
        let valid = if short {
            stop_loss.raw() > reference.raw()
        } else {
            stop_loss.raw() < reference.raw()
        };
        if !valid {
            return Err(GridError::InvalidParams);
        }
    }
    Ok(())
}

/// Builds the initial strategy state and ordered effects for immediate or trigger activation.
pub fn plan(input: &PlanInput) -> Result<Plan, GridError> {
    validate_params(&input.params, &input.rules)?;
    let reference = input
        .params
        .reference_price
        .ok_or(GridError::InvalidParams)?;
    validate_risk_levels(&input.params, reference)?;
    if reference.raw() <= input.params.lower_price.raw()
        || reference.raw() >= input.params.upper_price.raw()
    {
        return Err(GridError::InvalidReference);
    }
    let (levels, children, buy_count, sell_count) =
        make_levels(input.strategy_id, &input.params, &input.rules, reference)?;
    let mut effects = vec![
        Effect::SetStatus {
            status: GridStatus::Active,
            reason: StopReason::Triggered,
            revision: input.revision,
        },
        Effect::Emit {
            event: GridEvent::Activated,
        },
    ];
    effects.extend(required_transfers(
        input.strategy_id,
        &input.params,
        &input.rules,
        &levels,
        buy_count,
        sell_count,
    )?);
    effects.extend(children);

    let initial_filled_qty = match input.params.product {
        Product::Spot | Product::ForEx => {
            let inventory = params_qty(sell_count, input.params.quantity_per_grid)?;
            input
                .params
                .initial_position
                .checked_add(inventory)
                .ok_or(GridError::Overflow)?
        }
        Product::Perpetual | Product::Delivery => input.params.initial_position,
    };
    let state = GridState {
        strategy_id: input.strategy_id,
        semantics_version: crate::types::GRID_SEMANTICS_VERSION,
        params: input.params.clone(),
        status: GridStatus::Active,
        fence_target: FenceTarget::None,
        halt_reason: None,
        stop_reason: Some(StopReason::Triggered),
        revision: input.revision,
        levels,
        filled_qty: initial_filled_qty,
        cancelled_qty: Fixed::ZERO,
        last_fill_seq: input.reference.epoch,
        seen_fills: Vec::new(),
        pending_actions: Vec::new(),
        decision_watermark: input.reference.epoch,
        next_slice: 1,
        reference: Some(reference),
    };
    Ok(Plan { state, effects })
}

/// Fences a strategy before cancelling/closing its children.
pub fn fence(
    state: &GridState,
    target: FenceTarget,
    reason: StopReason,
) -> Result<Vec<Effect>, GridError> {
    if state.status.is_fenced() {
        return Ok(Vec::new());
    }
    let revision = state.revision.checked_add(1).ok_or(GridError::Overflow)?;
    if state.status == GridStatus::Armed {
        return Ok(vec![
            Effect::SetStatus {
                status: GridStatus::Stopped,
                reason: StopReason::CancelledBeforeTrigger,
                revision,
            },
            Effect::Emit {
                event: GridEvent::Fenced(reason),
            },
        ]);
    }
    let mut effects = vec![
        Effect::SetStatus {
            status: GridStatus::Stopping,
            reason,
            revision,
        },
        Effect::CancelChildren { revision },
    ];
    if target == FenceTarget::Close {
        effects.push(Effect::ScheduleClose {
            key: keys::close_key(state.strategy_id, revision),
        });
    }
    effects.push(Effect::Emit {
        event: GridEvent::Fenced(reason),
    });
    Ok(effects)
}

/// Resumes a safely drained `paused` strategy without silently changing parameters.
pub fn resume(state: &GridState) -> Result<Vec<Effect>, GridError> {
    if state.status != GridStatus::Paused || state.halt_reason.is_some() {
        return Err(GridError::InvalidState);
    }
    if state.working_children() != 0 {
        return Err(GridError::InvalidState);
    }
    let reference = state.reference.ok_or(GridError::InvalidState)?;
    let revision = state.revision.checked_add(1).ok_or(GridError::Overflow)?;
    let mut effects = vec![Effect::SetStatus {
        status: GridStatus::Active,
        reason: StopReason::Resumed,
        revision,
    }];
    for (index, level) in state.levels.iter().enumerate() {
        if level.state == LevelState::Dormant {
            continue;
        }
        if initial_side(level.price, reference) != Some(level.side) {
            return Err(GridError::InvalidState);
        }
        let key = keys::child_key(state.strategy_id, index as u32, state.next_slice);
        effects.push(Effect::OpenChild {
            key,
            level: index as u32,
            side: level.side,
            qty: state.params.quantity_per_grid,
            price: level.price,
            source_fill: None,
        });
    }
    Ok(effects)
}

/// Composes the deterministic `required_reserve` per asset from authoritative adapter inputs.
pub fn required_reserve(
    _state: &GridState,
    snapshot: &StrategySnapshot,
    _rules: &ProductRules,
) -> Result<ReserveByAsset, GridError> {
    let mut result = Vec::with_capacity(snapshot.assets.len());
    for asset in &snapshot.assets {
        let reserve = asset.required_reserve().ok_or(GridError::Overflow)?;
        if reserve.is_negative() {
            return Err(GridError::InvalidState);
        }
        result.push((asset.asset, reserve));
    }
    Ok(result)
}

/// Validates and emits effects for a live add-funds or take-funds transfer.
///
/// Transfer does not change status, `revision`, ladder or children. `Take` must leave the
/// required reserve intact for every asset.
pub fn on_transfer(
    state: &GridState,
    transfer: FundsTransfer,
    rules: &ProductRules,
    snapshot: &StrategySnapshot,
) -> Result<Vec<Effect>, GridError> {
    if let Some(expected) = transfer.expected_revision
        && expected != state.revision
    {
        return Err(GridError::StaleRevision);
    }
    if rules.transfer_step.raw() <= 0 {
        return Err(GridError::InvalidParams);
    }
    if transfer.amount.raw() <= 0 || transfer.amount.raw() % rules.transfer_step.raw() != 0 {
        return Err(GridError::InvalidPrecision);
    }
    let allowed = match transfer.direction {
        TransferDirection::Add => matches!(
            state.status,
            GridStatus::Active | GridStatus::Paused | GridStatus::Stopping
        ),
        TransferDirection::Take => matches!(
            state.status,
            GridStatus::Active
                | GridStatus::Paused
                | GridStatus::Stopped
                | GridStatus::Completed
                | GridStatus::Liquidated
                | GridStatus::Expired
        ),
    };
    if !allowed {
        return Err(GridError::InvalidTransferState);
    }
    if transfer.direction == TransferDirection::Take {
        let balance = snapshot
            .assets
            .iter()
            .find(|a| a.asset == transfer.asset)
            .ok_or(GridError::InsufficientFreeBalance)?;
        if balance.takeable().ok_or(GridError::Overflow)? < transfer.amount {
            return Err(GridError::InsufficientFreeBalance);
        }
    }
    let effect = match transfer.direction {
        TransferDirection::Add => Effect::TransferFromOwner {
            asset: transfer.asset,
            amount: transfer.amount,
            key: transfer.key,
        },
        TransferDirection::Take => Effect::TransferToOwner {
            asset: transfer.asset,
            amount: transfer.amount,
            key: transfer.key,
        },
    };
    Ok(vec![
        effect,
        Effect::Emit {
            event: GridEvent::Transfer(transfer.key),
        },
    ])
}

/// Settles accounting for a filled child and, unless fenced, opens at most one opposite child
/// at the adjacent level for the filled quantity.
///
/// The ledger must append `fill.key` to `state.seen_fills` and advance `state.last_fill_seq`
/// when committing `Effect::Emit(Filled(_))`; replays return no effects.
pub fn on_fill(
    state: &GridState,
    fill: GridFill,
    rules: &ProductRules,
) -> Result<Vec<Effect>, GridError> {
    if fill.qty.raw() <= 0 || fill.qty.raw() % rules.qty_step.raw() != 0 {
        return Err(GridError::InvalidFill);
    }
    if state.levels.get(fill.level as usize).is_none() {
        return Err(GridError::InvalidFill);
    }
    if state.seen_fills.contains(&fill.key) || fill.seq <= state.last_fill_seq {
        return Ok(Vec::new());
    }
    if state.status.is_fenced() {
        return Ok(vec![Effect::Emit {
            event: GridEvent::Filled(fill.key),
        }]);
    }
    let delta = fill
        .side
        .signed_delta(fill.qty)
        .ok_or(GridError::Overflow)?;
    let next_position = state
        .filled_qty
        .checked_add(delta)
        .ok_or(GridError::Overflow)?;
    let bound_violated = match state.params.mode {
        Mode::Long => next_position.is_negative(),
        Mode::Short => next_position.raw() > 0,
        Mode::Neutral => {
            !rules.allow_cross_zero && next_position.is_negative() != state.filled_qty.is_negative()
        }
    };
    let mut effects = vec![Effect::Emit {
        event: GridEvent::Filled(fill.key),
    }];
    if bound_violated {
        let action = PendingAction {
            key: keys::pending_key(
                state.strategy_id,
                state.revision,
                PendingKind::Replenishment,
            ),
            kind: PendingKind::Replenishment,
            reason: StopReason::RiskReplenishBlocked,
            revision: state.revision,
        };
        effects.push(Effect::RecordPending { action });
        effects.extend(fence(
            state,
            FenceTarget::Pause,
            StopReason::RiskReplenishBlocked,
        )?);
        return Ok(effects);
    }
    let target_index = match fill.side {
        crate::types::Side::Buy => fill.level.checked_add(1),
        crate::types::Side::Sell => fill.level.checked_sub(1),
    };
    if let Some(index) = target_index
        && let Some(target) = state.levels.get(index as usize)
    {
        effects.push(Effect::OpenChild {
            key: keys::child_key(state.strategy_id, index, state.next_slice),
            level: index,
            side: fill.side.opposite(),
            qty: fill.qty,
            price: target.price,
            source_fill: Some(fill.key),
        });
    }
    Ok(effects)
}

/// Records final child outcome; never creates a new child (replenishment is fill-driven only).
pub fn on_child_terminal(
    state: &GridState,
    child: ChildOutcome,
    _rules: &ProductRules,
) -> Result<Vec<Effect>, GridError> {
    if child.filled_qty.is_negative() || child.cancelled_qty.is_negative() {
        return Err(GridError::InvalidFill);
    }
    let _ = state;
    Ok(vec![Effect::Emit {
        event: GridEvent::Reconciled(child.key),
    }])
}

/// Evaluates a deterministic evidence-bearing observation decision.
pub fn on_observation(
    state: &GridState,
    decision: ObservationDecision,
    rules: &ProductRules,
) -> Result<Vec<Effect>, GridError> {
    if decision.revision != state.revision {
        return Err(GridError::StaleRevision);
    }
    if decision.epoch < state.decision_watermark {
        return Err(GridError::StaleObservation);
    }
    let mut effects = vec![Effect::Emit {
        event: GridEvent::Decision(decision.decision_id),
    }];
    match decision.kind {
        ObservationKind::StartTrigger => {
            if state.status != GridStatus::Armed {
                return Err(GridError::InvalidState);
            }
            let trigger = state.params.start_trigger.ok_or(GridError::InvalidState)?;
            if !trigger.crossed_by(decision.price) {
                return Err(GridError::InvalidState);
            }
            let mut params = state.params.clone();
            params.reference_price = Some(decision.price);
            params.start_trigger = None;
            let plan = plan(&PlanInput {
                strategy_id: state.strategy_id,
                revision: state.revision.checked_add(1).ok_or(GridError::Overflow)?,
                params,
                rules: rules.clone(),
                reference: PriceObservation {
                    price: decision.price,
                    epoch: decision.epoch,
                    source: decision.source,
                },
            })?;
            effects.extend(plan.effects);
        }
        ObservationKind::TakeProfit | ObservationKind::StopLoss => {
            if state.status != GridStatus::Active && state.status != GridStatus::Paused {
                return Err(GridError::InvalidState);
            }
            let reference = state.reference.ok_or(GridError::InvalidState)?;
            validate_risk_levels(&state.params, reference)?;
            let target_price = match decision.kind {
                ObservationKind::TakeProfit => {
                    state.params.take_profit.ok_or(GridError::InvalidState)?
                }
                _ => state.params.stop_loss.ok_or(GridError::InvalidState)?,
            };
            let expected_above = match state.params.mode {
                Mode::Short => decision.kind == ObservationKind::StopLoss,
                _ => decision.kind == ObservationKind::TakeProfit,
            };
            let crossed = if expected_above {
                decision.price >= target_price
            } else {
                decision.price <= target_price
            };
            if !crossed {
                return Err(GridError::InvalidState);
            }
            let reason = match decision.kind {
                ObservationKind::TakeProfit => StopReason::TakeProfit,
                _ => StopReason::StopLoss,
            };
            effects.extend(fence(state, FenceTarget::Close, reason)?);
        }
        ObservationKind::RangeExit => {
            if state.status != GridStatus::Active {
                return Err(GridError::InvalidState);
            }
            let target = match state.params.range_action {
                Some(crate::types::RangeAction::Close) => FenceTarget::Close,
                Some(crate::types::RangeAction::Pause) => FenceTarget::Pause,
                None => return Err(GridError::InvalidState),
            };
            let outside = decision.price.raw() <= state.params.lower_price.raw()
                || decision.price.raw() >= state.params.upper_price.raw();
            if !outside {
                return Err(GridError::InvalidState);
            }
            effects.extend(fence(state, target, StopReason::RangeExit)?);
        }
    }
    Ok(effects)
}

/// Records an externally missing/cancelled child and fences new children for reconciliation.
pub fn on_external_child_missing(
    state: &GridState,
    key: crate::types::ChildKey,
) -> Result<Vec<Effect>, GridError> {
    if state.status.is_fenced() {
        return Ok(Vec::new());
    }
    if state.status != GridStatus::Active {
        return Err(GridError::InvalidState);
    }
    let action = PendingAction {
        key: keys::pending_key(state.strategy_id, state.revision, PendingKind::ChildMissing),
        kind: PendingKind::ChildMissing,
        reason: StopReason::ChildMissing,
        revision: state.revision,
    };
    let mut effects = vec![
        Effect::RecordPending { action },
        Effect::Emit {
            event: GridEvent::Reconciled(key),
        },
    ];
    effects.extend(fence(state, FenceTarget::Pause, StopReason::ChildMissing)?);
    Ok(effects)
}

/// Helper for adapters: looks up `takeable` for an asset in a snapshot.
pub fn takeable_balance(asset: AssetId, snapshot: &StrategySnapshot) -> Result<Fixed, GridError> {
    let balance: &AssetBalance = snapshot
        .assets
        .iter()
        .find(|a| a.asset == asset)
        .ok_or(GridError::InsufficientFreeBalance)?;
    balance.takeable().ok_or(GridError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AssetBalance, ChildKey, ChildOutcome, DecisionId, ObservationSource, ProductRules, Side,
        Spacing, StrategyId, Trigger, TriggerDirection,
    };

    fn rules() -> ProductRules {
        ProductRules {
            base_asset: AssetId(1),
            quote_asset: AssetId(2),
            margin_asset: AssetId(2),
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            transfer_step: Fixed::from_units(1),
            min_qty: Fixed::from_units(1),
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 10,
            fee_buffer_bps: 100,
            initial_margin_rate_bps: 1_000,
            min_health_buffer: Fixed::from_units(5),
        }
    }

    fn params() -> GridParams {
        GridParams {
            product: Product::Spot,
            mode: Mode::Long,
            lower_price: Fixed::from_units(90),
            upper_price: Fixed::from_units(110),
            grid_count: 4,
            spacing: Spacing::Arithmetic,
            quantity_per_grid: Fixed::from_units(2),
            leverage: 1,
            initial_position: Fixed::ZERO,
            reference_price: Some(Fixed::from_units(100)),
            start_trigger: None,
            take_profit: Some(Fixed::from_units(108)),
            stop_loss: Some(Fixed::from_units(92)),
            range_action: None,
        }
    }

    fn input() -> PlanInput {
        PlanInput {
            strategy_id: StrategyId(7),
            revision: 1,
            params: params(),
            rules: rules(),
            reference: PriceObservation {
                price: Fixed::from_units(100),
                epoch: 10,
                source: ObservationSource::LastTrade,
            },
        }
    }

    fn snapshot(
        asset: AssetId,
        free: Fixed,
        held: Fixed,
        envelope: Fixed,
        fee: Fixed,
        margin: Fixed,
    ) -> StrategySnapshot {
        StrategySnapshot {
            assets: vec![AssetBalance {
                asset,
                free,
                held,
                remaining_envelope: envelope,
                fee_reserve: fee,
                position_margin: margin,
                health_buffer: Fixed::ZERO,
            }],
        }
    }

    fn open_child_count(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::OpenChild { .. }))
            .count()
    }

    #[test]
    fn plan_spot_creates_levels_funding_and_initial_children() {
        let plan = plan(&input()).unwrap();
        assert_eq!(plan.state.status, GridStatus::Active);
        assert_eq!(plan.state.revision, 1);
        assert_eq!(plan.state.levels.len(), 4);
        assert_eq!(plan.state.filled_qty, Fixed::from_units(4));
        assert_eq!(open_child_count(&plan.effects), 4);
        let transfers: Vec<_> = plan
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::TransferFromOwner { asset, amount, .. } => Some((*asset, *amount)),
                _ => None,
            })
            .collect();
        assert_eq!(transfers.len(), 2);
        assert_eq!(transfers[0].0, AssetId(1));
        assert_eq!(
            transfers[0].1,
            Fixed::from_raw(
                Fixed::from_units(4).raw()
                    + Fixed::from_units(4)
                        .checked_mul_u64_div_u64(100, 10_000)
                        .unwrap()
                        .raw()
            )
        );
        assert_eq!(transfers[1].0, AssetId(2));
        // Quote buys at 94 and 98 with qty 2: notional 192 + 100 bps fee buffer.
        let quote_needed = Fixed::from_units(2)
            .checked_mul(Fixed::from_units(94))
            .unwrap()
            .checked_add(
                Fixed::from_units(2)
                    .checked_mul(Fixed::from_units(98))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            transfers[1].1,
            quote_needed
                .checked_add(quote_needed.checked_mul_u64_div_u64(100, 10_000).unwrap())
                .unwrap()
        );
        assert!(matches!(
            plan.effects[0],
            Effect::SetStatus {
                status: GridStatus::Active,
                ..
            }
        ));
    }

    #[test]
    fn plan_derivative_funds_worst_case_margin_and_fees() {
        let mut i = input();
        i.params.product = Product::Perpetual;
        i.params.mode = Mode::Neutral;
        i.params.leverage = 5;
        i.rules.allow_short = true;
        i.rules.allow_cross_zero = true;
        let plan = plan(&i).unwrap();
        let transfers: Vec<_> = plan
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::TransferFromOwner { asset, amount, .. } => Some((*asset, *amount)),
                _ => None,
            })
            .collect();
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].0, AssetId(2));
        assert!(transfers[0].1 > Fixed::from_units(5));
    }

    #[test]
    fn gbpusd_spot_plan_and_replenishment() {
        let mut i = input();
        i.params.product = Product::Spot;
        i.params.take_profit = None;
        i.params.stop_loss = None;
        i.params.lower_price = Fixed::from_raw(1_29800 * crate::fixed::SCALE / 100_000);
        i.params.upper_price = Fixed::from_raw(1_30200 * crate::fixed::SCALE / 100_000);
        i.params.grid_count = 8;
        i.params.quantity_per_grid = Fixed::from_raw(769 * crate::fixed::SCALE / 100);
        i.rules.price_tick = Fixed::from_raw(crate::fixed::SCALE / 100_000); // 0.00001
        i.rules.qty_step = Fixed::from_raw(crate::fixed::SCALE / 100); // 0.01
        i.rules.min_qty = Fixed::from_raw(crate::fixed::SCALE / 100);
        i.rules.transfer_step = Fixed::from_raw(crate::fixed::SCALE / 100);
        i.rules.fee_buffer_bps = 2;
        i.params.reference_price = Some(Fixed::from_raw(1_30000 * crate::fixed::SCALE / 100_000));
        i.reference.price = i.params.reference_price.unwrap();
        let plan = plan(&i).unwrap();
        assert_eq!(plan.state.levels.len(), 8);
        assert_eq!(open_child_count(&plan.effects), 8);
        let transfers: Vec<_> = plan
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::TransferFromOwner { asset, amount, .. } => Some((*asset, *amount)),
                _ => None,
            })
            .collect();
        assert_eq!(transfers.len(), 2); // GBP base inventory + USD quote notional + fee buffers
        let buy_fill = GridFill {
            key: crate::types::FillKey(1),
            seq: 11,
            level: 3,
            side: Side::Buy,
            qty: Fixed::from_raw(769 * crate::fixed::SCALE / 100),
        };
        let effects = on_fill(&plan.state, buy_fill, &i.rules).unwrap();
        assert!(matches!(
            effects[1],
            Effect::OpenChild {
                level: 4,
                side: Side::Sell,
                ..
            }
        ));
    }

    #[test]
    fn plan_rejects_reference_on_level_or_out_of_band() {
        let mut i = input();
        i.params.reference_price = Some(Fixed::from_units(94));
        i.reference.price = Fixed::from_units(94);
        assert_eq!(plan(&i), Err(GridError::ReferenceOnLevel));
        i.params.reference_price = Some(Fixed::from_units(90));
        i.reference.price = Fixed::from_units(90);
        assert_eq!(plan(&i), Err(GridError::InvalidReference));
        i.params.reference_price = None;
        assert_eq!(plan(&i), Err(GridError::InvalidParams));
    }

    #[test]
    fn fence_covers_active_close_armed_and_idempotency() {
        let state = plan(&input()).unwrap().state;
        let effects = fence(&state, FenceTarget::Close, StopReason::StopLoss).unwrap();
        assert!(matches!(
            effects[0],
            Effect::SetStatus {
                status: GridStatus::Stopping,
                revision: 2,
                reason: StopReason::StopLoss
            }
        ));
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CancelChildren { revision: 2 }))
        );
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ScheduleClose { .. }))
        );
        let stopped = fence(&state, FenceTarget::Stop, StopReason::UserStop).unwrap();
        assert_eq!(stopped.len(), 3); // SetStatus + CancelChildren + Emit, no ScheduleClose
        assert!(
            !stopped
                .iter()
                .any(|e| matches!(e, Effect::ScheduleClose { .. }))
        );

        let mut armed = state.clone();
        armed.status = GridStatus::Armed;
        armed.levels.clear();
        let armed_effects = fence(&armed, FenceTarget::Stop, StopReason::UserStop).unwrap();
        assert!(matches!(
            armed_effects[0],
            Effect::SetStatus {
                status: GridStatus::Stopped,
                reason: StopReason::CancelledBeforeTrigger,
                ..
            }
        ));

        let mut stopping = state;
        stopping.status = GridStatus::Stopping;
        assert_eq!(
            fence(&stopping, FenceTarget::Stop, StopReason::UserStop),
            Ok(vec![])
        );
        assert!(is_fenced(&stopping));
    }

    #[test]
    fn resume_requires_clean_paused_state() {
        let state = plan(&input()).unwrap().state;
        let mut paused = state.clone();
        paused.status = GridStatus::Paused;
        paused
            .levels
            .iter_mut()
            .for_each(|l| l.working_children = 0);
        assert_eq!(resume(&state), Err(GridError::InvalidState));
        assert_eq!(
            resume(&paused),
            Ok(vec![
                Effect::SetStatus {
                    status: GridStatus::Active,
                    reason: StopReason::Resumed,
                    revision: 2
                },
                Effect::OpenChild {
                    key: keys::child_key(StrategyId(7), 0, 1),
                    level: 0,
                    side: Side::Buy,
                    qty: Fixed::from_units(2),
                    price: Fixed::from_units(94),
                    source_fill: None
                },
                Effect::OpenChild {
                    key: keys::child_key(StrategyId(7), 1, 1),
                    level: 1,
                    side: Side::Buy,
                    qty: Fixed::from_units(2),
                    price: Fixed::from_units(98),
                    source_fill: None
                },
                Effect::OpenChild {
                    key: keys::child_key(StrategyId(7), 2, 1),
                    level: 2,
                    side: Side::Sell,
                    qty: Fixed::from_units(2),
                    price: Fixed::from_units(102),
                    source_fill: None
                },
                Effect::OpenChild {
                    key: keys::child_key(StrategyId(7), 3, 1),
                    level: 3,
                    side: Side::Sell,
                    qty: Fixed::from_units(2),
                    price: Fixed::from_units(106),
                    source_fill: None
                },
            ])
        );
        paused.halt_reason = Some(StopReason::RiskReplenishBlocked);
        assert_eq!(resume(&paused), Err(GridError::InvalidState));
        paused.halt_reason = None;
        paused.levels[0].working_children = 1;
        assert_eq!(resume(&paused), Err(GridError::InvalidState));
    }

    #[test]
    fn required_reserve_and_takeable_balance_compose_authoritative_inputs() {
        let state = plan(&input()).unwrap().state;
        assert_eq!(
            required_reserve(&state, &StrategySnapshot { assets: vec![] }, &rules()),
            Ok(vec![])
        );
        let positive = AssetBalance {
            asset: AssetId(1),
            free: Fixed::from_units(100),
            held: Fixed::from_units(10),
            remaining_envelope: Fixed::from_units(20),
            fee_reserve: Fixed::from_units(2),
            position_margin: Fixed::from_units(5),
            health_buffer: Fixed::from_units(3),
        };
        let snap = StrategySnapshot {
            assets: vec![positive.clone()],
        };
        assert_eq!(
            required_reserve(&state, &snap, &rules()),
            Ok(vec![(AssetId(1), Fixed::from_units(30))])
        );
        assert_eq!(
            takeable_balance(AssetId(1), &snap),
            Ok(Fixed::from_units(70))
        );
        assert_eq!(
            takeable_balance(AssetId(3), &snap),
            Err(GridError::InsufficientFreeBalance)
        );

        let negative = StrategySnapshot {
            assets: vec![AssetBalance {
                asset: AssetId(2),
                remaining_envelope: Fixed::from_units(-100),
                ..positive
            }],
        };
        assert_eq!(
            required_reserve(&state, &negative, &rules()),
            Err(GridError::InvalidState)
        );
        let negative_total = snapshot(
            AssetId(1),
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::from_raw(i128::MIN),
            Fixed::ZERO,
            Fixed::ZERO,
        );
        assert!(required_reserve(&state, &negative_total, &rules()).is_err());
    }

    #[test]
    fn on_transfer_enforces_state_reserve_and_idempotency_guards() {
        let state = plan(&input()).unwrap().state;
        let snap = snapshot(
            AssetId(2),
            Fixed::from_units(50),
            Fixed::from_units(10),
            Fixed::from_units(20),
            Fixed::ZERO,
            Fixed::ZERO,
        ); // takeable 20
        let add = FundsTransfer {
            key: keys::transfer_key(StrategyId(7), 1),
            direction: TransferDirection::Add,
            asset: AssetId(2),
            amount: Fixed::from_units(5),
            expected_revision: Some(1),
        };
        assert_eq!(
            on_transfer(&state, add, &rules(), &snap),
            Ok(vec![
                Effect::TransferFromOwner {
                    asset: AssetId(2),
                    amount: Fixed::from_units(5),
                    key: add.key
                },
                Effect::Emit {
                    event: GridEvent::Transfer(add.key)
                },
            ])
        );
        let take = FundsTransfer {
            direction: TransferDirection::Take,
            amount: Fixed::from_units(20),
            ..add
        };
        assert_eq!(on_transfer(&state, take, &rules(), &snap).unwrap().len(), 2);
        let too_much = FundsTransfer {
            amount: Fixed::from_units(31),
            ..take
        };
        assert_eq!(
            on_transfer(&state, too_much, &rules(), &snap),
            Err(GridError::InsufficientFreeBalance)
        );
        let wrong_rev = FundsTransfer {
            expected_revision: Some(2),
            ..add
        };
        assert_eq!(
            on_transfer(&state, wrong_rev, &rules(), &snap),
            Err(GridError::StaleRevision)
        );
        let zero = FundsTransfer {
            amount: Fixed::ZERO,
            ..add
        };
        assert_eq!(
            on_transfer(&state, zero, &rules(), &snap),
            Err(GridError::InvalidPrecision)
        );
        let unaligned = FundsTransfer {
            amount: Fixed::from_raw(1),
            ..add
        };
        assert_eq!(
            on_transfer(&state, unaligned, &rules(), &snap),
            Err(GridError::InvalidPrecision)
        );
        let empty = StrategySnapshot { assets: vec![] };
        assert_eq!(
            on_transfer(&state, take, &rules(), &empty),
            Err(GridError::InsufficientFreeBalance)
        );

        let mut armed = state.clone();
        armed.status = GridStatus::Armed;
        assert_eq!(
            on_transfer(&armed, add, &rules(), &snap),
            Err(GridError::InvalidTransferState)
        );
        assert_eq!(
            on_transfer(&armed, take, &rules(), &snap),
            Err(GridError::InvalidTransferState)
        );
        let mut stopping = state.clone();
        stopping.status = GridStatus::Stopping;
        assert_eq!(
            on_transfer(&stopping, add, &rules(), &snap).unwrap().len(),
            2
        );
        assert_eq!(
            on_transfer(&stopping, take, &rules(), &snap),
            Err(GridError::InvalidTransferState)
        );
        let mut terminal = state;
        terminal.status = GridStatus::Completed;
        assert_eq!(
            on_transfer(&terminal, add, &rules(), &snap),
            Err(GridError::InvalidTransferState)
        );
        assert_eq!(
            on_transfer(&terminal, take, &rules(), &snap).unwrap().len(),
            2
        );
    }

    #[test]
    fn on_fill_replenishes_adjacent_level_once_and_stops_when_fenced() {
        let state = plan(&input()).unwrap().state;
        let fill = GridFill {
            key: crate::types::FillKey(99),
            seq: 11,
            level: 0,
            side: Side::Buy,
            qty: Fixed::from_units(2),
        };
        let effects = on_fill(&state, fill, &rules()).unwrap();
        assert_eq!(effects.len(), 2);
        assert!(matches!(
            effects[0],
            Effect::Emit {
                event: GridEvent::Filled(_)
            }
        ));
        assert!(
            matches!(effects[1], Effect::OpenChild { level: 1, side: Side::Sell, qty, source_fill: Some(_), .. } if qty == fill.qty)
        );

        let mut replayed = state.clone();
        replayed.seen_fills.push(fill.key);
        replayed.last_fill_seq = fill.seq;
        assert_eq!(on_fill(&replayed, fill, &rules()), Ok(vec![]));
        let mut stale = replayed;
        stale.seen_fills.clear();
        assert_eq!(on_fill(&stale, fill, &rules()), Ok(vec![]));

        let mut fenced = state.clone();
        fenced.status = GridStatus::Stopping;
        assert_eq!(
            on_fill(&fenced, fill, &rules()),
            Ok(vec![Effect::Emit {
                event: GridEvent::Filled(fill.key)
            }])
        );

        let mut seen = state.clone();
        seen.seen_fills.push(crate::types::FillKey(100));
        let lower = GridFill {
            key: crate::types::FillKey(101),
            seq: 5,
            ..fill
        };
        assert_eq!(on_fill(&seen, lower, &rules()), Ok(vec![])); // seq < last_fill_seq (10)
    }

    #[test]
    fn on_fill_accepts_opposite_side_replenishment_at_a_level() {
        let state = plan(&input()).unwrap().state;
        let fill = GridFill {
            key: crate::types::FillKey(2),
            seq: 11,
            level: 2,
            side: Side::Buy,
            qty: Fixed::from_units(1),
        };
        assert_eq!(state.levels[2].side, Side::Sell);
        let effects = on_fill(&state, fill, &rules()).unwrap();
        assert_eq!(effects.len(), 2);
        assert!(matches!(
            effects[0],
            Effect::Emit {
                event: GridEvent::Filled(key)
            } if key == fill.key
        ));
        assert!(matches!(
            effects[1],
            Effect::OpenChild {
                level: 3,
                side: Side::Sell,
                qty,
                ..
            } if qty == fill.qty
        ));
    }

    #[test]
    fn on_fill_handles_bound_violation_edges_and_invalid_input() {
        let state = plan(&input()).unwrap().state;
        let bad_side = GridFill {
            key: crate::types::FillKey(1),
            seq: 11,
            level: 0,
            side: Side::Sell,
            qty: Fixed::from_units(1),
        };
        // A replenished child can trade opposite to the level's initial side;
        // edge levels simply have no adjacent target.
        assert_eq!(
            on_fill(&state, bad_side, &rules()),
            Ok(vec![Effect::Emit {
                event: GridEvent::Filled(bad_side.key)
            }])
        );
        let bad_qty = GridFill {
            qty: Fixed::ZERO,
            ..bad_side
        };
        assert_eq!(
            on_fill(&state, bad_qty, &rules()),
            Err(GridError::InvalidFill)
        );
        let bad_level = GridFill {
            level: 9,
            side: Side::Buy,
            ..bad_side
        };
        assert_eq!(
            on_fill(&state, bad_level, &rules()),
            Err(GridError::InvalidFill)
        );
        let unaligned = GridFill {
            qty: Fixed::from_raw(1),
            side: Side::Buy,
            ..bad_side
        };
        assert_eq!(
            on_fill(&state, unaligned, &rules()),
            Err(GridError::InvalidFill)
        );

        // Selling from zero in Long mode breaches the mode bound and fences.
        let mut zero_inventory = state.clone();
        zero_inventory.filled_qty = Fixed::ZERO;
        let sell_at_zero = GridFill {
            level: 2,
            side: Side::Sell,
            ..bad_side
        };
        let effects = on_fill(&zero_inventory, sell_at_zero, &rules()).unwrap();
        assert!(effects.iter().any(|e| matches!(e, Effect::RecordPending { action } if action.reason == StopReason::RiskReplenishBlocked)));
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetStatus {
                status: GridStatus::Stopping,
                ..
            }
        )));

        // Edge levels have no adjacent opposite level after a reference shift.
        let mut edge = state.clone();
        edge.levels[3].side = Side::Buy;
        let top_buy = GridFill {
            level: 3,
            side: Side::Buy,
            ..bad_side
        };
        assert_eq!(on_fill(&edge, top_buy, &rules()).unwrap().len(), 1);
        edge.levels[0].side = Side::Sell;
        edge.filled_qty = Fixed::from_units(10);
        let bottom_sell = GridFill {
            level: 0,
            side: Side::Sell,
            ..bad_side
        };
        assert_eq!(on_fill(&edge, bottom_sell, &rules()).unwrap().len(), 1);
    }

    #[test]
    fn on_child_terminal_never_creates_a_child() {
        let state = plan(&input()).unwrap().state;
        let outcome = ChildOutcome {
            key: ChildKey(1),
            level: 0,
            side: Side::Buy,
            filled_qty: Fixed::from_units(1),
            cancelled_qty: Fixed::from_units(1),
        };
        assert_eq!(
            on_child_terminal(&state, outcome, &rules()),
            Ok(vec![Effect::Emit {
                event: GridEvent::Reconciled(ChildKey(1))
            }])
        );
        let negative = ChildOutcome {
            filled_qty: Fixed::from_units(-1),
            ..outcome
        };
        assert_eq!(
            on_child_terminal(&state, negative, &rules()),
            Err(GridError::InvalidFill)
        );
    }

    #[test]
    fn on_observation_activates_armed_and_checks_staleness() {
        let mut state = plan(&input()).unwrap().state;
        state.status = GridStatus::Armed;
        state.params.reference_price = None;
        state.params.start_trigger = Some(Trigger {
            price: Fixed::from_units(99),
            direction: TriggerDirection::Above,
        });
        state.levels.clear();
        let decision = ObservationDecision {
            decision_id: DecisionId(5),
            epoch: 12,
            revision: 1,
            kind: ObservationKind::StartTrigger,
            price: Fixed::from_units(100),
            source: ObservationSource::LastTrade,
        };
        let effects = on_observation(&state, decision, &rules()).unwrap();
        assert!(matches!(
            effects[0],
            Effect::Emit {
                event: GridEvent::Decision(DecisionId(5))
            }
        ));
        assert_eq!(open_child_count(&effects), 4);
        assert_eq!(
            on_observation(
                &state,
                ObservationDecision {
                    revision: 2,
                    ..decision
                },
                &rules()
            ),
            Err(GridError::StaleRevision)
        );
        assert_eq!(
            on_observation(
                &state,
                ObservationDecision {
                    epoch: 9,
                    ..decision
                },
                &rules()
            ),
            Err(GridError::StaleObservation)
        );
        let not_crossed = ObservationDecision {
            price: Fixed::from_units(98),
            ..decision
        };
        assert_eq!(
            on_observation(&state, not_crossed, &rules()),
            Err(GridError::InvalidState)
        );
        let mut active = state.clone();
        active.status = GridStatus::Active;
        assert_eq!(
            on_observation(&active, decision, &rules()),
            Err(GridError::InvalidState)
        );
    }

    #[test]
    fn on_observation_handles_tp_sl_range_and_orientation() {
        let state = plan(&input()).unwrap().state;
        let tp = ObservationDecision {
            decision_id: DecisionId(1),
            epoch: 20,
            revision: 1,
            kind: ObservationKind::TakeProfit,
            price: Fixed::from_units(108),
            source: ObservationSource::Mark,
        };
        let effects = on_observation(&state, tp, &rules()).unwrap();
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetStatus {
                reason: StopReason::TakeProfit,
                status: GridStatus::Stopping,
                ..
            }
        )));
        let bad_tp = ObservationDecision {
            price: Fixed::from_units(95),
            ..tp
        };
        assert_eq!(
            on_observation(&state, bad_tp, &rules()),
            Err(GridError::InvalidState)
        );
        let sl = ObservationDecision {
            kind: ObservationKind::StopLoss,
            price: Fixed::from_units(92),
            ..tp
        };
        let effects = on_observation(&state, sl, &rules()).unwrap();
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetStatus {
                reason: StopReason::StopLoss,
                ..
            }
        )));
        let mut range_state = state.clone();
        range_state.params.range_action = Some(crate::types::RangeAction::Pause);
        let range = ObservationDecision {
            kind: ObservationKind::RangeExit,
            price: Fixed::from_units(90),
            ..tp
        };
        let effects = on_observation(&range_state, range, &rules()).unwrap();
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetStatus {
                reason: StopReason::RangeExit,
                status: GridStatus::Stopping,
                ..
            }
        )));
        assert_eq!(
            on_observation(&state, range, &rules()),
            Err(GridError::InvalidState)
        );

        let mut short = state.clone();
        short.params.mode = Mode::Short;
        short.params.take_profit = Some(Fixed::from_units(92));
        short.params.stop_loss = Some(Fixed::from_units(108));
        let short_tp = ObservationDecision {
            price: Fixed::from_units(92),
            ..tp
        };
        assert!(
            on_observation(&short, short_tp, &rules())
                .unwrap()
                .iter()
                .any(|e| matches!(
                    e,
                    Effect::SetStatus {
                        reason: StopReason::TakeProfit,
                        ..
                    }
                ))
        );
        let short_sl = ObservationDecision {
            kind: ObservationKind::StopLoss,
            price: Fixed::from_units(108),
            ..tp
        };
        assert!(
            on_observation(&short, short_sl, &rules())
                .unwrap()
                .iter()
                .any(|e| matches!(
                    e,
                    Effect::SetStatus {
                        reason: StopReason::StopLoss,
                        ..
                    }
                ))
        );
        let mut armed = state.clone();
        armed.status = GridStatus::Armed;
        assert_eq!(
            on_observation(&armed, tp, &rules()),
            Err(GridError::InvalidState)
        );
    }

    #[test]
    fn on_external_child_missing_fences_once() {
        let state = plan(&input()).unwrap().state;
        let effects = on_external_child_missing(&state, ChildKey(77)).unwrap();
        assert!(effects.iter().any(|e| matches!(e, Effect::RecordPending { action } if action.kind == PendingKind::ChildMissing)));
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::SetStatus {
                reason: StopReason::ChildMissing,
                status: GridStatus::Stopping,
                ..
            }
        )));
        let mut fenced = state;
        fenced.status = GridStatus::Paused;
        assert_eq!(
            on_external_child_missing(&fenced, ChildKey(77)),
            Err(GridError::InvalidState)
        );
        fenced.status = GridStatus::Stopping;
        assert_eq!(on_external_child_missing(&fenced, ChildKey(77)), Ok(vec![]));
    }
}
