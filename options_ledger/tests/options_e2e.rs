//! Single-node end-to-end coverage for the options ledger.
//!
//! These tests exercise the real Raft state machine through the gRPC API:
//! contract bootstrap, risk policy/checkpoint, collateral, premium/margin
//! placement, outbox leases, binds, a two-sided fill, cancel and the
//! deterministic expiry settlement, plus snapshot and backup/restore parity.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::api;
use matchengine_options_ledger::api::pb::OutboxClaimRequest;
use matchengine_options_ledger::api::pb::ReadRequest;
use matchengine_options_ledger::api::pb::StreamUserEventsRequest;
use matchengine_options_ledger::api::pb::SubmitRequest;
use matchengine_options_ledger::api::pb::UserOverviewRequest;
use matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::OptionDispatcher;
use matchengine_options_ledger::network::NoopNetworkFactory;
use matchengine_options_ledger::types::AccountView;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::ExpirySettlement;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionAccountRisk;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionEvent;
use matchengine_options_ledger::types::OptionEventKind;
use matchengine_options_ledger::types::OptionMark;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionPositionView;
use matchengine_options_ledger::types::OptionResponse;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OptionRiskView;
use matchengine_options_ledger::types::OptionSettlement;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_options_ledger::wire;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::RaftSnapshotBuilder;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const NOW: u64 = 1_799_998_500_000;

struct Harness {
    dir: PathBuf,
    raft: OptionRaft,
    state_machine: OptionStateMachine,
    api: api::ApiHandle,
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-options-ledger-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open() -> Harness {
    open_dir(unique_dir(), true).await
}

async fn open_restored(dir: PathBuf) -> Harness {
    open_dir(dir, false).await
}

async fn open_dir(dir: PathBuf, initialize: bool) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        OptionLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = OptionStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-ledger-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    if initialize {
        raft.initialize(BTreeMap::from([(1, BasicNode::new("options-1"))]))
            .await
            .unwrap();
    }
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        raft.metrics().borrow_watched().current_leader,
        Some(1),
        "option ledger did not elect itself"
    );
    let api = api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    Harness {
        dir,
        raft,
        state_machine,
        api,
    }
}

async fn submit(
    client: &mut LedgerApiClient<tonic::transport::Channel>,
    command: OptionCommand,
) -> OptionResponse {
    let mut bytes = Vec::new();
    wire::encode_command(&command, &mut bytes).unwrap();
    let response = client
        .submit(SubmitRequest {
            command: bytes.into(),
        })
        .await
        .unwrap()
        .into_inner();
    wire::decode_response(&response.response).unwrap()
}

async fn read<T: serde::de::DeserializeOwned>(
    client: &mut LedgerApiClient<tonic::transport::Channel>,
    key: &str,
) -> T {
    let response = client
        .read(ReadRequest {
            key: key.to_string(),
            min_seq: 0,
            binary: false,
        })
        .await
        .unwrap()
        .into_inner();
    serde_json::from_slice(&response.payload).unwrap()
}

fn spec() -> OptionContractSpec {
    OptionContractSpec {
        contract_id: 1,
        target: 1,
        symbol_id: 1,
        underlying_id: asset_id("QQQ"),
        contract_multiplier: Fixed::from_units(100),
        quote_asset: asset_id("USD"),
        settlement_asset: asset_id("USD"),
        premium_asset: asset_id("USD"),
        expiry_ts: 1_800_000_000_000,
        last_trade_ts: 1_799_999_000_000,
        settlement_ts: 1_800_000_100_000,
        strike: Fixed::from_units(500),
        right: OptionRight::Call,
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1) / Fixed::from_units(100),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(1_000),
        max_position: Fixed::from_units(1_000),
        max_exercise: Fixed::from_units(1_000),
        status: matchengine_options_ledger::types::ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 500,
        max_leverage: 5,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

fn policy() -> OptionRiskPolicy {
    OptionRiskPolicy {
        underlying_id: asset_id("QQQ"),
        max_leverage_standard: 5,
        max_leverage_market_maker: 8,
        im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
        mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
        im_buffer: Fixed::from_units(1),
        mm_buffer: Fixed::from_units(1),
        max_short_notional_per_account: Fixed::ZERO,
        max_short_contracts_per_contract: Fixed::ZERO,
        max_open_interest_per_contract: Fixed::ZERO,
        close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
        liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
        liquidation_penalty: Fixed::ZERO,
        max_risk_age_ms: 5_000,
    }
}

fn checkpoint() -> OptionRiskCheckpoint {
    checkpoint_with(100, 5_000, 3_000, 1, NOW)
}

fn checkpoint_with(
    mark: i128,
    stress_im: i128,
    stress_mm: i128,
    epoch: u64,
    ts_ms: u64,
) -> OptionRiskCheckpoint {
    OptionRiskCheckpoint {
        underlying_id: asset_id("QQQ"),
        underlying_price: Fixed::from_units(500),
        epoch,
        ts_ms,
        marks: vec![OptionMark {
            contract: 1,
            mark: Fixed::from_units(mark),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(stress_im),
            stress_mm_per_contract: Fixed::from_units(stress_mm),
        }],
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

fn place(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> OptionCommand {
    place_with(order_id, user, side, hold_id, price, volume, 5, 1)
}

#[allow(clippy::too_many_arguments)]
fn place_with(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
    leverage: u32,
    epoch: u64,
) -> OptionCommand {
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: order_id,
        user,
        contract: 1,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(volume),
        margin_mode: MarginMode::Standard,
        requested_leverage: leverage,
        expected_risk_epoch: epoch,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id,
        now_ms: NOW,
        engine_order: engine_order(side, Fixed::from_units(price), Fixed::from_units(volume)),
    }
}

fn place_with_max_im(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
    max_initial_margin: Fixed,
) -> OptionCommand {
    let mut command = place(order_id, user, side, hold_id, price, volume);
    if let OptionCommand::PlaceOptionIntent {
        max_initial_margin: value,
        ..
    } = &mut command
    {
        *value = max_initial_margin;
    }
    command
}

fn place_reduce_only(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> OptionCommand {
    let mut command = place(order_id, user, side, hold_id, price, volume);
    if let OptionCommand::PlaceOptionIntent { reduce_only, .. } = &mut command {
        *reduce_only = true;
    }
    command
}

fn fill(log_index: u64, order_sequence: u64, counterparty: u64, side: OrderSide) -> OptionEvent {
    fill_qty(log_index, order_sequence, Some(counterparty), side, 1, 100)
}

fn fill_qty(
    log_index: u64,
    order_sequence: u64,
    counterparty: Option<u64>,
    side: OrderSide,
    volume: i128,
    price: i128,
) -> OptionEvent {
    fill_fees(
        log_index,
        order_sequence,
        counterparty,
        side,
        volume,
        price,
        Fixed::ZERO,
        Fixed::ZERO,
    )
}

#[allow(clippy::too_many_arguments)]
fn fill_fees(
    log_index: u64,
    order_sequence: u64,
    counterparty: Option<u64>,
    side: OrderSide,
    volume: i128,
    price: i128,
    taker_fee: Fixed,
    maker_fee: Fixed,
) -> OptionEvent {
    OptionEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence,
        counterparty_sequence: counterparty,
        previous_sequence: None,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(volume),
        notional: Fixed::from_units(price) * Fixed::from_units(volume),
        taker_fee,
        maker_fee,
    }
}

fn account_key(user: u64) -> String {
    format!("account:{user}:{}", asset_id("USD"))
}

fn terminated(log_index: u64, order_sequence: u64, kind: OptionEventKind) -> OptionEvent {
    OptionEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind,
        order_sequence,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(99),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(99),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commits_collateral_intent_fill_cancel_and_expiry_settlement() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();

    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                },
            )
            .await
            .is_ok()
        );
    }

    // A premium quote for a paid-in-full buy and an initial-margin quote for a
    // short writer: both reserve 10,000 USD for one 100-multiplier contract
    // at a 100.00 premium (the writer through the stress/leverage floor).
    let buy_quote: OptionAccountRisk = read(&mut client, "risk:7:1").await;
    assert_eq!(buy_quote.initial_margin, Fixed::ZERO);
    let quote: matchengine_options_ledger::types::OptionMarginQuote = read(
        &mut client,
        &format!("margin_quote:8:1:sell:100:1:false:standard:0:{NOW}"),
    )
    .await;
    assert_eq!(quote.initial_margin, Fixed::from_units(10_000));
    assert_eq!(quote.premium, Fixed::from_units(10_000));
    assert_eq!(quote.required_hold, Fixed::from_units(10_000));
    assert_eq!(quote.risk_epoch, 1);
    assert_eq!(quote.max_contracts, Fixed::from_units(10));

    let buy = place(10, 7, OrderSide::Buy, 12, 100, 1);
    assert!(matches!(
        submit(&mut client, buy).await.outcome,
        OptionOutcome::Intent { .. }
    ));
    let sell = place(20, 8, OrderSide::Sell, 22, 100, 1);
    assert!(matches!(
        submit(&mut client, sell).await.outcome,
        OptionOutcome::Intent { .. }
    ));
    let buyer: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(buyer.available, Fixed::from_units(90_000));
    assert_eq!(buyer.held, Fixed::from_units(10_000));
    let writer: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(writer.available, Fixed::from_units(90_000));
    assert_eq!(writer.held, Fixed::from_units(10_000));

    let claim = |worker: u64, now_ms: u64| {
        let mut client = client.clone();
        async move {
            let response = client
                .claim_outbox(OutboxClaimRequest {
                    worker,
                    now_ms,
                    lease_ms: 1_000,
                    limit: 10,
                    targets: vec![],
                })
                .await
                .unwrap()
                .into_inner();
            wire::decode_value::<Vec<matchengine_options_ledger::types::OutboxRecord>>(
                &response.payload,
            )
            .unwrap()
        }
    };
    let first = claim(99, 1_000).await;
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|record| record.attempts == 0));
    assert!(claim(7, 1_500).await.is_empty());
    let expired = claim(7, 2_100).await;
    assert_eq!(expired.len(), 2);
    assert!(expired.iter().all(|record| record.attempts == 1));

    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                },
            )
            .await
            .is_ok()
        );
    }

    // The engine reports one taker fill for the buy against the resting sell;
    // the ledger applies both sides from that single event.
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill(1, 1, 2, OrderSide::Buy)]),
            },
        )
        .await
        .is_ok()
    );

    let buyer: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(buyer.available, Fixed::from_units(90_000));
    assert_eq!(buyer.held, Fixed::ZERO);
    let writer: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(writer.available, Fixed::from_units(100_000));
    assert_eq!(writer.held, Fixed::from_units(10_000));

    let long: OptionPositionView = read(&mut client, "position:7:1").await;
    assert_eq!(long.position.size, Fixed::from_units(1));
    assert_eq!(long.position.entry_price, Fixed::from_units(100));
    assert_eq!(long.position.margin, Fixed::ZERO);
    assert_eq!(
        long.position.state,
        matchengine_options_ledger::types::OptionPositionState::Open
    );
    let short: OptionPositionView = read(&mut client, "position:8:1").await;
    assert_eq!(short.position.size, Fixed::from_units(-1));
    assert_eq!(short.position.margin, Fixed::from_units(10_000));
    assert_eq!(short.position.im_per_contract, Fixed::from_units(10_000));
    assert_eq!(short.position.mm_per_contract, Fixed::from_units(3_000));

    let mark: OptionMark = read(&mut client, "mark:1").await;
    assert_eq!(mark.mark, Fixed::from_units(100));
    let checkpoint: matchengine_options_ledger::types::OptionRiskCheckpoint = read(
        &mut client,
        &format!(
            "risk_checkpoint:{}",
            matchengine_options_ledger::types::asset_id("QQQ")
        ),
    )
    .await;
    assert_eq!(checkpoint.underlying_price, Fixed::from_units(500));
    assert_eq!(checkpoint.marks[0].mark, Fixed::from_units(100));
    let writer_risk: OptionAccountRisk = read(&mut client, "risk:8:1").await;
    assert_eq!(writer_risk.cash, Fixed::from_units(100_000));
    assert_eq!(writer_risk.margin_equity, Fixed::from_units(110_000));
    assert_eq!(writer_risk.initial_margin, Fixed::from_units(10_000));
    assert_eq!(writer_risk.maintenance_margin, Fixed::from_units(3_000));
    assert_eq!(writer_risk.risk_epoch, 1);
    let contract_risk: matchengine_options_ledger::types::OptionRiskView =
        read(&mut client, "contract_risk:1").await;
    assert_eq!(contract_risk.open_interest, Fixed::from_units(2));
    assert_eq!(contract_risk.positions, 2);

    // A second resting order is cancelled through the intent, then the engine
    // Cancelled event releases its hold. Order 30 buys at 99 (hold 9,900).
    assert!(
        submit(&mut client, place(30, 7, OrderSide::Buy, 32, 99, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            },
        )
        .await
        .is_ok()
    );
    let placed_buyer: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(placed_buyer.available, Fixed::from_units(80_100));
    assert_eq!(placed_buyer.held, Fixed::from_units(9_900));
    assert!(
        submit(
            &mut client,
            OptionCommand::CancelOptionIntent { order_id: 30 }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(2, 3, OptionEventKind::Cancelled)]),
            },
        )
        .await
        .is_ok()
    );
    let cancelled: matchengine_options_ledger::types::OrderView =
        read(&mut client, "order:30").await;
    assert_eq!(
        cancelled.order.state,
        matchengine_options_ledger::types::OrderState::Cancelled
    );
    assert_eq!(
        cancelled.cancel,
        Some(matchengine_options_ledger::types::OutboxState::Done)
    );
    let released_buyer: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(released_buyer.available, Fixed::from_units(90_000));
    assert_eq!(released_buyer.held, Fixed::ZERO);

    // Expiry: the 600.00 settlement makes the 500 call worth 100.00 per
    // underlying unit (10,000 USD per contract). The long is paid by the
    // clearing boundary; the short releases its margin and pays the intrinsic,
    // so both users end flat at their original 100,000 collateral.
    let settlement: OptionOutcome = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(600),
            settlement_ts: 1_800_000_100_000,
            evidence: "e2e call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    match settlement {
        OptionOutcome::ExpirySettled {
            exercises,
            done,
            settlement_price,
            ..
        } => {
            assert_eq!(exercises, 2);
            assert!(done);
            assert_eq!(settlement_price, Fixed::from_units(600));
        }
        other => panic!("unexpected settlement outcome: {other:?}"),
    }

    let buyer_final: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(buyer_final.available, Fixed::from_units(100_000));
    assert_eq!(buyer_final.held, Fixed::ZERO);
    let writer_final: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(writer_final.available, Fixed::from_units(100_000));
    assert_eq!(writer_final.held, Fixed::ZERO);

    let long_settlement: OptionSettlement = read(&mut client, "settlement:1:7").await;
    assert!(long_settlement.long);
    assert_eq!(long_settlement.intrinsic, Fixed::from_units(100));
    assert_eq!(long_settlement.value, Fixed::from_units(10_000));
    assert_eq!(long_settlement.shortfall, Fixed::ZERO);
    let short_settlement: OptionSettlement = read(&mut client, "settlement:1:8").await;
    assert!(!short_settlement.long);
    assert_eq!(short_settlement.value, Fixed::from_units(10_000));
    assert_eq!(short_settlement.shortfall, Fixed::ZERO);
    let settlement_record: ExpirySettlement = read(&mut client, "settlement:1").await;
    assert_eq!(settlement_record.epoch, 1);
    assert_eq!(settlement_record.settlement_price, Fixed::from_units(600));

    let long_after: Option<OptionPositionView> = read(&mut client, "position:7:1").await;
    assert!(long_after.is_none(), "a settled long is no longer open");
    let short_after: Option<OptionPositionView> = read(&mut client, "position:8:1").await;
    assert!(short_after.is_none(), "a settled short is no longer open");
    let contract: OptionContractSpec = read(&mut client, "contract:1").await;
    assert_eq!(
        contract.status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );

    // Snapshot and reopen: the settled contract, zero positions and empty
    // holds must survive a restart.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = OptionStateMachine::open(harness.dir.join("snapshot")).unwrap();
    assert_eq!(
        reopened.account_view(7, asset_id("USD")).await.available,
        Fixed::from_units(100_000)
    );
    assert_eq!(
        reopened.account_view(7, asset_id("USD")).await.held,
        Fixed::ZERO
    );
    assert_eq!(
        reopened.contract_view(1).await.unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );
    assert_eq!(
        reopened.settlement_record(1, 7).await.unwrap().value,
        Fixed::from_units(10_000)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paged_expiry_settlement_draws_insurance_and_records_the_shortfall() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                },
            )
            .await
            .is_ok()
        );
    }

    // One long and one short, fully filled at 100.00.
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .is_ok()
    );
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                },
            )
            .await
            .is_ok()
        );
    }
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill(1, 1, 2, OrderSide::Buy)]),
            },
        )
        .await
        .is_ok()
    );
    let long_before: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(long_before.available, Fixed::from_units(90_000));
    assert_eq!(long_before.held, Fixed::ZERO);
    let short_before: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(short_before.available, Fixed::from_units(100_000));
    assert_eq!(short_before.held, Fixed::from_units(10_000));

    // A working order blocks settlement until the halted contract has none.
    assert!(
        submit(&mut client, place(30, 7, OrderSide::Buy, 32, 99, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            },
        )
        .await
        .is_ok()
    );
    let blocked = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 1,
        },
    )
    .await;
    match blocked.outcome {
        OptionOutcome::Rejected { code } => assert_eq!(
            code,
            matchengine_options_ledger::types::OptionErrorCode::OpenOrdersRemain
        ),
        other => panic!("expected OpenOrdersRemain, got {other:?}"),
    }
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 30 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(2, 3, OptionEventKind::Cancelled)]),
            },
        )
        .await
        .is_ok()
    );

    // Seed part of the eventual shortfall. The 2,000.00 settlement makes the
    // 500 call worth 150,000 USD; the short has 110,000 USD (100,000 cash plus
    // the released 10,000 margin), so 40,000 is uncovered.
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::FundInsurance {
                transfer_id: 10,
                pool: 1,
                asset: quote,
                amount: Fixed::from_units(25_000),
            }
        )
        .await
        .outcome,
        OptionOutcome::InsuranceFunded { balance, .. } if balance == Fixed::from_units(25_000)
    ));

    // Page 1 settles the long only. The contract stays Settling because the
    // short is still open.
    let first = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 1,
        },
    )
    .await
    .outcome;
    match first {
        OptionOutcome::ExpirySettled {
            exercises,
            done,
            settlement_price,
            ..
        } => {
            assert_eq!(exercises, 1);
            assert!(!done);
            assert_eq!(settlement_price, Fixed::from_units(2_000));
        }
        other => panic!("unexpected first settlement page: {other:?}"),
    }
    assert_eq!(
        read::<OptionContractSpec>(&mut client, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Settling
    );
    let long_after: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(long_after.available, Fixed::from_units(240_000));
    assert_eq!(long_after.held, Fixed::ZERO);
    let long_settlement: matchengine_options_ledger::types::OptionSettlement =
        read(&mut client, "settlement:1:7").await;
    assert!(long_settlement.long);
    assert_eq!(long_settlement.intrinsic, Fixed::from_units(1_500));
    assert_eq!(long_settlement.value, Fixed::from_units(150_000));
    assert_eq!(long_settlement.shortfall, Fixed::ZERO);
    assert!(
        read::<Option<matchengine_options_ledger::types::OptionSettlement>>(
            &mut client,
            "settlement:1:8"
        )
        .await
        .is_none()
    );

    // Page 2 settles the short: release margin, pay all collateral, draw the
    // 25,000 insurance pool and record the remaining 15,000 shortfall.
    let second = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 1,
        },
    )
    .await
    .outcome;
    match second {
        OptionOutcome::ExpirySettled {
            exercises,
            done,
            settlement_price,
            ..
        } => {
            assert_eq!(exercises, 1);
            assert!(done);
            assert_eq!(settlement_price, Fixed::from_units(2_000));
        }
        other => panic!("unexpected second settlement page: {other:?}"),
    }
    let short_after: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(short_after.available, Fixed::ZERO);
    assert_eq!(short_after.held, Fixed::ZERO);
    let short_settlement: matchengine_options_ledger::types::OptionSettlement =
        read(&mut client, "settlement:1:8").await;
    assert!(!short_settlement.long);
    assert_eq!(short_settlement.value, Fixed::from_units(150_000));
    assert_eq!(short_settlement.shortfall, Fixed::from_units(15_000));
    let insurance: matchengine_options_ledger::types::InsuranceFund =
        read(&mut client, "insurance:1").await;
    assert_eq!(insurance.balance, Fixed::ZERO);
    assert_eq!(
        read::<OptionContractSpec>(&mut client, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );
    assert!(
        read::<Option<OptionPositionView>>(&mut client, "position:7:1")
            .await
            .is_none()
    );
    assert!(
        read::<Option<OptionPositionView>>(&mut client, "position:8:1")
            .await
            .is_none()
    );

    // Same epoch and price is an idempotent replay; a different epoch or price
    // cannot rewrite the immutable settlement.
    let replay = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    assert!(matches!(
        replay,
        OptionOutcome::ExpirySettled {
            exercises: 0,
            done: true,
            ..
        }
    ));
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(240_000)
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(8))
            .await
            .available,
        Fixed::ZERO
    );
    let wrong_epoch = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 2,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await;
    match wrong_epoch.outcome {
        OptionOutcome::Rejected { code } => assert_eq!(
            code,
            matchengine_options_ledger::types::OptionErrorCode::ExpiryAlreadySettled
        ),
        other => panic!("expected ExpiryAlreadySettled, got {other:?}"),
    }
    let wrong_price = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_100),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await;
    match wrong_price.outcome {
        OptionOutcome::Rejected { code } => assert_eq!(
            code,
            matchengine_options_ledger::types::OptionErrorCode::InvalidSettlementPrice
        ),
        other => panic!("expected InvalidSettlementPrice, got {other:?}"),
    }

    // Delisting is the tombstone after settlement. A duplicate settlement
    // replay is still an idempotent `done` and must not regress it to
    // `Settled`.
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::Delisted,
            }
        )
        .await
        .outcome,
        OptionOutcome::ContractStatus {
            status: matchengine_options_ledger::types::ContractStatus::Delisted,
            ..
        }
    ));
    let after_delist = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(2_000),
            settlement_ts: 1_800_000_100_000,
            evidence: "paged call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    assert!(matches!(
        after_delist,
        OptionOutcome::ExpirySettled {
            exercises: 0,
            done: true,
            ..
        }
    ));
    assert_eq!(
        read::<OptionContractSpec>(&mut client, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Delisted
    );

    // Snapshot and reopen: the settlement records, shortfall, closed positions
    // and empty insurance pool survive.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = OptionStateMachine::open(harness.dir.join("snapshot")).unwrap();
    let reopened_long = reopened.settlement_record(1, 7).await.unwrap();
    assert_eq!(reopened_long.value, Fixed::from_units(150_000));
    assert_eq!(reopened_long.shortfall, Fixed::ZERO);
    let reopened_short = reopened.settlement_record(1, 8).await.unwrap();
    assert_eq!(reopened_short.value, Fixed::from_units(150_000));
    assert_eq!(reopened_short.shortfall, Fixed::from_units(15_000));
    assert_eq!(
        reopened.insurance_view(1).await.unwrap().balance,
        Fixed::ZERO
    );
    assert_eq!(
        reopened.contract_view(1).await.unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Delisted
    );
    assert!(reopened.position_view(7, 1).await.is_none());
    assert!(reopened.position_view(8, 1).await.is_none());
    assert_eq!(
        reopened.account_view(7, quote).await.available,
        Fixed::from_units(240_000)
    );
    assert_eq!(reopened.account_view(8, quote).await.available, Fixed::ZERO);

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reduce_only_guards_side_reservations_and_lifecycle_gates() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            }
        )
        .await
        .is_ok()
    );

    // Open a one-contract long. A missing counterparty makes clearing the
    // seller side, so this isolates the buyer position and cash leg.
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, None, OrderSide::Buy, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(1)
    );

    // A reduce-only order must be the side that closes the position.
    match submit(
        &mut client,
        place_reduce_only(11, 7, OrderSide::Buy, 12, 100, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::InvalidOrder
            );
        }
        other => panic!("wrong-side reduce-only buy was accepted: {other:?}"),
    }
    // It cannot exceed the closable volume.
    match submit(
        &mut client,
        place_reduce_only(13, 7, OrderSide::Sell, 14, 100, 2),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::InvalidOrder
            );
        }
        other => panic!("over-close reduce-only sell was accepted: {other:?}"),
    }

    // One reduce-only sell reserves the whole long; a second is refused until
    // the first is terminal.
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(15, 7, OrderSide::Sell, 16, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    match submit(
        &mut client,
        place_reduce_only(17, 7, OrderSide::Sell, 18, 100, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::InvalidOrder
            );
        }
        other => panic!("reserved volume was double-booked: {other:?}"),
    }
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 15,
                engine_id: 1,
                engine_sequence: 2,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 15 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(2, 2, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );

    // The hold-free reduce-only order can be amended without changing its
    // reduce-only flag or reservation, and cancellation releases it again.
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(19, 7, OrderSide::Sell, 20, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 19,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::AmendOptionIntent {
                order_id: 19,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                now_ms: NOW,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, OptionCommand::ConfirmAmend { order_id: 19 })
            .await
            .is_ok()
    );
    let amended: matchengine_options_ledger::types::OrderView = read(&mut client, "order:19").await;
    assert_eq!(amended.order.price, Fixed::from_units(101));
    assert!(amended.order.reduce_only);
    assert!(amended.order.pending_amend.is_none());
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 19 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(3, 3, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );

    // CloseOnly and ExpiryHalt block new risk but still allow reduction.
    assert!(
        submit(
            &mut client,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::CloseOnly,
            }
        )
        .await
        .is_ok()
    );
    match submit(&mut client, place(21, 7, OrderSide::Buy, 22, 100, 1))
        .await
        .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::ContractNotTrading
            );
        }
        other => panic!("close-only accepted new risk: {other:?}"),
    }
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(23, 7, OrderSide::Sell, 24, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 23,
                engine_id: 1,
                engine_sequence: 4,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 23 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(4, 4, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );

    assert!(
        submit(
            &mut client,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::ExpiryHalt,
            }
        )
        .await
        .is_ok()
    );
    match submit(&mut client, place(25, 7, OrderSide::Sell, 26, 100, 1))
        .await
        .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::ContractNotTrading
            );
        }
        other => panic!("expiry halt accepted new risk: {other:?}"),
    }
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(27, 7, OrderSide::Sell, 28, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 27,
                engine_id: 1,
                engine_sequence: 5,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 27 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(5, 5, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
            }
        )
        .await
        .is_ok()
    );

    // A target close-only gate blocks new risk but not reduction.
    assert!(
        submit(
            &mut client,
            OptionCommand::SetTargetStatus {
                target: 1,
                close_only: true,
                reason: "engine write lost".to_string(),
            }
        )
        .await
        .is_ok()
    );
    match submit(&mut client, place(29, 7, OrderSide::Buy, 30, 100, 1))
        .await
        .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::TargetClosed
            );
        }
        other => panic!("target close-only accepted new risk: {other:?}"),
    }
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(31, 7, OrderSide::Sell, 32, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 31,
                engine_id: 1,
                engine_sequence: 6,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 31 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(6, 6, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetTargetStatus {
                target: 1,
                close_only: false,
                reason: "reconciled".to_string(),
            }
        )
        .await
        .is_ok()
    );

    // Settlement owns every position once it starts; a late reduce-only order
    // would race the settlement pages, so even reduction is refused.
    assert!(
        submit(
            &mut client,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::Settling,
            }
        )
        .await
        .is_ok()
    );
    match submit(
        &mut client,
        place_reduce_only(33, 7, OrderSide::Sell, 34, 100, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::ContractNotTrading
            );
        }
        other => panic!("settling accepted a reduce-only order: {other:?}"),
    }

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fees_are_charged_on_both_fill_sides() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    let mut contract = spec();
    // 0.5% maker, 1% taker, 0.1% settlement.
    contract.maker_fee_rate = Fixed::from_units(5) / Fixed::from_units(1_000);
    contract.taker_fee_rate = Fixed::from_units(1) / Fixed::from_units(100);
    contract.settlement_fee_rate = Fixed::from_units(1) / Fixed::from_units(1_000);
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: contract }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                }
            )
            .await
            .is_ok()
        );
    }
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .is_ok()
    );
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await
            .is_ok()
        );
    }
    // The event fees are per underlying unit; the multiplier scales them to
    // 100 USD taker and 50 USD maker.
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_fees(
                    1,
                    1,
                    Some(2),
                    OrderSide::Buy,
                    1,
                    100,
                    Fixed::from_units(1),
                    Fixed::from_units(1) / Fixed::from_units(2),
                )]),
            }
        )
        .await
        .is_ok()
    );
    let buyer: AccountView = read(&mut client, &account_key(7)).await;
    assert_eq!(buyer.available, Fixed::from_units(89_900));
    assert_eq!(buyer.held, Fixed::ZERO);
    let writer: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(writer.available, Fixed::from_units(99_950));
    assert_eq!(writer.held, Fixed::from_units(10_000));
    let buy_order: matchengine_options_ledger::types::OrderView =
        read(&mut client, "order:10").await;
    assert_eq!(buy_order.order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        buy_order.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );
    let sell_order: matchengine_options_ledger::types::OrderView =
        read(&mut client, "order:20").await;
    assert_eq!(sell_order.order.filled_volume, Fixed::from_units(1));

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_fills_cancel_remainder_and_settlement_fee() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    let mut contract = spec();
    contract.maker_fee_rate = Fixed::from_units(5) / Fixed::from_units(1_000);
    contract.taker_fee_rate = Fixed::from_units(1) / Fixed::from_units(100);
    contract.settlement_fee_rate = Fixed::from_units(1) / Fixed::from_units(1_000);
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: contract }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            }
        )
        .await
        .is_ok()
    );

    // Buy two contracts; the taker fee is 1 USD per underlying unit, so each
    // half fill pays 100 USD on top of the 10,000 premium.
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 2))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    for log_index in [1, 2] {
        assert!(
            submit(
                &mut client,
                OptionCommand::ApplyOptionEvents {
                    target: 1,
                    engine_id: 1,
                    events: Arc::new(vec![fill_fees(
                        log_index,
                        1,
                        None,
                        OrderSide::Buy,
                        1,
                        100,
                        Fixed::from_units(1),
                        Fixed::from_units(1) / Fixed::from_units(2),
                    )]),
                }
            )
            .await
            .is_ok()
        );
    }
    let filled: matchengine_options_ledger::types::OrderView = read(&mut client, "order:10").await;
    assert_eq!(filled.order.filled_volume, Fixed::from_units(2));
    assert_eq!(
        filled.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(79_800)
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(2)
    );

    // Reduce one contract, then cancel the other half. The 200 USD fee reserve
    // is released when the remainder becomes terminal.
    assert!(
        submit(
            &mut client,
            place_reduce_only(11, 7, OrderSide::Sell, 13, 100, 2)
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 11,
                engine_id: 1,
                engine_sequence: 2,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_fees(
                    3,
                    2,
                    None,
                    OrderSide::Sell,
                    1,
                    100,
                    Fixed::from_units(1),
                    Fixed::from_units(1) / Fixed::from_units(2),
                )]),
            }
        )
        .await
        .is_ok()
    );
    let partial: matchengine_options_ledger::types::OrderView = read(&mut client, "order:11").await;
    assert_eq!(partial.order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        partial.order.state,
        matchengine_options_ledger::types::OrderState::PartiallyFilled
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(1)
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 11 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(4, 2, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );
    let cancelled: matchengine_options_ledger::types::OrderView =
        read(&mut client, "order:11").await;
    assert_eq!(
        cancelled.order.state,
        matchengine_options_ledger::types::OrderState::Cancelled
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(89_700)
    );

    // Settle the remaining contract at 600 with a 0.1% settlement fee: value
    // 10,000, fee 10, so the long receives 9,990.
    let settlement = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(600),
            settlement_ts: 1_800_000_100_000,
            evidence: "fee settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    assert!(matches!(
        settlement,
        OptionOutcome::ExpirySettled { done: true, .. }
    ));
    let record: matchengine_options_ledger::types::OptionSettlement =
        read(&mut client, "settlement:1:7").await;
    assert_eq!(record.value, Fixed::from_units(10_000));
    assert_eq!(record.fee, Fixed::from_units(10));
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(99_690)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn risk_policy_caps_and_placement_gates_reject_new_risk() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    let mut contract = spec();
    contract.max_position = Fixed::from_units(6);
    contract.max_order = Fixed::from_units(6);
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: contract }
        )
        .await
        .is_ok()
    );
    let mut risk = policy();
    risk.max_short_notional_per_account = Fixed::from_units(50_000);
    risk.max_short_contracts_per_contract = Fixed::from_units(2);
    assert!(
        submit(&mut client, OptionCommand::SetRiskPolicy { policy: risk })
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                }
            )
            .await
            .is_ok()
        );
    }

    // Per-contract short cap (2): three contracts is rejected even though the
    // 30,000 notional is below the account cap.
    match submit(
        &mut client,
        place_with(10, 8, OrderSide::Sell, 12, 100, 3, 5, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::PositionLimit
            );
        }
        other => panic!("short-contract cap was not enforced: {other:?}"),
    }
    // Per-account short notional (50,000): six contracts is 60,000.
    match submit(
        &mut client,
        place_with(11, 8, OrderSide::Sell, 13, 100, 6, 5, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::PositionLimit
            );
        }
        other => panic!("short-notional cap was not enforced: {other:?}"),
    }
    // Policy leverage cap is 5; requesting 6 is refused.
    match submit(
        &mut client,
        place_with(12, 8, OrderSide::Sell, 14, 100, 1, 6, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::LeverageAboveCap
            );
        }
        other => panic!("leverage cap was not enforced: {other:?}"),
    }
    // Position cap (6): fill five, then a two-lot would project seven.
    assert!(matches!(
        submit(
            &mut client,
            place_with(13, 7, OrderSide::Buy, 15, 100, 5, 5, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 13,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 3, None, OrderSide::Buy, 5, 100)]),
            }
        )
        .await
        .is_ok()
    );
    match submit(
        &mut client,
        place_with(14, 7, OrderSide::Buy, 16, 100, 2, 5, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::PositionLimit
            );
        }
        other => panic!("position cap was not enforced: {other:?}"),
    }
    // A stale expected epoch and a too-small max initial margin are refused.
    match submit(
        &mut client,
        place_with(17, 8, OrderSide::Sell, 19, 100, 1, 5, 99),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::StaleRisk
            );
        }
        other => panic!("stale risk epoch was accepted: {other:?}"),
    }
    match submit(
        &mut client,
        place_with_max_im(18, 8, OrderSide::Sell, 20, 100, 1, Fixed::from_units(1)),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::QuoteExceeded
            );
        }
        other => panic!("max initial margin was not enforced: {other:?}"),
    }
    // The same order shape is accepted inside every cap.
    assert!(matches!(
        submit(
            &mut client,
            place_with(19, 8, OrderSide::Sell, 21, 100, 1, 5, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_interest_cap_counts_existing_positions() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    let mut contract = spec();
    contract.max_position = Fixed::from_units(10);
    contract.max_order = Fixed::from_units(10);
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: contract }
        )
        .await
        .is_ok()
    );
    let mut risk = policy();
    risk.max_short_notional_per_account = Fixed::from_units(1_000_000);
    risk.max_short_contracts_per_contract = Fixed::from_units(10);
    risk.max_open_interest_per_contract = Fixed::from_units(3);
    assert!(
        submit(&mut client, OptionCommand::SetRiskPolicy { policy: risk })
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                }
            )
            .await
            .is_ok()
        );
    }
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 2))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22, 100, 2))
            .await
            .is_ok()
    );
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await
            .is_ok()
        );
    }
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, Some(2), OrderSide::Buy, 2, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:8:1")
            .await
            .position
            .size,
        Fixed::from_units(-2)
    );
    // Open interest is 2; a new short of 2 would make 4 > 3.
    match submit(
        &mut client,
        place_with(30, 8, OrderSide::Sell, 32, 100, 2, 5, 1),
    )
    .await
    .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::PositionLimit
            );
        }
        other => panic!("open-interest cap was not enforced: {other:?}"),
    }
    // Two goes to exactly the cap and is allowed.
    assert!(matches!(
        submit(
            &mut client,
            place_with(31, 8, OrderSide::Sell, 33, 100, 1, 5, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_backing_gate_blocks_new_risk_but_allows_reduction() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            }
        )
        .await
        .is_ok()
    );
    // Open a long while backing is healthy (missing backing is healthy).
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, None, OrderSide::Buy, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::SetBridgeBacking {
                asset: quote,
                spot_escrow: Fixed::ZERO,
                liability: Fixed::from_units(100_000),
                reason: "escrow leak".to_string(),
                now_ms: NOW,
            }
        )
        .await
        .outcome,
        OptionOutcome::BridgeBacking { backed: false, .. }
    ));
    match submit(&mut client, place(11, 7, OrderSide::Buy, 13, 100, 1))
        .await
        .outcome
    {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::BridgeNotBacked
            );
        }
        other => panic!("under-backed ledger accepted new risk: {other:?}"),
    }
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(12, 7, OrderSide::Sell, 14, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 12,
                engine_id: 1,
                engine_sequence: 2,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 12 }
        )
        .await
        .outcome,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(2, 2, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::SetBridgeBacking {
                asset: quote,
                spot_escrow: Fixed::from_units(100_000),
                liability: Fixed::from_units(100_000),
                reason: "reconciled".to_string(),
                now_ms: NOW,
            }
        )
        .await
        .outcome,
        OptionOutcome::BridgeBacking { backed: true, .. }
    ));
    assert!(matches!(
        submit(&mut client, place(13, 7, OrderSide::Buy, 15, 100, 1))
            .await
            .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn otm_and_empty_contract_settlement() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, None, OrderSide::Buy, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(90_000)
    );

    // A 400.00 settlement leaves a 500 call out of the money: zero intrinsic,
    // zero fee, and the long's premium stays spent.
    let otm = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 1,
            epoch: 1,
            settlement_price: Fixed::from_units(400),
            settlement_ts: 1_800_000_100_000,
            evidence: "otm call settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    match otm {
        OptionOutcome::ExpirySettled {
            exercises,
            done,
            settlement_price,
            ..
        } => {
            assert_eq!(exercises, 1);
            assert!(done);
            assert_eq!(settlement_price, Fixed::from_units(400));
        }
        other => panic!("unexpected OTM settlement: {other:?}"),
    }
    let record: matchengine_options_ledger::types::OptionSettlement =
        read(&mut client, "settlement:1:7").await;
    assert!(record.long);
    assert_eq!(record.intrinsic, Fixed::ZERO);
    assert_eq!(record.value, Fixed::ZERO);
    assert_eq!(record.fee, Fixed::ZERO);
    assert!(
        read::<Option<OptionPositionView>>(&mut client, "position:7:1")
            .await
            .is_none()
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7))
            .await
            .available,
        Fixed::from_units(90_000)
    );

    // A contract with no positions settles immediately with zero exercises.
    let mut empty = spec();
    empty.contract_id = 2;
    empty.target = 2;
    empty.symbol_id = 2;
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: empty }
        )
        .await
        .is_ok()
    );
    let empty_result = submit(
        &mut client,
        OptionCommand::SettleExpiryBatch {
            contract: 2,
            epoch: 1,
            settlement_price: Fixed::from_units(600),
            settlement_ts: 1_800_000_100_000,
            evidence: "empty contract settlement".to_string(),
            max_positions: 0,
        },
    )
    .await
    .outcome;
    match empty_result {
        OptionOutcome::ExpirySettled {
            exercises,
            done,
            settlement_price,
            ..
        } => {
            assert_eq!(exercises, 0);
            assert!(done);
            assert_eq!(settlement_price, Fixed::from_units(600));
        }
        other => panic!("unexpected empty settlement: {other:?}"),
    }
    assert_eq!(
        read::<OptionContractSpec>(&mut client, "contract:2")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::ExpirySettlement>(&mut client, "settlement:2")
            .await
            .settlement_price,
        Fixed::from_units(600)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_fill_and_superseded_amend_are_idempotent() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, None, OrderSide::Buy, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );

    // Cancelling an already filled order must not release the fill's hold or
    // reopen the position.
    let cancel_after_fill = submit(
        &mut client,
        OptionCommand::CancelOptionOrder { order_id: 10 },
    )
    .await
    .outcome;
    assert!(
        !matches!(cancel_after_fill, OptionOutcome::Rejected { .. }),
        "{cancel_after_fill:?}"
    );
    let filled: matchengine_options_ledger::types::OrderView = read(&mut client, "order:10").await;
    assert_eq!(
        filled.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(7)).await.held,
        Fixed::ZERO
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(1)
    );

    // A fill that lands before the amend confirmation keeps the executed
    // price; the late amend is retired without repricing the order.
    assert!(
        submit(&mut client, place(20, 7, OrderSide::Buy, 22, 99, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 20,
                engine_id: 1,
                engine_sequence: 2,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::AmendOptionIntent {
                order_id: 20,
                new_price: Fixed::from_units(98),
                new_volume: Fixed::from_units(1),
                now_ms: NOW,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(2, 2, None, OrderSide::Buy, 1, 99)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, OptionCommand::ConfirmAmend { order_id: 20 })
            .await
            .is_ok()
    );
    let superseded: matchengine_options_ledger::types::OrderView =
        read(&mut client, "order:20").await;
    assert_eq!(superseded.order.price, Fixed::from_units(99));
    assert_eq!(superseded.order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        superseded.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );
    assert!(superseded.order.pending_amend.is_none());
    assert_eq!(
        superseded.amend,
        Some(matchengine_options_ledger::types::OutboxState::Done)
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(2)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bootstrap_configures_contracts_idempotently() {
    let harness = open().await;
    let spec = spec();
    tokio::time::timeout(
        Duration::from_secs(5),
        matchengine_options_ledger::bootstrap::apply(harness.raft.clone(), 1, vec![spec.clone()]),
    )
    .await
    .expect("bootstrap should configure the contract");
    let configured = harness
        .state_machine
        .contract_view(spec.contract_id)
        .await
        .expect("contract is configured");
    assert_eq!(configured.target, spec.target);
    assert_eq!(configured.price_tick, spec.price_tick);
    assert_eq!(configured.contract_multiplier, Fixed::from_units(100));

    // A second bootstrap run sees ContractExists and completes without a
    // duplicate write.
    tokio::time::timeout(
        Duration::from_secs(5),
        matchengine_options_ledger::bootstrap::apply(harness.raft.clone(), 1, vec![spec]),
    )
    .await
    .expect("bootstrap should be idempotent");

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_dispatcher_awaits_without_replicating_claims() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: asset_id("USD"),
                amount: Fixed::from_units(100_000),
            },
        )
        .await
        .is_ok()
    );

    let ledger =
        OptionLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    let view = ledger.user_state(7, asset_id("USD"), 1, 8).await.unwrap();
    assert_eq!(view.user, 7);
    assert_eq!(view.account.available, Fixed::from_units(100_000));
    assert!(view.positions.is_empty());
    assert!(view.transfers.is_empty());
    assert_eq!(view.seq, harness.state_machine.seq().await);

    let mut dispatcher =
        OptionDispatcher::new(ledger, HashMap::new(), 128, Duration::from_millis(10))
            .unwrap()
            .with_lease(42, 10_000)
            .with_await_pending(Duration::from_millis(150));

    // Three idle waits complete without a replicated claim.
    let idle_seq = harness.state_machine.seq().await;
    for _ in 0..3 {
        dispatcher.tick().await;
    }
    assert_eq!(
        harness.state_machine.seq().await,
        idle_seq,
        "an idle dispatcher must not write ClaimOutbox"
    );
    assert_eq!(dispatcher.stats().scanned, 0);
    assert_eq!(dispatcher.stats().await_waits, 3);
    assert_eq!(dispatcher.stats().await_timeouts, 3);
    assert_eq!(dispatcher.stats().await_ready, 0);

    // A new intent wakes the watch; the dispatcher claims exactly one entry
    // and consumes the preview page.
    assert!(matches!(
        submit(&mut client, place(100, 7, OrderSide::Buy, 101, 100, 1))
            .await
            .outcome,
        OptionOutcome::Intent { .. }
    ));
    let placed_seq = harness.state_machine.seq().await;
    dispatcher.tick().await;
    assert_eq!(
        harness.state_machine.seq().await,
        placed_seq + 1,
        "the claim should add one replicated entry"
    );
    assert_eq!(dispatcher.stats().scanned, 1);
    assert_eq!(dispatcher.stats().await_ready, 1);

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_orders_wakes_on_options_bind_and_cancel() {
    use matchengine_options_ledger::types::OrderState;
    use matchengine_options_ledger::types::OutboxKind;
    use matchengine_options_ledger::types::WaitOrder;

    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: asset_id("USD"),
                amount: Fixed::from_units(100_000),
            },
        )
        .await
        .is_ok()
    );
    let ledger =
        OptionLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    for order_id in [100u128, 101] {
        assert!(matches!(
            submit(
                &mut client,
                place(order_id, 7, OrderSide::Buy, order_id + 10, 100, 1)
            )
            .await
            .outcome,
            OptionOutcome::Intent { .. }
        ));
    }

    let waiting = {
        let ledger = ledger.clone();
        tokio::spawn(async move {
            ledger
                .wait_orders(&[WaitOrder {
                    order_id: 100,
                    kind: OutboxKind::Submit,
                    wait_ms: 5_000,
                }])
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!waiting.is_finished(), "pending submit returned early");
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 100,
                engine_id: 1,
                engine_sequence: 1,
            },
        )
        .await
        .is_ok()
    );
    let views = waiting.await.unwrap().unwrap();
    let view = views[0].as_ref().expect("bound options view");
    assert_eq!(view.order.engine_sequence, Some(1));

    let began = std::time::Instant::now();
    let views = ledger
        .wait_orders(&[WaitOrder {
            order_id: 101,
            kind: OutboxKind::Submit,
            wait_ms: 60,
        }])
        .await
        .unwrap();
    assert!(began.elapsed() >= Duration::from_millis(50));
    assert_eq!(
        views[0].as_ref().expect("pending view").order.state,
        OrderState::PendingSubmit
    );

    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 101,
                engine_id: 1,
                engine_sequence: 2,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CancelOptionIntent { order_id: 101 }
        )
        .await
        .is_ok()
    );
    let waiting = {
        let ledger = ledger.clone();
        tokio::spawn(async move {
            ledger
                .wait_orders(&[WaitOrder {
                    order_id: 101,
                    kind: OutboxKind::Cancel,
                    wait_ms: 5_000,
                }])
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!waiting.is_finished(), "pending cancel returned early");
    assert!(
        submit(
            &mut client,
            OptionCommand::CancelOptionOrder { order_id: 101 }
        )
        .await
        .is_ok()
    );
    let views = waiting.await.unwrap().unwrap();
    assert_eq!(
        views[0].as_ref().expect("cancelled view").order.state,
        OrderState::Cancelled
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_and_restore_preserve_the_options_state_digest() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: asset_id("USD"),
                amount: Fixed::from_units(100_000),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    let before_value: serde_json::Value = read(&mut client, "state_hash").await;
    let before: matchengine_raft::store::backup::StateDigest =
        serde_json::from_value(before_value).unwrap();
    let Harness {
        dir,
        raft,
        state_machine,
        api,
    } = harness;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    drop(state_machine);

    let bundle = unique_dir();
    let restored_dir = unique_dir();
    let manifest = matchengine_raft::store::backup::create_data_backup(
        "options-ledger",
        &dir,
        &bundle,
        Some(before.clone()),
    )
    .unwrap();
    assert_eq!(manifest.state.as_ref(), Some(&before));
    matchengine_raft::store::backup::verify_data_backup(&bundle).unwrap();
    matchengine_raft::store::backup::restore_data_backup(&bundle, &restored_dir).unwrap();

    let restored = open_restored(restored_dir.clone()).await;
    let mut restored_client = LedgerApiClient::connect(format!("http://{}", restored.api.addr))
        .await
        .unwrap();
    let after_value: serde_json::Value = read(&mut restored_client, "state_hash").await;
    let after: matchengine_raft::store::backup::StateDigest =
        serde_json::from_value(after_value).unwrap();
    assert_eq!(after, before, "restored option state digest differs");
    restored.api.shutdown().await;
    restored.raft.shutdown().await.unwrap();
    drop(restored.state_machine);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bundle);
    let _ = std::fs::remove_dir_all(&restored_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn risk_close_liquidates_a_short_with_the_insurance_waterfall() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                },
            )
            .await
            .is_ok()
        );
    }

    // Create a one-contract short through one replicated fill.
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .is_ok()
    );
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit(
                &mut client,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                },
            )
            .await
            .is_ok()
        );
    }
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill(1, 1, 2, OrderSide::Buy)]),
            },
        )
        .await
        .is_ok()
    );

    // The long has no margin requirement. The short's health uses only its
    // own position, current stress and mark-to-market PnL.
    let long_risk: OptionAccountRisk = read(&mut client, "risk:7:1").await;
    assert_eq!(long_risk.initial_margin, Fixed::ZERO);
    assert_eq!(long_risk.maintenance_margin, Fixed::ZERO);
    let short_risk: OptionAccountRisk = read(&mut client, "risk:8:1").await;
    assert_eq!(short_risk.initial_margin, Fixed::from_units(10_000));
    assert_eq!(short_risk.maintenance_margin, Fixed::from_units(3_000));
    assert!(short_risk.health > Fixed::from_units(1));

    // A healthy account cannot be force-closed.
    let healthy_short = read::<OptionPositionView>(&mut client, "position:8:1").await;
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::LiquidateOptionPosition {
                decision_id: 500,
                user: 8,
                contract: 1,
                position_seq: healthy_short.position.updated_seq,
                mark_epoch: 1,
                execution_price: Fixed::from_units(100),
                reason: "premature".to_string(),
                evidence: "test".to_string(),
                now_ms: NOW,
            }
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::AccountHealthy
        }
    ));
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(8)).await.held,
        Fixed::from_units(10_000)
    );

    // A mark spike pushes the short below liquidation. A new short is now
    // rejected as close-only while a reduce-only/buy path stays available.
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint_with(2_000, 4_000_000, 3_000_000, 2, NOW + 1_000),
            }
        )
        .await
        .is_ok()
    );
    let short_risk: OptionAccountRisk = read(&mut client, "risk:8:1").await;
    assert!(short_risk.health <= Fixed::from_units(1));
    assert!(short_risk.close_only);
    assert_eq!(
        short_risk.liquidation_health,
        Fixed::from_units(2) / Fixed::from_units(10)
    );
    assert_eq!(short_risk.risk_epoch, 2);
    let close_only = place(30, 8, OrderSide::Sell, 32, 2_000, 1);
    match submit(&mut client, close_only).await.outcome {
        OptionOutcome::Rejected { code } => {
            assert_eq!(
                code,
                matchengine_options_ledger::types::OptionErrorCode::AccountCloseOnly
            );
        }
        other => panic!("expected account close-only, got {other:?}"),
    }

    let long = read::<OptionPositionView>(&mut client, "position:7:1").await;
    let short = read::<OptionPositionView>(&mut client, "position:8:1").await;
    let liquidation = |decision_id: u128,
                       user: u64,
                       position_seq: u64,
                       mark_epoch: u64,
                       execution_price: i128| {
        OptionCommand::LiquidateOptionPosition {
            decision_id,
            user,
            contract: 1,
            position_seq,
            mark_epoch,
            execution_price: Fixed::from_units(execution_price),
            reason: "guard".to_string(),
            evidence: "guard".to_string(),
            now_ms: NOW + 1_000,
        }
    };

    // Liquidation guards: only an under-margined short at the current epoch
    // and sequence, inside the execution band and without working orders, may
    // be force-closed.
    assert!(matches!(
        submit(
            &mut client,
            liquidation(501, 7, long.position.updated_seq, 2, 2_000)
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::UnknownPosition
        }
    ));
    assert!(matches!(
        submit(
            &mut client,
            liquidation(502, 8, short.position.updated_seq, 1, 2_000)
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::StaleRisk
        }
    ));
    assert!(matches!(
        submit(
            &mut client,
            liquidation(503, 8, short.position.updated_seq + 1, 2, 2_000)
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::DecisionConflict
        }
    ));
    assert!(matches!(
        submit(
            &mut client,
            liquidation(504, 8, short.position.updated_seq, 2, 2_200)
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::InvalidOrder
        }
    ));

    // A working order blocks the close until it is retired.
    let mut working = place_reduce_only(40, 8, OrderSide::Buy, 42, 100, 1);
    if let OptionCommand::PlaceOptionIntent {
        expected_risk_epoch,
        now_ms,
        ..
    } = &mut working
    {
        *expected_risk_epoch = 2;
        *now_ms = NOW + 1_000;
    }
    assert!(matches!(
        submit(&mut client, working).await.outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 40,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
        .is_ok()
    );
    assert!(matches!(
        submit(
            &mut client,
            liquidation(505, 8, short.position.updated_seq, 2, 2_000)
        )
        .await
        .outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::OpenOrdersRemain
        }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::CancelOptionIntent { order_id: 40 }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![terminated(3, 3, OptionEventKind::Cancelled)]),
            }
        )
        .await
        .is_ok()
    );
    let still_open = read::<OptionPositionView>(&mut client, "position:8:1").await;
    assert_eq!(still_open.position.size, short.position.size);
    assert_eq!(still_open.position.margin, short.position.margin);

    // Seed half of the eventual waterfall.
    assert!(matches!(
        submit(
            &mut client,
            OptionCommand::FundInsurance {
                transfer_id: 10,
                pool: 1,
                asset: quote,
                amount: Fixed::from_units(50_000),
            }
        )
        .await
        .outcome,
        OptionOutcome::InsuranceFunded { balance, .. } if balance == Fixed::from_units(50_000)
    ));

    let decision_id = 999_u128;
    let command = OptionCommand::LiquidateOptionPosition {
        decision_id,
        user: 8,
        contract: 1,
        position_seq: short.position.updated_seq,
        mark_epoch: 2,
        execution_price: Fixed::from_units(2_000),
        reason: "margin_call".to_string(),
        evidence: "mark=2000,stress_mm=3000000".to_string(),
        now_ms: NOW + 1_000,
    };
    let outcome = submit(&mut client, command.clone()).await.outcome;
    let (contracts, margin_released, insurance_draw, shortfall, bankruptcy) = match outcome {
        OptionOutcome::Liquidated {
            contracts,
            margin_released,
            insurance_draw,
            shortfall,
            bankruptcy_price,
            ..
        } => (
            contracts,
            margin_released,
            insurance_draw,
            shortfall,
            bankruptcy_price,
        ),
        other => panic!("expected liquidation, got {other:?}"),
    };
    assert_eq!(contracts, Fixed::from_units(1));
    assert_eq!(margin_released, Fixed::from_units(10_000));
    assert_eq!(insurance_draw, Fixed::from_units(50_000));
    assert_eq!(shortfall, Fixed::from_units(40_000));
    // entry 100 + (cash 100,000 + margin 10,000) / (100 × 1)
    assert_eq!(bankruptcy, Fixed::from_units(1_200));

    let writer: AccountView = read(&mut client, &account_key(8)).await;
    assert_eq!(writer.available, Fixed::ZERO);
    assert_eq!(writer.held, Fixed::ZERO);
    let closed: Option<OptionPositionView> = read(&mut client, "position:8:1").await;
    assert!(closed.is_none());
    let record: matchengine_options_ledger::types::OptionLiquidation =
        read(&mut client, "liquidation:999").await;
    assert_eq!(record.decision_id, decision_id);
    assert_eq!(record.shortfall, Fixed::from_units(40_000));
    assert_eq!(record.insurance_draw, Fixed::from_units(50_000));

    // Replaying the exact decision is a no-op; changing it under the same id
    // is rejected.
    let replay = submit(&mut client, command).await.outcome;
    assert!(matches!(
        replay,
        OptionOutcome::Liquidated {
            insurance_draw,
            shortfall,
            ..
        } if insurance_draw == Fixed::from_units(50_000)
            && shortfall == Fixed::from_units(40_000)
    ));
    assert_eq!(
        read::<AccountView>(&mut client, &account_key(8))
            .await
            .available,
        Fixed::ZERO
    );
    let conflict = OptionCommand::LiquidateOptionPosition {
        decision_id,
        user: 8,
        contract: 1,
        position_seq: 0,
        mark_epoch: 2,
        execution_price: Fixed::from_units(1_900),
        reason: "margin_call".to_string(),
        evidence: "conflict".to_string(),
        now_ms: NOW + 1_000,
    };
    assert!(matches!(
        submit(&mut client, conflict).await.outcome,
        OptionOutcome::Rejected {
            code: matchengine_options_ledger::types::OptionErrorCode::DecisionConflict
        }
    ));

    // The frozen decision, closed position and zero user balance survive a
    // snapshot restart.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = OptionStateMachine::open(harness.dir.join("snapshot")).unwrap();
    assert_eq!(
        reopened.liquidation(decision_id).await.unwrap().shortfall,
        Fixed::from_units(40_000)
    );
    assert_eq!(reopened.account_view(8, quote).await.available, Fixed::ZERO);

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_close_removes_execution_state_and_survives_a_snapshot() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    let quote = asset_id("USD");
    assert!(
        submit(
            &mut client,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: quote,
                amount: Fixed::from_units(100_000),
            },
        )
        .await
        .is_ok()
    );

    // Buy one contract at 100 (premium 10,000) and bind/fill it.
    assert!(matches!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .outcome,
        OptionOutcome::Intent { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(1, 1, None, OrderSide::Buy, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert_eq!(
        read::<OptionPositionView>(&mut client, "position:7:1")
            .await
            .position
            .size,
        Fixed::from_units(1)
    );

    // A reduce-only sell closes the whole position. The row is removed rather
    // than left as a zero-size tombstone.
    assert!(matches!(
        submit(
            &mut client,
            place_reduce_only(11, 7, OrderSide::Sell, 13, 100, 1)
        )
        .await
        .outcome,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit(
            &mut client,
            OptionCommand::BindOptionOrder {
                order_id: 11,
                engine_id: 1,
                engine_sequence: 2,
            }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill_qty(2, 2, None, OrderSide::Sell, 1, 100)]),
            }
        )
        .await
        .is_ok()
    );
    assert!(
        read::<Option<OptionPositionView>>(&mut client, "position:7:1")
            .await
            .is_none(),
        "a fully closed position is removed"
    );
    let stats: matchengine_options_ledger::types::OptionStats = read(&mut client, "stats").await;
    assert_eq!(stats.positions, 0);
    assert!(
        read::<Vec<OptionPositionView>>(&mut client, "positions:7")
            .await
            .is_empty()
    );
    let page: matchengine_options_ledger::types::OptionPositionPage =
        read(&mut client, "positions_page:0:0:10").await;
    assert!(
        page.is_empty() && page.contracts.is_empty(),
        "the bounded risk sweep page omits the closed position"
    );
    let contract_page: matchengine_options_ledger::types::OptionPositionPage =
        read(&mut client, "positions_by_contract:1:0:10").await;
    assert!(
        contract_page.is_empty() && contract_page.contracts.is_empty(),
        "the contract-scoped risk page omits the closed position"
    );
    let risk: OptionRiskView = read(&mut client, "contract_risk:1").await;
    assert_eq!(risk.open_interest, Fixed::ZERO);
    assert_eq!(risk.positions, 0);

    // The live position map stays empty through a snapshot round trip.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = OptionStateMachine::open(harness.dir.join("snapshot")).unwrap();
    assert_eq!(reopened.stats().await.positions, 0);
    assert!(
        reopened.position_view(7, 1).await.is_none(),
        "the snapshot does not resurrect a closed position"
    );
    assert!(reopened.positions_view(7).await.is_empty());
    assert!(reopened.positions_page(None, 10).await.is_empty());
    assert!(reopened.positions_by_contract(1, 0, 10).await.is_empty());
    assert_eq!(
        reopened.contract_risk(1).await.unwrap().open_interest,
        Fixed::ZERO
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test]
async fn private_feed_and_overview_expose_user_changes() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    submit(
        &mut client,
        OptionCommand::ConfigureContract { spec: spec() },
    )
    .await;
    submit(
        &mut client,
        OptionCommand::SetRiskPolicy { policy: policy() },
    )
    .await;
    submit(
        &mut client,
        OptionCommand::SetRiskCheckpoint {
            checkpoint: checkpoint(),
        },
    )
    .await;
    submit(
        &mut client,
        OptionCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: asset_id("USD"),
            amount: Fixed::from_units(10_000),
        },
    )
    .await;

    let after = harness.state_machine.seq().await;
    let mut events = client
        .stream_user_events(StreamUserEventsRequest {
            after_seq: after,
            min_user: 0,
            max_user: 0,
        })
        .await
        .unwrap()
        .into_inner();

    submit(&mut client, place(2, 7, OrderSide::Buy, 2, 10, 1)).await;
    let batch = tokio::time::timeout(Duration::from_secs(5), events.message())
        .await
        .unwrap()
        .unwrap()
        .expect("user event batch");
    assert!(!batch.resync);
    let decoded: Vec<matchengine_options_ledger::types::OptionUserEvent> =
        wire::decode_value(&batch.payload).unwrap();
    assert!(
        decoded.iter().any(|event| event.user == 7
            && event.order_id == Some(2)
            && event.kind == matchengine_options_ledger::types::OptionUserEventKind::OrderChanged),
        "{decoded:?}"
    );

    let overview = client
        .get_user_overview(UserOverviewRequest {
            user: 7,
            asset: 0,
            order_limit: 64,
            transfer_limit: 8,
            min_seq: 0,
            leader_only: false,
        })
        .await
        .unwrap()
        .into_inner();
    let view: matchengine_options_ledger::types::UserOverviewView =
        wire::decode_value(&overview.payload).unwrap();
    assert_eq!(7, view.user);
    assert!(view.account.held > Fixed::ZERO);
    assert_eq!(1, view.orders.len());
}
