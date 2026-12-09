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
use matchengine_options_ledger::api::pb::SubmitRequest;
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
        .submit(SubmitRequest { command: bytes })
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
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: order_id,
        user,
        contract: 1,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(volume),
        margin_mode: MarginMode::Standard,
        requested_leverage: 5,
        expected_risk_epoch: 1,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id,
        now_ms: NOW,
        engine_order: engine_order(side, Fixed::from_units(price), Fixed::from_units(volume)),
    }
}

fn fill(log_index: u64, order_sequence: u64, counterparty: u64, side: OrderSide) -> OptionEvent {
    OptionEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence,
        counterparty_sequence: Some(counterparty),
        previous_sequence: None,
        side,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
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

    let short = read::<OptionPositionView>(&mut client, "position:8:1").await;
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
