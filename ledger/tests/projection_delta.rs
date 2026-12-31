//! Projection deltas must fold to exactly the authoritative ledger state.

use matchengine_ledger::LedgerState;
use matchengine_ledger::projection::ProjectionSnapshot;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_ledger::types::OrderSide;
use matchengine_ledger::types::OutboxKind;
use matchengine_ledger::wire;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order as EngineOrder;
use matchengine_raft::order_book::OrderSide as EngineSide;

fn engine_order(side: OrderSide, price: i128, volume: i128) -> EngineOrder {
    let side = match side {
        OrderSide::Buy => EngineSide::Buy,
        OrderSide::Sell => EngineSide::Sell,
    };
    let mut order = EngineOrder::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

fn apply(
    state: &mut LedgerState,
    projected: &mut ProjectionSnapshot,
    entries_out: &mut Vec<matchengine_ledger::projection::ProjectionEntry>,
    command: LedgerCommand,
) -> matchengine_ledger::Response {
    let response = state.apply(&command);
    let entries = state.take_projection_entries();
    for entry in entries {
        projected.apply_entry(&entry);
        entries_out.push(entry);
    }
    assert_eq!(projected, &state.projection_snapshot());
    response
}

#[test]
fn committed_commands_project_exact_final_rows_including_rollback_and_rejections() {
    let mut state = LedgerState::default();
    state.enable_projection_journal();
    let mut projected = ProjectionSnapshot {
        seq: 0,
        accounts: Vec::new(),
        holds: Vec::new(),
        orders: Vec::new(),
        outbox: Vec::new(),
    };
    let mut entries = Vec::new();

    let deposit = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(10_000),
            external_ref: 1,
        },
    );
    assert!(deposit.is_ok());
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Deposit {
            user: 8,
            asset: 1,
            amount: Fixed::from_units(1_000),
            external_ref: 2,
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::PlaceIntent {
            order_id: 10,
            client_key: 101,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 11,
            hold_asset: 2,
            hold_amount: Fixed::from_units(200),
            engine_order: engine_order(OrderSide::Buy, 100, 2),
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 20,
            client_key: 201,
            user: 8,
            target: 1,
            side: OrderSide::Sell,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 21,
            hold_asset: 1,
            hold_amount: Fixed::from_units(2),
            client_order_id: "sell-20".to_string(),
            engine_order: engine_order(OrderSide::Sell, 100, 2),
        },
    );
    assert!(
        apply(
            &mut state,
            &mut projected,
            &mut entries,
            LedgerCommand::BindOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 10,
            },
        )
        .is_ok()
    );
    assert!(
        apply(
            &mut state,
            &mut projected,
            &mut entries,
            LedgerCommand::BindOrder {
                order_id: 20,
                engine_id: 1,
                engine_sequence: 20,
            },
        )
        .is_ok()
    );
    let fill = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::SettleFill {
            event: (1, 1, 1, 0),
            taker_order: 10,
            maker_order: 20,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::ZERO,
            taker_fee_asset: 2,
            maker_fee: Fixed::ZERO,
            maker_fee_asset: 1,
        },
    );
    assert!(matches!(fill.outcome, LedgerOutcome::Settled { .. }));
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::CancelIntent { order_id: 10 },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::CancelOrder { order_id: 10 },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::AmendIntent {
            order_id: 20,
            new_price: Fixed::from_units(101),
            new_volume: Fixed::from_units(1),
            new_hold_amount: Fixed::from_units(1),
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::ConfirmAmend { order_id: 20 },
    );
    let claim = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::ClaimOutbox {
            worker: 9,
            now_ms: 1_000,
            lease_ms: 5_000,
            limit: 10,
            targets: Vec::new(),
        },
    );
    assert!(claim.is_ok(), "{claim}");
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Withdraw {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
            external_ref: 3,
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Reserve {
            hold_id: 30,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(50),
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Release {
            hold_id: 30,
            amount: Fixed::from_units(50),
        },
    );
    // A Batch entry produces one projection entry per sub-command and no
    // wrapper entry of its own.
    let batch = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Batch {
            commands: vec![
                LedgerCommand::Deposit {
                    user: 9,
                    asset: 2,
                    amount: Fixed::from_units(5),
                    external_ref: 4,
                },
                LedgerCommand::Transfer {
                    from: 7,
                    to: 9,
                    asset: 2,
                    amount: Fixed::from_units(7),
                },
            ],
        },
    );
    assert_eq!(batch.batch.len(), 2);
    let rejected = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Withdraw {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(999_999),
            external_ref: 99,
        },
    );
    assert!(matches!(rejected.outcome, LedgerOutcome::Rejected { .. }));
    // Quarantine mutates both the outbox and the order.
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::PlaceIntent {
            order_id: 50,
            client_key: 501,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 51,
            hold_asset: 2,
            hold_amount: Fixed::from_units(100),
            engine_order: engine_order(OrderSide::Buy, 100, 1),
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::QuarantineOutbox {
            order_id: 50,
            kind: OutboxKind::Submit,
            reason: "test".to_string(),
        },
    );

    assert_eq!(projected, state.projection_snapshot());
    assert_eq!(state.validate(), Ok(()));
    assert_eq!(entries.len(), state.seq() as usize);
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry.seq, index as u64 + 1);
        assert_eq!(entry.entry_no, 0);
        assert!(wire::decode_command(&entry.command_payload).is_ok());
        assert!(wire::decode_response(&entry.response_payload).is_ok());
    }
    assert!(entries.last().unwrap().ok);
    assert_eq!(entries[entries.len() - 1].seq, state.seq());
    assert!(entries.iter().any(|entry| !entry.ok));

    // Durable history rows: every created order appears in order_history and
    // the fill emits one leg per order with exact fees and trade id.
    let history_ids: std::collections::BTreeSet<u128> = entries
        .iter()
        .flat_map(|entry| entry.delta.order_history.iter().map(|(id, _)| *id))
        .collect();
    assert!(history_ids.contains(&10));
    assert!(history_ids.contains(&20));
    assert!(history_ids.contains(&50));
    let fill_entry = entries
        .iter()
        .find(|entry| !entry.delta.fills.is_empty())
        .expect("fill projection entry");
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
    assert_eq!(taker.side, OrderSide::Buy);
    assert_eq!(maker.side, OrderSide::Sell);
    assert_eq!(taker.trade_id(), 1_000);
    assert_eq!(maker.trade_id(), 1_000);
    assert_eq!(taker.volume, Fixed::from_units(1));
    assert_eq!(maker.notional, Fixed::from_units(100));
    assert_eq!(taker.client_order_id, None);
    assert_eq!(maker.client_order_id.as_deref(), Some("sell-20"));
}

#[test]
fn rolled_back_placement_batch_projects_only_restored_rows() {
    let mut state = LedgerState::default();
    state.enable_projection_journal();
    let mut projected = ProjectionSnapshot {
        seq: 0,
        accounts: Vec::new(),
        holds: Vec::new(),
        orders: Vec::new(),
        outbox: Vec::new(),
    };
    let mut entries = Vec::new();

    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(10_000),
            external_ref: 1,
        },
    );
    apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 10,
            client_key: 101,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 11,
            hold_asset: 2,
            hold_amount: Fixed::from_units(200),
            client_order_id: "buy-10".to_string(),
            engine_order: engine_order(OrderSide::Buy, 100, 2),
        },
    );
    let before_orders = state.orders().len();
    let before_outbox = state.outbox().len();
    let before_holds = state.holds().len();
    let before_available = state.available(7, 2);
    let before_held = state.held(7, 2);

    let placement = |order_id: u128, hold: i128| LedgerCommand::PlaceIntentWithClientOrderId {
        order_id,
        client_key: order_id,
        user: 7,
        target: 1,
        side: OrderSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(2),
        hold_id: order_id + 1_000,
        hold_asset: 2,
        hold_amount: Fixed::from_units(hold),
        client_order_id: format!("batch-{order_id}"),
        engine_order: engine_order(OrderSide::Buy, 100, 2),
    };
    let batch = apply(
        &mut state,
        &mut projected,
        &mut entries,
        LedgerCommand::Batch {
            commands: vec![placement(20, 200), placement(21, 199)],
        },
    );
    assert_eq!(batch.batch.len(), 2);
    assert!(!batch.batch[1].is_ok());
    assert_eq!(state.order(20), None);
    assert_eq!(state.order(21), None);
    assert_eq!(state.client_order_id(20), None);
    assert_eq!(state.client_order_id(21), None);
    assert_eq!(state.orders().len(), before_orders);
    assert_eq!(state.outbox().len(), before_outbox);
    assert_eq!(state.holds().len(), before_holds);
    assert_eq!(state.available(7, 2), before_available);
    assert_eq!(state.held(7, 2), before_held);

    let batch_entries = &entries[entries.len() - 2..];
    assert_eq!(batch_entries.len(), 2);
    for entry in batch_entries {
        assert!(entry.delta.orders.iter().all(|(_, row)| row.is_none()));
        assert!(entry.delta.holds.iter().all(|(_, row)| row.is_none()));
        assert!(entry.delta.outbox.iter().all(|(_, row)| row.is_none()));
        assert!(entry.delta.order_history.is_empty());
        assert!(entry.delta.fills.is_empty());
    }
    assert_eq!(projected, state.projection_snapshot());
    assert_eq!(entries.len(), state.seq() as usize);
}

#[test]
fn unenabled_projection_emits_no_journal_entries() {
    let mut state = LedgerState::default();
    let response = state.apply(&LedgerCommand::Deposit {
        user: 1,
        asset: 2,
        amount: Fixed::from_units(10),
        external_ref: 1,
    });
    assert!(response.is_ok());
    assert!(state.take_projection_entries().is_empty());
    let snapshot = state.projection_snapshot();
    assert_eq!(snapshot.seq, 1);
    assert_eq!(snapshot.accounts.len(), 2);
    assert!(snapshot.holds.is_empty());
    assert!(snapshot.orders.is_empty());
    assert!(snapshot.outbox.is_empty());
}
