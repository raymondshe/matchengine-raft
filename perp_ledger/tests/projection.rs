//! Perp history projection capture and snapshot-fold invariants.

use std::collections::BTreeMap;
use std::sync::Arc;

use matchengine_perp_ledger::PerpState;
use matchengine_perp_ledger::projection::ProjectionEntry;
use matchengine_perp_ledger::projection::ProjectionSnapshot;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeState;
use matchengine_perp_ledger::types::FundingNotional;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;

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

fn engine_order(side: OrderSide) -> Order {
    let mut order = Order::new(
        match side {
            OrderSide::Buy => EngineSide::Buy,
            OrderSide::Sell => EngineSide::Sell,
        },
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    order.timestamp = 1_700_000_000_000;
    order
}

fn place(order_id: u128, user: u64, side: OrderSide, client_order_id: &str) -> PerpCommand {
    PerpCommand::PlacePerpIntentWithClientOrderId {
        order_id,
        client_key: order_id,
        user,
        instrument: 1,
        side,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id: order_id + 1,
        hold_amount: Fixed::from_units(10),
        client_order_id: client_order_id.to_string(),
        engine_order: engine_order(side),
    }
}

fn fill_event() -> PerpCommand {
    PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: Arc::new(vec![PerpEvent {
            event_id: EventId {
                log_index: 5,
                ordinal: 0,
            },
            kind: PerpEventKind::Fill,
            order_sequence: 10,
            counterparty_sequence: Some(20),
            previous_sequence: None,
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::from_raw(100_000_000_000_000_000),
            maker_fee: Fixed::from_raw(50_000_000_000_000_000),
        }]),
    }
}

fn apply(state: &mut PerpState, entries: &mut Vec<ProjectionEntry>, command: PerpCommand) {
    let response = state.apply(&command);
    assert!(response.is_ok(), "{command} -> {response:?}");
    entries.extend(state.take_projection_entries());
}

#[test]
fn perp_projection_captures_orders_fills_and_transfers() {
    let mut state = PerpState::default();
    state.enable_projection_journal();
    let mut entries = Vec::new();

    apply(
        &mut state,
        &mut entries,
        PerpCommand::ConfigureInstrument { spec: spec() },
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        apply(
            &mut state,
            &mut entries,
            PerpCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        );
    }
    apply(
        &mut state,
        &mut entries,
        place(10, 7, OrderSide::Buy, "perp-buy"),
    );
    apply(
        &mut state,
        &mut entries,
        place(20, 8, OrderSide::Sell, "perp-sell"),
    );
    for (order_id, sequence) in [(10, 10), (20, 20)] {
        apply(
            &mut state,
            &mut entries,
            PerpCommand::BindPerpOrder {
                order_id,
                engine_id: 1,
                engine_sequence: sequence,
                cell: 0,
            },
        );
    }
    apply(&mut state, &mut entries, fill_event());
    apply(
        &mut state,
        &mut entries,
        PerpCommand::BeginBridgeTransfer {
            transfer_id: 30,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(25),
            direction: BridgeDirection::Deposit,
            now_ms: 1_700_000_000_100,
        },
    );
    for (to, now_ms) in [
        (BridgeState::SpotSourceApplied, 1_700_000_000_110),
        (BridgeState::SpotDestinationApplied, 1_700_000_000_120),
        (BridgeState::Complete, 1_700_000_000_130),
    ] {
        apply(
            &mut state,
            &mut entries,
            PerpCommand::AdvanceBridgeTransfer {
                transfer_id: 30,
                to,
                now_ms,
            },
        );
    }
    assert_eq!(entries.len(), state.seq() as usize);

    let mut projected = ProjectionSnapshot {
        seq: 0,
        orders: Vec::new(),
        transfers: Vec::new(),
    };
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry.seq, index as u64 + 1);
        assert_eq!(entry.entry_no, 0);
        assert!(matchengine_perp_ledger::wire::decode_command(&entry.command_payload).is_ok());
        assert!(matchengine_perp_ledger::wire::decode_response(&entry.response_payload).is_ok());
        projected.apply_entry(entry);
    }
    assert_eq!(projected, state.projection_snapshot());

    let history_ids: BTreeMap<u128, _> = entries
        .iter()
        .flat_map(|entry| {
            entry
                .delta
                .orders
                .iter()
                .map(|(id, order)| (*id, order.clone()))
        })
        .collect();
    assert_eq!(
        history_ids.get(&10).unwrap().client_order_id.as_deref(),
        Some("perp-buy")
    );
    assert_eq!(
        history_ids.get(&10).unwrap().intent.state.as_str(),
        "filled"
    );
    assert_eq!(history_ids.get(&10).unwrap().target, 1);

    let fill_entry = entries
        .iter()
        .find(|entry| !entry.delta.fills.is_empty())
        .expect("fill entry");
    assert_eq!(fill_entry.delta.fills.len(), 2);
    let taker = fill_entry
        .delta
        .fills
        .iter()
        .find(|fill| !fill.is_maker)
        .unwrap();
    let maker = fill_entry
        .delta
        .fills
        .iter()
        .find(|fill| fill.is_maker)
        .unwrap();
    assert_eq!(taker.order_id, 10);
    assert_eq!(maker.order_id, 20);
    assert_eq!(taker.order_sequence, 10);
    assert_eq!(maker.order_sequence, 20);
    assert_eq!(taker.side, OrderSide::Buy);
    assert_eq!(maker.side, OrderSide::Sell);
    assert_eq!(taker.trade_id(), 5_000);
    assert_eq!(taker.fee, Fixed::from_raw(100_000_000_000_000_000));
    assert_eq!(maker.fee, Fixed::from_raw(50_000_000_000_000_000));
    assert_eq!(taker.fee_asset, 2);
    assert_eq!(taker.realized_pnl, Fixed::ZERO);
    assert_eq!(taker.time_ms, 1_700_000_000_000);
    assert_eq!(taker.client_order_id.as_deref(), Some("perp-buy"));
    assert_eq!(maker.client_order_id.as_deref(), Some("perp-sell"));

    let transfer_entry = entries
        .iter()
        .rev()
        .find(|entry| !entry.delta.transfers.is_empty())
        .expect("transfer entry");
    let transfer = &transfer_entry.delta.transfers[0].1;
    assert_eq!(transfer.transfer_id, 30);
    assert_eq!(transfer.state, BridgeState::Complete);
    assert_eq!(transfer.amount, Fixed::from_units(25));
    assert_eq!(transfer.user, 7);
}

#[test]
fn rolled_back_placement_batch_emits_no_history_rows() {
    let mut state = PerpState::default();
    state.enable_projection_journal();
    let mut entries = Vec::new();
    apply(
        &mut state,
        &mut entries,
        PerpCommand::ConfigureInstrument { spec: spec() },
    );
    apply(
        &mut state,
        &mut entries,
        PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(10),
        },
    );
    let mut first = place(10, 7, OrderSide::Buy, "good");
    let mut second = place(11, 7, OrderSide::Buy, "bad");
    if let PerpCommand::PlacePerpIntentWithClientOrderId { hold_amount, .. } = &mut first {
        *hold_amount = Fixed::from_units(10);
    }
    if let PerpCommand::PlacePerpIntentWithClientOrderId { hold_amount, .. } = &mut second {
        *hold_amount = Fixed::from_units(1_000);
    }
    let before = entries.len();
    let response = state.apply(&PerpCommand::Batch {
        commands: vec![first, second],
    });
    assert!(matches!(
        response.outcome,
        matchengine_perp_ledger::types::PerpOutcome::Batch { applied: 2 }
    ));
    assert!(response.batch[1].is_rejected());
    let batch_entries = &state.take_projection_entries();
    assert_eq!(batch_entries.len(), 2);
    assert_eq!(entries.len(), before);
    for entry in batch_entries {
        assert!(entry.delta.orders.is_empty());
        assert!(entry.delta.fills.is_empty());
        assert!(entry.delta.transfers.is_empty());
    }
    assert!(state.projection_snapshot().orders.is_empty());
}

#[test]
fn unenabled_projection_emits_no_entries() {
    let mut state = PerpState::default();
    let response = state.apply(&PerpCommand::ConfigureInstrument { spec: spec() });
    assert!(response.is_ok());
    assert!(state.take_projection_entries().is_empty());
}

trait RejectedOutcome {
    fn is_rejected(&self) -> bool;
}

impl RejectedOutcome for matchengine_perp_ledger::types::PerpResponse {
    fn is_rejected(&self) -> bool {
        matches!(
            self.outcome,
            matchengine_perp_ledger::types::PerpOutcome::Rejected { .. }
        )
    }
}
