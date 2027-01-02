use super::*;
use crate::types::MarginTier;
use crate::types::MarkPoint;
use crate::types::PostingRole;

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
    let mut order = matchengine_raft::order_book::Order::new(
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

fn with_client_id(command: PerpCommand, client_order_id: &str) -> PerpCommand {
    match command {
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
        } => PerpCommand::PlacePerpIntentWithClientOrderId {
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
            client_order_id: client_order_id.to_string(),
            engine_order,
        },
        other => other,
    }
}

fn bind(order_id: OrderId, engine_sequence: u64) -> PerpCommand {
    PerpCommand::BindPerpOrder {
        order_id,
        engine_id: 1,
        engine_sequence,
        cell: 0,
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
        previous_sequence: None,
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

#[allow(clippy::too_many_arguments)]
fn conditional(
    order_id: OrderId,
    user: UserId,
    side: OrderSide,
    price: u64,
    volume: u64,
    leverage: u32,
    reduce_only: bool,
    trigger_kind: TriggerKind,
    trigger_price: u64,
    trigger_source: TriggerSource,
) -> PerpCommand {
    let price = Fixed::from_units(i128::from(price));
    let volume = Fixed::from_units(i128::from(volume));
    PerpCommand::PlacePerpConditional {
        order_id,
        client_key: order_id,
        user,
        instrument: 1,
        side,
        price,
        volume,
        leverage,
        reduce_only,
        trigger_kind,
        trigger_price: Fixed::from_units(i128::from(trigger_price)),
        trigger_source,
        engine_order: engine_order(side, price, volume),
    }
}

#[test]
fn place_rejects_mismatched_or_unsupported_engine_orders() {
    let mut state = two_user_state();

    let mut mismatched = place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10);
    if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut mismatched {
        engine_order.price = Fixed::from_units(101);
    }
    assert!(matches!(
        state.apply(&mismatched).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));

    let mut stop = place(11, 7, OrderSide::Buy, 100, 1, 10, false, 13, 10);
    if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut stop {
        engine_order.stop_price = Fixed::from_units(99);
    }
    assert!(matches!(
        state.apply(&stop).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));

    let mut quote = place(12, 7, OrderSide::Buy, 100, 1, 10, false, 14, 10);
    if let PerpCommand::PlacePerpIntent { engine_order, .. } = &mut quote {
        engine_order.volume_unit = matchengine_raft::order_book::VolumeUnit::Quote;
    }
    assert!(matches!(
        state.apply(&quote).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
}

#[test]
fn market_intents_use_a_reference_price_but_the_engine_order_has_none() {
    let mut state = two_user_state();
    let mut order = engine_order(OrderSide::Buy, Fixed::from_units(100), Fixed::from_units(1));
    order.live = matchengine_raft::order_book::OrderType::Market;
    order.price = Fixed::ZERO;
    let market = PerpCommand::PlacePerpIntent {
        order_id: 30,
        client_key: 30,
        user: 7,
        instrument: 1,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id: 30,
        hold_amount: Fixed::from_units(10),
        engine_order: order,
    };
    assert!(matches!(
        state.apply(&market).outcome,
        PerpOutcome::Intent {
            order_id: 30,
            state: OrderState::PendingSubmit,
            ..
        }
    ));

    let mut priced_market = order;
    priced_market.price = Fixed::from_units(100);
    let rejected = PerpCommand::PlacePerpIntent {
        order_id: 31,
        client_key: 31,
        user: 7,
        instrument: 1,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id: 31,
        hold_amount: Fixed::from_units(10),
        engine_order: priced_market,
    };
    assert!(matches!(
        state.apply(&rejected).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
}

#[test]
fn market_at_trigger_conditionals_keep_a_reference_price_and_market_engine_order() {
    let mut state = two_user_state();
    let mut engine = engine_order(OrderSide::Buy, Fixed::ZERO, Fixed::from_units(1));
    engine.live = matchengine_raft::order_book::OrderType::Market;
    let reference = Fixed::from_units(100);
    let command = PerpCommand::PlacePerpConditional {
        order_id: 32,
        client_key: 32,
        user: 7,
        instrument: 1,
        side: OrderSide::Buy,
        price: reference,
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        trigger_kind: TriggerKind::StopLoss,
        trigger_price: Fixed::from_units(99),
        trigger_source: TriggerSource::Mark,
        engine_order: engine,
    };
    let placed = state.apply(&command);
    assert!(matches!(
        placed.outcome,
        PerpOutcome::Conditional {
            order_id: 32,
            state: ConditionalState::Pending,
            ..
        }
    ));
    let view = state.conditional(32).expect("conditional");
    assert_eq!(
        view.engine_order.live,
        matchengine_raft::order_book::OrderType::Market
    );
    assert_eq!(view.engine_order.price, Fixed::ZERO);
    assert_eq!(view.price, reference);
    let view = crate::types::ConditionalOrderView::from(view);
    assert_eq!(view.order_type, "market");
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 800,
                order_id: 32,
                trigger_kind: TriggerKind::StopLoss,
                position_seq: 0,
                mark_epoch: 1,
                mark: Fixed::from_units(100),
                reason: "mark_trigger".to_string(),
                evidence: "test".to_string(),
            })
            .outcome,
        PerpOutcome::Triggered { order_id: 32, .. }
    ));
    let order = state.order_view(32).expect("triggered order");
    assert_eq!(order.order.price, reference);
    assert_eq!(
        order.order.engine_order.live,
        matchengine_raft::order_book::OrderType::Market
    );
    assert_eq!(order.order.engine_order.price, Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn close_only_blocks_risk_increasing_amends_but_allows_reductions() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 2, 10, false, 12, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::SetTargetStatus {
                target: 1,
                close_only: true,
                reason: "test close-only".to_string(),
            })
            .is_ok()
    );

    let increased = state.apply(&PerpCommand::AmendPerpIntent {
        order_id: 10,
        new_price: Fixed::from_units(101),
        new_volume: Fixed::from_units(3),
        new_hold_amount: Fixed::from_units(31),
    });
    assert!(matches!(
        increased.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TargetClosed
        }
    ));

    let reduced = state.apply(&PerpCommand::AmendPerpIntent {
        order_id: 10,
        new_price: Fixed::from_units(99),
        new_volume: Fixed::from_units(1),
        new_hold_amount: Fixed::from_units(10),
    });
    assert!(matches!(reduced.outcome, PerpOutcome::Applied { .. }));
    assert_eq!(
        state.order(10).unwrap().pending_amend.unwrap().new_volume,
        Fixed::from_units(1)
    );
}

#[test]
fn bridge_transfers_follow_direction_states_and_gate_new_risk() {
    let mut state = two_user_state();
    let begin = PerpCommand::BeginBridgeTransfer {
        transfer_id: 1,
        user: 7,
        asset: 2,
        amount: Fixed::from_units(100),
        direction: BridgeDirection::Deposit,
        now_ms: 1_000,
    };
    assert!(matches!(
        state.apply(&begin).outcome,
        PerpOutcome::BridgeTransfer {
            state: BridgeState::Pending,
            ..
        }
    ));
    assert!(matches!(
        state.apply(&begin).outcome,
        PerpOutcome::BridgeTransfer {
            state: BridgeState::Pending,
            ..
        }
    ));
    let invalid = PerpCommand::BeginBridgeTransfer {
        transfer_id: crate::types::BRIDGE_REF_NAMESPACE,
        user: 7,
        asset: 2,
        amount: Fixed::from_units(1),
        direction: BridgeDirection::Deposit,
        now_ms: 1_500,
    };
    assert!(matches!(
        state.apply(&invalid).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    let conflict = PerpCommand::BeginBridgeTransfer {
        transfer_id: 1,
        user: 7,
        asset: 2,
        amount: Fixed::from_units(1),
        direction: BridgeDirection::Deposit,
        now_ms: 2_000,
    };
    assert!(matches!(
        state.apply(&conflict).outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TransferConflict
        }
    ));

    let deposit = |to| PerpCommand::AdvanceBridgeTransfer {
        transfer_id: 1,
        to,
        now_ms: 1_100,
    };
    // Skipping the source leg is rejected.
    assert!(matches!(
        state
            .apply(&deposit(BridgeState::SpotDestinationApplied))
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidBridgeTransition
        }
    ));
    assert!(
        state
            .apply(&deposit(BridgeState::SpotSourceApplied))
            .is_ok()
    );
    assert!(
        state
            .apply(&deposit(BridgeState::SpotDestinationApplied))
            .is_ok()
    );
    assert!(state.apply(&deposit(BridgeState::Complete)).is_ok());
    assert_eq!(state.bridge_stats().complete, 1);
    assert_eq!(state.bridge_stats().pending, 0);

    // A withdrawal starts with the perp leg.
    assert!(
        state
            .apply(&PerpCommand::BeginBridgeTransfer {
                transfer_id: 2,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(40),
                direction: BridgeDirection::Withdraw,
                now_ms: 2_000,
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AdvanceBridgeTransfer {
                transfer_id: 2,
                to: BridgeState::PerpApplied,
                now_ms: 2_100,
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::FailBridgeTransfer {
                transfer_id: 2,
                reason: "test".to_string(),
                now_ms: 2_200,
            })
            .is_ok()
    );
    assert_eq!(state.bridge_stats().failed, 1);

    // The gate blocks a new non-reduce-only placement when the escrow does
    // not cover perp liabilities, and clears when reconciliation says it is
    // backed.
    assert_eq!(state.bridge_liability(2), Fixed::from_units(2_000));
    assert!(
        state
            .apply(&PerpCommand::SetBridgeBacking {
                asset: 2,
                spot_escrow: Fixed::from_units(1_000),
                liability: Fixed::from_units(2_000),
                reason: "under".to_string(),
                now_ms: 3_000,
            })
            .is_ok()
    );
    assert!(matches!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::BridgeNotBacked
        }
    ));
    assert!(
        state
            .apply(&PerpCommand::SetBridgeBacking {
                asset: 2,
                spot_escrow: Fixed::from_units(2_000),
                liability: Fixed::from_units(2_000),
                reason: "backed".to_string(),
                now_ms: 3_100,
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
            .is_ok()
    );
}

#[test]
fn close_only_keeps_idempotent_retries_and_allows_reduce_only_conditionals() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::SetTargetStatus {
                target: 1,
                close_only: true,
                reason: "test close-only".to_string(),
            })
            .is_ok()
    );

    // A retry of the already-accepted placement resolves to the existing
    // intent instead of failing the close-only gate.
    let retry = state.apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10));
    assert!(matches!(
        retry.outcome,
        PerpOutcome::Intent { order_id: 10, .. }
    ));

    // A genuinely new non-reduce-only placement is still gated.
    let rejected = state.apply(&place(11, 7, OrderSide::Buy, 99, 1, 10, false, 13, 10));
    assert!(matches!(
        rejected.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TargetClosed
        }
    ));

    // A protective reduce-only conditional adds no risk and is allowed.
    let protective = state.apply(&conditional(
        20,
        7,
        OrderSide::Sell,
        110,
        1,
        10,
        true,
        TriggerKind::TakeProfit,
        111,
        TriggerSource::Mark,
    ));
    assert!(matches!(
        protective.outcome,
        PerpOutcome::Conditional { order_id: 20, .. }
    ));

    // An entry conditional still adds risk and stays gated.
    let entry = state.apply(&conditional(
        21,
        7,
        OrderSide::Buy,
        100,
        1,
        10,
        false,
        TriggerKind::StopLoss,
        90,
        TriggerSource::Mark,
    ));
    assert!(matches!(
        entry.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TargetClosed
        }
    ));
}

#[test]
fn cross_cell_postings_apply_one_side_and_skip_duplicates() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    let event_id = EventId {
        log_index: 9,
        ordinal: 1,
    };
    let posting = PerpPosting {
        event_id,
        kind: PerpEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: event_id,
        postings: vec![posting],
    });
    assert!(matches!(
        response.outcome,
        PerpOutcome::PostingsIngested { applied: 1, .. }
    ));
    assert_eq!(
        state.order_view(10).unwrap().order.filled_volume,
        Fixed::from_units(1)
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(1)
    );

    let response = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: event_id,
        postings: vec![posting],
    });
    assert!(matches!(
        response.outcome,
        PerpOutcome::PostingsIngested { skipped: 1, .. }
    ));
    assert_eq!(
        state.order_view(10).unwrap().order.filled_volume,
        Fixed::from_units(1)
    );
    assert!(state.posting_applied(1, 9, 1));

    // A router retry carries an earlier posting batch after the cell already
    // reached the page boundary. It is skipped as a replay and the cursor
    // stays at the page boundary rather than regressing to the page event id.
    let page_cursor = EventId {
        log_index: 10,
        ordinal: 0,
    };
    let advance = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: page_cursor,
        postings: Vec::new(),
    });
    assert!(matches!(
        advance.outcome,
        PerpOutcome::PostingsIngested {
            applied: 0,
            skipped: 0,
            cursor,
        } if cursor == page_cursor
    ));
    let stale = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: event_id,
        postings: vec![posting],
    });
    assert!(
        matches!(
            stale.outcome,
            PerpOutcome::PostingsIngested {
                applied: 0,
                skipped: 1,
                cursor,
            } if cursor == page_cursor
        ),
        "{stale:?}"
    );
    state.validate().unwrap();
}

#[test]
fn maker_posting_uses_the_opposite_side() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 22, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(20, 2)).is_ok());
    let posting = PerpPosting {
        event_id: EventId {
            log_index: 10,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
        order_sequence: 2,
        counterparty_sequence: Some(1),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        fee: Fixed::ZERO,
        role: PostingRole::Maker,
    };
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpPostings {
                target: 1,
                engine_id: 1,
                cursor: EventId {
                    log_index: 10,
                    ordinal: 0
                },
                postings: vec![posting],
            })
            .is_ok()
    );
    assert_eq!(
        state.position_view(8, 1).unwrap().position.size,
        Fixed::from_units(-1)
    );
    state.validate().unwrap();
}

#[test]
fn conditional_trigger_logs_a_decision_and_reuses_the_hold() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&conditional(
                100,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                false,
                TriggerKind::TakeProfit,
                110,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(state.stats().conditional_orders, 1);
    assert!(
        state
            .triggerable(1, Fixed::from_units(109), None, 10)
            .is_empty()
    );
    assert_eq!(
        state.triggerable(1, Fixed::from_units(110), None, 10).len(),
        1
    );

    let response = state.apply(&PerpCommand::TriggerPerpConditional {
        decision_id: 500,
        order_id: 100,
        trigger_kind: TriggerKind::TakeProfit,
        position_seq: 0,
        mark_epoch: 1,
        mark: Fixed::from_units(111),
        reason: "mark crossed take-profit".to_string(),
        evidence: "oracle-a=111".to_string(),
    });
    assert!(matches!(response.outcome, PerpOutcome::Triggered { .. }));
    assert_eq!(state.stats().decisions, 1);
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    let order = state.order_view(100).expect("triggered order");
    assert_eq!(order.order.state, OrderState::PendingSubmit);
    assert_eq!(order.order.decision_id, Some(500));
    let decision = state.decision(500).expect("decision");
    assert_eq!(decision.mark, Fixed::from_units(111));
    assert_eq!(decision.position_seq, 0);
    assert!(
        state
            .pending_outbox(10)
            .iter()
            .any(|record| record.order_id == 100 && record.kind == OutboxKind::Submit)
    );

    // The same decision retried is idempotent; a different one conflicts.
    assert!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 500,
                order_id: 100,
                trigger_kind: TriggerKind::TakeProfit,
                position_seq: 0,
                mark_epoch: 1,
                mark: Fixed::from_units(111),
                reason: "retry".to_string(),
                evidence: "retry".to_string(),
            })
            .is_ok()
    );
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 501,
                order_id: 100,
                trigger_kind: TriggerKind::TakeProfit,
                position_seq: 0,
                mark_epoch: 1,
                mark: Fixed::from_units(111),
                reason: "duplicate".to_string(),
                evidence: "duplicate".to_string(),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::DecisionConflict
        }
    ));
    state.validate().unwrap();
}

#[test]
fn conditional_cancel_releases_the_hold_and_stale_marks_are_rejected() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&conditional(
                200,
                7,
                OrderSide::Buy,
                100,
                1,
                10,
                false,
                TriggerKind::TakeProfit,
                90,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert!(
        state
            .apply(&PerpCommand::CancelPerpConditional { order_id: 200 })
            .is_ok()
    );
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(
        state.conditional(200).unwrap().state,
        ConditionalState::Cancelled
    );
    assert!(
        state
            .triggerable(1, Fixed::from_units(80), None, 10)
            .is_empty()
    );

    assert!(
        state
            .apply(&PerpCommand::SetMarkCheckpoint {
                epoch: 5,
                marks: vec![(
                    1,
                    MarkPoint {
                        index: Fixed::from_units(100),
                        mark: Fixed::from_units(100),
                        timestamp_ms: 1,
                    },
                )],
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&conditional(
                210,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                false,
                TriggerKind::TakeProfit,
                110,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 600,
                order_id: 210,
                trigger_kind: TriggerKind::TakeProfit,
                position_seq: 0,
                mark_epoch: 4,
                mark: Fixed::from_units(111),
                reason: "stale".to_string(),
                evidence: "stale".to_string(),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::StaleMark
        }
    ));
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 601,
                order_id: 210,
                trigger_kind: TriggerKind::TakeProfit,
                position_seq: 0,
                mark_epoch: 5,
                mark: Fixed::from_units(100),
                reason: "not crossed".to_string(),
                evidence: "not crossed".to_string(),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TriggerNotCrossed
        }
    ));
    assert!(matches!(
        state
            .apply(&conditional(
                220,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                false,
                TriggerKind::StopLoss,
                90,
                TriggerSource::Last,
            ))
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::TriggerSourceUnsupported
        }
    ));
    assert!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 602,
                order_id: 210,
                trigger_kind: TriggerKind::TakeProfit,
                position_seq: 0,
                mark_epoch: 5,
                mark: Fixed::from_units(111),
                reason: "mark crossed".to_string(),
                evidence: "oracle-a=111".to_string(),
            })
            .is_ok()
    );
    assert_eq!(state.decision(602).unwrap().mark_epoch, 5);
    state.validate().unwrap();
}

#[test]
fn reduce_only_trigger_requires_the_current_position_sequence() {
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );
    let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
    assert!(
        state
            .apply(&conditional(
                300,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                true,
                TriggerKind::StopLoss,
                90,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 700,
                order_id: 300,
                trigger_kind: TriggerKind::StopLoss,
                position_seq: position_seq + 1,
                mark_epoch: 1,
                mark: Fixed::from_units(89),
                reason: "stale position".to_string(),
                evidence: "test".to_string(),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::StalePosition
        }
    ));
    assert!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 701,
                order_id: 300,
                trigger_kind: TriggerKind::StopLoss,
                position_seq,
                mark_epoch: 1,
                mark: Fixed::from_units(89),
                reason: "stop-loss".to_string(),
                evidence: "oracle-a=89".to_string(),
            })
            .is_ok()
    );
    let order = state.order_view(300).expect("reduce-only order");
    assert!(order.order.reduce_only);
    state.validate().unwrap();
}

#[test]
fn reduce_only_fill_cannot_flip_the_position() {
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );
    // A full-size reduce-only order rests, then a normal sell flips the
    // position before the reduce-only fill. The ledger must reject the
    // stale reduce-only fill instead of opening unintended exposure.
    assert!(
        state
            .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 30, 1))
            .is_ok()
    );
    assert!(state.apply(&bind(30, 3)).is_ok());
    assert!(
        state
            .apply(&place(31, 7, OrderSide::Sell, 100, 2, 10, false, 31, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(31, 4)).is_ok());
    assert!(
        state
            .apply(&place(33, 8, OrderSide::Buy, 100, 2, 10, false, 33, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(33, 5)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(2, 4, 5, OrderSide::Sell, 100, 2)]),
            })
            .is_ok()
    );
    assert!(state.position_view(7, 1).unwrap().position.size < Fixed::ZERO);
    assert!(matches!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(3, 3, 5, OrderSide::Sell, 100, 1)]),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
}

#[test]
fn mark_checkpoint_sweeps_out_of_band_risk_but_not_reduce_only_orders() {
    let mut state = two_user_state();
    let checkpoint = |epoch: u64, mark: u64| PerpCommand::SetMarkCheckpoint {
        epoch,
        marks: vec![(
            1,
            MarkPoint {
                index: Fixed::from_units(i128::from(mark)),
                mark: Fixed::from_units(i128::from(mark)),
                timestamp_ms: 1,
            },
        )],
    };
    assert!(state.apply(&checkpoint(1, 100)).is_ok());
    // Open a one-unit long.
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );
    // One new-risk buy and one reduce-only sell, both at 100.
    assert!(
        state
            .apply(&place(30, 7, OrderSide::Buy, 100, 1, 10, false, 30, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(30, 3)).is_ok());
    assert!(
        state
            .apply(&place(31, 7, OrderSide::Sell, 100, 1, 10, true, 31, 1))
            .is_ok()
    );
    assert!(state.apply(&bind(31, 4)).is_ok());
    // A 20% mark move (100 -> 80) is beyond the 5% band.
    assert!(state.apply(&checkpoint(2, 80)).is_ok());
    assert!(state.order_view(30).unwrap().order.cancel_pending);
    assert!(
        state
            .outbox
            .get(&(30, OutboxKind::Cancel))
            .is_some_and(|record| record.state == OutboxState::Pending)
    );
    assert!(!state.order_view(31).unwrap().order.cancel_pending);
    assert!(!state.outbox.contains_key(&(31, OutboxKind::Cancel)));
}

#[test]
fn conditionals_are_listed_per_user_newest_first() {
    let mut state = two_user_state();
    for (id, user) in [(100, 7), (101, 7), (102, 8)] {
        assert!(
            state
                .apply(&conditional(
                    id,
                    user,
                    OrderSide::Buy,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::StopLoss,
                    101,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
    }
    let rows = state.conditionals(7, 16);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, 101);
    assert_eq!(rows[1].id, 100);
    assert!(rows.iter().all(|row| row.user == 7));
    assert_eq!(state.conditionals(7, 1).len(), 1);
    assert_eq!(state.conditionals(8, 16)[0].id, 102);
    state.validate().unwrap();
}

#[test]
fn user_state_view_uses_per_user_indexes_and_limits() {
    let mut state = two_user_state();
    for (transfer_id, user, now_ms) in [(1, 7, 1_000), (2, 7, 2_000), (3, 8, 3_000)] {
        assert!(matches!(
            state
                .apply(&PerpCommand::BeginBridgeTransfer {
                    transfer_id,
                    user,
                    asset: 2,
                    amount: Fixed::from_units(10),
                    direction: BridgeDirection::Deposit,
                    now_ms,
                })
                .outcome,
            PerpOutcome::BridgeTransfer { .. }
        ));
    }
    for (id, user) in [(100, 7), (101, 7), (102, 8)] {
        assert!(
            state
                .apply(&conditional(
                    id,
                    user,
                    OrderSide::Buy,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::StopLoss,
                    101,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
    }

    let view = state.user_state_view(7, 2, 1, 16, 16);
    assert_eq!(view.user, 7);
    assert_eq!(view.asset, 2);
    assert_eq!(view.instrument, 1);
    assert_eq!(view.account.available, Fixed::from_units(980));
    assert_eq!(view.conditionals.len(), 2);
    assert_eq!(view.conditionals[0].id, "101");
    assert_eq!(view.transfers.len(), 2);
    assert_eq!(view.transfers[0].transfer_id, "2");
    assert_eq!(view.seq, state.seq);

    let limited = state.user_state_view(7, 2, 1, 1, 1);
    assert_eq!(limited.conditionals.len(), 1);
    assert_eq!(limited.conditionals[0].id, "101");
    assert_eq!(limited.transfers.len(), 1);
    assert_eq!(limited.transfers[0].transfer_id, "2");
    assert!(!view.positions.iter().any(|row| row.position.user != 7));
}

#[test]
fn reduce_only_reservations_block_concurrent_over_close() {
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)]),
            })
            .is_ok()
    );
    // Two one-unit reduce-only orders fit the two-unit long.
    assert!(
        state
            .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 30, 1))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(31, 7, OrderSide::Sell, 100, 1, 10, true, 31, 1))
            .is_ok()
    );
    // A third would over-close and is rejected while the first two rest.
    assert!(matches!(
        state
            .apply(&place(32, 7, OrderSide::Sell, 100, 1, 10, true, 32, 1))
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    // TP and SL conditionals may coexist before either fires.
    assert!(
        state
            .apply(&conditional(
                40,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                true,
                TriggerKind::StopLoss,
                90,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    assert!(
        state
            .apply(&conditional(
                41,
                7,
                OrderSide::Sell,
                100,
                1,
                10,
                true,
                TriggerKind::TakeProfit,
                110,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    // The two resting orders already reserve the whole position, so the
    // stop cannot also trigger.
    let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 700,
                order_id: 40,
                trigger_kind: TriggerKind::StopLoss,
                position_seq,
                mark_epoch: 1,
                mark: Fixed::from_units(89),
                reason: "stop".to_string(),
                evidence: "test".to_string(),
            })
            .outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::StalePosition
        }
    ));
    state.validate().unwrap();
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

fn canonical(positions: Vec<Position>, mut accounts: Vec<(AccountKey, Buckets)>) -> CanonicalState {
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
        client_order_ids: Vec::new(),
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
        conditionals: Vec::new(),
        conditional_client_keys: Vec::new(),
        decisions: Vec::new(),
        target_status: Vec::new(),
        bindings: Vec::new(),
        router_seq: 0,
        bridge_transfers: Vec::new(),
        bridge_backing: Vec::new(),
        terminal_watermark: 0,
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
    assert_eq!(response.batch[0].seq, 1);
    assert_eq!(response.batch[1].seq, 2);
    assert_eq!(response.seq, 2);
    assert_eq!(state.seq(), 2);
    assert_eq!(state.available(7, 2), Fixed::from_units(100));
    assert_eq!(state.available(8, 2), Fixed::from_units(200));
    state.validate().unwrap();
}

#[test]
fn placement_batch_rolls_back_all_reservations_on_any_rejection() {
    let mut state = two_user_state();
    let valid = with_client_id(
        place(10, 7, OrderSide::Buy, 100, 1, 10, false, 10, 10),
        "batch-good-1",
    );
    // 1001 exceeds spec.max_order, so the second command is rejected after
    // the first has already validated and reserved its hold.
    let oversized = with_client_id(
        place(11, 7, OrderSide::Buy, 100, 1_001, 10, false, 11, 10_010),
        "batch-oversized",
    );
    let response = state.apply(&PerpCommand::Batch {
        commands: vec![valid.clone(), oversized.clone()],
    });
    assert_eq!(response.batch.len(), 2);
    assert!(matches!(
        response.batch[0].outcome,
        PerpOutcome::Intent {
            order_id: 10,
            state: OrderState::PendingSubmit,
            ..
        }
    ));
    assert!(matches!(
        response.batch[1].outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    // The batch entry is atomic for placements: no order, hold, client key or
    // dispatchable outbox record from the valid item may survive.
    assert!(state.order(10).is_none());
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert!(state.holds.is_empty());
    assert!(!state.client_keys.contains_key(&(7, 10)));
    assert!(!state.client_order_ids.contains_key(&10));
    assert!(!state.outbox.contains_key(&(10, OutboxKind::Submit)));
    assert!(state.outbox_leases.is_empty());
    assert!(state.pending_outbox(10).is_empty());
    state.validate().unwrap();

    // A leading rejection must not let a later valid item reserve either.
    let later_valid = with_client_id(
        place(12, 7, OrderSide::Buy, 100, 1, 10, false, 12, 10),
        "batch-good-2",
    );
    let response = state.apply(&PerpCommand::Batch {
        commands: vec![oversized, later_valid],
    });
    assert!(matches!(
        response.batch[0].outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    assert!(matches!(
        response.batch[1].outcome,
        PerpOutcome::Intent { order_id: 12, .. }
    ));
    assert!(state.order(12).is_none());
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert!(state.pending_outbox(10).is_empty());
    assert!(!state.client_keys.contains_key(&(7, 12)));
    assert!(!state.client_order_ids.contains_key(&12));
    state.validate().unwrap();

    // The client key and order id remain reusable after the rolled-back try.
    let retried = state.apply(&valid);
    assert!(matches!(
        retried.outcome,
        PerpOutcome::Intent {
            order_id: 10,
            state: OrderState::PendingSubmit,
            ..
        }
    ));
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(state.pending_outbox(10).len(), 1);
    assert_eq!(
        state.client_order_ids.get(&10).map(String::as_str),
        Some("batch-good-1")
    );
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
                engine_order: engine_order(
                    OrderSide::Buy,
                    Fixed::from_units(100),
                    Fixed::from_units(1),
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

fn amended_event(
    log_index: u64,
    previous_sequence: u64,
    order_sequence: u64,
    price: i64,
    volume: i64,
) -> PerpEvent {
    PerpEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind: PerpEventKind::Amended,
        order_sequence,
        counterparty_sequence: None,
        previous_sequence: Some(previous_sequence),
        side: OrderSide::Buy,
        price: Fixed::from_units(i128::from(price)),
        volume: Fixed::from_units(i128::from(volume)),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    }
}

#[test]
fn amend_reserves_delta_and_confirms_new_terms() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());

    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(21),
            })
            .is_ok()
    );
    let pending = state.order(100).unwrap();
    assert!(pending.pending_amend.is_some());
    assert_eq!(pending.state, OrderState::Open);
    assert_eq!(state.available(7, 2), Fixed::from_units(979));
    assert_eq!(state.held(7, 2), Fixed::from_units(21));
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(OutboxState::Pending)
    );
    // The dispatcher closes the engine-write outbox record but leaves the
    // terms pending for the ingestor's replicated Amended event.
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    assert!(state.order(100).unwrap().pending_amend.is_some());
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(OutboxState::Done)
    );
    state.validate().unwrap();

    assert!(
        state
            .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
            .is_ok()
    );
    let amended = state.order(100).unwrap();
    assert_eq!(amended.price, Fixed::from_units(101));
    assert_eq!(amended.volume, Fixed::from_units(2));
    assert_eq!(amended.hold_amount, Fixed::from_units(21));
    assert!(amended.pending_amend.is_none());
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(OutboxState::Done)
    );
    // Duplicate confirmation is idempotent.
    assert!(
        state
            .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(979));
    assert_eq!(state.held(7, 2), Fixed::from_units(21));
    state.validate().unwrap();
}

#[test]
fn amend_release_waits_for_confirm_and_reject_restores_the_delta() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());

    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(100),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(10),
            })
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(980));
    assert_eq!(state.held(7, 2), Fixed::from_units(20));
    assert!(
        state
            .apply(&PerpCommand::ConfirmAmend { order_id: 100 })
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(state.order(100).unwrap().volume, Fixed::from_units(1));

    // An increase reserves immediately; a rejection releases the delta.
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(100),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(20),
            })
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(980));
    assert_eq!(state.held(7, 2), Fixed::from_units(20));
    assert!(
        state
            .apply(&PerpCommand::RejectAmend { order_id: 100 })
            .is_ok()
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    let restored = state.order(100).unwrap();
    assert_eq!(restored.volume, Fixed::from_units(1));
    assert_eq!(restored.hold_amount, Fixed::from_units(10));
    assert!(restored.pending_amend.is_none());
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(OutboxState::Dead)
    );
    state.validate().unwrap();
}

#[test]
fn amended_event_confirms_pending_terms_and_moves_the_sequence() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(21),
            })
            .is_ok()
    );

    let event = amended_event(1, 1, 2, 101, 2);
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![event]),
            })
            .is_ok()
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.volume, Fixed::from_units(2));
    assert_eq!(order.engine_sequence, Some(2));
    assert!(order.pending_amend.is_none());
    assert_eq!(
        state.order_view(100).unwrap().amend,
        Some(OutboxState::Done)
    );
    assert!(state.order_by_sequence(1, 1).is_none());
    assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 100);
    state.validate().unwrap();
}

#[test]
fn cancel_supersedes_a_pending_amend_not_yet_dispatched() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(21),
            })
            .is_ok()
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(21));

    let cancel = state.apply(&PerpCommand::CancelPerpIntent { order_id: 100 });
    assert!(cancel.is_ok(), "{cancel:?}");
    let view = state.order_view(100).unwrap();
    assert!(view.order.cancel_pending);
    assert!(view.order.pending_amend.is_none());
    assert_eq!(view.order.price, Fixed::from_units(100));
    assert_eq!(view.order.volume, Fixed::from_units(1));
    assert_eq!(view.order.hold_amount, Fixed::from_units(10));
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(view.amend, Some(OutboxState::Done));
    assert_eq!(view.cancel, Some(OutboxState::Pending));
    state.validate().unwrap();
}

#[test]
fn cancel_supersedes_a_dispatched_amend_until_the_amended_event_confirms() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(21),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    assert!(state.apply(&bind(100, 2)).is_ok());

    let cancel = state.apply(&PerpCommand::CancelPerpIntent { order_id: 100 });
    assert!(cancel.is_ok(), "{cancel:?}");
    let view = state.order_view(100).unwrap();
    assert!(view.order.cancel_pending);
    // The amended terms stay pending so a fill ordered before the Amended
    // event still applies the old terms; the dispatcher's cancel request
    // carries the pending price.
    assert!(view.order.pending_amend.is_some());
    assert_eq!(view.order.price, Fixed::from_units(100));
    assert_eq!(view.order.volume, Fixed::from_units(2));
    assert_eq!(view.order.hold_amount, Fixed::from_units(20));
    assert_eq!(state.held(7, 2), Fixed::from_units(21));
    assert_eq!(view.order.engine_sequence, Some(2));
    assert_eq!(state.order_by_sequence(1, 2).unwrap().order.id, 100);
    assert_eq!(view.amend, Some(OutboxState::Done));
    assert_eq!(view.cancel, Some(OutboxState::Pending));
    state.validate().unwrap();

    // An old-sequence fill ordered before the amend, then the Amended and
    // Cancelled events, settle the original volume and the new open volume
    // without rejecting the page.
    let old_fill = fill(1, 1, 99, OrderSide::Buy, 100, 1);
    let amended = amended_event(2, 1, 2, 101, 2);
    let cancelled = PerpEvent {
        event_id: EventId {
            log_index: 3,
            ordinal: 0,
        },
        kind: PerpEventKind::Cancelled,
        order_sequence: 2,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(101),
        volume: Fixed::from_units(2),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    // The maker side of the fill is an unrelated resting order on sequence 99.
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 100, 1, 10, false, 201, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(200, 99)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![old_fill, amended]),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![cancelled]),
            })
            .is_ok()
    );
    let settled = state.order(100).unwrap();
    assert_eq!(settled.state, OrderState::Cancelled);
    assert_eq!(settled.price, Fixed::from_units(101));
    // filled 1 (old terms) + new open volume 2.
    assert_eq!(settled.volume, Fixed::from_units(3));
    assert_eq!(settled.filled_volume, Fixed::from_units(1));
    assert_eq!(settled.engine_sequence, Some(2));
    assert!(settled.pending_amend.is_none());
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(state.held(8, 2), Fixed::from_units(10));
    state.validate().unwrap();
}

#[test]
fn fill_on_superseded_sequence_applies_before_amend_confirms() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 100, 2, 10, false, 201, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(state.apply(&bind(200, 2)).is_ok());
    // Rebinding the same order/sequence is idempotent and does not append a
    // duplicate entry to the router binding log.
    let bindings_before = state.bindings_since(0, 10).len();
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert_eq!(state.bindings_since(0, 10).len(), bindings_before);

    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(11),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    // The dispatcher records the amendment's new engine sequence before the
    // ingestor consumes the earlier fill on the old sequence.
    assert!(state.apply(&bind(100, 3)).is_ok());
    assert!(state.order_by_sequence(1, 1).is_none());
    assert_eq!(state.binding(1, 1).unwrap().order_id, 100);

    let events = vec![
        fill(1, 1, 2, OrderSide::Buy, 100, 1),
        amended_event(2, 1, 3, 101, 1),
    ];
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(events),
    });
    assert!(
        matches!(response.outcome, PerpOutcome::Ingested { applied: 2, .. }),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.volume, Fixed::from_units(2));
    assert_eq!(order.filled_volume, Fixed::from_units(1));
    assert_eq!(order.engine_sequence, Some(3));
    assert_eq!(order.state, OrderState::PartiallyFilled);
    assert!(order.pending_amend.is_none());
    assert_eq!(state.order_by_sequence(1, 3).unwrap().order.id, 100);
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(1)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(11));
    state.validate().unwrap();
}

#[test]
fn amended_event_in_one_page_lets_a_later_maker_fill_exceed_the_prior_open_volume() {
    let mut state = two_user_state();
    // Maker: partially filled Sell 2 -> filled 1, then a pending amend raises
    // the remaining open volume from 1 to 2.
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Sell, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    // First taker fills 1 of the maker.
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Buy, 100, 1, 10, false, 201, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(200, 2)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 2, 1, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );
    assert_eq!(
        state.order(100).unwrap().filled_volume,
        Fixed::from_units(1)
    );
    assert_eq!(
        state.order(100).unwrap().open_volume(),
        Fixed::from_units(1)
    );

    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(100),
                new_volume: Fixed::from_units(2),
                new_hold_amount: Fixed::from_units(20),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    // The dispatcher records the new engine sequence before the ingestor
    // consumes the Amended event, leaving the order pending confirmation.
    assert!(state.apply(&bind(100, 3)).is_ok());
    assert!(state.order(100).unwrap().pending_amend.is_some());
    assert_eq!(state.order(100).unwrap().engine_sequence, Some(3));

    // Second taker takes the post-amend remaining volume of 2 in one fill.
    assert!(
        state
            .apply(&place(201, 8, OrderSide::Buy, 100, 2, 10, false, 202, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(201, 4)).is_ok());

    let amended = PerpEvent {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: PerpEventKind::Amended,
        order_sequence: 3,
        counterparty_sequence: None,
        previous_sequence: Some(1),
        side: OrderSide::Sell,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(2),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(vec![amended, fill(3, 4, 3, OrderSide::Buy, 100, 2)]),
    });
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::Ingested {
                applied: 2,
                skipped: 0,
                ..
            }
        ),
        "{response:?}"
    );
    let maker = state.order(100).unwrap();
    assert_eq!(maker.volume, Fixed::from_units(3));
    assert_eq!(maker.filled_volume, Fixed::from_units(3));
    assert_eq!(maker.state, OrderState::Filled);
    assert!(maker.pending_amend.is_none());
    assert_eq!(maker.engine_sequence, Some(3));
    let taker = state.order(201).unwrap();
    assert_eq!(taker.filled_volume, Fixed::from_units(2));
    assert_eq!(taker.state, OrderState::Filled);
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        -Fixed::from_units(3)
    );
    assert_eq!(
        state.position_view(8, 1).unwrap().position.size,
        Fixed::from_units(3)
    );
    state.validate().unwrap();
}

#[test]
fn cumulative_in_page_overfills_are_rejected_before_any_state_changes() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 100, 2, 10, false, 201, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(state.apply(&bind(200, 2)).is_ok());

    // Each fill alone fits the initial open volume, but together they exceed
    // it. The page must fail validation without applying the first fill.
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(vec![
            fill(1, 1, 2, OrderSide::Buy, 100, 1),
            fill(2, 1, 2, OrderSide::Buy, 100, 2),
        ]),
    });
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::InvalidOrder
            }
        ),
        "{response:?}"
    );
    assert_eq!(state.order(100).unwrap().filled_volume, Fixed::ZERO);
    assert_eq!(state.order(100).unwrap().state, OrderState::Open);
    assert_eq!(state.order(200).unwrap().filled_volume, Fixed::ZERO);
    assert!(state.position_view(7, 1).is_none());
    assert!(state.position_view(8, 1).is_none());
    assert!(state.engine_cursors.is_empty());
    state.validate().unwrap();
}

#[test]
fn cross_cell_postings_resolve_a_superseded_sequence() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(11),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    assert!(state.apply(&bind(100, 3)).is_ok());

    let fill_posting = PerpPosting {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(99),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let amended_posting = PerpPosting {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: PerpEventKind::Amended,
        order_sequence: 3,
        counterparty_sequence: None,
        previous_sequence: Some(3),
        side: OrderSide::Buy,
        price: Fixed::from_units(101),
        volume: Fixed::from_units(1),
        notional: Fixed::ZERO,
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: EventId {
            log_index: 2,
            ordinal: 0,
        },
        postings: vec![fill_posting, amended_posting],
    });
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::PostingsIngested { applied: 2, .. }
        ),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.volume, Fixed::from_units(2));
    assert_eq!(order.filled_volume, Fixed::from_units(1));
    assert_eq!(order.state, OrderState::PartiallyFilled);
    assert!(order.pending_amend.is_none());
    assert_eq!(state.held(7, 2), Fixed::from_units(11));
    state.validate().unwrap();
}

#[test]
fn cross_cell_amend_posting_binds_the_new_sequence_before_the_dispatcher_rebind() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(11),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );

    // The router saw the Amended event before the dispatcher's rebind, so it
    // routed the posting through the old binding but still carried the new
    // engine sequence. Applying it must confirm the terms and bind sequence 3.
    let amended_posting = PerpPosting {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: PerpEventKind::Amended,
        order_sequence: 3,
        counterparty_sequence: None,
        previous_sequence: Some(1),
        side: OrderSide::Buy,
        price: Fixed::from_units(101),
        volume: Fixed::from_units(1),
        notional: Fixed::ZERO,
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: EventId {
            log_index: 1,
            ordinal: 0,
        },
        postings: vec![amended_posting],
    });
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::PostingsIngested { applied: 1, .. }
        ),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.volume, Fixed::from_units(1));
    assert_eq!(order.engine_sequence, Some(3));
    assert!(order.pending_amend.is_none());
    assert!(state.binding(1, 3).is_some());

    let fill_posting = PerpPosting {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
        order_sequence: 3,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(101),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(101),
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&PerpCommand::ApplyPerpPostings {
        target: 1,
        engine_id: 1,
        cursor: EventId {
            log_index: 2,
            ordinal: 0,
        },
        postings: vec![fill_posting],
    });
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::PostingsIngested { applied: 1, .. }
        ),
        "{response:?}"
    );
    assert_eq!(
        state.order(100).unwrap().filled_volume,
        Fixed::from_units(1)
    );
    state.validate().unwrap();
}

#[test]
fn terminal_amend_restores_terms_for_late_fills_after_early_cancel() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 101, 3, 10, false, 201, 31))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(state.apply(&bind(200, 99)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 100,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(3),
                new_hold_amount: Fixed::from_units(31),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&PerpCommand::AckAmendDispatch { order_id: 100 })
            .is_ok()
    );
    assert!(state.apply(&bind(100, 2)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::CancelPerpIntent { order_id: 100 })
            .is_ok()
    );
    // The dispatcher settles the cancel from the engine's `order_not_found`
    // response before the ingestor consumes the accepted amend and its fills.
    assert!(
        state
            .apply(&PerpCommand::CancelPerpOrder { order_id: 100 })
            .is_ok()
    );
    assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);
    assert_eq!(state.held(7, 2), Fixed::ZERO);

    let events = vec![
        amended_event(1, 1, 2, 101, 3),
        fill(2, 2, 99, OrderSide::Buy, 101, 2),
        fill(3, 2, 99, OrderSide::Buy, 101, 1),
    ];
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(events),
    });
    assert!(
        matches!(response.outcome, PerpOutcome::Ingested { applied: 3, .. }),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.state, OrderState::Filled);
    assert_eq!(order.price, Fixed::from_units(101));
    assert_eq!(order.volume, Fixed::from_units(3));
    assert_eq!(order.filled_volume, Fixed::from_units(3));
    assert_eq!(order.engine_sequence, Some(2));
    assert!(order.pending_amend.is_none());
    assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(3)
    );
    state.validate().unwrap();
}

#[test]
fn late_fills_after_an_early_cancel_settlement_apply_without_reopening() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 2, 10, false, 101, 20))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 100, 2, 10, false, 201, 20))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(state.apply(&bind(200, 2)).is_ok());
    // The dispatcher settles the cancel from the engine response before the
    // ingestor consumes the fill ordered ahead of that cancel.
    assert!(
        state
            .apply(&PerpCommand::CancelPerpOrder { order_id: 100 })
            .is_ok()
    );
    assert_eq!(state.order(100).unwrap().state, OrderState::Cancelled);
    assert_eq!(state.held(7, 2), Fixed::ZERO);

    let cancelled = PerpEvent {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: PerpEventKind::Cancelled,
        order_sequence: 1,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    let events = vec![fill(1, 1, 2, OrderSide::Buy, 100, 1), cancelled];
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(events),
    });
    assert!(
        matches!(response.outcome, PerpOutcome::Ingested { applied: 2, .. }),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.state, OrderState::Cancelled);
    assert_eq!(order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(1)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    assert_eq!(state.held(8, 2), Fixed::from_units(20));
    assert_eq!(
        state
            .terminal_orders
            .iter()
            .filter(|(_, order_id)| *order_id == 100)
            .count(),
        1
    );
    state.validate().unwrap();

    // A second fill on the same old sequence completes the order; it becomes
    // Filled (the engine filled it before the cancel could apply) while the
    // resting maker is filled too.
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(vec![fill(3, 1, 2, OrderSide::Buy, 100, 1)]),
    });
    assert!(
        matches!(response.outcome, PerpOutcome::Ingested { applied: 1, .. }),
        "{response:?}"
    );
    let order = state.order(100).unwrap();
    assert_eq!(order.state, OrderState::Filled);
    assert_eq!(order.filled_volume, Fixed::from_units(2));
    assert_eq!(state.order(200).unwrap().state, OrderState::Filled);
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(2)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(20));
    assert_eq!(
        state
            .terminal_orders
            .iter()
            .filter(|(_, order_id)| *order_id == 100)
            .count(),
        1
    );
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
        previous_sequence: None,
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
                events: std::sync::Arc::new(vec![rejected]),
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
fn full_fill_retires_a_pending_cancel() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(100, 7, OrderSide::Buy, 100, 1, 10, false, 101, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 8, OrderSide::Sell, 100, 1, 10, false, 201, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(100, 1)).is_ok());
    assert!(state.apply(&bind(200, 2)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::CancelPerpIntent { order_id: 100 })
            .is_ok()
    );
    assert!(state.order_view(100).unwrap().order.cancel_pending);

    let event = fill(1, 1, 2, OrderSide::Buy, 100, 1);
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![event]),
            })
            .is_ok()
    );
    let view = state.order_view(100).unwrap();
    assert_eq!(view.order.state, OrderState::Filled);
    assert!(!view.order.cancel_pending);
    assert_eq!(view.cancel, Some(OutboxState::Done));

    // A late cancel for the already-filled order is an idempotent no-op and
    // must not create a new pending outbox record.
    assert!(
        state
            .apply(&PerpCommand::CancelPerpIntent { order_id: 100 })
            .is_ok()
    );
    let view = state.order_view(100).unwrap();
    assert_eq!(view.order.state, OrderState::Filled);
    assert!(!view.order.cancel_pending);
    assert_eq!(view.cancel, Some(OutboxState::Done));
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

    // The explicit claim preview still shows the owner's renewable lease, but
    // the idle wait preview treats every active lease as exclusive.
    assert_eq!(state.claimable_outbox(11, 1_050, 10, &[]).len(), 1);
    assert!(
        state
            .claimable_outbox_for_wait(11, 1_050, 10, &[])
            .is_empty()
    );
    assert_eq!(state.claimable_outbox_for_wait(11, 1_100, 10, &[]).len(), 1);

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
        events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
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
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)]),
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)]),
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
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell, 110, 1)]),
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
                events: std::sync::Arc::new(vec![fill(3, 5, 6, OrderSide::Sell, 90, 1)]),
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
fn full_close_releases_the_entire_position_margin() {
    let mut state = two_user_state();
    let price = Fixed::from_raw(100_000_000_000_000_000_010);
    let volume = Fixed::from_raw(300_000_000_000_000_000);
    let hold = Fixed::from_raw(10_100_000_000_000_000_000);
    let place =
        |order_id: OrderId, user: UserId, side: OrderSide, reduce_only: bool, hold_id: HoldId| {
            PerpCommand::PlacePerpIntent {
                order_id,
                client_key: order_id,
                user,
                instrument: 1,
                side,
                price,
                volume,
                leverage: 3,
                reduce_only,
                hold_id,
                hold_amount: hold,
                engine_order: engine_order(side, price, volume),
            }
        };
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, false, 12))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(20, 8, OrderSide::Sell, false, 22))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    assert!(state.apply(&bind(20, 2)).is_ok());
    let fill =
        |log_index: u64, order_sequence: u64, counterparty_sequence: u64, side: OrderSide| {
            PerpEvent {
                event_id: EventId {
                    log_index,
                    ordinal: 0,
                },
                kind: PerpEventKind::Fill,
                order_sequence,
                counterparty_sequence: Some(counterparty_sequence),
                previous_sequence: None,
                side,
                price,
                volume,
                notional: price * volume,
                taker_fee: Fixed::ZERO,
                maker_fee: Fixed::ZERO,
            }
        };
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy)]),
            })
            .is_ok()
    );
    let opened = state.position_view(7, 1).unwrap().position;
    assert_eq!(opened.size, volume);
    // 100.00000000000000001 * 0.3 / 3
    assert_eq!(opened.margin, Fixed::from_raw(10_000_000_000_000_000_001));
    state.validate().unwrap();

    assert!(
        state
            .apply(&place(30, 7, OrderSide::Sell, true, 32))
            .is_ok()
    );
    assert!(state.apply(&place(40, 8, OrderSide::Buy, true, 42)).is_ok());
    assert!(state.apply(&bind(30, 3)).is_ok());
    assert!(state.apply(&bind(40, 4)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell)]),
            })
            .is_ok()
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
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
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell, 110, 2)]),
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
                events: std::sync::Arc::new(vec![fill(1, 2, 1, OrderSide::Sell, 110, 1)]),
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
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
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
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell, 100, 1)]),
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
                    events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 2)]),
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
    let oversized_reduce = state.apply(&place(12, 7, OrderSide::Sell, 100, 9, 10, true, 14, 10));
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

fn liquidation(
    decision_id: DecisionId,
    user: UserId,
    position_seq: u64,
    volume: u64,
    mark_epoch: u64,
    mark: u64,
) -> PerpCommand {
    PerpCommand::StartLiquidation {
        decision_id,
        user,
        instrument: 1,
        position_seq,
        volume: Fixed::from_units(i128::from(volume)),
        mark_epoch,
        mark: Fixed::from_units(i128::from(mark)),
        reason: "test liquidation".to_string(),
        evidence: "unit".to_string(),
    }
}

#[test]
fn liquidation_decision_is_idempotent_and_creates_one_market_reduce() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    let response = state.apply(&liquidation(41, 7, 1, 10, 2, 89));
    let (order_id, bankruptcy) = match response.outcome {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            volume,
            state: OrderState::PendingSubmit,
            ..
        } => {
            assert_eq!(volume, Fixed::from_units(10));
            (order_id, bankruptcy_price)
        }
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert_eq!(bankruptcy, Fixed::from_units(99));
    let order = state.order(order_id).unwrap();
    assert!(order.reduce_only);
    assert_eq!(order.side, OrderSide::Sell);
    assert_eq!(
        order.engine_order.live,
        matchengine_raft::order_book::OrderType::Limit
    );
    assert_eq!(order.engine_order.tif, TimeInForce::Ioc);
    assert!(order.engine_order.price < Fixed::from_units(89));
    assert_eq!(order.hold_amount, Fixed::ZERO);
    assert_eq!(
        state.order_view(order_id).unwrap().submit,
        OutboxState::Pending
    );

    // The same decision is idempotent; a second decision for the same open
    // position conflicts.
    let retry = state.apply(&liquidation(41, 7, 1, 10, 2, 89));
    assert!(matches!(
        retry.outcome,
        PerpOutcome::Liquidation { order_id: retried, .. } if retried == order_id
    ));
    let conflict = state.apply(&liquidation(42, 7, 1, 10, 2, 89));
    assert!(matches!(
        conflict.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::DecisionConflict
        }
    ));
    // A stale mark epoch, stale position sequence and a healthy position
    // are all rejected before a second order can be created.
    let stale_mark = state.apply(&liquidation(43, 7, 1, 10, 1, 89));
    assert!(matches!(
        stale_mark.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::StaleMark
        }
    ));
    let stale_seq = state.apply(&liquidation(44, 7, 2, 10, 3, 89));
    assert!(matches!(
        stale_seq.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::StalePosition
        }
    ));
    state.validate().unwrap();
}

#[test]
fn partial_liquidation_keeps_the_remainder_and_a_new_sequence_re_decides() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    let order_id = match state.apply(&liquidation(70, 7, 1, 5, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(
        state
            .apply_fill_to_order(
                order_id,
                Fixed::from_units(100),
                Fixed::from_units(5),
                Fixed::ZERO,
                2,
            )
            .is_ok()
    );
    let partial = state.position_view(7, 1).unwrap().position;
    assert_eq!(partial.size, Fixed::from_units(5));
    assert_eq!(partial.margin, Fixed::from_units(5));
    let order = state.order_view(order_id).unwrap();
    assert_eq!(order.order.state, OrderState::Filled);
    assert_eq!(order.order.filled_volume, Fixed::from_units(5));

    // The first decision fully filled its 5-unit target, so the next scan
    // uses the new position sequence for the remainder.
    let next = state.apply(&liquidation(72, 7, 2, 5, 1, 89));
    assert!(
        matches!(next.outcome, PerpOutcome::Liquidation { volume, .. } if volume == Fixed::from_units(5)),
        "{next:?}"
    );
    state.validate().unwrap();
}

#[test]
fn liquidation_fill_settles_at_bankruptcy_and_moves_the_delta_to_insurance() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(100),
            })
            .is_ok()
    );
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(100)
    );
    let order_id = match state.apply(&liquidation(50, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(
        state
            .apply_fill_to_order(
                order_id,
                Fixed::from_units(89),
                Fixed::from_units(10),
                Fixed::ZERO,
                2
            )
            .is_ok()
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(-10));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    // Actual 89 vs bankruptcy 99 loses 100 more; the pool absorbs it.
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn a_better_than_bankruptcy_fill_surplus_goes_to_the_pool() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    let order_id = match state.apply(&liquidation(51, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(
        state
            .apply_fill_to_order(
                order_id,
                Fixed::from_units(101),
                Fixed::from_units(10),
                Fixed::ZERO,
                2
            )
            .is_ok()
    );
    // User is settled at 99 (net 0); the 20 actual-vs-bankruptcy surplus
    // is credited to the insurance pool.
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(20)
    );
    state.validate().unwrap();
}

#[test]
fn engine_adl_auction_pairs_a_profitable_counterparty_at_bankruptcy() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(7, 10, 100, 10, 90),
            position(8, -10, 100, 100, 111),
        ],
        credit_accounts(&[7, 8], 1_000),
    ));
    let liquidation_order = match state
        .apply(&PerpCommand::StartLiquidationAuction {
            decision_id: 71,
            user: 7,
            instrument: 1,
            position_seq: 1,
            volume: Fixed::from_units(10),
            mark_epoch: 1,
            mark: Fixed::from_units(89),
            reason: "auction test".to_string(),
            evidence: "engine_adl".to_string(),
        })
        .outcome
    {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    let risk = state.risk_orders(1, 10);
    assert_eq!(risk.len(), 1);
    let adl = &risk[0];
    assert_eq!(adl.user, 8);
    assert_eq!(adl.side, OrderSide::Buy);
    assert!(adl.reduce_only);
    assert_eq!(adl.price, Fixed::from_units(99));
    assert_eq!(adl.volume, Fixed::from_units(10));
    assert_eq!(adl.engine_order.live, OrderType::Limit);
    assert_eq!(adl.engine_order.tif, TimeInForce::Gtc);
    assert_eq!(adl.engine_order.owner_id, Some(8));
    assert_eq!(
        state
            .decisions
            .values()
            .filter(|decision| decision.trigger_kind == TriggerKind::Adl)
            .count(),
        1
    );

    // The engine matches the liquidation IOC and the ADL buy at bankruptcy
    // 99. The trader settles at equity; the counterparty keeps only the
    // bankruptcy-price profit, so the insurance pool is untouched.
    state
        .apply_fill_to_order(
            liquidation_order,
            Fixed::from_units(99),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    state
        .apply_fill_to_order(
            adl.id,
            Fixed::from_units(99),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    let liquidated = state.position_view(7, 1).unwrap().position;
    assert_eq!(liquidated.size, Fixed::ZERO);
    assert_eq!(liquidated.margin, Fixed::ZERO);
    assert_eq!(liquidated.realized_pnl, Fixed::from_units(-10));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    let counterparty = state.position_view(8, 1).unwrap().position;
    assert_eq!(counterparty.size, Fixed::ZERO);
    assert_eq!(counterparty.margin, Fixed::ZERO);
    assert_eq!(counterparty.realized_pnl, Fixed::from_units(10));
    assert_eq!(state.available(8, 2), Fixed::from_units(1_110));
    assert_eq!(
        state
            .insurance_view(1)
            .map_or(Fixed::ZERO, |pool| pool.balance),
        Fixed::ZERO
    );
    assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn backstop_auction_funds_the_insurance_vault_and_returns_a_cancel() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 71,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(40),
            })
            .is_ok()
    );
    match state
        .apply(&PerpCommand::StartLiquidationAuction {
            decision_id: 72,
            user: 7,
            instrument: 1,
            position_seq: 1,
            volume: Fixed::from_units(10),
            mark_epoch: 1,
            mark: Fixed::from_units(89),
            reason: "backstop test".to_string(),
            evidence: "insurance_vault".to_string(),
        })
        .outcome
    {
        PerpOutcome::Liquidation { .. } => {}
        other => panic!("unexpected liquidation outcome: {other:?}"),
    }
    let risk = state.risk_orders(1, 10);
    assert_eq!(risk.len(), 1);
    let backstop = &risk[0];
    assert_eq!(backstop.user, BACKSTOP_USER);
    assert_eq!(backstop.side, OrderSide::Buy);
    assert!(!backstop.reduce_only);
    assert_eq!(backstop.price, Fixed::from_units(99));
    // 40 USDT must cover the 4.95 margin plus the 10 mark loss per unit at
    // 99 vs mark 89, so the vault backs two units (margin 9.9).
    assert_eq!(backstop.volume, Fixed::from_units(2));
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        "30.1".parse::<Fixed>().unwrap()
    );
    assert_eq!(
        state.held(BACKSTOP_USER, 2),
        "9.9".parse::<Fixed>().unwrap()
    );
    assert_eq!(state.available(BACKSTOP_USER, 2), Fixed::ZERO);
    state.validate().unwrap();

    // The risk worker cancels a stale backstop; its unused hold returns to the
    // grouped pool instead of remaining stranded.
    state
        .terminate_order(backstop.id, OrderState::Cancelled, 2)
        .unwrap();
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(40)
    );
    assert_eq!(state.held(BACKSTOP_USER, 2), Fixed::ZERO);
    assert!(state.active_adls.is_empty());
    state.validate().unwrap();
}

#[test]
fn engine_adl_auction_pairs_a_profitable_long_for_a_short_liquidation() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(7, -10, 100, 10, 110),
            position(8, 10, 100, 100, 90),
        ],
        credit_accounts(&[7, 8], 1_000),
    ));
    let liquidation_order = match state
        .apply(&PerpCommand::StartLiquidationAuction {
            decision_id: 73,
            user: 7,
            instrument: 1,
            position_seq: 1,
            volume: Fixed::from_units(10),
            mark_epoch: 1,
            mark: Fixed::from_units(111),
            reason: "short auction test".to_string(),
            evidence: "engine_adl".to_string(),
        })
        .outcome
    {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    let risk = state.risk_orders(1, 10);
    assert_eq!(risk.len(), 1);
    let adl = &risk[0];
    assert_eq!(adl.user, 8);
    assert_eq!(adl.side, OrderSide::Sell);
    assert!(adl.reduce_only);
    assert_eq!(adl.price, Fixed::from_units(101));
    assert_eq!(adl.volume, Fixed::from_units(10));

    state
        .apply_fill_to_order(
            liquidation_order,
            Fixed::from_units(101),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    state
        .apply_fill_to_order(
            adl.id,
            Fixed::from_units(101),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::ZERO
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.realized_pnl,
        Fixed::from_units(-10)
    );
    assert_eq!(
        state.position_view(8, 1).unwrap().position.size,
        Fixed::ZERO
    );
    assert_eq!(
        state.position_view(8, 1).unwrap().position.realized_pnl,
        Fixed::from_units(10)
    );
    assert_eq!(state.available(8, 2), Fixed::from_units(1_110));
    state.validate().unwrap();
}

#[test]
fn backstop_auction_fill_opens_the_vault_position() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 72,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(40),
            })
            .is_ok()
    );
    let liquidation_order = match state
        .apply(&PerpCommand::StartLiquidationAuction {
            decision_id: 74,
            user: 7,
            instrument: 1,
            position_seq: 1,
            volume: Fixed::from_units(10),
            mark_epoch: 1,
            mark: Fixed::from_units(89),
            reason: "backstop fill test".to_string(),
            evidence: "insurance_vault".to_string(),
        })
        .outcome
    {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    let risk = state.risk_orders(1, 10);
    assert_eq!(risk.len(), 1);
    let backstop = risk[0];
    state
        .apply_fill_to_order(
            liquidation_order,
            Fixed::from_units(99),
            Fixed::from_units(2),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    state
        .apply_fill_to_order(
            backstop.id,
            Fixed::from_units(99),
            Fixed::from_units(2),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    let vault = state.position_view(BACKSTOP_USER, 1).unwrap().position;
    assert_eq!(vault.size, Fixed::from_units(2));
    assert_eq!(vault.entry_price, Fixed::from_units(99));
    assert_eq!(vault.margin, "9.9".parse::<Fixed>().unwrap());
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(8)
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.realized_pnl,
        Fixed::from_units(-2)
    );
    assert!(state.active_adls.is_empty());
    state.validate().unwrap();
}

#[test]
fn adl_index_updates_incrementally_after_a_margin_change() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(7, 10, 100, 10, 90),
            position(8, -10, 100, 100, 111),
        ],
        credit_accounts(&[7, 8], 1_000),
    ));
    state.warm_adl_index(1, Fixed::from_units(89));
    let rank = "1.1".parse::<Fixed>().unwrap();
    assert!(
        state
            .adl_index
            .get(&(1, OrderSide::Sell))
            .unwrap()
            .contains(&(rank, 8))
    );
    let remaining = state.absorb_shortfall(
        1,
        2,
        Fixed::from_units(50),
        Fixed::from_units(89),
        AccountKey::clearing(2),
        99,
        1,
        2,
    );
    assert_eq!(remaining, Fixed::ZERO);
    let new_rank = "2.2".parse::<Fixed>().unwrap();
    let shorts = state.adl_index.get(&(1, OrderSide::Sell)).unwrap();
    assert!(!shorts.contains(&(rank, 8)));
    assert!(shorts.contains(&(new_rank, 8)));
    state.validate().unwrap();
}

#[test]
fn insurance_depletion_falls_back_to_adl_margin_clawback() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(7, 10, 100, 10, 90),
            position(8, -10, 100, 100, 111),
        ],
        credit_accounts(&[7, 8], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(40),
            })
            .is_ok()
    );
    let order_id = match state.apply(&liquidation(52, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(
        state
            .apply_fill_to_order(
                order_id,
                Fixed::from_units(89),
                Fixed::from_units(10),
                Fixed::ZERO,
                2
            )
            .is_ok()
    );
    // The 100 deficit consumes the 40 pool and 60 of the profitable
    // short's 100 margin.
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::from_units(40)
    );
    assert_eq!(state.held(8, 2), Fixed::from_units(40));
    let adl = state
        .decisions
        .values()
        .find(|record| record.trigger_kind == TriggerKind::Adl)
        .cloned()
        .expect("ADL decision");
    assert_eq!(adl.user, 8);
    assert_eq!(adl.trigger_price, Fixed::from_units(60));
    state.validate().unwrap();
}

#[test]
fn unbound_lifecycle_events_advance_the_cursor_but_unbound_fills_block() {
    let mut state = two_user_state();
    let cancelled = PerpEvent {
        event_id: EventId {
            log_index: 40,
            ordinal: 0,
        },
        kind: PerpEventKind::Cancelled,
        order_sequence: 999,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::ZERO,
        volume: Fixed::ZERO,
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(vec![cancelled]),
    });
    match response.outcome {
        PerpOutcome::Ingested {
            applied, cursor, ..
        } => {
            assert_eq!(applied, 1);
            assert_eq!(
                cursor,
                EventId {
                    log_index: 40,
                    ordinal: 0
                }
            );
        }
        other => panic!("unexpected outcome: {other:?}"),
    }

    let fill = fill(41, 998, 997, OrderSide::Buy, 100, 1);
    let response = state.apply(&PerpCommand::ApplyPerpEvents {
        target: 1,
        engine_id: 1,
        events: std::sync::Arc::new(vec![fill]),
    });
    assert!(matches!(
        response.outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::UnknownSequence
        }
    ));
    state.validate().unwrap();
}

#[test]
fn funding_shortfall_is_covered_by_adl_at_the_sweep_boundary() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(7, 10, 100, 1, 90),
            position(8, -10, 100, 1_000, 111),
        ],
        credit_accounts(&[7, 8], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::SetMarkCheckpoint {
                epoch: 1,
                marks: vec![(
                    1,
                    MarkPoint {
                        index: Fixed::from_units(90),
                        mark: Fixed::from_units(90),
                        timestamp_ms: 1,
                    },
                )],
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
            .apply(&PerpCommand::SettleFundingChunk {
                instrument: 1,
                funding_epoch: 1,
                chunk_id: 1,
                funding_index: Fixed::from_units(2),
                max_positions: 10,
            })
            .is_ok()
    );
    // The long can only pay 1 of its 20 owed; the funding account is short
    // 19 until End covers it from the profitable short's margin.
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::funding(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(-19)
    );
    assert!(
        state
            .apply(&PerpCommand::EndFundingSweep {
                instrument: 1,
                funding_epoch: 1,
            })
            .is_ok()
    );
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::funding(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::ZERO
    );
    // Short margin: 1000 + 20 received - 19 ADL = 1001.
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::from_units(1_001)
    );
    assert_eq!(state.held(8, 2), Fixed::from_units(1_001));
    state.validate().unwrap();
}

// ---- order-type, position-operation and liquidation matrix ----

#[allow(clippy::too_many_arguments)]
fn intent_with_engine(
    order_id: OrderId,
    side: OrderSide,
    price: u64,
    volume: u64,
    leverage: u32,
    reduce_only: bool,
    hold_amount: u64,
    engine_order: matchengine_raft::order_book::Order,
) -> PerpCommand {
    PerpCommand::PlacePerpIntent {
        order_id,
        client_key: order_id,
        user: 7,
        instrument: 1,
        side,
        price: Fixed::from_units(i128::from(price)),
        volume: Fixed::from_units(i128::from(volume)),
        leverage,
        reduce_only,
        hold_id: order_id,
        hold_amount: Fixed::from_units(i128::from(hold_amount)),
        engine_order,
    }
}

fn expect_rejected(state: &mut PerpState, command: PerpCommand, expected: PerpErrorCode) {
    let response = state.apply(&command);
    match response.outcome {
        PerpOutcome::Rejected { code } => assert_eq!(code, expected, "{response:?}"),
        other => panic!("expected {expected:?}, got {other:?}"),
    }
}

fn expect_rejected_without_side_effects(
    state: &mut PerpState,
    command: PerpCommand,
    expected: PerpErrorCode,
) {
    let before = (
        state.orders.len(),
        state.outbox.len(),
        state.decisions.len(),
        state.available(7, 2),
        state.held(7, 2),
    );
    expect_rejected(state, command, expected);
    assert_eq!(
        (
            state.orders.len(),
            state.outbox.len(),
            state.decisions.len(),
            state.available(7, 2),
            state.held(7, 2),
        ),
        before
    );
}

/// Places and fills one order directly. Unit tests use this to build
/// position fixtures without an engine sequence; the event-driven path is
/// covered separately by `ApplyPerpEvents` tests and the pipeline suite.
#[allow(clippy::too_many_arguments)]
fn fill_order(
    state: &mut PerpState,
    order_id: OrderId,
    user: UserId,
    side: OrderSide,
    price: u64,
    volume: u64,
    leverage: u32,
    reduce_only: bool,
    hold_amount: u64,
    fill_price: u64,
    fee: u64,
    seq: u64,
) {
    let response = state.apply(&place(
        order_id,
        user,
        side,
        price,
        volume,
        leverage,
        reduce_only,
        order_id,
        hold_amount,
    ));
    assert!(
        matches!(
            response.outcome,
            PerpOutcome::Intent {
                order_id: id,
                state: OrderState::PendingSubmit,
                ..
            } if id == order_id
        ),
        "{response:?}"
    );
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(i128::from(fill_price)),
            Fixed::from_units(i128::from(volume)),
            Fixed::from_units(i128::from(fee)),
            seq,
        )
        .unwrap();
}

#[test]
fn perp_order_shapes_accept_limit_market_tif_and_refuse_engine_features() {
    let base = engine_order(OrderSide::Buy, Fixed::from_units(100), Fixed::from_units(1));

    // Supported shapes: plain limit with every TIF, post-only and market.
    let mut accepted: Vec<(&str, matchengine_raft::order_book::Order)> = Vec::new();
    accepted.push(("limit gtc", base));
    let mut order = base;
    order.tif = TimeInForce::Ioc;
    accepted.push(("limit ioc", order));
    let mut order = base;
    order.tif = TimeInForce::Fok;
    accepted.push(("limit fok", order));
    let mut order = base;
    order.post_only = true;
    accepted.push(("limit post-only", order));
    let mut order = base;
    order.live = matchengine_raft::order_book::OrderType::Market;
    order.price = Fixed::ZERO;
    accepted.push(("market", order));
    for (index, (name, engine)) in accepted.into_iter().enumerate() {
        let mut state = two_user_state();
        let response = state.apply(&intent_with_engine(
            500 + index as u128,
            OrderSide::Buy,
            100,
            1,
            10,
            false,
            10,
            engine,
        ));
        assert!(
            matches!(
                response.outcome,
                PerpOutcome::Intent {
                    state: OrderState::PendingSubmit,
                    ..
                }
            ),
            "{name}: {response:?}"
        );
    }

    // Unsupported engine features are refused before any reservation.
    let mut cases: Vec<(&str, PerpCommand)> = Vec::new();
    let mut order = base;
    order.stop_price = Fixed::from_units(99);
    cases.push((
        "stop",
        intent_with_engine(520, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.trail_offset = Fixed::from_units(1);
    cases.push((
        "trailing",
        intent_with_engine(521, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.peg = Some(matchengine_raft::order_book::PegReference::Midpoint);
    cases.push((
        "peg",
        intent_with_engine(522, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.market_to_limit = true;
    cases.push((
        "market-to-limit",
        intent_with_engine(523, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.display_volume = Fixed::from_units(1);
    cases.push((
        "iceberg display",
        intent_with_engine(524, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.hidden_volume = Fixed::from_units(1);
    cases.push((
        "iceberg hidden",
        intent_with_engine(525, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    let mut order = base;
    order.volume_unit = matchengine_raft::order_book::VolumeUnit::Quote;
    cases.push((
        "quote volume",
        intent_with_engine(526, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    cases.push((
        "engine side mismatch",
        intent_with_engine(
            527,
            OrderSide::Buy,
            100,
            1,
            10,
            false,
            10,
            engine_order(
                OrderSide::Sell,
                Fixed::from_units(100),
                Fixed::from_units(1),
            ),
        ),
    ));
    let mut order = base;
    order.symbol_id = 2;
    cases.push((
        "symbol mismatch",
        intent_with_engine(528, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    cases.push((
        "limit price mismatch",
        intent_with_engine(529, OrderSide::Buy, 101, 1, 10, false, 10, base),
    ));
    cases.push((
        "volume mismatch",
        intent_with_engine(530, OrderSide::Buy, 100, 2, 10, false, 20, base),
    ));
    let mut order = base;
    order.live = matchengine_raft::order_book::OrderType::Market;
    order.price = Fixed::from_units(100);
    cases.push((
        "priced market",
        intent_with_engine(531, OrderSide::Buy, 100, 1, 10, false, 10, order),
    ));
    cases.push((
        "reduce-only with no position",
        intent_with_engine(
            532,
            OrderSide::Sell,
            100,
            1,
            10,
            true,
            0,
            engine_order(
                OrderSide::Sell,
                Fixed::from_units(100),
                Fixed::from_units(1),
            ),
        ),
    ));
    cases.push((
        "zero leverage",
        intent_with_engine(533, OrderSide::Buy, 100, 1, 0, false, 10, base),
    ));
    cases.push((
        "excess leverage",
        intent_with_engine(534, OrderSide::Buy, 100, 1, 21, false, 10, base),
    ));
    cases.push((
        "zero price",
        intent_with_engine(535, OrderSide::Buy, 0, 1, 10, false, 0, base),
    ));
    cases.push((
        "zero volume",
        intent_with_engine(536, OrderSide::Buy, 100, 0, 10, false, 0, base),
    ));
    cases.push((
        "volume above max order",
        intent_with_engine(537, OrderSide::Buy, 100, 1_001, 10, false, 10, base),
    ));
    for (name, command) in cases {
        let mut state = two_user_state();
        expect_rejected(&mut state, command, PerpErrorCode::InvalidOrder);
        assert_eq!(state.available(7, 2), Fixed::from_units(1_000), "{name}");
        assert_eq!(state.held(7, 2), Fixed::ZERO, "{name}");
        assert!(state.orders.is_empty(), "{name}");
        assert!(state.outbox.is_empty(), "{name}");
        state.validate().unwrap();
    }
    let mut state = two_user_state();
    expect_rejected(
        &mut state,
        intent_with_engine(538, OrderSide::Buy, 100, 1, 10, false, 9, base),
        PerpErrorCode::InsufficientCollateral,
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);

    // A duplicate client key conflicts on different terms and resolves
    // idempotently on the same terms; an existing order id is refused.
    let mut state = two_user_state();
    let first = intent_with_engine(540, OrderSide::Buy, 100, 1, 10, false, 10, base);
    assert!(matches!(
        state.apply(&first).outcome,
        PerpOutcome::Intent { .. }
    ));
    let mut retry = first.clone();
    if let PerpCommand::PlacePerpIntent { order_id, .. } = &mut retry {
        *order_id = 541;
    }
    assert!(matches!(
        state.apply(&retry).outcome,
        PerpOutcome::Intent { order_id: 540, .. }
    ));
    let mut conflict = first.clone();
    if let PerpCommand::PlacePerpIntent {
        order_id,
        price,
        engine_order,
        ..
    } = &mut conflict
    {
        *order_id = 542;
        *price = Fixed::from_units(101);
        engine_order.price = Fixed::from_units(101);
    }
    expect_rejected(&mut state, conflict, PerpErrorCode::DuplicateClientKey);
    let mut collision = first.clone();
    if let PerpCommand::PlacePerpIntent {
        client_key,
        hold_id,
        ..
    } = &mut collision
    {
        *client_key = 999;
        *hold_id = 999;
    }
    expect_rejected(&mut state, collision, PerpErrorCode::InvalidOrder);
    state.validate().unwrap();

    // A close-only target refuses new risk but keeps reduce-only orders.
    let mut state = two_user_state();
    assert!(
        state
            .apply(&PerpCommand::SetTargetStatus {
                target: 1,
                close_only: true,
                reason: "test".to_string(),
            })
            .is_ok()
    );
    expect_rejected(
        &mut state,
        intent_with_engine(550, OrderSide::Buy, 100, 1, 10, false, 10, base),
        PerpErrorCode::TargetClosed,
    );
    let mut unknown = intent_with_engine(551, OrderSide::Buy, 100, 1, 10, false, 10, base);
    if let PerpCommand::PlacePerpIntent { instrument, .. } = &mut unknown {
        *instrument = 2;
    }
    expect_rejected(&mut state, unknown, PerpErrorCode::UnknownInstrument);
    state.validate().unwrap();
}

#[test]
fn long_position_operations_preserve_margin_pnl_and_indices() {
    let mut state = two_user_state();
    // Open 2 @100, add 2 @110, close 2 @120, flip 3 @130 to short 1,
    // then close the short @120.
    fill_order(
        &mut state,
        10,
        7,
        OrderSide::Buy,
        100,
        2,
        10,
        false,
        20,
        100,
        0,
        1,
    );
    let position = state.position_view(7, 1).unwrap().position;
    assert_eq!(position.size, Fixed::from_units(2));
    assert_eq!(position.entry_price, Fixed::from_units(100));
    assert_eq!(position.margin, Fixed::from_units(20));
    assert_eq!(state.available(7, 2), Fixed::from_units(980));
    assert_eq!(state.held(7, 2), Fixed::from_units(20));

    fill_order(
        &mut state,
        11,
        7,
        OrderSide::Buy,
        110,
        2,
        10,
        false,
        22,
        110,
        0,
        2,
    );
    let position = state.position_view(7, 1).unwrap().position;
    assert_eq!(position.size, Fixed::from_units(4));
    assert_eq!(position.entry_price, Fixed::from_units(105));
    assert_eq!(position.margin, Fixed::from_units(42));
    assert_eq!(state.available(7, 2), Fixed::from_units(958));
    assert_eq!(state.held(7, 2), Fixed::from_units(42));
    assert_eq!(
        state.instrument_risk(1).unwrap().open_interest,
        Fixed::from_units(4)
    );

    fill_order(
        &mut state,
        12,
        7,
        OrderSide::Sell,
        120,
        2,
        10,
        true,
        0,
        120,
        0,
        3,
    );
    let position = state.position_view(7, 1).unwrap().position;
    assert_eq!(position.size, Fixed::from_units(2));
    assert_eq!(position.entry_price, Fixed::from_units(105));
    assert_eq!(position.margin, Fixed::from_units(21));
    assert_eq!(position.realized_pnl, Fixed::from_units(30));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_009));
    assert_eq!(state.held(7, 2), Fixed::from_units(21));

    fill_order(
        &mut state,
        13,
        7,
        OrderSide::Sell,
        130,
        3,
        10,
        false,
        39,
        130,
        0,
        4,
    );
    let flipped = state.position_view(7, 1).unwrap().position;
    assert_eq!(flipped.size, Fixed::from_units(-1));
    assert_eq!(flipped.entry_price, Fixed::from_units(130));
    assert_eq!(flipped.margin, Fixed::from_units(13));
    assert_eq!(flipped.realized_pnl, Fixed::from_units(80));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_067));
    assert_eq!(state.held(7, 2), Fixed::from_units(13));
    assert_eq!(
        state.instrument_risk(1).unwrap().open_interest,
        Fixed::from_units(1)
    );

    fill_order(
        &mut state,
        14,
        7,
        OrderSide::Buy,
        120,
        1,
        10,
        true,
        0,
        120,
        0,
        5,
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(90));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_090));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(state.stats().positions, 0);
    assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
    assert!(state.risk_index.is_empty());
    assert!(
        state
            .liquidation_candidates(1, Fixed::from_units(1), 10)
            .is_empty()
    );
    state.validate().unwrap();
}

#[test]
fn short_position_operations_mirror_long_accounting() {
    let mut state = two_user_state();
    fill_order(
        &mut state,
        20,
        7,
        OrderSide::Sell,
        100,
        2,
        10,
        false,
        20,
        100,
        0,
        1,
    );
    fill_order(
        &mut state,
        21,
        7,
        OrderSide::Sell,
        90,
        2,
        10,
        false,
        18,
        90,
        0,
        2,
    );
    let position = state.position_view(7, 1).unwrap().position;
    assert_eq!(position.size, Fixed::from_units(-4));
    assert_eq!(position.entry_price, Fixed::from_units(95));
    assert_eq!(position.margin, Fixed::from_units(38));
    assert_eq!(state.available(7, 2), Fixed::from_units(962));
    assert_eq!(state.held(7, 2), Fixed::from_units(38));

    fill_order(
        &mut state,
        22,
        7,
        OrderSide::Buy,
        80,
        2,
        10,
        true,
        0,
        80,
        0,
        3,
    );
    let position = state.position_view(7, 1).unwrap().position;
    assert_eq!(position.size, Fixed::from_units(-2));
    assert_eq!(position.margin, Fixed::from_units(19));
    assert_eq!(position.realized_pnl, Fixed::from_units(30));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_011));
    assert_eq!(state.held(7, 2), Fixed::from_units(19));

    fill_order(
        &mut state,
        23,
        7,
        OrderSide::Buy,
        70,
        3,
        10,
        false,
        21,
        70,
        0,
        4,
    );
    let flipped = state.position_view(7, 1).unwrap().position;
    assert_eq!(flipped.size, Fixed::from_units(1));
    assert_eq!(flipped.entry_price, Fixed::from_units(70));
    assert_eq!(flipped.margin, Fixed::from_units(7));
    assert_eq!(flipped.realized_pnl, Fixed::from_units(80));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_073));
    assert_eq!(state.held(7, 2), Fixed::from_units(7));

    fill_order(
        &mut state,
        24,
        7,
        OrderSide::Sell,
        80,
        1,
        10,
        true,
        0,
        80,
        0,
        5,
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(90));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_090));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert!(state.risk_index.is_empty());
    state.validate().unwrap();
}

#[test]
fn fees_are_charged_from_the_order_hold_and_conserved() {
    let mut state = two_user_state();
    // 2 @100 at 10x needs 20 margin and reserves 1 for fees.
    fill_order(
        &mut state,
        30,
        7,
        OrderSide::Buy,
        100,
        2,
        10,
        false,
        21,
        100,
        1,
        1,
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.margin,
        Fixed::from_units(20)
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(979));
    assert_eq!(state.held(7, 2), Fixed::from_units(20));
    // The fee is charged after margin is taken: 1 is left from the hold,
    // so 0.5 comes from held and 0.5 would have come from available.
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::fee(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(1)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(20));

    // Close with a fee larger than the (empty) reduce-only hold: the rest
    // comes from available and the fee account still sums to zero.
    fill_order(
        &mut state,
        31,
        7,
        OrderSide::Sell,
        100,
        2,
        10,
        true,
        0,
        100,
        2,
        2,
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(997));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::fee(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(3)
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::ZERO
    );
    state.validate().unwrap();
}

#[test]
fn mark_conditionals_cover_tp_sl_directions_and_lifecycle() {
    let mut state = two_user_state();
    fill_order(
        &mut state,
        60,
        7,
        OrderSide::Buy,
        100,
        2,
        10,
        false,
        20,
        100,
        0,
        1,
    );
    let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;

    // Pending TP and SL for the same long coexist: neither reserves size
    // until it triggers, and each re-checks the live position then.
    for (order_id, trigger_kind, trigger_price, price) in [
        (70, TriggerKind::TakeProfit, 120, 119),
        (71, TriggerKind::StopLoss, 90, 89),
    ] {
        let response = state.apply(&conditional(
            order_id,
            7,
            OrderSide::Sell,
            price,
            2,
            10,
            true,
            trigger_kind,
            trigger_price,
            TriggerSource::Mark,
        ));
        assert!(
            matches!(
                response.outcome,
                PerpOutcome::Conditional {
                    order_id: id,
                    state: ConditionalState::Pending,
                    ..
                } if id == order_id
            ),
            "{response:?}"
        );
    }
    let ids = |state: &PerpState, mark: u64| -> Vec<OrderId> {
        state
            .triggerable(1, Fixed::from_units(i128::from(mark)), None, 10)
            .into_iter()
            .map(|conditional| conditional.id)
            .collect()
    };
    assert!(ids(&state, 115).is_empty());
    assert_eq!(ids(&state, 120), vec![70]);
    assert_eq!(ids(&state, 90), vec![71]);
    assert!(ids(&state, 100).is_empty());

    // A non-crossed mark, a stale position and a stale epoch are refused
    // before a decision is recorded.
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 1,
            order_id: 70,
            trigger_kind: TriggerKind::TakeProfit,
            position_seq,
            mark_epoch: 1,
            mark: Fixed::from_units(115),
            reason: "tp".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::TriggerNotCrossed,
    );
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 1,
            order_id: 70,
            trigger_kind: TriggerKind::TakeProfit,
            position_seq: position_seq + 1,
            mark_epoch: 1,
            mark: Fixed::from_units(120),
            reason: "tp".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::StalePosition,
    );
    let triggered = state.apply(&PerpCommand::TriggerPerpConditional {
        decision_id: 1,
        order_id: 70,
        trigger_kind: TriggerKind::TakeProfit,
        position_seq,
        mark_epoch: 2,
        mark: Fixed::from_units(120),
        reason: "tp".to_string(),
        evidence: "test".to_string(),
    });
    assert!(
        matches!(
            triggered.outcome,
            PerpOutcome::Triggered {
                order_id: 70,
                state: OrderState::PendingSubmit,
                ..
            }
        ),
        "{triggered:?}"
    );
    let retry = state.apply(&PerpCommand::TriggerPerpConditional {
        decision_id: 1,
        order_id: 70,
        trigger_kind: TriggerKind::TakeProfit,
        position_seq,
        mark_epoch: 2,
        mark: Fixed::from_units(120),
        reason: "tp".to_string(),
        evidence: "test".to_string(),
    });
    assert!(
        matches!(retry.outcome, PerpOutcome::Triggered { order_id: 70, .. }),
        "{retry:?}"
    );
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 2,
            order_id: 70,
            trigger_kind: TriggerKind::TakeProfit,
            position_seq,
            mark_epoch: 2,
            mark: Fixed::from_units(120),
            reason: "tp".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::DecisionConflict,
    );

    // The triggered TP already reserves the whole position, so the SL
    // cannot trigger on top of it; a stale epoch is refused even earlier.
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 3,
            order_id: 71,
            trigger_kind: TriggerKind::StopLoss,
            position_seq,
            mark_epoch: 1,
            mark: Fixed::from_units(90),
            reason: "sl".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::StaleMark,
    );
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 3,
            order_id: 71,
            trigger_kind: TriggerKind::StopLoss,
            position_seq,
            mark_epoch: 2,
            mark: Fixed::from_units(90),
            reason: "sl".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::StalePosition,
    );
    assert!(
        state
            .apply(&PerpCommand::CancelPerpConditional { order_id: 71 })
            .is_ok()
    );
    assert!(ids(&state, 90).is_empty());
    expect_rejected(
        &mut state,
        PerpCommand::TriggerPerpConditional {
            decision_id: 4,
            order_id: 71,
            trigger_kind: TriggerKind::StopLoss,
            position_seq,
            mark_epoch: 3,
            mark: Fixed::from_units(90),
            reason: "sl".to_string(),
            evidence: "test".to_string(),
        },
        PerpErrorCode::InvalidOrder,
    );

    // The triggered order is a normal reduce-only order with the same
    // terms; filling it closes the position.
    state
        .apply_fill_to_order(
            70,
            Fixed::from_units(119),
            Fixed::from_units(2),
            Fixed::ZERO,
            3,
        )
        .unwrap();
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::ZERO
    );
    assert_eq!(state.order(70).unwrap().state, OrderState::Filled);
    assert_eq!(state.available(7, 2), Fixed::from_units(1_038));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    state.validate().unwrap();

    // Short TP/SL use the mirrored crossing rules and a buy child.
    let mut state = two_user_state();
    fill_order(
        &mut state,
        80,
        7,
        OrderSide::Sell,
        100,
        2,
        10,
        false,
        20,
        100,
        0,
        1,
    );
    let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
    for (order_id, trigger_kind, trigger_price, price) in [
        (81, TriggerKind::TakeProfit, 80, 81),
        (82, TriggerKind::StopLoss, 120, 119),
    ] {
        assert!(matches!(
            state
                .apply(&conditional(
                    order_id,
                    7,
                    OrderSide::Buy,
                    price,
                    2,
                    10,
                    true,
                    trigger_kind,
                    trigger_price,
                    TriggerSource::Mark,
                ))
                .outcome,
            PerpOutcome::Conditional {
                state: ConditionalState::Pending,
                ..
            }
        ));
    }
    let triggered = state.apply(&PerpCommand::TriggerPerpConditional {
        decision_id: 10,
        order_id: 81,
        trigger_kind: TriggerKind::TakeProfit,
        position_seq,
        mark_epoch: 1,
        mark: Fixed::from_units(80),
        reason: "tp".to_string(),
        evidence: "test".to_string(),
    });
    assert!(
        matches!(
            triggered.outcome,
            PerpOutcome::Triggered {
                order_id: 81,
                state: OrderState::PendingSubmit,
                ..
            }
        ),
        "{triggered:?}"
    );
    let child = state.order(81).unwrap();
    assert_eq!(child.side, OrderSide::Buy);
    assert_eq!(child.price, Fixed::from_units(81));
    assert!(child.reduce_only);
    state
        .apply_fill_to_order(
            81,
            Fixed::from_units(81),
            Fixed::from_units(2),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::ZERO
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(1_038));
    state.validate().unwrap();

    // Exact trigger equality fires for all four TP/SL side combinations.
    let mut state = two_user_state();
    for (order_id, kind, side) in [
        (90, TriggerKind::TakeProfit, OrderSide::Buy),
        (91, TriggerKind::TakeProfit, OrderSide::Sell),
        (92, TriggerKind::StopLoss, OrderSide::Buy),
        (93, TriggerKind::StopLoss, OrderSide::Sell),
    ] {
        assert!(matches!(
            state
                .apply(&conditional(
                    order_id,
                    7,
                    side,
                    100,
                    1,
                    10,
                    false,
                    kind,
                    100,
                    TriggerSource::Mark
                ))
                .outcome,
            PerpOutcome::Conditional {
                state: ConditionalState::Pending,
                ..
            }
        ));
    }
    let at_boundary = state.triggerable(1, Fixed::from_units(100), None, 10);
    assert_eq!(
        at_boundary
            .iter()
            .map(|conditional| conditional.id)
            .collect::<Vec<_>>(),
        vec![90, 91, 92, 93]
    );
    assert_eq!(
        state.triggerable(1, Fixed::from_units(101), None, 10).len(),
        2
    );
    assert_eq!(
        state.triggerable(1, Fixed::from_units(99), None, 10).len(),
        2
    );
    expect_rejected(
        &mut state,
        conditional(
            94,
            7,
            OrderSide::Buy,
            100,
            1,
            10,
            false,
            TriggerKind::TakeProfit,
            101,
            TriggerSource::Last,
        ),
        PerpErrorCode::TriggerSourceUnsupported,
    );
    state.validate().unwrap();
}

#[test]
fn liquidation_long_and_short_settle_exactly_at_bankruptcy() {
    // Long: entry 100, size 10, margin 10 -> bankruptcy 99.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(100),
            })
            .is_ok()
    );
    let (order_id, bankruptcy) = match state.apply(&liquidation(41, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            volume,
            state: OrderState::PendingSubmit,
            ..
        } => {
            assert_eq!(volume, Fixed::from_units(10));
            (order_id, bankruptcy_price)
        }
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert_eq!(bankruptcy, Fixed::from_units(99));
    let order = state.order(order_id).unwrap();
    assert_eq!(order.side, OrderSide::Sell);
    assert!(order.reduce_only);
    assert_eq!(order.engine_order.live, OrderType::Limit);
    assert_eq!(order.engine_order.tif, TimeInForce::Ioc);
    // The 500 bps band edge is 84.55; the spec tick is 1, so the sell IOC
    // floors to 84 for engine admission.
    assert_eq!(order.engine_order.price, Fixed::from_units(84));
    assert_eq!(order.engine_order.owner_id, Some(7));
    assert_eq!(order.engine_order.maker_fee_rate, Fixed::ZERO);
    assert_eq!(order.engine_order.taker_fee_rate, Fixed::ZERO);
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(-10));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
    assert!(state.risk_index.is_empty());
    assert_eq!(
        state
            .decisions
            .values()
            .filter(|decision| decision.trigger_kind == TriggerKind::Adl)
            .count(),
        0
    );
    state.validate().unwrap();

    // Short: entry 100, size -10, margin 10 -> bankruptcy 101.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(8, -10, 100, 10, 110)],
        credit_accounts(&[8], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 2,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(100),
            })
            .is_ok()
    );
    let (order_id, bankruptcy) = match state.apply(&liquidation(42, 8, 1, 10, 1, 111)).outcome {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            ..
        } => (order_id, bankruptcy_price),
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert_eq!(bankruptcy, Fixed::from_units(101));
    let order = state.order(order_id).unwrap();
    assert_eq!(order.side, OrderSide::Buy);
    // 116.55 at 500 bps rounds up to the spec's 1-unit tick.
    assert_eq!(order.engine_order.price, Fixed::from_units(117));
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(111),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    let closed = state.position_view(8, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(state.available(8, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(8, 2), Fixed::ZERO);
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    assert_eq!(state.instrument_risk(1).unwrap().open_interest, Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn partial_liquidations_keep_the_remainder_indexed_and_re_decide() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(100),
            })
            .is_ok()
    );
    let order_id = match state.apply(&liquidation(50, 7, 1, 4, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(95),
            Fixed::from_units(4),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    let partial = state.position_view(7, 1).unwrap().position;
    assert_eq!(partial.size, Fixed::from_units(6));
    assert_eq!(partial.entry_price, Fixed::from_units(100));
    assert_eq!(partial.margin, Fixed::from_units(6));
    assert_eq!(partial.realized_pnl, Fixed::from_units(-4));
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(84)
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::from_units(6));
    let candidates = state.liquidation_candidates(1, Fixed::from_units(95), 10);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].user, 7);
    assert_eq!(candidates[0].liquidation_price, Fixed::from_units(100));

    let position_seq = partial.updated_seq;
    let order_id = match state
        .apply(&liquidation(51, 7, position_seq, 6, 2, 95))
        .outcome
    {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            ..
        } => {
            assert_eq!(bankruptcy_price, Fixed::from_units(99));
            order_id
        }
        other => panic!("unexpected second liquidation outcome: {other:?}"),
    };
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(95),
            Fixed::from_units(6),
            Fixed::ZERO,
            3,
        )
        .unwrap();
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(60)
    );
    assert!(state.risk_index.is_empty());
    state.validate().unwrap();
}

#[test]
fn liquidation_settles_at_current_equity_after_funding_between_decision_and_fill() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 40, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(1_000),
            })
            .is_ok()
    );
    // The decision snapshots a 96 bankruptcy with the pre-funding margin.
    let order_id = match state.apply(&liquidation(60, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            ..
        } => {
            assert_eq!(bankruptcy_price, Fixed::from_units(96));
            order_id
        }
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    // Funding lands before the IOC fills: 20 is paid from margin, so the
    // current equity is 20, not the decision's 40.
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
                max_positions: 10,
            })
            .is_ok()
    );
    assert_eq!(
        state.position_view(7, 1).unwrap().position.margin,
        Fixed::from_units(20)
    );
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    // Released margin is 20 and the settlement PnL is -20, so the trader
    // nets exactly zero from available; the 90 actual-vs-equity deficit is
    // the insurance/ADL waterfall's problem.
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(910)
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(-20));
    state.validate().unwrap();
}

#[test]
fn liquidation_fee_is_part_of_the_waterfall() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    state.instruments.get_mut(&1).unwrap().liquidation_fee_rate =
        Fixed::from_units(1) / Fixed::from_units(100);
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(200),
            })
            .is_ok()
    );
    let order_id = match state.apply(&liquidation(70, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    // Deficit 100 + 8.9 fee = 108.9 from the pool.
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(911) / Fixed::from_units(10)
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    state.validate().unwrap();

    // A better-than-bankruptcy fill pays its fee out of the surplus first.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    state.instruments.get_mut(&1).unwrap().liquidation_fee_rate =
        Fixed::from_units(1) / Fixed::from_units(100);
    let order_id = match state.apply(&liquidation(71, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(101),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    // Actual +10 less the settlement -10 is a 20 surplus; the fee is
    // 101 * 10 * 1% = 10.1, leaving 9.9 for the pool.
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(99) / Fixed::from_units(10)
    );
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    state.validate().unwrap();
}

#[test]
fn liquidation_caps_volume_against_reduce_only_orders() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(1_000),
            })
            .is_ok()
    );
    assert!(
        state
            .apply(&place(200, 7, OrderSide::Sell, 120, 4, 10, true, 200, 0))
            .is_ok()
    );
    // Four units are already promised to the user's reduce-only close, so
    // the liquidation takes only the unreserved six.
    let order_id = match state.apply(&liquidation(80, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation {
            order_id, volume, ..
        } => {
            assert_eq!(volume, Fixed::from_units(6));
            order_id
        }
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert_eq!(state.order(order_id).unwrap().volume, Fixed::from_units(6));
    // The remaining four cannot be double-promised by another order.
    expect_rejected(
        &mut state,
        place(201, 7, OrderSide::Sell, 121, 6, 10, true, 201, 0),
        PerpErrorCode::InvalidOrder,
    );
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(6),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(4)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(4));
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(940)
    );
    assert_eq!(state.order(200).unwrap().state, OrderState::PendingSubmit);
    state.validate().unwrap();

    // If reduce-only orders fully cover the position, no liquidation
    // order is created and the worker must retry after they resolve.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&place(210, 7, OrderSide::Sell, 120, 10, 10, true, 210, 0))
            .is_ok()
    );
    let before = (
        state.orders.len(),
        state.outbox.len(),
        state.decisions.len(),
    );
    expect_rejected(
        &mut state,
        liquidation(81, 7, 1, 10, 1, 89),
        PerpErrorCode::DecisionConflict,
    );
    assert_eq!(
        (
            state.orders.len(),
            state.outbox.len(),
            state.decisions.len()
        ),
        before
    );
    state.validate().unwrap();
}

#[test]
fn liquidation_waterfall_socializes_uncovered_loss_pro_rata() {
    // Equal notional and ample margin: the 100 loss splits 50/50.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(8, 10, 100, 100, 90), position(9, 10, 100, 100, 90)],
        credit_accounts(&[8, 9], 1_000),
    ));
    let remaining = state.absorb_shortfall(
        1,
        2,
        Fixed::from_units(100),
        Fixed::from_units(89),
        AccountKey::clearing(2),
        99,
        1,
        2,
    );
    assert_eq!(remaining, Fixed::ZERO);
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::from_units(50)
    );
    assert_eq!(
        state.position_view(9, 1).unwrap().position.margin,
        Fixed::from_units(50)
    );
    assert_eq!(state.held(8, 2), Fixed::from_units(50));
    assert_eq!(state.held(9, 2), Fixed::from_units(50));
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::clearing(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(100)
    );
    state.validate().unwrap();

    // Capped margins leave explicit unallocated bad debt.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(8, 10, 100, 20, 90), position(9, 10, 100, 30, 90)],
        credit_accounts(&[8, 9], 1_000),
    ));
    let remaining = state.absorb_shortfall(
        1,
        2,
        Fixed::from_units(100),
        Fixed::from_units(89),
        AccountKey::clearing(2),
        99,
        1,
        2,
    );
    assert_eq!(remaining, Fixed::from_units(50));
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(
        state.position_view(9, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(state.held(8, 2), Fixed::ZERO);
    assert_eq!(state.held(9, 2), Fixed::ZERO);
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::clearing(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(50)
    );
    state.validate().unwrap();

    // The fill path routes the liquidation deficit through the same
    // socialized-loss branch when no profitable position exists.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90), position(8, 10, 100, 100, 90)],
        credit_accounts(&[7, 8], 1_000),
    ));
    let order_id = match state.apply(&liquidation(90, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(state.held(8, 2), Fixed::ZERO);
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    // 10 from the trader's realized loss settlement plus 100 socialized.
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::clearing(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(110)
    );
    state.validate().unwrap();
}

#[test]
fn adl_ranks_profitable_positions_by_leverage_and_skips_losers() {
    let mut state = PerpState::from_canonical(canonical(
        vec![
            position(8, -1, 100, 10, 110),
            position(9, -10, 100, 100, 110),
            position(10, -1, 100, 50, 110),
            position(11, 1, 100, 10, 90),
        ],
        credit_accounts(&[8, 9, 10, 11], 1_000),
    ));
    let remaining = state.absorb_shortfall(
        1,
        2,
        Fixed::from_units(100),
        Fixed::from_units(89),
        AccountKey::clearing(2),
        99,
        1,
        2,
    );
    assert_eq!(remaining, Fixed::ZERO);
    // The two 1.1-ranked shorts absorb in user-id order; the 0.22 short
    // keeps its margin and the losing long is untouched.
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(
        state.position_view(9, 1).unwrap().position.margin,
        Fixed::from_units(10)
    );
    assert_eq!(
        state.position_view(10, 1).unwrap().position.margin,
        Fixed::from_units(50)
    );
    assert_eq!(
        state.position_view(11, 1).unwrap().position.margin,
        Fixed::from_units(10)
    );
    let adl: Vec<(UserId, Fixed)> = state
        .decision_queue
        .iter()
        .filter_map(|decision_id| state.decisions.get(decision_id))
        .filter(|decision| decision.trigger_kind == TriggerKind::Adl)
        .map(|decision| (decision.user, decision.trigger_price))
        .collect();
    assert_eq!(
        adl,
        vec![(8, Fixed::from_units(10)), (9, Fixed::from_units(90))]
    );
    state.validate().unwrap();
}

#[test]
fn invalid_liquidation_decisions_have_no_side_effects() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(0, 7, 1, 10, 1, 89),
        PerpErrorCode::InvalidOrder,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(1, 7, 1, 0, 1, 89),
        PerpErrorCode::InvalidOrder,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(2, 7, 1, 10, 1, 0),
        PerpErrorCode::InvalidOrder,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(3, 7, 1, 10, 0, 89),
        PerpErrorCode::InvalidOrder,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(4, 7, 1, 11, 1, 89),
        PerpErrorCode::InvalidOrder,
    );
    let mut long_reason = liquidation(5, 7, 1, 10, 1, 89);
    if let PerpCommand::StartLiquidation { reason, .. } = &mut long_reason {
        *reason = "x".repeat(MAX_DECISION_TEXT + 1);
    }
    expect_rejected_without_side_effects(&mut state, long_reason, PerpErrorCode::InvalidOrder);
    let mut unknown = liquidation(6, 7, 1, 10, 1, 89);
    if let PerpCommand::StartLiquidation { instrument, .. } = &mut unknown {
        *instrument = 2;
    }
    expect_rejected_without_side_effects(&mut state, unknown, PerpErrorCode::UnknownInstrument);
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(7, 9, 1, 10, 1, 89),
        PerpErrorCode::StalePosition,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(8, 7, 2, 10, 1, 89),
        PerpErrorCode::StalePosition,
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(9, 7, 1, 10, 1, 101),
        PerpErrorCode::NoLiquidationNeeded,
    );
    state.instruments.get_mut(&1).unwrap().max_order = Fixed::from_units(5);
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(10, 7, 1, 6, 1, 89),
        PerpErrorCode::InvalidOrder,
    );
    state.instruments.get_mut(&1).unwrap().max_order = Fixed::from_units(1_000);

    let order_id = match state.apply(&liquidation(11, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    let before = (
        state.orders.len(),
        state.outbox.len(),
        state.decisions.len(),
    );
    assert!(matches!(
        state.apply(&liquidation(11, 7, 1, 10, 1, 89)).outcome,
        PerpOutcome::Liquidation { order_id: retried, .. } if retried == order_id
    ));
    assert_eq!(
        (
            state.orders.len(),
            state.outbox.len(),
            state.decisions.len()
        ),
        before
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(12, 7, 1, 10, 1, 89),
        PerpErrorCode::DecisionConflict,
    );
    state.mark_epoch = 5;
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(13, 7, 1, 10, 4, 89),
        PerpErrorCode::StaleMark,
    );

    // An existing order at the deterministic liquidation id conflicts.
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7, 8], 1_000),
    ));
    let collision = LIQUIDATION_ORDER_BASE | 14;
    assert!(
        state
            .apply(&place(
                collision,
                8,
                OrderSide::Buy,
                100,
                1,
                10,
                false,
                collision,
                10
            ))
            .is_ok()
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(14, 7, 1, 10, 1, 89),
        PerpErrorCode::DecisionConflict,
    );
    state.validate().unwrap();
}

#[test]
fn rejected_or_cancelled_liquidation_orders_rearm_the_next_decision() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    let first = match state.apply(&liquidation(120, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(
        state
            .apply(&PerpCommand::RejectPerpOrder { order_id: first })
            .is_ok()
    );
    assert_eq!(state.order(first).unwrap().state, OrderState::Rejected);
    assert_eq!(state.order_view(first).unwrap().submit, OutboxState::Done);
    let second = match state.apply(&liquidation(121, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected second liquidation outcome: {other:?}"),
    };
    assert_ne!(first, second);
    assert!(
        state
            .apply(&PerpCommand::CancelPerpOrder { order_id: second })
            .is_ok()
    );
    assert_eq!(state.order(second).unwrap().state, OrderState::Cancelled);
    assert!(matches!(
        state.apply(&liquidation(122, 7, 1, 10, 1, 89)).outcome,
        PerpOutcome::Liquidation { .. }
    ));
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(10)
    );
    assert_eq!(state.held(7, 2), Fixed::from_units(10));
    state.validate().unwrap();
}

#[test]
fn partial_liquidation_fill_then_cancel_rearms_for_the_remainder() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7, 8], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(1_000),
            })
            .is_ok()
    );
    // A resting bid is the counterparty for the liquidation's partial IOC.
    assert!(
        state
            .apply(&place(20, 8, OrderSide::Buy, 89, 4, 10, false, 20, 36))
            .is_ok()
    );
    assert!(state.apply(&bind(20, 2)).is_ok());
    let first = match state.apply(&liquidation(130, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    assert!(state.apply(&bind(first, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Sell, 89, 4)]),
            })
            .is_ok()
    );
    let partial = state.position_view(7, 1).unwrap().position;
    assert_eq!(partial.size, Fixed::from_units(6));
    assert_eq!(partial.margin, Fixed::from_units(6));
    assert_eq!(
        state.order(first).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(
        state.insurance_view(1).unwrap().balance,
        Fixed::from_units(960)
    );
    expect_rejected_without_side_effects(
        &mut state,
        liquidation(131, 7, partial.updated_seq, 6, 1, 89),
        PerpErrorCode::DecisionConflict,
    );

    // The engine cancels the unfilled IOC remainder; the active marker
    // clears and the new position sequence can be liquidated.
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![PerpEvent {
                    event_id: EventId {
                        log_index: 2,
                        ordinal: 0,
                    },
                    kind: PerpEventKind::Cancelled,
                    order_sequence: 1,
                    counterparty_sequence: None,
                    previous_sequence: None,
                    side: OrderSide::Sell,
                    price: Fixed::ZERO,
                    volume: Fixed::ZERO,
                    notional: Fixed::ZERO,
                    taker_fee: Fixed::ZERO,
                    maker_fee: Fixed::ZERO,
                }]),
            })
            .is_ok()
    );
    assert_eq!(state.order(first).unwrap().state, OrderState::Cancelled);
    assert_eq!(
        state.order(first).unwrap().filled_volume,
        Fixed::from_units(4)
    );
    let remainder = match state
        .apply(&liquidation(132, 7, partial.updated_seq, 6, 2, 89))
        .outcome
    {
        PerpOutcome::Liquidation {
            order_id, volume, ..
        } => {
            assert_eq!(volume, Fixed::from_units(6));
            order_id
        }
        other => panic!("unexpected remainder liquidation outcome: {other:?}"),
    };
    assert_eq!(state.order(remainder).unwrap().side, OrderSide::Sell);
    assert_eq!(
        state.order(remainder).unwrap().state,
        OrderState::PendingSubmit
    );
    assert_eq!(
        state.position_view(8, 1).unwrap().position.size,
        Fixed::from_units(4)
    );
    state.validate().unwrap();
}

#[test]
fn funding_reprices_the_liquidation_index_and_bankruptcy() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .liquidation_candidates(1, Fixed::from_units(95), 10)
            .is_empty()
    );
    assert!(
        state
            .apply(&PerpCommand::BeginFundingSweep {
                instrument: 1,
                funding_epoch: 1,
                funding_index: Fixed::from_units(1),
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
                funding_index: Fixed::from_units(1),
                max_positions: 10,
            })
            .is_ok()
    );
    let funded = state.position_view(7, 1).unwrap().position;
    assert_eq!(funded.margin, Fixed::ZERO);
    assert_eq!(funded.liquidation_price, Fixed::from_units(100));
    let candidates = state.liquidation_candidates(1, Fixed::from_units(95), 10);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].user, 7);
    assert!(candidates[0].health < Fixed::ZERO);
    assert_eq!(candidates[0].liquidation_price, Fixed::from_units(100));

    let order_id = match state.apply(&liquidation(140, 7, 1, 10, 1, 95)).outcome {
        PerpOutcome::Liquidation {
            order_id,
            bankruptcy_price,
            ..
        } => {
            assert_eq!(bankruptcy_price, Fixed::from_units(100));
            order_id
        }
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    // 90.25 at 500 bps floors to the spec's 1-unit tick.
    assert_eq!(
        state.order(order_id).unwrap().engine_order.price,
        Fixed::from_units(90)
    );
    state.validate().unwrap();
}

#[test]
fn market_orders_fill_at_the_engine_price_and_top_up_margin() {
    let mut state = two_user_state();
    // Market buy with a 100 reference price for the hold; it fills at 105,
    // so the taker adds 0.5 of margin from available.
    let mut market = engine_order(OrderSide::Buy, Fixed::from_units(100), Fixed::from_units(1));
    market.live = matchengine_raft::order_book::OrderType::Market;
    market.price = Fixed::ZERO;
    market.tif = TimeInForce::Ioc;
    assert!(matches!(
        state
            .apply(&intent_with_engine(
                40,
                OrderSide::Buy,
                100,
                1,
                10,
                false,
                10,
                market,
            ))
            .outcome,
        PerpOutcome::Intent { .. }
    ));
    assert!(
        state
            .apply(&place(41, 8, OrderSide::Sell, 105, 1, 10, false, 41, 11))
            .is_ok()
    );
    assert!(state.apply(&bind(40, 1)).is_ok());
    assert!(state.apply(&bind(41, 2)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 105, 1)]),
            })
            .is_ok()
    );
    let taker = state.position_view(7, 1).unwrap().position;
    assert_eq!(taker.size, Fixed::from_units(1));
    assert_eq!(taker.entry_price, Fixed::from_units(105));
    assert_eq!(
        taker.margin,
        Fixed::from_units(10) + Fixed::from_units(1) / Fixed::from_units(2)
    );
    assert_eq!(
        state.available(7, 2),
        Fixed::from_units(1_000)
            - Fixed::from_units(10)
            - Fixed::from_units(1) / Fixed::from_units(2)
    );
    assert_eq!(
        state.held(7, 2),
        Fixed::from_units(10) + Fixed::from_units(1) / Fixed::from_units(2)
    );
    assert_eq!(
        state.instrument_risk(1).unwrap().open_interest,
        Fixed::from_units(2)
    );

    // A reduce-only market sell closes the taker at 95 with no reserve.
    let mut market = engine_order(OrderSide::Sell, Fixed::from_units(95), Fixed::from_units(1));
    market.live = matchengine_raft::order_book::OrderType::Market;
    market.price = Fixed::ZERO;
    market.tif = TimeInForce::Ioc;
    assert!(matches!(
        state
            .apply(&intent_with_engine(
                42,
                OrderSide::Sell,
                95,
                1,
                10,
                true,
                0,
                market,
            ))
            .outcome,
        PerpOutcome::Intent { .. }
    ));
    assert!(
        state
            .apply(&place(43, 8, OrderSide::Buy, 95, 1, 10, false, 43, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(42, 3)).is_ok());
    assert!(state.apply(&bind(43, 4)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(2, 3, 4, OrderSide::Sell, 95, 1)]),
            })
            .is_ok()
    );
    let closed = state.position_view(7, 1).unwrap().position;
    assert_eq!(closed.size, Fixed::ZERO);
    assert_eq!(closed.margin, Fixed::ZERO);
    assert_eq!(closed.realized_pnl, Fixed::from_units(-10));
    assert_eq!(state.available(7, 2), Fixed::from_units(990));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn liquidation_price_tracks_margin_side_and_funding() {
    let mmr = Fixed::from_units(1) / Fixed::from_units(100);
    let mut state = two_user_state();
    fill_order(
        &mut state,
        50,
        7,
        OrderSide::Buy,
        100,
        10,
        10,
        false,
        100,
        100,
        0,
        1,
    );
    let long = state.position_view(7, 1).unwrap().position;
    assert_eq!(long.margin, Fixed::from_units(100));
    assert_eq!(
        long.liquidation_price,
        (Fixed::from_units(1_000) - Fixed::from_units(100))
            / (Fixed::from_units(10) * (Fixed::from_units(1) - mmr))
    );
    // Funding reduces the long's margin and moves liquidation closer.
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
                max_positions: 10,
            })
            .is_ok()
    );
    let funded = state.position_view(7, 1).unwrap().position;
    assert_eq!(funded.margin, Fixed::from_units(80));
    assert_eq!(
        funded.liquidation_price,
        (Fixed::from_units(1_000) - Fixed::from_units(80))
            / (Fixed::from_units(10) * (Fixed::from_units(1) - mmr))
    );
    assert!(funded.liquidation_price > long.liquidation_price);
    state.validate().unwrap();

    let mut state = two_user_state();
    fill_order(
        &mut state,
        51,
        7,
        OrderSide::Sell,
        100,
        10,
        10,
        false,
        100,
        100,
        0,
        1,
    );
    let short = state.position_view(7, 1).unwrap().position;
    assert_eq!(
        short.liquidation_price,
        (Fixed::from_units(1_000) + Fixed::from_units(100))
            / (Fixed::from_units(10) * (Fixed::from_units(1) + mmr))
    );
    assert!(short.liquidation_price > Fixed::from_units(100));
    state.validate().unwrap();
}

#[test]
fn decision_retention_keeps_open_liquidation_settlements() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(7, 10, 100, 10, 90)],
        credit_accounts(&[7], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(100),
            })
            .is_ok()
    );
    let order_id = match state.apply(&liquidation(150, 7, 1, 10, 1, 89)).outcome {
        PerpOutcome::Liquidation { order_id, .. } => order_id,
        other => panic!("unexpected liquidation outcome: {other:?}"),
    };
    let template = state.decisions.get(&150).unwrap().clone();
    for decision_id in [151, 152] {
        let mut record = template.clone();
        record.decision_id = decision_id;
        // No order with this id, so it is not pinned.
        record.order_id = 999;
        state.push_decision(record);
    }
    // The oldest decision belongs to a live liquidation order and must
    // survive; the next oldest is evicted instead.
    state.prune_decisions_to(2);
    assert!(state.decisions.contains_key(&150));
    assert!(!state.decisions.contains_key(&151));
    assert!(state.decisions.contains_key(&152));

    // The delayed fill still finds the settlement terms and reaches the
    // waterfall. Without the pin it would be treated as a plain close.
    state
        .apply_fill_to_order(
            order_id,
            Fixed::from_units(89),
            Fixed::from_units(10),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(state.available(7, 2), Fixed::from_units(1_000));
    assert_eq!(state.held(7, 2), Fixed::ZERO);
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    state.validate().unwrap();
}

#[test]
fn liquidation_waterfall_runs_pool_then_adl_then_socialized_loss() {
    let mut state = PerpState::from_canonical(canonical(
        vec![position(8, -1, 100, 20, 110), position(9, 10, 100, 50, 90)],
        credit_accounts(&[8, 9], 1_000),
    ));
    assert!(
        state
            .apply(&PerpCommand::FundInsurance {
                transfer_id: 1,
                pool: 1,
                asset: 2,
                amount: Fixed::from_units(10),
            })
            .is_ok()
    );
    let remaining = state.absorb_shortfall(
        1,
        2,
        Fixed::from_units(100),
        Fixed::from_units(89),
        AccountKey::clearing(2),
        99,
        1,
        2,
    );
    // 10 pool + 20 ADL from the profitable short + 50 socialized from the
    // long = 80 covered; 20 is unallocated bad debt.
    assert_eq!(remaining, Fixed::from_units(20));
    assert_eq!(state.insurance_view(1).unwrap().balance, Fixed::ZERO);
    assert_eq!(
        state.position_view(8, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(
        state.position_view(9, 1).unwrap().position.margin,
        Fixed::ZERO
    );
    assert_eq!(
        state
            .accounts
            .get(&AccountKey::clearing(2))
            .map_or(Fixed::ZERO, |buckets| buckets.available),
        Fixed::from_units(80)
    );
    let adl_users: Vec<UserId> = state
        .decision_queue
        .iter()
        .filter_map(|decision_id| state.decisions.get(decision_id))
        .filter(|decision| decision.trigger_kind == TriggerKind::Adl)
        .map(|decision| decision.user)
        .collect();
    assert_eq!(adl_users, vec![8, 9]);
    state.validate().unwrap();
}

#[test]
fn position_views_use_the_user_index_and_keep_instrument_order() {
    let mut canonical = canonical(Vec::new(), credit_accounts(&[7, 8], 1_000));
    let mut instrument2 = spec();
    instrument2.instrument_id = 2;
    canonical.instruments.push((2, instrument2));
    let mut second = position(7, 1, 200, 0, 180);
    second.instrument = 2;
    canonical.positions = vec![
        ((7, 1), position(7, 1, 100, 0, 90)),
        ((7, 2), second),
        ((8, 1), position(8, 1, 100, 0, 90)),
    ];
    let mut state = PerpState::from_canonical(canonical);
    let instruments = |state: &PerpState, user: UserId| -> Vec<u32> {
        state
            .positions_view(user)
            .into_iter()
            .map(|view| view.position.instrument)
            .collect()
    };
    assert_eq!(instruments(&state, 7), vec![1, 2]);
    assert_eq!(instruments(&state, 8), vec![1]);
    assert!(instruments(&state, 9).is_empty());

    // The live fill path inserts a newly created position into the index.
    assert!(
        state
            .apply(&PerpCommand::CreditCollateral {
                transfer_id: 99,
                user: 9,
                asset: 2,
                amount: Fixed::from_units(1_000),
            })
            .is_ok()
    );
    let command = PerpCommand::PlacePerpIntent {
        order_id: 900,
        client_key: 900,
        user: 9,
        instrument: 2,
        side: OrderSide::Buy,
        price: Fixed::from_units(200),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id: 900,
        hold_amount: Fixed::from_units(20),
        engine_order: engine_order(OrderSide::Buy, Fixed::from_units(200), Fixed::from_units(1)),
    };
    assert!(matches!(
        state.apply(&command).outcome,
        PerpOutcome::Intent { .. }
    ));
    state
        .apply_fill_to_order(
            900,
            Fixed::from_units(200),
            Fixed::from_units(1),
            Fixed::ZERO,
            1,
        )
        .unwrap();
    assert_eq!(instruments(&state, 9), vec![2]);
    assert_eq!(state.user_positions.len(), 4);
    state.validate().unwrap();
}

#[test]
fn risk_index_updates_in_place_when_the_liquidation_price_is_unchanged() {
    let mut state = two_user_state();
    fill_order(
        &mut state,
        10,
        7,
        OrderSide::Buy,
        100,
        10,
        10,
        false,
        100,
        100,
        0,
        1,
    );
    let liq = state
        .position_view(7, 1)
        .unwrap()
        .position
        .liquidation_price;
    assert!(liq > Fixed::ZERO);
    assert_eq!(state.risk_index.get(&1).unwrap().longs.len(), 1);
    assert!(
        state
            .risk_index
            .get(&1)
            .unwrap()
            .longs
            .contains_key(&(liq, 7))
    );

    // Proportional closes keep the same liquidation price: the ladder entry
    // is reused instead of being removed and reinserted.
    fill_order(
        &mut state,
        11,
        7,
        OrderSide::Sell,
        100,
        5,
        10,
        true,
        0,
        100,
        0,
        2,
    );
    assert_eq!(
        state
            .position_view(7, 1)
            .unwrap()
            .position
            .liquidation_price,
        liq
    );
    assert_eq!(state.risk_index.get(&1).unwrap().longs.len(), 1);
    fill_order(
        &mut state,
        12,
        7,
        OrderSide::Sell,
        100,
        3,
        10,
        true,
        0,
        100,
        0,
        3,
    );
    assert_eq!(
        state
            .position_view(7, 1)
            .unwrap()
            .position
            .liquidation_price,
        liq
    );
    assert_eq!(state.risk_index.get(&1).unwrap().longs.len(), 1);

    // A flip moves the entry from the long ladder to the short ladder.
    fill_order(
        &mut state,
        13,
        7,
        OrderSide::Sell,
        100,
        4,
        10,
        false,
        40,
        100,
        0,
        4,
    );
    let flipped = state.position_view(7, 1).unwrap().position;
    assert_eq!(flipped.size, Fixed::from_units(-2));
    assert!(state.risk_index.get(&1).unwrap().longs.is_empty());
    assert!(
        state
            .risk_index
            .get(&1)
            .unwrap()
            .shorts
            .contains_key(&(flipped.liquidation_price, 7))
    );
    state.validate().unwrap();
}

#[test]
fn reduce_only_reservation_index_is_cross_checked_after_every_update() {
    fn assert_index(state: &PerpState, exclude: OrderId) {
        assert_eq!(
            state.reserved_reduce_volume(7, 1, OrderSide::Sell, exclude),
            state.reserved_reduce_volume_scan(7, 1, OrderSide::Sell, exclude),
        );
    }

    let mut state = two_user_state();
    fill_order(
        &mut state,
        10,
        7,
        OrderSide::Buy,
        100,
        10,
        10,
        false,
        100,
        100,
        0,
        1,
    );
    assert_index(&state, 0);

    // Placements add their full open volume.
    assert!(
        state
            .apply(&place(20, 7, OrderSide::Sell, 110, 3, 10, true, 20, 0))
            .is_ok()
    );
    assert_index(&state, 0);
    assert!(
        state
            .apply(&place(21, 7, OrderSide::Sell, 111, 2, 10, true, 21, 0))
            .is_ok()
    );
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(5)
    );

    // A pending amend keeps the old reservation; confirmation applies the
    // new open volume.
    assert!(state.apply(&bind(20, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 20,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(1),
            })
            .is_ok()
    );
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(5)
    );
    assert!(
        state
            .apply(&PerpCommand::ConfirmAmend { order_id: 20 })
            .is_ok()
    );
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(3)
    );

    // A fill decrements the open volume.
    state
        .apply_fill_to_order(
            21,
            Fixed::from_units(111),
            Fixed::from_units(1),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(2)
    );

    // A terminal cancel removes the remaining open volume.
    assert!(
        state
            .apply(&PerpCommand::CancelPerpOrder { order_id: 20 })
            .is_ok()
    );
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(1)
    );

    // Risk-increasing orders never enter the reduce-only index.
    assert!(
        state
            .apply(&place(22, 7, OrderSide::Sell, 109, 1, 10, false, 22, 11))
            .is_ok()
    );
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(1)
    );

    // A reduce-only trigger creates an order and adds its volume; filling it
    // removes that volume again.
    assert!(
        state
            .apply(&conditional(
                30,
                7,
                OrderSide::Sell,
                99,
                1,
                10,
                true,
                TriggerKind::StopLoss,
                90,
                TriggerSource::Mark,
            ))
            .is_ok()
    );
    let position_seq = state.position_view(7, 1).unwrap().position.updated_seq;
    assert!(matches!(
        state
            .apply(&PerpCommand::TriggerPerpConditional {
                decision_id: 1,
                order_id: 30,
                trigger_kind: TriggerKind::StopLoss,
                position_seq,
                mark_epoch: 1,
                mark: Fixed::from_units(90),
                reason: "sl".to_string(),
                evidence: "test".to_string(),
            })
            .outcome,
        PerpOutcome::Triggered { .. }
    ));
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(2)
    );
    state
        .apply_fill_to_order(
            30,
            Fixed::from_units(99),
            Fixed::from_units(1),
            Fixed::ZERO,
            3,
        )
        .unwrap();
    assert_index(&state, 0);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::from_units(1)
    );
    state.validate().unwrap();
}

#[test]
fn failed_reduce_only_fill_is_atomic() {
    let mut state = two_user_state();
    fill_order(
        &mut state,
        40,
        7,
        OrderSide::Buy,
        100,
        2,
        10,
        false,
        20,
        100,
        0,
        1,
    );
    assert!(
        state
            .apply(&place(41, 7, OrderSide::Sell, 110, 2, 10, true, 41, 0))
            .is_ok()
    );
    // A risk-increasing sell shrinks the position first, so the reduce-only
    // order now over-closes it.
    assert!(
        state
            .apply(&place(42, 7, OrderSide::Sell, 100, 1, 10, false, 42, 10))
            .is_ok()
    );
    state
        .apply_fill_to_order(
            42,
            Fixed::from_units(100),
            Fixed::from_units(1),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(1)
    );
    let reserved = state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0);
    assert_eq!(reserved, Fixed::from_units(2));
    let response = state.apply_fill_to_order(
        41,
        Fixed::from_units(110),
        Fixed::from_units(2),
        Fixed::ZERO,
        3,
    );
    assert_eq!(response, Err(PerpErrorCode::InvalidOrder));
    let order = state.order(41).unwrap();
    assert_eq!(order.state, OrderState::PendingSubmit);
    assert_eq!(order.filled_volume, Fixed::ZERO);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        reserved
    );
    assert_eq!(
        state.reserved_reduce_volume_scan(7, 1, OrderSide::Sell, 0),
        reserved
    );
}

#[test]
fn rejected_router_page_preserves_cursor_and_retries_after_terminal_cancel() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 10, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 20, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    assert!(state.apply(&bind(20, 2)).is_ok());
    let opening = EventId {
        log_index: 1,
        ordinal: 0,
    };
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );
    assert_eq!(state.engine_cursor(1, 1), Some(opening));

    // A reduce-only sell and normal opposing orders. The normal sell closes
    // user 7's long position in the page; the following reduce-only fill would
    // then open a new short, so its validation rejects the whole event page.
    assert!(
        state
            .apply(&place(30, 7, OrderSide::Sell, 100, 1, 10, true, 30, 1))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(31, 7, OrderSide::Sell, 100, 1, 10, false, 31, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(40, 8, OrderSide::Buy, 100, 1, 10, false, 40, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(41, 8, OrderSide::Buy, 100, 1, 10, false, 41, 10))
            .is_ok()
    );
    for (order_id, sequence) in [(30, 3), (31, 4), (40, 5), (41, 6)] {
        assert!(state.apply(&bind(order_id, sequence)).is_ok());
    }
    let sentinel = EventId {
        log_index: 4,
        ordinal: 0,
    };
    let page = || PerpCommand::Batch {
        commands: vec![
            PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![
                    fill(2, 4, 5, OrderSide::Sell, 100, 1),
                    fill(3, 3, 6, OrderSide::Sell, 100, 1),
                ]),
            },
            PerpCommand::ApplyPerpPostings {
                target: 1,
                engine_id: 1,
                cursor: sentinel,
                postings: Vec::new(),
            },
        ],
    };
    let first = state.apply(&page());
    assert_eq!(first.batch.len(), 2);
    assert!(matches!(
        first.batch[0].outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    assert!(matches!(
        first.batch[1].outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::InvalidOrder
        }
    ));
    assert_eq!(first.batch[1].seq, first.batch[0].seq + 1);
    assert_eq!(state.engine_cursor(1, 1), Some(opening));
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(1)
    );
    assert_eq!(state.order(31).unwrap().filled_volume, Fixed::ZERO);
    state.validate().unwrap();

    // Operator recovery: terminalize the stale reduce-only order after its
    // engine fill, then replay the same page from the preserved cursor. The
    // late fill now settles without reopening a terminal order.
    assert!(
        state
            .apply(&PerpCommand::CancelPerpOrder { order_id: 30 })
            .is_ok()
    );
    assert_eq!(state.order(30).unwrap().state, OrderState::Cancelled);
    let replay = state.apply(&page());
    assert_eq!(replay.batch.len(), 2);
    assert!(replay.batch.iter().all(PerpResponse::is_ok), "{replay:?}");
    assert_eq!(state.engine_cursor(1, 1), Some(sentinel));
    assert_eq!(state.order(31).unwrap().state, OrderState::Filled);
    assert_eq!(state.order(30).unwrap().state, OrderState::Filled);
    assert_eq!(
        state.position_view(7, 1).unwrap().position.size,
        Fixed::from_units(-1)
    );
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::ZERO
    );
    state.validate().unwrap();
}

#[test]
fn router_page_batch_does_not_execute_commands_after_a_rejection() {
    let mut state = two_user_state();
    for (order_id, user, side, sequence) in [
        (10, 7, OrderSide::Buy, 1),
        (20, 8, OrderSide::Sell, 2),
        (30, 7, OrderSide::Buy, 3),
        (40, 8, OrderSide::Sell, 4),
    ] {
        assert!(
            state
                .apply(&place(
                    order_id, user, side, 100, 1, 10, false, order_id, 10
                ))
                .is_ok()
        );
        assert!(state.apply(&bind(order_id, sequence)).is_ok());
    }

    let valid = fill(10, 1, 2, OrderSide::Buy, 100, 1);
    let invalid = fill(11, 999, 1_000, OrderSide::Buy, 100, 1);
    let valid_posting = crate::types::PerpPosting {
        event_id: EventId {
            log_index: 12,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
        order_sequence: 3,
        counterparty_sequence: Some(4),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        fee: Fixed::ZERO,
        role: PostingRole::Taker,
    };
    let response = state.apply(&PerpCommand::Batch {
        commands: vec![
            PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![valid]),
            },
            PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![invalid]),
            },
            PerpCommand::ApplyPerpPostings {
                target: 1,
                engine_id: 1,
                cursor: EventId {
                    log_index: 12,
                    ordinal: 0,
                },
                postings: vec![valid_posting],
            },
            PerpCommand::ApplyPerpPostings {
                target: 1,
                engine_id: 1,
                cursor: EventId {
                    log_index: 13,
                    ordinal: 0,
                },
                postings: Vec::new(),
            },
        ],
    });
    assert_eq!(response.batch.len(), 4);
    assert!(matches!(
        response.batch[0].outcome,
        PerpOutcome::Ingested { applied: 1, .. }
    ));
    assert!(matches!(
        response.batch[1].outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::UnknownSequence
        }
    ));
    assert!(
        response.batch[2..].iter().all(|response| matches!(
            response.outcome,
            PerpOutcome::Rejected {
                code: PerpErrorCode::UnknownSequence
            }
        )),
        "{response:?}"
    );
    assert_eq!(
        state.engine_cursor(1, 1),
        Some(EventId {
            log_index: 10,
            ordinal: 0,
        })
    );
    assert_eq!(state.order(10).unwrap().state, OrderState::Filled);
    assert_eq!(state.order(30).unwrap().filled_volume, Fixed::ZERO);
    assert!(!state.posting_applied(1, 12, 0));
    state.validate().unwrap();
}

#[test]
fn confirming_an_amend_after_a_full_fill_does_not_resurrect_the_reservation() {
    let mut state = two_user_state();
    fill_order(
        &mut state,
        50,
        7,
        OrderSide::Buy,
        100,
        10,
        10,
        false,
        100,
        100,
        0,
        1,
    );
    assert!(
        state
            .apply(&place(51, 7, OrderSide::Sell, 110, 2, 10, true, 51, 0))
            .is_ok()
    );
    assert!(state.apply(&bind(51, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 51,
                new_price: Fixed::from_units(111),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(1),
            })
            .is_ok()
    );
    // The engine fills the old terms before the amend is confirmed.
    state
        .apply_fill_to_order(
            51,
            Fixed::from_units(110),
            Fixed::from_units(2),
            Fixed::ZERO,
            2,
        )
        .unwrap();
    assert_eq!(state.order(51).unwrap().state, OrderState::Filled);
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::ZERO
    );
    assert!(
        state
            .apply(&PerpCommand::ConfirmAmend { order_id: 51 })
            .is_ok()
    );
    // A terminal order must stay out of the reservation index even if a late
    // confirm extends its recorded volume.
    assert_eq!(
        state.reserved_reduce_volume(7, 1, OrderSide::Sell, 0),
        Fixed::ZERO
    );
    assert_eq!(
        state.reserved_reduce_volume_scan(7, 1, OrderSide::Sell, 0),
        Fixed::ZERO
    );
    assert_eq!(state.order(51).unwrap().state, OrderState::Filled);
    state.validate().unwrap();
}

#[test]
fn outbox_index_tracks_amend_and_target_filters() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 10, 10))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::AmendPerpIntent {
                order_id: 10,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(11),
            })
            .is_ok()
    );
    let pending = state.pending_outbox(10);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, OutboxKind::Amend);
    let claimed = state.claim_outbox(1, 1_000_000, 1_000, 10, &[1]);
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].kind, OutboxKind::Amend);
    assert!(state.claim_outbox(1, 1_000_000, 1_000, 10, &[2]).is_empty());
    state.validate().unwrap();
}

#[test]
fn binding_page_reports_the_replicated_eviction_watermark() {
    let mut state = two_user_state();
    assert_eq!(state.binding_watermark(), 0);
    for order_id in 10u128..13 {
        assert!(
            state
                .apply(&place(
                    order_id,
                    7,
                    OrderSide::Buy,
                    100,
                    1,
                    10,
                    false,
                    order_id,
                    order_id as u64,
                ))
                .is_ok()
        );
        assert!(state.apply(&bind(order_id, (order_id - 9) as u64)).is_ok());
    }
    assert_eq!(state.binding_watermark(), 0);
    assert_eq!(state.bindings_since(0, 8192).len(), 3);

    state.prune_bindings_to(1);
    let page = state.binding_page(0, 8192);
    assert_eq!(page.watermark, 2);
    assert_eq!(page.bindings.len(), 1);
    assert_eq!(page.bindings[0].engine_sequence, 3);
    assert_eq!(state.bindings_since(0, 8192), page.bindings);
    state.validate().unwrap();
}

#[test]
fn bounded_read_pages_use_derived_indexes_and_survive_reload() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 10, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(20, 8, OrderSide::Sell, 100, 1, 10, false, 20, 10,))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    assert!(state.apply(&bind(20, 2)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::ApplyPerpEvents {
                target: 1,
                engine_id: 1,
                events: std::sync::Arc::new(vec![fill(1, 1, 2, OrderSide::Buy, 100, 1)]),
            })
            .is_ok()
    );

    // Newest-first order page, user-indexed position page and binary-seeked
    // binding pages are all bounded by their requested limit.
    assert_eq!(state.orders_page(1)[0].order.id, 20);
    assert_eq!(state.orders_page(10).len(), 2);
    let positions = state.positions_page(1);
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].position.user, 7);
    assert_eq!(state.positions_page(10).len(), 2);
    let page = state.bindings_since(0, 1);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].engine_sequence, 1);
    let page = state.bindings_since(1, 1);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].engine_sequence, 2);
    assert!(state.bindings_since(2, 8_192).is_empty());

    // Complete/failed/all/pending bridge pages are served by the derived
    // state indexes in creation order.
    let begin = |transfer_id: u128, now_ms: u64| PerpCommand::BeginBridgeTransfer {
        transfer_id,
        user: 7,
        asset: 2,
        amount: Fixed::from_units(10),
        direction: BridgeDirection::Deposit,
        now_ms,
    };
    assert!(state.apply(&begin(1, 1_000)).is_ok());
    for to in [
        BridgeState::SpotSourceApplied,
        BridgeState::SpotDestinationApplied,
        BridgeState::Complete,
    ] {
        assert!(
            state
                .apply(&PerpCommand::AdvanceBridgeTransfer {
                    transfer_id: 1,
                    to,
                    now_ms: 1_100,
                })
                .is_ok()
        );
    }
    assert!(state.apply(&begin(2, 2_000)).is_ok());
    assert!(
        state
            .apply(&PerpCommand::FailBridgeTransfer {
                transfer_id: 2,
                reason: "test".to_string(),
                now_ms: 2_100,
            })
            .is_ok()
    );
    assert!(state.apply(&begin(3, 3_000)).is_ok());
    let ids = |rows: Vec<BridgeTransfer>| -> Vec<u128> {
        rows.into_iter().map(|row| row.transfer_id).collect()
    };
    assert_eq!(
        ids(state.bridge_transfers_by_state(Some(BridgeState::Complete), 10)),
        vec![1]
    );
    assert_eq!(
        ids(state.bridge_transfers_by_state(Some(BridgeState::Failed), 10)),
        vec![2]
    );
    assert_eq!(ids(state.bridge_transfers_by_state(None, 2)), vec![1, 2]);
    assert_eq!(
        ids(state.bridge_transfers_by_state(None, 10)),
        vec![1, 2, 3]
    );
    let stats = state.bridge_stats();
    assert_eq!(stats.total, 3);
    assert_eq!(stats.pending, 1);
    assert_eq!(stats.complete, 1);
    assert_eq!(stats.failed, 1);
    assert_eq!(stats.pending_amount, Fixed::from_units(10));

    // Rebuilding the derived indexes from a snapshot preserves the pages.
    let restored = PerpState::from_canonical(state.canonical());
    assert_eq!(restored.orders_page(1)[0].order.id, 20);
    assert_eq!(restored.positions_page(1)[0].position.user, 7);
    assert_eq!(restored.bindings_since(1, 1)[0].engine_sequence, 2);
    assert_eq!(
        ids(restored.bridge_transfers_by_state(Some(BridgeState::Complete), 10)),
        vec![1]
    );
    assert_eq!(restored.bridge_stats(), stats);
    restored.validate().unwrap();
}

#[test]
fn triggerable_page_stays_bounded_when_a_mark_crosses_hundreds() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&PerpCommand::CreditCollateral {
                transfer_id: 99,
                user: 9,
                asset: 2,
                amount: Fixed::from_units(1_000_000),
            })
            .is_ok()
    );
    for index in 0u128..520 {
        let order_id = 1_000 + index;
        assert!(
            state
                .apply(&conditional(
                    order_id,
                    9,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::TakeProfit,
                    110,
                    TriggerSource::Mark,
                ))
                .is_ok()
        );
    }
    let page = state.triggerable(1, Fixed::from_units(120), None, 10);
    assert_eq!(page.len(), 10);
    assert!(
        page.iter()
            .all(|conditional| (1_000..1_520).contains(&conditional.id))
    );
    // The exact order-id path stays deterministic for ordinary pages.
    let exact = state.triggerable(1, Fixed::from_units(120), None, 1_000);
    assert_eq!(exact.len(), 520);
    assert_eq!(exact[0].id, 1_000);
    assert!(exact.windows(2).all(|pair| pair[0].id < pair[1].id));
    state.validate().unwrap();
}

#[test]
fn terminal_order_retention_prunes_bindings_and_allows_a_retry() {
    let mut state = two_user_state();
    assert!(
        state
            .apply(&place(10, 7, OrderSide::Buy, 100, 1, 10, false, 10, 10))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(11, 7, OrderSide::Buy, 101, 1, 10, false, 11, 11))
            .is_ok()
    );
    assert!(
        state
            .apply(&place(12, 7, OrderSide::Buy, 102, 1, 10, false, 12, 11))
            .is_ok()
    );
    assert!(state.apply(&bind(10, 1)).is_ok());
    for order_id in [10, 11, 12] {
        assert!(
            state
                .apply(&PerpCommand::RejectPerpOrder { order_id })
                .is_ok()
        );
    }
    assert_eq!(state.terminal_orders.len(), 3);
    let watermark_before = state.terminal_watermark;

    state.prune_terminal_orders_to(1);
    assert!(state.order(10).is_none());
    assert!(state.order(11).is_none());
    assert_eq!(state.order(12).unwrap().state, OrderState::Rejected);
    assert!(state.terminal_watermark > watermark_before);
    assert_eq!(state.terminal_orders.len(), 1);
    assert!(!state.client_keys.contains_key(&(7, 10)));
    assert!(!state.client_keys.contains_key(&(7, 11)));
    assert!(state.client_keys.contains_key(&(7, 12)));
    assert!(!state.sequence_orders.contains_key(&(1, 1)));
    assert!(!state.outbox.contains_key(&(10, OutboxKind::Submit)));
    assert!(!state.outbox.contains_key(&(11, OutboxKind::Submit)));
    assert!(state.outbox.contains_key(&(12, OutboxKind::Submit)));
    assert!(state.outbox_leases.is_empty());

    // The old client key is outside the retention window, so it can create a
    // fresh intent; inside the window the retry would resolve to the terminal
    // order instead.
    let mut retry = place(20, 7, OrderSide::Buy, 100, 1, 10, false, 20, 10);
    if let PerpCommand::PlacePerpIntent { client_key, .. } = &mut retry {
        *client_key = 10;
    }
    assert!(matches!(
        state.apply(&retry).outcome,
        PerpOutcome::Intent { order_id: 20, .. }
    ));
    state.validate().unwrap();
}

#[test]
fn terminal_conditional_retention_prunes_client_keys() {
    let mut state = two_user_state();
    for (order_id, trigger) in [(30, 110), (31, 111), (32, 112)] {
        assert!(matches!(
            state
                .apply(&conditional(
                    order_id,
                    7,
                    OrderSide::Sell,
                    100,
                    1,
                    10,
                    false,
                    TriggerKind::TakeProfit,
                    trigger,
                    TriggerSource::Mark,
                ))
                .outcome,
            PerpOutcome::Conditional {
                state: ConditionalState::Pending,
                ..
            }
        ));
    }
    for order_id in [30, 31, 32] {
        assert!(
            state
                .apply(&PerpCommand::CancelPerpConditional { order_id })
                .is_ok()
        );
    }
    assert_eq!(state.terminal_conditionals.len(), 3);
    state.prune_terminal_conditionals_to(1);
    assert!(state.conditional(30).is_none());
    assert!(state.conditional(31).is_none());
    assert_eq!(
        state.conditional(32).unwrap().state,
        ConditionalState::Cancelled
    );
    assert!(!state.conditional_client_keys.contains_key(&(7, 30)));
    assert!(state.conditional_client_keys.contains_key(&(7, 32)));
    assert!(state.conditional_index.is_empty());

    let mut retry = conditional(
        33,
        7,
        OrderSide::Sell,
        100,
        1,
        10,
        false,
        TriggerKind::TakeProfit,
        113,
        TriggerSource::Mark,
    );
    if let PerpCommand::PlacePerpConditional { client_key, .. } = &mut retry {
        *client_key = 30;
    }
    assert!(matches!(
        state.apply(&retry).outcome,
        PerpOutcome::Conditional {
            order_id: 33,
            state: ConditionalState::Pending,
            ..
        }
    ));
    state.validate().unwrap();
}

#[test]
fn terminal_bridge_transfer_retention_is_bounded() {
    let mut state = PerpState::from_canonical(canonical(Vec::new(), credit_accounts(&[7], 1_000)));
    for (transfer_id, seq) in [(1u128, 1u64), (2, 2), (3, 3)] {
        state.bridge_transfers.insert(
            transfer_id,
            BridgeTransfer {
                transfer_id,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1),
                direction: BridgeDirection::Deposit,
                state: BridgeState::Complete,
                reason: "complete".to_string(),
                created_ms: seq,
                updated_ms: seq,
                updated_seq: seq,
            },
        );
        state.record_terminal_bridge_transfer(transfer_id);
    }
    assert_eq!(state.terminal_bridge_transfers.len(), 3);
    state.prune_terminal_bridge_transfers_to(1);
    assert!(!state.bridge_transfers.contains_key(&1));
    assert!(!state.bridge_transfers.contains_key(&2));
    assert!(state.bridge_transfers.contains_key(&3));
    assert_eq!(state.terminal_bridge_transfers.len(), 1);
    assert!(state.bridge_pending.is_empty());
    state.validate().unwrap();
}

#[test]
fn seen_fill_ring_keeps_only_the_newest_window() {
    let mut state = PerpState::default();
    for log_index in 0..5 {
        state.record_seen_fill_to((1, log_index, 0), 3);
    }
    assert_eq!(state.seen_fills.len(), 3);
    assert_eq!(state.seen_fill_order.len(), 3);
    assert!(!state.seen_fills.contains(&(1, 0, 0)));
    assert!(!state.seen_fills.contains(&(1, 1, 0)));
    for log_index in 2..5 {
        assert!(state.seen_fills.contains(&(1, log_index, 0)));
    }
    let canonical = state.canonical();
    assert_eq!(canonical.seen_fills.len(), 3);
    let loaded = PerpState::from_canonical(canonical);
    assert_eq!(loaded.seen_fills.len(), 3);
    for log_index in 2..5 {
        assert!(loaded.seen_fills.contains(&(1, log_index, 0)));
    }
    assert_eq!(loaded.seen_fill_order.len(), 3);
}

#[test]
fn randomized_margin_fills_and_rejects_preserve_conservation_invariants() {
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
                    amount: Fixed::from_units(1_000_000),
                })
                .is_ok()
        );
    }

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut orders = Vec::new();
    let mut next_order = 1_000u128;
    let mut next_log = 1u64;

    for step in 0..300 {
        let choice = next() % 10;
        if choice <= 4 {
            let order_id = next_order;
            next_order += 1;
            let user = if next() % 2 == 0 { 7 } else { 8 };
            let side = if next() % 2 == 0 {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            };
            let price = 80 + (next() % 5) * 10;
            let volume = 1 + next() % 3;
            let hold = price * volume / 10;
            let response = state.apply(&place(
                order_id, user, side, price, volume, 10, false, order_id, hold,
            ));
            if matches!(response.outcome, PerpOutcome::Intent { .. }) {
                orders.push((order_id, user, side, price, volume));
            }
        } else if choice <= 8 {
            let open: Vec<_> = orders
                .iter()
                .filter(|(order_id, ..)| {
                    state.orders.get(order_id).is_some_and(|order| {
                        !order.state.is_terminal() && order.open_volume() > Fixed::ZERO
                    })
                })
                .copied()
                .collect();
            if !open.is_empty() {
                let (order_id, _, _, price, _) = open[next() as usize % open.len()];
                let remaining = (state.orders.get(&order_id).unwrap().open_volume().raw()
                    / 1_000_000_000_000_000_000) as u64;
                let volume = (1 + next() % remaining.max(1)) as i128;
                let response = state.apply_fill_to_order(
                    order_id,
                    Fixed::from_units(price as i128),
                    Fixed::from_units(volume),
                    Fixed::ZERO,
                    next_log,
                );
                assert!(
                    response.is_ok(),
                    "step {step} fill of open order {order_id} failed: {response:?}"
                );
                next_log += 1;
            }
        } else {
            let open: Vec<_> = orders
                .iter()
                .filter(|(order_id, ..)| {
                    state
                        .orders
                        .get(order_id)
                        .is_some_and(|order| !order.state.is_terminal())
                })
                .map(|(order_id, ..)| *order_id)
                .collect();
            if !open.is_empty() {
                let order_id = open[next() as usize % open.len()];
                let response = state.apply(&PerpCommand::RejectPerpOrder { order_id });
                assert!(response.is_ok(), "step {step} reject failed: {response:?}");
            }
        }
        state.validate().unwrap_or_else(|error| {
            panic!("step {step} broke a perp invariant: {error}");
        });
        if step % 25 == 0 {
            let restored = PerpState::from_canonical(state.canonical());
            assert_eq!(restored.state_hash(), state.state_hash());
            restored.validate().unwrap();
        }
    }
    assert!(!orders.is_empty());
    let restored = PerpState::from_canonical(state.canonical());
    assert_eq!(restored.state_hash(), state.state_hash());
    restored.validate().unwrap();
}
