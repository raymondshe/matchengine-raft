//! 1,000-target ledger fan-out: claims, binds and per-target cursors in one
//! process. This is the state-machine evidence for the multi-target dispatcher
//! and ingestor; it does not start 1,000 engines.

use std::time::Instant;

use matchengine_perp_ledger::state::PerpState;
use matchengine_perp_ledger::types::FundingNotional;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide as PerpOrderSide;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::PerpResponse;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;

const TARGETS: u32 = 1_000;
const QUOTE: u32 = 2;

fn spec(instrument: u32) -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: instrument,
        target: u64::from(instrument),
        symbol_id: 1,
        base_asset: 1,
        quote_asset: QUOTE,
        settlement_asset: QUOTE,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        max_leverage: 20,
        margin_tiers: vec![MarginTier {
            max_notional: Fixed::from_units(1_000_000),
            max_leverage: 20,
            maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
        }],
        funding_interval_ms: 8 * 60 * 60 * 1000,
        funding_notional: FundingNotional::Mark,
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

fn apply_ok(state: &mut PerpState, command: PerpCommand) -> PerpResponse {
    let response = state.apply(&command);
    assert!(response.is_ok(), "{response:?}");
    response
}

#[test]
fn thousand_targets_claim_bind_and_advance_their_own_cursors() {
    let setup = Instant::now();
    let mut state = PerpState::default();
    for instrument in 1..=TARGETS {
        apply_ok(
            &mut state,
            PerpCommand::ConfigureInstrument {
                spec: spec(instrument),
            },
        );
    }
    for instrument in 1..=TARGETS {
        let user = u64::from(instrument);
        apply_ok(
            &mut state,
            PerpCommand::CreditCollateral {
                transfer_id: u128::from(instrument),
                user,
                asset: QUOTE,
                amount: Fixed::from_units(1_000),
            },
        );
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        engine_order.symbol_id = 1;
        apply_ok(
            &mut state,
            PerpCommand::PlacePerpIntent {
                order_id: u128::from(instrument),
                client_key: u128::from(instrument),
                user,
                instrument,
                side: PerpOrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                leverage: 10,
                reduce_only: false,
                hold_id: 1_000_000 + u128::from(instrument),
                hold_amount: Fixed::from_units(10),
                engine_order,
            },
        );
    }
    let setup = setup.elapsed();
    assert_eq!(state.stats().orders, u64::from(TARGETS));
    assert_eq!(state.stats().pending_outbox, u64::from(TARGETS));

    // One claim page covers all 1,000 targets. The lease belongs to one
    // dispatcher process; a different worker cannot take it before expiry.
    let claimed = state.claim_outbox(7, 1_000, 30_000, 4_096, &[]);
    assert_eq!(claimed.len(), TARGETS as usize);
    assert_eq!(state.stats().outbox_leases, u64::from(TARGETS));
    assert!(state.claim_outbox(8, 1_001, 30_000, 4_096, &[1]).is_empty());

    let bind = Instant::now();
    for chunk in claimed.chunks(128) {
        let commands = chunk
            .iter()
            .map(|record| PerpCommand::BindPerpOrder {
                order_id: record.order_id,
                engine_id: 1,
                engine_sequence: 1,
                cell: 0,
            })
            .collect();
        apply_ok(&mut state, PerpCommand::Batch { commands });
    }
    let bind = bind.elapsed();
    assert_eq!(state.stats().pending_outbox, 0);
    assert_eq!(state.stats().outbox_leases, 0);

    // Each target has its own engine cursor and sequence namespace. Applying a
    // lifecycle page per target is the ingestor's per-target fan-out.
    let cursor = Instant::now();
    for instrument in 1..=TARGETS {
        let target = u64::from(instrument);
        let response = state.apply(&PerpCommand::ApplyPerpEvents {
            target,
            engine_id: 1,
            events: std::sync::Arc::new(vec![PerpEvent {
                event_id: EventId {
                    log_index: u64::from(instrument),
                    ordinal: 0,
                },
                kind: PerpEventKind::Rested,
                order_sequence: 1,
                counterparty_sequence: None,
                previous_sequence: None,
                side: PerpOrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }]),
        });
        assert!(
            matches!(response.outcome, PerpOutcome::Ingested { applied: 1, .. }),
            "{response:?}"
        );
    }
    let cursor = cursor.elapsed();
    for instrument in 1..=TARGETS {
        assert_eq!(
            state
                .engine_cursor(u64::from(instrument), 1)
                .map(|cursor| cursor.log_index),
            Some(u64::from(instrument))
        );
    }

    let hash_start = Instant::now();
    let hash = state.state_hash();
    let reloaded = PerpState::from_canonical(state.canonical());
    assert_eq!(reloaded.state_hash(), hash);
    let hash = hash_start.elapsed();
    reloaded.validate().unwrap();

    println!(
        "targets={TARGETS} setup={setup:?} claim+bind={bind:?} cursor_fanout={cursor:?} state_hash+reload={hash:?}"
    );
    assert!(
        bind < std::time::Duration::from_secs(5),
        "1,000-target bind took {bind:?}"
    );
    assert!(
        cursor < std::time::Duration::from_secs(5),
        "1,000-target cursor fan-out took {cursor:?}"
    );
}
