use super::*;
use crate::types::DeliveryContractStatus;
use crate::types::DeliveryContractType;
use crate::types::DeliveryMarginTier;
use crate::types::OutboxKind;
use crate::types::PostingRole;
use crate::types::WaitOrder;
use std::sync::Arc;

fn f(value: &str) -> Fixed {
    value.parse().unwrap()
}

fn spec(status: DeliveryContractStatus) -> ContractSpec {
    ContractSpec {
        contract_id: 1,
        target: 1,
        symbol_id: 1,
        base_asset: 1,
        quote_asset: 2,
        contract_multiplier: f("100"),
        price_tick: f("1"),
        qty_step: f("1"),
        min_order: f("1"),
        max_position: f("1000000"),
        max_order: f("1000000"),
        max_leverage: 20,
        margin_tiers: vec![DeliveryMarginTier {
            max_notional_base: f("1000000"),
            max_leverage: 20,
            maintenance_margin_rate: f("0.01"),
            maintenance_amount_base: Fixed::ZERO,
        }],
        liquidation_fee_rate: f("0.01"),
        maker_fee_rate: f("0.0005"),
        taker_fee_rate: f("0.0005"),
        settlement_fee_rate: f("0.0005"),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
        expiry_ts: 4_102_444_800_000,
        last_trade_ts: 4_102_444_800_000,
        settlement_ts: 4_102_444_805_000,
        cutoff_before_expiry_ms: 600_000,
        settlement_window_ms: 1_800_000,
        min_settlement_samples: 3,
        settlement_sources: Vec::new(),
        delist_after_ms: 0,
        status,
        contract_type: DeliveryContractType::CurrentQuarter,
        display_alias: "BTCUSD_QUARTER".to_string(),
    }
}

fn engine_order(side: OrderSide, price: Fixed, volume: Fixed) -> Order {
    let mut order = Order::new(
        match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        },
        price,
        volume,
        0,
    );
    order.symbol_id = 1;
    order
}

fn fee_reserve(spec: &ContractSpec, price: Fixed, volume: Fixed) -> Fixed {
    math::fee_base(
        volume,
        spec.contract_multiplier,
        price,
        spec.maker_fee_rate
            .max(spec.taker_fee_rate)
            .max(Fixed::ZERO),
    )
    .unwrap()
}

fn required_hold(spec: &ContractSpec, price: Fixed, volume: Fixed, leverage: u32) -> Fixed {
    let margin = spec.initial_margin(volume, price, leverage).unwrap();
    margin + fee_reserve(spec, price, volume)
}

fn funded_state(collateral: &str) -> DeliveryState {
    let mut state = DeliveryState::default();
    assert!(
        state
            .apply(&DeliveryCommand::ConfigureContract {
                spec: spec(DeliveryContractStatus::Trading),
            })
            .is_ok()
    );
    for (user, transfer) in [(7_u64, 1_u128), (8, 2)] {
        let response = state.apply(&DeliveryCommand::CreditCollateral {
            transfer_id: transfer,
            user,
            asset: 1,
            amount: f(collateral),
        });
        assert!(response.is_ok(), "{:?}", response.outcome);
    }
    state
}

#[allow(clippy::too_many_arguments)]
fn place_with_hold(
    state: &mut DeliveryState,
    order_id: OrderId,
    user: UserId,
    side: OrderSide,
    price: &str,
    volume: &str,
    leverage: u32,
    reduce_only: bool,
    hold: Fixed,
) -> DeliveryResponse {
    let price = f(price);
    let volume = f(volume);
    state.apply(&DeliveryCommand::PlaceDeliveryIntent {
        order_id,
        client_key: order_id,
        user,
        contract: 1,
        side,
        price,
        volume,
        leverage,
        reduce_only,
        hold_id: order_id,
        hold_amount: hold,
        engine_order: engine_order(side, price, volume),
    })
}

#[allow(clippy::too_many_arguments)]
fn place(
    state: &mut DeliveryState,
    order_id: OrderId,
    user: UserId,
    side: OrderSide,
    price: &str,
    volume: &str,
    leverage: u32,
    reduce_only: bool,
) -> DeliveryResponse {
    let price_value = f(price);
    let volume_value = f(volume);
    let spec = state.contracts.get(&1).cloned().unwrap();
    let hold = if reduce_only {
        fee_reserve(&spec, price_value, volume_value)
    } else {
        required_hold(&spec, price_value, volume_value, leverage)
    };
    place_with_hold(
        state,
        order_id,
        user,
        side,
        price,
        volume,
        leverage,
        reduce_only,
        hold,
    )
}

fn bind(state: &mut DeliveryState, order_id: OrderId, sequence: u64) {
    let response = state.apply(&DeliveryCommand::BindDeliveryOrder {
        order_id,
        engine_id: 1,
        engine_sequence: sequence,
        cell: 0,
    });
    assert!(response.is_ok(), "{:?}", response.outcome);
}

fn fill_event(
    log_index: u64,
    taker_sequence: u64,
    maker_sequence: u64,
    side: OrderSide,
    price: &str,
    volume: &str,
) -> DeliveryEvent {
    DeliveryEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind: DeliveryEventKind::Fill,
        order_sequence: taker_sequence,
        counterparty_sequence: Some(maker_sequence),
        previous_sequence: None,
        side,
        price: f(price),
        volume: f(volume),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    }
}

fn apply_fill(
    state: &mut DeliveryState,
    log_index: u64,
    taker_sequence: u64,
    maker_sequence: u64,
    side: OrderSide,
    price: &str,
    volume: &str,
) {
    let event = fill_event(
        log_index,
        taker_sequence,
        maker_sequence,
        side,
        price,
        volume,
    );
    let response = state.apply(&DeliveryCommand::ApplyDeliveryEvents {
        target: 1,
        engine_id: 1,
        events: Arc::new(vec![event]),
    });
    assert!(response.is_ok(), "{:?}", response.outcome);
    assert!(state.validate().is_ok(), "{:?}", state.validate());
}

#[test]
fn apply_reports_post_apply_watermark_for_single_and_batch_commands() {
    let mut state = DeliveryState::default();
    let first = state.apply(&DeliveryCommand::CreditCollateral {
        transfer_id: 1,
        user: 7,
        asset: 2,
        amount: f("100"),
    });
    assert!(first.is_ok(), "{:?}", first.outcome);
    assert_eq!(first.seq, 1);
    assert_eq!(state.seq(), 1);

    let batch = state.apply(&DeliveryCommand::Batch {
        commands: vec![
            DeliveryCommand::CreditCollateral {
                transfer_id: 2,
                user: 8,
                asset: 2,
                amount: f("200"),
            },
            DeliveryCommand::CreditCollateral {
                transfer_id: 3,
                user: 9,
                asset: 2,
                amount: f("300"),
            },
        ],
    });
    assert_eq!(batch.seq, 3);
    assert_eq!(batch.batch[0].seq, 2);
    assert_eq!(batch.batch[1].seq, 3);
    assert_eq!(state.seq(), 3);
}

#[test]
fn contract_lifecycle_status_gates_new_risk_and_allows_close_only_reductions() {
    let mut state = DeliveryState::default();
    let response = state.apply(&DeliveryCommand::ConfigureContract {
        spec: spec(DeliveryContractStatus::Listed),
    });
    assert!(response.is_ok(), "{:?}", response.outcome);
    state.apply(&DeliveryCommand::CreditCollateral {
        transfer_id: 1,
        user: 7,
        asset: 1,
        amount: f("1"),
    });
    // Listed rejects new risk.
    let rejected = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractNotTrading
        }
    ));
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::Trading,
            })
            .is_ok()
    );
    let placed = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(placed.is_ok(), "{:?}", placed.outcome);
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::CloseOnly,
            })
            .is_ok()
    );
    // CloseOnly rejects a new risk-increasing order but allows cancels.
    let rejected = place(&mut state, 11, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractNotTrading
        }
    ));
    let cancel = state.apply(&DeliveryCommand::CancelDeliveryIntent { order_id: 10 });
    assert!(cancel.is_ok(), "{:?}", cancel.outcome);
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::ExpiryHalt,
            })
            .is_ok()
    );
    let rejected = place(&mut state, 12, 7, OrderSide::Sell, "10000", "1", 10, true);
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractNotTrading
        }
    ));
}

#[test]
fn inverse_fill_accounting_fees_margin_and_harmonic_entry() {
    let mut state = funded_state("2");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");

    let long = state.positions.get(&(7, 1)).copied().unwrap();
    let short = state.positions.get(&(8, 1)).copied().unwrap();
    assert_eq!(long.size, f("100"));
    assert_eq!(short.size, f("-100"));
    assert_eq!(long.entry_price, f("10000"));
    assert_eq!(long.margin, f("0.1"));
    assert_eq!(short.margin, f("0.1"));
    assert_eq!(state.available(7, 1), f("1.8995"));
    assert_eq!(state.available(8, 1), f("1.8995"));
    assert_eq!(state.held(7, 1), f("0.1"));
    assert_eq!(
        state.accounts.get(&AccountKey::fee(1)).unwrap().available,
        f("0.001")
    );
    assert_eq!(state.orders.get(&10).unwrap().state, OrderState::Filled);
    assert_eq!(state.orders.get(&20).unwrap().state, OrderState::Filled);

    // Add to both sides at 11000; the harmonic entry is shared.
    let buy2 = place(&mut state, 11, 7, OrderSide::Buy, "11000", "100", 10, false);
    assert!(buy2.is_ok(), "{:?}", buy2.outcome);
    let sell2 = place(
        &mut state,
        21,
        8,
        OrderSide::Sell,
        "11000",
        "100",
        10,
        false,
    );
    assert!(sell2.is_ok(), "{:?}", sell2.outcome);
    bind(&mut state, 11, 3);
    bind(&mut state, 21, 4);
    apply_fill(&mut state, 2, 3, 4, OrderSide::Buy, "11000", "100");
    let long = state.positions.get(&(7, 1)).copied().unwrap();
    let expected_entry =
        math::entry_price_after_add(f("100"), f("10000"), f("100"), f("11000")).unwrap();
    assert_eq!(long.size, f("200"));
    assert_eq!(long.entry_price, expected_entry);
    assert!(long.entry_price < f("10500"));
    assert!(state.validate().is_ok());
}

#[test]
fn partial_close_and_flip_realize_inverse_pnl() {
    let mut state = funded_state("5");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");

    // User 7 sells 50 at 11000; user 8 buys 50 at 11000.
    let sell_close = place(&mut state, 30, 7, OrderSide::Sell, "11000", "50", 10, true);
    assert!(sell_close.is_ok(), "{:?}", sell_close.outcome);
    let buy_close = place(&mut state, 40, 8, OrderSide::Buy, "11000", "50", 10, true);
    assert!(buy_close.is_ok(), "{:?}", buy_close.outcome);
    bind(&mut state, 30, 3);
    bind(&mut state, 40, 4);
    apply_fill(&mut state, 2, 3, 4, OrderSide::Sell, "11000", "50");
    let long = state.positions.get(&(7, 1)).copied().unwrap();
    assert_eq!(long.size, f("50"));
    assert_eq!(long.entry_price, f("10000"));
    let expected_pnl = math::realized_pnl(f("50"), f("10000"), f("11000"), f("100")).unwrap();
    assert_eq!(long.realized_pnl, expected_pnl);
    assert!(expected_pnl > Fixed::ZERO);
    assert_eq!(long.margin, f("0.05"));
    assert!(state.validate().is_ok());

    // User 7 sells 100 at 12000: close the 50 long and open a 50 short.
    let flip_sell = place(
        &mut state,
        31,
        7,
        OrderSide::Sell,
        "12000",
        "100",
        10,
        false,
    );
    assert!(flip_sell.is_ok(), "{:?}", flip_sell.outcome);
    let flip_buy = place(&mut state, 41, 8, OrderSide::Buy, "12000", "100", 10, false);
    assert!(flip_buy.is_ok(), "{:?}", flip_buy.outcome);
    bind(&mut state, 31, 5);
    bind(&mut state, 41, 6);
    apply_fill(&mut state, 3, 5, 6, OrderSide::Sell, "12000", "100");
    let long = state.positions.get(&(7, 1)).copied().unwrap();
    assert_eq!(long.size, f("-50"));
    assert_eq!(long.entry_price, f("12000"));
    assert!(long.realized_pnl > expected_pnl);
    assert!(state.validate().is_ok());
}

#[test]
fn expiry_settlement_pages_idempotently_and_rejects_conflicts() {
    let mut state = funded_state("2");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");

    // Cannot settle while Trading or before ExpiryHalt.
    let early = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("10500"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 3,
        evidence: "test".to_string(),
        max_positions: 1,
    });
    assert!(matches!(
        early.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractNotTrading
        }
    ));
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::ExpiryHalt,
            })
            .is_ok()
    );
    // Insufficient samples are rejected fail-closed.
    let bad_samples = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("10500"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 2,
        evidence: "test".to_string(),
        max_positions: 1,
    });
    assert!(matches!(
        bad_samples.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InvalidOrder
        }
    ));

    // First page settles one user and keeps the contract Settling.
    let first = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("10500"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 3,
        evidence: "window:10500".to_string(),
        max_positions: 1,
    });
    assert!(matches!(
        first.outcome,
        DeliveryOutcome::Settlement {
            settled: 1,
            remaining: 1,
            done: false,
            ..
        }
    ));
    assert_eq!(
        state.contracts.get(&1).unwrap().status,
        DeliveryContractStatus::Settling
    );
    assert_eq!(state.positions.len(), 1);

    // Repeating the same page price is idempotent and finishes the other user.
    let second = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("10500"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 3,
        evidence: "window:10500".to_string(),
        max_positions: 10,
    });
    assert!(matches!(
        second.outcome,
        DeliveryOutcome::Settlement {
            settled: 1,
            remaining: 0,
            done: true,
            ..
        }
    ));
    assert!(state.positions.is_empty());
    assert_eq!(
        state.contracts.get(&1).unwrap().status,
        DeliveryContractStatus::Settled
    );
    assert!(state.validate().is_ok());
    let settlement = state.settlement_view(1).unwrap();
    assert_eq!(settlement.settlement_price, f("10500"));
    let records = state.settlement_records_view(1, 10);
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.contracts == f("100")));
    // Long gross PnL is positive; short is negative and symmetric in magnitude.
    let long = records.iter().find(|record| record.long).unwrap();
    let short = records.iter().find(|record| !record.long).unwrap();
    assert_eq!(long.realized_pnl, -short.realized_pnl);
    assert_eq!(long.settlement_fee, short.settlement_fee);

    // A conflicting price or epoch is rejected after settlement.
    let conflict = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("10600"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 3,
        evidence: "different".to_string(),
        max_positions: 10,
    });
    assert!(matches!(
        conflict.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::SettlementConflict
        }
    ));
    // Settled is an immutable boundary; only Delisted may follow.
    let reverted = state.apply(&DeliveryCommand::SetContractStatus {
        contract: 1,
        status: DeliveryContractStatus::Trading,
    });
    assert!(matches!(
        reverted.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InvalidOrder
        }
    ));
    assert_eq!(
        state.contracts.get(&1).unwrap().status,
        DeliveryContractStatus::Settled
    );
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::Delisted,
            })
            .is_ok()
    );
}

#[test]
fn settlement_draws_insurance_and_records_shortfall_without_negative_balance() {
    let mut state = DeliveryState::default();
    assert!(
        state
            .apply(&DeliveryCommand::ConfigureContract {
                spec: spec(DeliveryContractStatus::Trading),
            })
            .is_ok()
    );
    // One user with just enough collateral for the order hold.
    let hold = required_hold(
        &spec(DeliveryContractStatus::Trading),
        f("10000"),
        f("100"),
        10,
    );
    assert!(
        state
            .apply(&DeliveryCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: 1,
                amount: hold,
            })
            .is_ok()
    );
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    // Counterparty with ample collateral.
    assert!(
        state
            .apply(&DeliveryCommand::CreditCollateral {
                transfer_id: 2,
                user: 8,
                asset: 1,
                amount: f("5"),
            })
            .is_ok()
    );
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");
    // Fund a tiny insurance pool so the loss shortfall is partially covered.
    assert!(
        state
            .apply(&DeliveryCommand::FundInsurance {
                transfer_id: 9,
                pool: 1,
                asset: 1,
                amount: f("0.01"),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::ExpiryHalt,
            })
            .is_ok()
    );
    let settle = state.apply(&DeliveryCommand::SettleDeliveryBatch {
        contract: 1,
        epoch: 1,
        settlement_price: f("4000"),
        settlement_ts: 4_102_444_805_000,
        window_start_ms: 4_102_444_803_200,
        window_end_ms: 4_102_444_805_000,
        sample_count: 3,
        evidence: "crash".to_string(),
        max_positions: 10,
    });
    assert!(matches!(
        settle.outcome,
        DeliveryOutcome::Settlement { done: true, .. }
    ));
    assert!(state.available(7, 1) >= Fixed::ZERO);
    let records = state.settlement_records_view(1, 10);
    let long = records.iter().find(|record| record.long).unwrap();
    assert!(long.shortfall > Fixed::ZERO);
    assert!(state.validate().is_ok());
}

#[test]
fn canonical_round_trip_preserves_delivery_state() {
    let mut state = funded_state("2");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok());
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok());
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");
    let canonical = state.canonical();
    let restored = DeliveryState::from_canonical(canonical);
    assert_eq!(state.state_hash(), restored.state_hash());
    assert!(restored.validate().is_ok());
    assert_eq!(restored.positions.len(), 2);
}

#[test]
fn posting_fills_use_the_cell_spec_fee_not_the_event_fee() {
    let mut state = funded_state("2");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok());
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok());
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    // Posting says fee 0; the ledger must compute 0.0005 BTC from the spec.
    let posting = DeliveryPosting {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: DeliveryEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: f("10000"),
        volume: f("100"),
        notional: Fixed::ZERO,
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&DeliveryCommand::ApplyDeliveryPostings {
        target: 1,
        engine_id: 1,
        cursor: EventId {
            log_index: 1,
            ordinal: 0,
        },
        postings: vec![posting],
    });
    assert!(response.is_ok(), "{:?}", response.outcome);
    assert_eq!(
        state.accounts.get(&AccountKey::fee(1)).unwrap().available,
        f("0.0005")
    );
    assert!(state.validate().is_ok());
}

#[test]
fn reduce_only_place_holds_only_fee_reserve_and_releases_it() {
    // User 7 opens a 100-contract long: margin 0.1 + fee 0.0005 leaves
    // 0.0008 available. A reduce-only close needs only the 0.0005 fee
    // reserve, even though its full initial-margin hold would be 0.1005.
    let mut state = funded_state("0.1013");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");
    assert_eq!(state.available(7, 1), f("0.0008"));
    assert_eq!(state.held(7, 1), f("0.1"));

    let spec = state.contracts.get(&1).cloned().unwrap();
    let full_hold = required_hold(&spec, f("10000"), f("100"), 10);
    let fee = fee_reserve(&spec, f("10000"), f("100"));
    assert_eq!(full_hold, f("0.1005"));
    assert_eq!(fee, f("0.0005"));
    assert!(state.available(7, 1) < full_hold);
    assert!(state.available(7, 1) > fee);

    // Even a caller submitting the legacy full-margin hold only has the fee
    // reserve debited, recorded on the order/hold and eventually released.
    let placed = place_with_hold(
        &mut state,
        30,
        7,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        true,
        full_hold,
    );
    match &placed.outcome {
        DeliveryOutcome::Intent {
            order_id,
            hold_id,
            state: order_state,
            available,
            held,
        } => {
            assert_eq!(*order_id, 30);
            assert_eq!(*hold_id, 30);
            assert_eq!(*order_state, OrderState::PendingSubmit);
            assert_eq!(*available, f("0.0003"));
            assert_eq!(*held, f("0.1005"));
        }
        other => panic!("expected intent, got {other:?}"),
    }
    let order = state.orders.get(&30).unwrap();
    assert!(order.reduce_only);
    assert_eq!(order.hold_amount, fee);
    assert_eq!(state.hold_remaining(30), Some(fee));
    assert_eq!(state.available(7, 1), f("0.0003"));
    assert_eq!(state.held(7, 1), f("0.1005"));
    assert!(state.validate().is_ok());

    // A reduce-only hold below the fee reserve is rejected.
    let underfunded = place_with_hold(
        &mut state,
        31,
        7,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        true,
        f("0.0004"),
    );
    assert!(matches!(
        underfunded.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InsufficientCollateral
        }
    ));

    bind(&mut state, 30, 3);
    let cancelled = state.apply(&DeliveryCommand::ApplyDeliveryEvents {
        target: 1,
        engine_id: 1,
        events: Arc::new(vec![DeliveryEvent {
            event_id: EventId {
                log_index: 2,
                ordinal: 0,
            },
            kind: DeliveryEventKind::Cancelled,
            order_sequence: 3,
            counterparty_sequence: None,
            previous_sequence: None,
            side: OrderSide::Sell,
            price: f("10000"),
            volume: f("100"),
            notional: Fixed::ZERO,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
        }]),
    });
    assert!(cancelled.is_ok(), "{:?}", cancelled.outcome);
    assert_eq!(state.orders.get(&30).unwrap().state, OrderState::Cancelled);
    assert_eq!(state.hold_remaining(30), None);
    assert_eq!(state.available(7, 1), f("0.0008"));
    assert_eq!(state.held(7, 1), f("0.1"));
    assert!(state.validate().is_ok());
}

#[test]
fn reduce_only_conditional_holds_only_fee_reserve_and_releases_it() {
    let mut state = funded_state("0.0008");
    let spec = state.contracts.get(&1).cloned().unwrap();
    let full_hold = required_hold(&spec, f("10000"), f("100"), 10);
    let fee = fee_reserve(&spec, f("10000"), f("100"));
    assert_eq!(full_hold, f("0.1005"));
    assert_eq!(fee, f("0.0005"));

    // A non-reduce-only conditional still needs the full initial margin.
    let rejected = state.apply(&DeliveryCommand::PlaceDeliveryConditional {
        order_id: 20,
        client_key: 20,
        user: 7,
        contract: 1,
        side: OrderSide::Buy,
        price: f("10000"),
        volume: f("100"),
        leverage: 10,
        reduce_only: false,
        trigger_kind: TriggerKind::TakeProfit,
        trigger_price: f("11000"),
        trigger_source: TriggerSource::Mark,
        engine_order: engine_order(OrderSide::Buy, f("10000"), f("100")),
    });
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InsufficientCollateral
        }
    ));

    // The reduce-only conditional with the same collateral reserves only its
    // worst-case fee reserve.
    let placed = state.apply(&DeliveryCommand::PlaceDeliveryConditional {
        order_id: 30,
        client_key: 30,
        user: 7,
        contract: 1,
        side: OrderSide::Sell,
        price: f("10000"),
        volume: f("100"),
        leverage: 10,
        reduce_only: true,
        trigger_kind: TriggerKind::TakeProfit,
        trigger_price: f("11000"),
        trigger_source: TriggerSource::Mark,
        engine_order: engine_order(OrderSide::Sell, f("10000"), f("100")),
    });
    match &placed.outcome {
        DeliveryOutcome::Conditional {
            order_id,
            hold_id,
            state: conditional_state,
            available,
            held,
        } => {
            assert_eq!(*order_id, 30);
            assert_eq!(*hold_id, 30);
            assert_eq!(*conditional_state, ConditionalState::Pending);
            assert_eq!(*available, f("0.0003"));
            assert_eq!(*held, f("0.0005"));
        }
        other => panic!("expected conditional, got {other:?}"),
    }
    let conditional = state.conditionals.get(&30).unwrap();
    assert!(conditional.reduce_only);
    assert_eq!(conditional.hold_amount, fee);
    assert_eq!(state.hold_remaining(30), Some(fee));
    assert_eq!(state.available(7, 1), f("0.0003"));
    assert_eq!(state.held(7, 1), f("0.0005"));
    assert!(state.validate().is_ok());

    let cancelled = state.apply(&DeliveryCommand::CancelDeliveryConditional { order_id: 30 });
    assert!(cancelled.is_ok(), "{:?}", cancelled.outcome);
    assert_eq!(
        state.conditionals.get(&30).unwrap().state,
        ConditionalState::Cancelled
    );
    assert_eq!(state.hold_remaining(30), None);
    assert_eq!(state.available(7, 1), f("0.0008"));
    assert_eq!(state.held(7, 1), Fixed::ZERO);
    assert!(state.validate().is_ok());
}

#[test]
fn non_reduce_only_place_still_requires_full_margin() {
    let mut state = funded_state("0.0008");
    let rejected = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InsufficientCollateral
        }
    ));
    assert_eq!(state.available(7, 1), f("0.0008"));
    assert_eq!(state.held(7, 1), Fixed::ZERO);
    assert!(state.holds.is_empty());
    assert!(state.validate().is_ok());
}

#[test]
fn mark_checkpoint_rejects_deviation_from_previous_accepted_mark() {
    let mut state = funded_state("1");
    let first = state.apply(&DeliveryCommand::SetMarkCheckpoint {
        epoch: 1,
        marks: vec![(
            1,
            MarkPoint {
                index: f("100"),
                mark: f("100"),
                timestamp_ms: 1_000,
            },
        )],
    });
    assert!(first.is_ok(), "{:?}", first.outcome);

    let rejected = state.apply(&DeliveryCommand::SetMarkCheckpoint {
        epoch: 2,
        marks: vec![(
            1,
            MarkPoint {
                index: f("106"),
                mark: f("106"),
                timestamp_ms: 2_000,
            },
        )],
    });
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::MarkDeviation
        }
    ));
    assert_eq!(state.mark_checkpoint.get(&1).unwrap().mark, f("100"));
    assert_eq!(state.mark_epoch, 1);

    let accepted = state.apply(&DeliveryCommand::SetMarkCheckpoint {
        epoch: 2,
        marks: vec![(
            1,
            MarkPoint {
                index: f("104"),
                mark: f("104"),
                timestamp_ms: 3_000,
            },
        )],
    });
    assert!(accepted.is_ok(), "{:?}", accepted.outcome);
    assert_eq!(state.mark_checkpoint.get(&1).unwrap().mark, f("104"));
    assert_eq!(state.mark_epoch, 2);
}

#[test]
fn configure_contract_updates_metadata_and_preserves_runtime_status() {
    let mut state = DeliveryState::default();
    let base = spec(DeliveryContractStatus::Trading);
    assert!(
        state
            .apply(&DeliveryCommand::ConfigureContract { spec: base.clone() })
            .is_ok()
    );
    assert!(
        state
            .apply(&DeliveryCommand::SetContractStatus {
                contract: 1,
                status: DeliveryContractStatus::CloseOnly,
            })
            .is_ok()
    );
    // A promoted contract re-bootstrap updates alias/type without reverting
    // the live lifecycle status.
    let mut promoted = base.clone();
    promoted.status = DeliveryContractStatus::Trading;
    promoted.contract_type = DeliveryContractType::NextQuarter;
    promoted.display_alias = "BTCUSD_NEXT_QUARTER".to_string();
    let response = state.apply(&DeliveryCommand::ConfigureContract { spec: promoted });
    assert!(matches!(
        response.outcome,
        DeliveryOutcome::Configured { contract: 1 }
    ));
    let stored = state.contracts.get(&1).unwrap();
    assert_eq!(stored.status, DeliveryContractStatus::CloseOnly);
    assert_eq!(stored.contract_type, DeliveryContractType::NextQuarter);
    assert_eq!(stored.display_alias, "BTCUSD_NEXT_QUARTER");
    assert!(state.validate().is_ok());

    let updated = state.apply(&DeliveryCommand::UpdateContractSpec {
        contract: 1,
        contract_type: DeliveryContractType::CurrentQuarter,
        display_alias: "BTCUSD_QUARTER".to_string(),
    });
    assert!(matches!(
        updated.outcome,
        DeliveryOutcome::ContractUpdated { contract: 1 }
    ));
    assert_eq!(
        state.contracts.get(&1).unwrap().display_alias,
        "BTCUSD_QUARTER"
    );
    assert_eq!(
        state.contracts.get(&1).unwrap().status,
        DeliveryContractStatus::CloseOnly
    );

    // Immutable term changes are still rejected.
    let mut changed = base;
    changed.price_tick = f("0.2");
    let rejected = state.apply(&DeliveryCommand::ConfigureContract { spec: changed });
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractExists
        }
    ));
    let unknown = state.apply(&DeliveryCommand::UpdateContractSpec {
        contract: 99,
        contract_type: DeliveryContractType::CurrentQuarter,
        display_alias: "X".to_string(),
    });
    assert!(matches!(
        unknown.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::UnknownContract
        }
    ));
}

#[test]
fn admin_close_expires_orders_cancels_conditionals_settles_and_releases_holds() {
    let mut state = funded_state("5");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");

    // One resting order plus one pending reduce-only conditional still hold
    // collateral when the administrative close runs.
    let resting = place(&mut state, 30, 7, OrderSide::Buy, "9000", "1", 10, false);
    assert!(resting.is_ok(), "{:?}", resting.outcome);
    bind(&mut state, 30, 3);
    let conditional = state.apply(&DeliveryCommand::PlaceDeliveryConditional {
        order_id: 40,
        client_key: 40,
        user: 8,
        contract: 1,
        side: OrderSide::Buy,
        price: f("11000"),
        volume: f("100"),
        leverage: 10,
        reduce_only: true,
        trigger_kind: TriggerKind::TakeProfit,
        trigger_price: f("9000"),
        trigger_source: TriggerSource::Mark,
        engine_order: engine_order(OrderSide::Buy, f("11000"), f("100")),
    });
    assert!(
        matches!(conditional.outcome, DeliveryOutcome::Conditional { .. }),
        "{:?}",
        conditional.outcome
    );
    assert!(state.held(7, 1) > Fixed::ZERO);
    assert!(state.held(8, 1) > Fixed::ZERO);
    assert_eq!(state.positions.len(), 2);

    let closed = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: f("10500"),
        now_ms: 1_000_000,
        reason: "manual chain rotation".to_string(),
    });
    match closed.outcome {
        DeliveryOutcome::AdminClosed {
            contract,
            orders_expired,
            conditionals_cancelled,
            positions_settled,
            settlement_price,
            settlement_ts,
            status,
            already_closed,
        } => {
            assert_eq!(contract, 1);
            assert_eq!(orders_expired, 1);
            assert_eq!(conditionals_cancelled, 1);
            assert_eq!(positions_settled, 2);
            assert_eq!(settlement_price, f("10500"));
            assert_eq!(settlement_ts, 1_000_000);
            assert_eq!(status, DeliveryContractStatus::Delisted);
            assert!(!already_closed);
        }
        other => panic!("expected admin closed, got {other:?}"),
    }
    assert_eq!(
        state.contracts.get(&1).unwrap().status,
        DeliveryContractStatus::Delisted
    );
    assert!(state.positions.is_empty());
    assert!(state.holds.is_empty());
    assert_eq!(state.held(7, 1), Fixed::ZERO);
    assert_eq!(state.held(8, 1), Fixed::ZERO);
    assert!(state.available(7, 1) >= Fixed::ZERO);
    assert!(state.available(8, 1) >= Fixed::ZERO);
    assert!(
        state
            .outbox
            .values()
            .all(|record| record.state != OutboxState::Pending)
    );
    assert_eq!(state.settlement_records.len(), 2);
    let settlement = state.settlements.get(&1).unwrap();
    assert_eq!(settlement.settlement_price, f("10500"));
    assert_eq!(settlement.sample_count, 3);
    assert_eq!(settlement.evidence, "manual chain rotation");
    assert!(state.validate().is_ok());

    // Repeating the close is idempotent and keeps the original immutable
    // settlement record even when a different price is supplied.
    let replay = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: f("99999"),
        now_ms: 2_000_000,
        reason: "retry".to_string(),
    });
    match replay.outcome {
        DeliveryOutcome::AdminClosed {
            orders_expired,
            conditionals_cancelled,
            positions_settled,
            settlement_price,
            settlement_ts,
            status,
            already_closed,
            ..
        } => {
            assert_eq!(orders_expired, 0);
            assert_eq!(conditionals_cancelled, 0);
            assert_eq!(positions_settled, 0);
            assert_eq!(settlement_price, f("10500"));
            assert_eq!(settlement_ts, 1_000_000);
            assert_eq!(status, DeliveryContractStatus::Delisted);
            assert!(already_closed);
        }
        other => panic!("expected idempotent close, got {other:?}"),
    }
    assert!(state.validate().is_ok());
}

#[test]
fn admin_close_without_price_requires_a_fresh_mark_checkpoint() {
    let mut state = funded_state("5");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");

    let missing = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: Fixed::ZERO,
        now_ms: 10_000,
        reason: "no price".to_string(),
    });
    assert!(matches!(
        missing.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::StaleMark
        }
    ));
    let checkpoint = state.apply(&DeliveryCommand::SetMarkCheckpoint {
        epoch: 1,
        marks: vec![(
            1,
            MarkPoint {
                index: f("10300"),
                mark: f("10300"),
                timestamp_ms: 9_000,
            },
        )],
    });
    assert!(checkpoint.is_ok(), "{:?}", checkpoint.outcome);
    let stale = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: Fixed::ZERO,
        now_ms: 20_000,
        reason: "stale price".to_string(),
    });
    assert!(matches!(
        stale.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::StaleMark
        }
    ));
    let closed = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: Fixed::ZERO,
        now_ms: 12_000,
        reason: "fresh mark".to_string(),
    });
    match closed.outcome {
        DeliveryOutcome::AdminClosed {
            settlement_price,
            positions_settled,
            status,
            ..
        } => {
            assert_eq!(settlement_price, f("10300"));
            assert_eq!(positions_settled, 2);
            assert_eq!(status, DeliveryContractStatus::Delisted);
        }
        other => panic!("expected mark-priced close, got {other:?}"),
    }
    assert!(state.validate().is_ok());
}

#[test]
fn admin_closed_contract_ignores_late_fills_and_rejects_new_risk() {
    let mut state = funded_state("5");
    let buy = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(buy.is_ok(), "{:?}", buy.outcome);
    let sell = place(
        &mut state,
        20,
        8,
        OrderSide::Sell,
        "10000",
        "100",
        10,
        false,
    );
    assert!(sell.is_ok(), "{:?}", sell.outcome);
    bind(&mut state, 10, 1);
    bind(&mut state, 20, 2);
    apply_fill(&mut state, 1, 1, 2, OrderSide::Buy, "10000", "100");
    let closed = state.apply(&DeliveryCommand::AdminCloseContract {
        contract: 1,
        settlement_price: f("10500"),
        now_ms: 1_500_000,
        reason: "rotation".to_string(),
    });
    assert!(
        matches!(closed.outcome, DeliveryOutcome::AdminClosed { .. }),
        "{:?}",
        closed.outcome
    );
    let positions_before = state.positions.len();
    let available_before = (state.available(7, 1), state.available(8, 1));
    // A late fill replay referencing already-settled sequences must be
    // ignored rather than reopening positions.
    let late = state.apply(&DeliveryCommand::ApplyDeliveryEvents {
        target: 1,
        engine_id: 1,
        events: Arc::new(vec![fill_event(2, 1, 2, OrderSide::Buy, "10500", "100")]),
    });
    assert!(late.is_ok(), "{:?}", late.outcome);
    assert_eq!(state.positions.len(), positions_before);
    assert_eq!(
        (state.available(7, 1), state.available(8, 1)),
        available_before
    );
    let rejected = place(&mut state, 30, 7, OrderSide::Buy, "10500", "1", 10, false);
    assert!(matches!(
        rejected.outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::ContractNotTrading
        }
    ));
    assert!(state.validate().is_ok());
}

#[test]
fn wait_order_view_tracks_submit_cancel_and_amend_predicates() {
    let mut state = funded_state("1000000");
    let placed = place(&mut state, 10, 7, OrderSide::Buy, "10000", "100", 10, false);
    assert!(placed.is_ok(), "{:?}", placed.outcome);
    let wait = |kind: OutboxKind| WaitOrder {
        order_id: 10,
        kind,
        wait_ms: 1_000,
    };
    assert!(state.wait_order_view(&wait(OutboxKind::Submit)).is_none());
    bind(&mut state, 10, 1);
    assert!(state.wait_order_view(&wait(OutboxKind::Submit)).is_some());

    let hold = state.orders.get(&10).unwrap().hold_amount;
    assert!(
        state
            .apply(&DeliveryCommand::AmendDeliveryIntent {
                order_id: 10,
                new_price: f("10000"),
                new_volume: f("100"),
                new_hold_amount: hold,
            })
            .is_ok()
    );
    assert!(state.wait_order_view(&wait(OutboxKind::Amend)).is_none());
    assert!(
        state
            .apply(&DeliveryCommand::ConfirmAmend { order_id: 10 })
            .is_ok()
    );
    assert!(state.wait_order_view(&wait(OutboxKind::Amend)).is_some());

    assert!(
        state
            .apply(&DeliveryCommand::CancelDeliveryIntent { order_id: 10 })
            .is_ok()
    );
    assert!(state.wait_order_view(&wait(OutboxKind::Cancel)).is_none());
    assert!(
        state
            .apply(&DeliveryCommand::CancelDeliveryOrder { order_id: 10 })
            .is_ok()
    );
    assert!(state.wait_order_view(&wait(OutboxKind::Cancel)).is_some());
    assert!(state.wait_order_view(&wait(OutboxKind::Submit)).is_some());
}

#[test]
fn wait_preview_ignores_the_callers_active_lease_until_expiry() {
    let mut state = funded_state("1000000");
    assert!(place(&mut state, 10, 7, OrderSide::Buy, "100", "1", 10, false).is_ok());
    let claimed = state.claim_outbox(11, 1_000, 500, 10, &[]);
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].order_id, 10);

    // Renewal preview still sees the owner's lease; the idle wait preview
    // treats it as exclusive and only wakes after expiry.
    assert_eq!(state.claimable_outbox(11, 1_100, 10, &[]).len(), 1);
    assert!(
        state
            .claimable_outbox_for_wait(11, 1_100, 10, &[])
            .is_empty()
    );
    assert_eq!(state.claimable_outbox_for_wait(11, 1_500, 10, &[]).len(), 1);
}

#[test]
fn placement_batch_rolls_back_all_reservations_on_any_rejection() {
    let mut state = funded_state("1000000");
    let spec_value = state.contracts.get(&1).cloned().unwrap();
    let hold = required_hold(&spec_value, f("100"), f("1"), 10);
    let place_with_id = |order_id: OrderId, volume: Fixed, client_order_id: &str| {
        DeliveryCommand::PlaceDeliveryIntentWithClientOrderId {
            order_id,
            client_key: order_id,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price: f("100"),
            volume,
            leverage: 10,
            reduce_only: false,
            hold_id: order_id,
            hold_amount: hold,
            client_order_id: client_order_id.to_string(),
            engine_order: engine_order(OrderSide::Buy, f("100"), volume),
        }
    };
    let valid = place_with_id(10, f("1"), "delivery-batch-good");
    // 1,000,001 exceeds spec.max_order; the first valid reservation must not
    // remain dispatchable after the batch commits.
    let oversized = place_with_id(11, f("1000001"), "delivery-batch-oversized");
    let response = state.apply(&DeliveryCommand::Batch {
        commands: vec![valid.clone(), oversized],
    });
    assert_eq!(response.batch.len(), 2);
    assert!(matches!(
        response.batch[0].outcome,
        DeliveryOutcome::Intent {
            order_id: 10,
            state: OrderState::PendingSubmit,
            ..
        }
    ));
    assert!(matches!(
        response.batch[1].outcome,
        DeliveryOutcome::Rejected {
            code: DeliveryErrorCode::InvalidOrder
        }
    ));
    assert!(state.order(10).is_none());
    assert_eq!(state.available(7, 1), f("1000000"));
    assert_eq!(state.held(7, 1), Fixed::ZERO);
    assert!(state.holds.is_empty());
    assert!(!state.client_keys.contains_key(&(7, 10)));
    assert!(!state.client_order_ids.contains_key(&10));
    assert!(!state.outbox.contains_key(&(10, OutboxKind::Submit)));
    assert!(state.outbox_leases.is_empty());
    assert!(state.pending_outbox(10).is_empty());
    state.validate().unwrap();

    let retried = state.apply(&valid);
    assert!(matches!(
        retried.outcome,
        DeliveryOutcome::Intent {
            order_id: 10,
            state: OrderState::PendingSubmit,
            ..
        }
    ));
    assert_eq!(state.available(7, 1), f("1000000") - hold);
    assert_eq!(state.held(7, 1), hold);
    assert_eq!(state.pending_outbox(10).len(), 1);
    assert_eq!(
        state.client_order_ids.get(&10).map(String::as_str),
        Some("delivery-batch-good")
    );
    state.validate().unwrap();
}

#[test]
fn outbox_leases_are_exclusive_persist_snapshots_and_expire_once() {
    let mut state = funded_state("1000000");
    assert!(place(&mut state, 10, 7, OrderSide::Buy, "10000", "1", 10, false).is_ok());
    assert!(place(&mut state, 20, 8, OrderSide::Sell, "10000", "1", 10, false).is_ok());
    let claimed = state.claim_outbox(11, 1_000, 500, 10, &[]);
    assert_eq!(claimed.len(), 2);
    assert!(claimed.iter().all(|record| {
        state
            .outbox_lease(record.order_id, record.kind)
            .unwrap()
            .owner
            == 11
    }));
    assert!(
        state.claim_outbox(12, 1_100, 500, 10, &[]).is_empty(),
        "another dispatcher cannot take an active lease"
    );
    assert_eq!(
        state.claim_outbox(11, 1_100, 500, 10, &[]).len(),
        2,
        "the owning dispatcher renews its lease idempotently"
    );

    let restored = DeliveryState::from_canonical(state.canonical());
    assert_eq!(restored.state_hash(), state.state_hash());
    assert_eq!(
        restored.outbox_lease(10, OutboxKind::Submit).unwrap().owner,
        11
    );
    assert!(restored.validate().is_ok());

    let reclaimed = state.claim_outbox(12, 1_600, 500, 10, &[]);
    assert_eq!(reclaimed.len(), 2);
    assert!(reclaimed.iter().all(|record| {
        state
            .outbox_lease(record.order_id, record.kind)
            .unwrap()
            .owner
            == 12
    }));
    assert!(
        state
            .apply(&DeliveryCommand::RejectDeliveryOrder { order_id: 10 })
            .is_ok()
    );
    assert!(state.outbox_lease(10, OutboxKind::Submit).is_none());
    state.validate().unwrap();
}

#[test]
fn randomized_delivery_fills_and_cancels_preserve_conservation_invariants() {
    let mut state = funded_state("1000000");
    let prices = ["9000", "9500", "10000", "10500", "11000"];
    let mut seed = 0x51ed_270b_1234_9876u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut orders = Vec::new();
    let mut next_order = 1_000u128;
    let mut next_sequence = 1u64;
    let mut next_log = 1u64;
    let mut fills = 0usize;
    let mut cancels = 0usize;

    for step in 0..300 {
        let choice = next() % 10;
        if choice <= 3 {
            let order_id = next_order;
            next_order += 1;
            let user = if next() % 2 == 0 { 7 } else { 8 };
            let side = if next() % 2 == 0 {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let price = prices[next() as usize % prices.len()];
            let volume = (1 + next() % 3).to_string();
            let response = place(&mut state, order_id, user, side, price, &volume, 10, false);
            if response.is_ok() {
                let bound = state.apply(&DeliveryCommand::BindDeliveryOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: next_sequence,
                    cell: 0,
                });
                assert!(bound.is_ok(), "step {step} bind failed: {bound:?}");
                orders.push(order_id);
                next_sequence += 1;
            }
        } else if choice <= 8 {
            let mut open = orders
                .iter()
                .filter_map(|order_id| {
                    let order = state.orders.get(order_id)?;
                    (!order.state.is_terminal() && order.open_volume() > Fixed::ZERO)
                        .then_some(*order_id)
                })
                .collect::<Vec<_>>();
            if open.len() < 2 {
                continue;
            }
            let taker = open.swap_remove(next() as usize % open.len());
            let Some(maker_index) = open.iter().position(|order_id| {
                state
                    .orders
                    .get(order_id)
                    .is_some_and(|maker| maker.side != state.orders[&taker].side)
            }) else {
                continue;
            };
            let maker = open[maker_index];
            let (taker_order, maker_order) = (state.orders[&taker], state.orders[&maker]);
            let max_volume = taker_order
                .open_volume()
                .min(maker_order.open_volume())
                .raw()
                / 1_000_000_000_000_000_000;
            if max_volume <= 0 {
                continue;
            }
            let volume = 1 + next() % (max_volume as u64).min(3);
            let event = DeliveryEvent {
                event_id: EventId {
                    log_index: next_log,
                    ordinal: 0,
                },
                kind: DeliveryEventKind::Fill,
                order_sequence: taker_order.engine_sequence.unwrap(),
                counterparty_sequence: Some(maker_order.engine_sequence.unwrap()),
                previous_sequence: None,
                side: taker_order.side,
                price: maker_order.price,
                volume: Fixed::from_units(i128::from(volume)),
                notional: Fixed::ZERO,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            };
            let response = state.apply(&DeliveryCommand::ApplyDeliveryEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![event]),
            });
            assert!(
                response.is_ok(),
                "step {step} fill failed: {:?}",
                response.outcome
            );
            next_log += 1;
            fills += 1;
        } else {
            let open = orders
                .iter()
                .filter(|order_id| {
                    state
                        .orders
                        .get(order_id)
                        .is_some_and(|order| !order.state.is_terminal())
                })
                .copied()
                .collect::<Vec<_>>();
            if let Some(order_id) = open.get(next() as usize % open.len().max(1)).copied() {
                let response = state.apply(&DeliveryCommand::CancelDeliveryOrder { order_id });
                if response.is_ok() {
                    cancels += 1;
                }
            }
        }
        state.validate().unwrap_or_else(|error| {
            panic!("step {step} broke a delivery invariant: {error}");
        });
        if step % 25 == 0 {
            let restored = DeliveryState::from_canonical(state.canonical());
            assert_eq!(restored.state_hash(), state.state_hash());
            restored.validate().unwrap();
        }
    }
    assert!(!orders.is_empty());
    assert!(fills > 0);
    assert!(cancels > 0);
    let restored = DeliveryState::from_canonical(state.canonical());
    assert_eq!(restored.state_hash(), state.state_hash());
    restored.validate().unwrap();
}
