//! Stateless grid-observer helper and worker loop.
//!
//! The observer reads paged candidates from the spot ledger and evaluates the
//! pure grid predicates against one recorded market observation. It never
//! owns funds, orders or strategy state; every submission is an idempotent
//! evidence-bearing `ApplyGridObservationWithEvidence` command and the ledger
//! revalidates revision, epoch, source and predicate before mutating state.

use std::fmt;

use matchengine_grid_core::Fixed as CoreFixed;
use matchengine_grid_core::keys;
use matchengine_grid_core::machine;
use matchengine_grid_core::types::ObservationKind;
use matchengine_grid_core::types::StrategyId;
use matchengine_raft::order_book::Fixed;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::grid::GridDecisionCandidate;
use crate::grid::GridObservationDecision;
use crate::grid::OBS_RANGE_EXIT;
use crate::grid::OBS_START_TRIGGER;
use crate::grid::OBS_STOP_LOSS;
use crate::grid::OBS_TAKE_PROFIT;
use crate::grid::core_params;
use crate::grid::core_rules;
use crate::types::LedgerCommand;
use crate::types::LedgerOutcome;
use crate::types::LedgerResponse;
use crate::types::TargetId;

/// Decision commands submitted in one Raft entry. Batching bounds the number
/// of sequential consensus commits caused by one market observation.
const OBSERVER_COMMAND_BATCH_LIMIT: usize = 64;

/// One recorded market observation for a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridObservation {
    pub target: TargetId,
    pub price: Fixed,
    /// Monotonic observation epoch (unix milliseconds or a market sequence).
    pub epoch: u64,
    /// `0` last trade, `1` mark.
    pub source: u8,
    pub healthy: bool,
}

/// Counters returned by one observer tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObserverStats {
    pub candidates: u64,
    pub decisions: u64,
    pub submitted: u64,
    pub rejected: u64,
    pub errors: u64,
    pub pages: u64,
}

#[derive(Debug)]
pub enum ObserverError {
    Ledger(ClientError),
}

impl fmt::Display for ObserverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => write!(f, "grid observer ledger: {error}"),
        }
    }
}

impl std::error::Error for ObserverError {}

impl From<ClientError> for ObserverError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

fn fmt_fixed(value: CoreFixed) -> String {
    Fixed::from_raw(value.raw()).to_string()
}

fn source_matches(candidate: &GridDecisionCandidate, source: u8) -> bool {
    let spot = matches!(candidate.params.product, 0 | 3);
    if spot { source == 0 } else { source == 1 }
}

fn crosses_above_or_below(
    kind: ObservationKind,
    short_mode: bool,
    price: CoreFixed,
    target: CoreFixed,
) -> bool {
    let above = match kind {
        ObservationKind::StopLoss => short_mode,
        ObservationKind::TakeProfit => !short_mode,
        _ => false,
    };
    if above {
        price.raw() >= target.raw()
    } else {
        price.raw() <= target.raw()
    }
}

/// Pure deterministic evaluation for one candidate and observation. Returns
/// `None` when the candidate is not actionable, the observation is stale or
/// the product/source gate is not satisfied.
pub fn evaluate_candidate(
    candidate: &GridDecisionCandidate,
    observation: &GridObservation,
    entries_enabled: bool,
) -> Option<GridObservationDecision> {
    if !observation.healthy
        || observation.price <= Fixed::ZERO
        || observation.target != candidate.target
    {
        return None;
    }
    if observation.epoch <= candidate.decision_watermark {
        return None;
    }
    if !source_matches(candidate, observation.source) {
        return None;
    }
    let params = core_params(
        &candidate.params,
        &candidate.risk,
        candidate.reference,
        candidate.trigger,
    )?;
    let rules = core_rules(&candidate.params);
    if matches!(candidate.status, 3..=8) {
        return None;
    }
    let short_mode = candidate.params.mode == 1;
    let price = CoreFixed::from_raw(observation.price.raw());
    let (kind, kind_code, threshold) = match candidate.status {
        0 => {
            if !entries_enabled {
                return None;
            }
            let trigger = params.start_trigger?;
            let crossed = match trigger.direction {
                matchengine_grid_core::types::TriggerDirection::Above => {
                    price.raw() >= trigger.price.raw()
                }
                matchengine_grid_core::types::TriggerDirection::Below => {
                    price.raw() <= trigger.price.raw()
                }
            };
            if !crossed {
                return None;
            }
            (
                ObservationKind::StartTrigger,
                OBS_START_TRIGGER,
                trigger.price,
            )
        }
        1 | 2 => {
            let take_profit = params.take_profit;
            let stop_loss = params.stop_loss;
            if let Some(take_profit) = take_profit
                && crosses_above_or_below(
                    ObservationKind::TakeProfit,
                    short_mode,
                    price,
                    take_profit,
                )
            {
                (ObservationKind::TakeProfit, OBS_TAKE_PROFIT, take_profit)
            } else if let Some(stop_loss) = stop_loss
                && crosses_above_or_below(ObservationKind::StopLoss, short_mode, price, stop_loss)
            {
                (ObservationKind::StopLoss, OBS_STOP_LOSS, stop_loss)
            } else if candidate.status == 1
                && params.range_action.is_some()
                && (price.raw() <= params.lower_price.raw()
                    || price.raw() >= params.upper_price.raw())
            {
                (
                    ObservationKind::RangeExit,
                    OBS_RANGE_EXIT,
                    if price.raw() <= params.lower_price.raw() {
                        params.lower_price
                    } else {
                        params.upper_price
                    },
                )
            } else {
                return None;
            }
        }
        _ => return None,
    };
    // Check the core predicate too so observer and ledger share one rule set.
    let state = match candidate.reference {
        Some(reference) => {
            let mut params = params.clone();
            params.reference_price = Some(CoreFixed::from_raw(reference));
            let input = matchengine_grid_core::types::PlanInput {
                strategy_id: StrategyId(candidate.strategy_id),
                revision: candidate.revision,
                params,
                rules: rules.clone(),
                reference: matchengine_grid_core::types::PriceObservation {
                    price: CoreFixed::from_raw(reference),
                    epoch: observation.epoch.max(1),
                    source: if observation.source == 0 {
                        matchengine_grid_core::types::ObservationSource::LastTrade
                    } else {
                        matchengine_grid_core::types::ObservationSource::Mark
                    },
                },
            };
            machine::plan(&input).ok()?.state
        }
        None => {
            // Armed grid: build a minimal armed state for on_observation.
            matchengine_grid_core::types::GridState {
                strategy_id: StrategyId(candidate.strategy_id),
                semantics_version: matchengine_grid_core::GRID_SEMANTICS_VERSION,
                params: params.clone(),
                status: matchengine_grid_core::types::GridStatus::Armed,
                fence_target: matchengine_grid_core::types::FenceTarget::None,
                halt_reason: None,
                stop_reason: None,
                revision: candidate.revision,
                levels: Vec::new(),
                filled_qty: CoreFixed::ZERO,
                cancelled_qty: CoreFixed::ZERO,
                last_fill_seq: 0,
                seen_fills: Vec::new(),
                pending_actions: Vec::new(),
                decision_watermark: candidate.decision_watermark,
                next_slice: 1,
                reference: None,
            }
        }
    };
    let source = if observation.source == 0 {
        matchengine_grid_core::types::ObservationSource::LastTrade
    } else {
        matchengine_grid_core::types::ObservationSource::Mark
    };
    let decision_id = keys::decision_key(
        StrategyId(candidate.strategy_id),
        observation.epoch,
        kind_code,
    );
    let decision = matchengine_grid_core::types::ObservationDecision {
        decision_id,
        epoch: observation.epoch,
        revision: candidate.revision,
        kind,
        price,
        source,
    };
    if candidate.last_decision_id == Some(decision_id.0) {
        return None;
    }
    machine::on_observation(&state, decision, &rules).ok()?;
    let kind_label = match kind {
        ObservationKind::StartTrigger => "start_trigger",
        ObservationKind::TakeProfit => "take_profit",
        ObservationKind::StopLoss => "stop_loss",
        ObservationKind::RangeExit => "range_exit",
    };
    let evidence = format!(
        "kind={kind_label};price={};threshold={};epoch={};revision={};source={};strategy={}",
        fmt_fixed(price),
        fmt_fixed(threshold),
        observation.epoch,
        candidate.revision,
        observation.source,
        candidate.strategy_id,
    );
    Some(GridObservationDecision {
        user: candidate.owner_user_id,
        strategy_id: candidate.strategy_id,
        decision_id: decision_id.0,
        epoch: observation.epoch,
        revision: candidate.revision,
        kind: kind_code,
        price: observation.price,
        source: observation.source,
        evidence,
    })
}

/// Stateless observer for one ledger target.
pub struct GridObserver {
    ledger: LedgerClient,
    target: TargetId,
    page_limit: u32,
}

impl GridObserver {
    pub fn new(ledger: LedgerClient, target: TargetId, page_limit: u32) -> Self {
        Self {
            ledger,
            target,
            page_limit: page_limit.clamp(1, 4096),
        }
    }

    pub fn target(&self) -> TargetId {
        self.target
    }

    /// Scans a bounded page loop and submits every actionable decision. Each
    /// submission is idempotent and independently validated by the ledger.
    pub async fn tick(
        &mut self,
        observation: &GridObservation,
    ) -> Result<ObserverStats, ObserverError> {
        let mut stats = ObserverStats::default();
        if !observation.healthy || observation.price <= Fixed::ZERO {
            return Ok(stats);
        }
        let mut after = 0u64;
        let mut pending = Vec::new();
        loop {
            let page = self
                .ledger
                .grid_decision_candidates(self.target, after, self.page_limit)
                .await?;
            stats.pages += 1;
            if !page.policy.enabled {
                submit_decision_batch(&mut self.ledger, &mut pending, &mut stats).await;
                return Ok(stats);
            }
            let entries_enabled = page.policy.entries_enabled;
            stats.candidates += page.candidates.len() as u64;
            for candidate in &page.candidates {
                let Some(decision) = evaluate_candidate(candidate, observation, entries_enabled)
                else {
                    continue;
                };
                stats.decisions += 1;
                let command = LedgerCommand::ApplyGridObservationWithEvidence {
                    user: decision.user,
                    strategy_id: decision.strategy_id,
                    decision_id: decision.decision_id,
                    epoch: decision.epoch,
                    revision: decision.revision,
                    kind: decision.kind,
                    price: decision.price,
                    source: decision.source,
                    evidence: decision.evidence,
                };
                pending.push(command);
                if pending.len() >= OBSERVER_COMMAND_BATCH_LIMIT {
                    submit_decision_batch(&mut self.ledger, &mut pending, &mut stats).await;
                }
            }
            match page.next_after_strategy_id {
                Some(next) if next > after => after = next,
                _ => break,
            }
        }
        submit_decision_batch(&mut self.ledger, &mut pending, &mut stats).await;
        Ok(stats)
    }
}

async fn submit_decision_batch(
    ledger: &mut LedgerClient,
    pending: &mut Vec<LedgerCommand>,
    stats: &mut ObserverStats,
) {
    if pending.is_empty() {
        return;
    }
    let commands = std::mem::take(pending);
    let count = commands.len() as u64;
    let response = match ledger.submit(&LedgerCommand::Batch { commands }).await {
        Ok(response) => response,
        Err(_) => {
            stats.errors += count;
            return;
        }
    };
    if !matches!(&response.outcome, LedgerOutcome::Batch { .. }) || response.batch.is_empty() {
        stats.errors += count;
        return;
    }
    count_decision_responses(&response, stats);
}

fn count_decision_responses(response: &LedgerResponse, stats: &mut ObserverStats) {
    for item in &response.batch {
        match &item.outcome {
            LedgerOutcome::Grid { .. } => stats.submitted += 1,
            _ => stats.rejected += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::GridParams;
    use crate::grid::GridRisk;
    use crate::grid::GridTrigger;
    use crate::grid::TRIGGER_ABOVE;
    use crate::grid::TRIGGER_BELOW;
    use matchengine_grid_core::SCALE;

    fn params() -> GridParams {
        GridParams {
            product: 0,
            mode: 0,
            lower_price: 90 * SCALE,
            upper_price: 110 * SCALE,
            grid_count: 4,
            spacing: 0,
            quantity_per_grid: SCALE,
            leverage: 1,
            initial_position: 0,
            base_asset: 1,
            quote_asset: 2,
            margin_asset: 2,
            price_tick: SCALE,
            qty_step: SCALE,
            transfer_step: SCALE,
            min_qty: SCALE,
            max_grid_count: 200,
            allow_short: false,
            allow_cross_zero: false,
            max_leverage: 1,
            fee_buffer_bps: 10,
            initial_margin_rate_bps: 0,
            min_health_buffer: 0,
        }
    }

    fn candidate(status: u8) -> GridDecisionCandidate {
        GridDecisionCandidate {
            strategy_id: 7,
            owner_user_id: 9,
            target: 1,
            symbol_id: 1,
            status,
            revision: 1,
            params: params(),
            risk: GridRisk {
                take_profit: Some(108 * SCALE),
                stop_loss: Some(92 * SCALE),
                range_action: Some(0),
                exit_slippage_bps: 50,
            },
            trigger: None,
            reference: Some(100 * SCALE),
            decision_watermark: 10,
            last_decision_id: None,
            pending_action: None,
        }
    }

    fn observation(price: i128, epoch: u64) -> GridObservation {
        GridObservation {
            target: 1,
            price: Fixed::from_units(price),
            epoch,
            source: 0,
            healthy: true,
        }
    }

    #[test]
    fn armed_trigger_evaluates_above_below_and_entry_kill_switch() {
        let mut armed = candidate(0);
        armed.reference = None;
        armed.trigger = Some(GridTrigger {
            price: 99 * SCALE,
            direction: TRIGGER_ABOVE,
        });
        assert!(evaluate_candidate(&armed, &observation(98, 20), true).is_none());
        let decision = evaluate_candidate(&armed, &observation(99, 20), true).unwrap();
        assert_eq!(decision.kind, OBS_START_TRIGGER);
        assert!(evaluate_candidate(&armed, &observation(99, 20), false).is_none());
        armed.trigger = Some(GridTrigger {
            price: 101 * SCALE,
            direction: TRIGGER_BELOW,
        });
        assert!(evaluate_candidate(&armed, &observation(102, 20), true).is_none());
        assert!(evaluate_candidate(&armed, &observation(101, 20), true).is_some());
    }

    #[test]
    fn tp_sl_range_and_staleness_follow_product_gates() {
        let active = candidate(1);
        assert!(evaluate_candidate(&active, &observation(100, 20), true).is_none());
        let tp = evaluate_candidate(&active, &observation(108, 20), true).unwrap();
        assert_eq!(tp.kind, OBS_TAKE_PROFIT);
        let sl = evaluate_candidate(&active, &observation(92, 20), true).unwrap();
        assert_eq!(sl.kind, OBS_STOP_LOSS);
        let mut range_candidate = active.clone();
        range_candidate.risk.stop_loss = Some(80 * SCALE);
        let range = evaluate_candidate(&range_candidate, &observation(90, 20), true).unwrap();
        assert_eq!(range.kind, OBS_RANGE_EXIT);
        let mut wait_candidate = range_candidate.clone();
        wait_candidate.risk.range_action = None;
        assert!(evaluate_candidate(&wait_candidate, &observation(90, 20), true).is_none());
        assert!(evaluate_candidate(&active, &observation(108, 10), true).is_none());
        let mut stale = observation(108, 20);
        stale.healthy = false;
        assert!(evaluate_candidate(&active, &stale, true).is_none());
        let mut wrong_source = observation(108, 20);
        wrong_source.source = 1;
        assert!(evaluate_candidate(&active, &wrong_source, true).is_none());
        let mut short = candidate(1);
        short.params.product = 1;
        short.params.mode = 1;
        short.risk.take_profit = Some(92 * SCALE);
        short.risk.stop_loss = Some(108 * SCALE);
        let mut mark = observation(92, 20);
        mark.source = 1;
        assert_eq!(
            evaluate_candidate(&short, &mark, true).unwrap().kind,
            OBS_TAKE_PROFIT
        );
        mark.price = Fixed::from_units(108);
        assert_eq!(
            evaluate_candidate(&short, &mark, true).unwrap().kind,
            OBS_STOP_LOSS
        );
    }

    #[test]
    fn ids_are_deterministic_and_duplicate_decision_is_skipped() {
        let active = candidate(1);
        let first = evaluate_candidate(&active, &observation(108, 20), true).unwrap();
        let second = evaluate_candidate(&active, &observation(108, 20), true).unwrap();
        assert_eq!(first.decision_id, second.decision_id);
        let mut seen = active;
        seen.last_decision_id = Some(first.decision_id);
        assert!(evaluate_candidate(&seen, &observation(108, 20), true).is_none());
    }

    #[test]
    fn batch_responses_count_submitted_and_rejected_decisions() {
        let response = LedgerResponse {
            seq: 3,
            outcome: LedgerOutcome::Batch { applied: 2 },
            records: Vec::new(),
            batch: vec![
                LedgerResponse {
                    seq: 2,
                    outcome: LedgerOutcome::Grid {
                        strategy_id: 1,
                        revision: 2,
                    },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
                LedgerResponse {
                    seq: 3,
                    outcome: LedgerOutcome::Rejected {
                        code: crate::types::LedgerErrorCode::GridState,
                    },
                    records: Vec::new(),
                    batch: Vec::new(),
                },
            ],
        };
        let mut stats = ObserverStats::default();
        count_decision_responses(&response, &mut stats);
        assert_eq!(stats.submitted, 1);
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.errors, 0);
    }
}
