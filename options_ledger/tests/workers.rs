//! Options worker integration: expiry phases and the risk-close waterfall.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::Router;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::api;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::EngineTarget;
use matchengine_options_ledger::dispatch::OptionDispatcher;
use matchengine_options_ledger::expiry::ExpiryConfig;
use matchengine_options_ledger::expiry::ExpiryWorker;
use matchengine_options_ledger::expiry::ExpiryWorkerSet;
use matchengine_options_ledger::expiry::SettlementSource;
use matchengine_options_ledger::network::NoopNetworkFactory;
use matchengine_options_ledger::risk_close::RiskConfig;
use matchengine_options_ledger::risk_close::RiskSetConfig;
use matchengine_options_ledger::risk_close::RiskWorker;
use matchengine_options_ledger::risk_close::RiskWorkerSet;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionEvent;
use matchengine_options_ledger::types::OptionEventKind;
use matchengine_options_ledger::types::OptionMark;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
const NOW: u64 = 1_799_998_500_000;

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-options-expiry-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open() -> (PathBuf, OptionRaft, OptionStateMachine, api::ApiHandle) {
    let dir = unique_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        OptionLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = OptionStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-expiry-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let raft = openraft::Raft::new(
        1,
        Arc::new(config.validate().unwrap()),
        NoopNetworkFactory,
        log,
        state_machine.clone(),
    )
    .await
    .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("options-1"))]))
        .await
        .unwrap();
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        raft.metrics().borrow_watched().current_leader,
        Some(1),
        "options ledger did not elect itself"
    );
    let api = api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    (dir, raft, state_machine, api)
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
        expiry_ts: NOW + 20_000,
        last_trade_ts: NOW + 10_000,
        settlement_ts: NOW + 30_000,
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
    OptionRiskCheckpoint {
        underlying_id: asset_id("QQQ"),
        underlying_price: Fixed::from_units(500),
        epoch: 1,
        ts_ms: NOW,
        marks: vec![OptionMark {
            contract: 1,
            mark: Fixed::from_units(100),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(5_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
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

fn place(order_id: u128, user: u64, side: OrderSide, hold_id: u128) -> OptionCommand {
    place_at(order_id, user, side, hold_id, 100)
}

fn place_at(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
) -> OptionCommand {
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: order_id,
        user,
        contract: 1,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(1),
        margin_mode: MarginMode::Standard,
        requested_leverage: 5,
        expected_risk_epoch: 1,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id,
        now_ms: NOW,
        engine_order: engine_order(side, Fixed::from_units(price), Fixed::from_units(1)),
    }
}

fn place_reduce_only_at(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    epoch: u64,
    now_ms: u64,
) -> OptionCommand {
    let mut command = place_at(order_id, user, side, hold_id, price);
    if let OptionCommand::PlaceOptionIntent {
        reduce_only,
        expected_risk_epoch,
        now_ms: ticket_now,
        ..
    } = &mut command
    {
        *reduce_only = true;
        *expected_risk_epoch = epoch;
        *ticket_now = now_ms;
    }
    command
}

async fn submit_ok(
    client: &mut matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient<
        tonic::transport::Channel,
    >,
    command: OptionCommand,
) -> bool {
    !matches!(
        submit(client, command).await,
        OptionOutcome::Rejected { .. }
    )
}

async fn submit(
    client: &mut matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient<
        tonic::transport::Channel,
    >,
    command: OptionCommand,
) -> OptionOutcome {
    let mut bytes = Vec::new();
    matchengine_options_ledger::wire::encode_command(&command, &mut bytes).unwrap();
    let response = client
        .submit(matchengine_options_ledger::api::pb::SubmitRequest {
            command: bytes.into(),
        })
        .await
        .unwrap()
        .into_inner();
    matchengine_options_ledger::wire::decode_response(&response.response)
        .unwrap()
        .outcome
}

async fn read<T: serde::de::DeserializeOwned>(
    client: &mut matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient<
        tonic::transport::Channel,
    >,
    key: &str,
) -> T {
    let response = client
        .read(matchengine_options_ledger::api::pb::ReadRequest {
            key: key.to_string(),
            min_seq: 0,
            binary: false,
        })
        .await
        .unwrap()
        .into_inner();
    serde_json::from_slice(&response.payload).unwrap()
}

async fn seed_filled_contract(
    admin: &mut matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient<
        tonic::transport::Channel,
    >,
) {
    assert!(matches!(
        submit(admin, OptionCommand::ConfigureContract { spec: spec() }).await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(admin, OptionCommand::SetRiskPolicy { policy: policy() }).await,
        OptionOutcome::RiskPolicy { .. }
    ));
    assert!(matches!(
        submit(
            admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(matches!(
            submit(
                admin,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                }
            )
            .await,
            OptionOutcome::Applied { .. }
        ));
    }
    assert!(matches!(
        submit(admin, place(10, 7, OrderSide::Buy, 12)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(admin, place(20, 8, OrderSide::Sell, 22)).await,
        OptionOutcome::Intent { .. }
    ));
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit_ok(
                admin,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await
        );
    }
    let fill = OptionEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    assert!(
        submit_ok(
            admin,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill]),
            }
        )
        .await
    );
}

#[derive(Clone)]
struct MockSourceReply {
    status: u16,
    body: String,
}

type SharedSourceReply = Arc<Mutex<MockSourceReply>>;

#[derive(Clone)]
struct MockSources {
    replies: Arc<Vec<SharedSourceReply>>,
}

async fn mock_settlement_source(
    State(sources): State<MockSources>,
    Path(index): Path<usize>,
) -> Response {
    let reply = sources.replies[index].lock().unwrap().clone();
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(CONTENT_TYPE, "application/json")], reply.body).into_response()
}

fn source_reply(status: u16, body: impl Into<String>) -> SharedSourceReply {
    Arc::new(Mutex::new(MockSourceReply {
        status,
        body: body.into(),
    }))
}

fn set_source_reply(reply: &SharedSourceReply, status: u16, body: impl Into<String>) {
    *reply.lock().unwrap() = MockSourceReply {
        status,
        body: body.into(),
    };
}

fn worker(client: &OptionLedgerClient) -> ExpiryWorker {
    ExpiryWorker::new(
        client.clone(),
        ExpiryConfig {
            contract: 1,
            open_ts: 0,
            cutoff_before_last_trade_ms: 5_000,
            settlement_delay_ms: 0,
            delist_after_ms: 0,
            max_positions: 100,
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            page_limit: 128,
            admin_close: false,
            admin_close_price: String::new(),
        },
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_force_expires_orders_stuck_after_the_cancel_grace() {
    let (_dir, _raft, _state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;
    assert!(matches!(
        submit(&mut admin, place(30, 7, OrderSide::Buy, 32)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
    );
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let mut worker = ExpiryWorker::new(
        client,
        ExpiryConfig {
            contract: 1,
            open_ts: 0,
            cutoff_before_last_trade_ms: 5_000,
            settlement_delay_ms: 0,
            delist_after_ms: 0,
            max_positions: 100,
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            page_limit: 128,
            admin_close: false,
            admin_close_price: String::new(),
        },
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap();
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "close_only");
    let halted = worker.tick(NOW + 10_000).await.unwrap();
    assert_eq!(halted.phase, "halting_orders");
    assert_eq!(halted.open_orders_cancelled, 1);
    assert_eq!(
        read::<matchengine_options_ledger::types::OrderView>(&mut admin, "order:30")
            .await
            .order
            .state,
        matchengine_options_ledger::types::OrderState::Open
    );

    // No dispatcher/engine settles the cancel; after the 30s grace the expiry
    // worker finalizes the order and releases its outbox/hold.
    let forced = worker.tick(NOW + 40_000).await.unwrap();
    assert_eq!(forced.phase, "halting_orders");
    assert_eq!(forced.open_orders_expired, 1);
    let expired =
        read::<matchengine_options_ledger::types::OrderView>(&mut admin, "order:30").await;
    assert_eq!(
        expired.order.state,
        matchengine_options_ledger::types::OrderState::Expired
    );
    assert!(!expired.order.cancel_pending);
    assert!(expired.order.pending_amend.is_none());
    assert_eq!(
        expired.cancel,
        Some(matchengine_options_ledger::types::OutboxState::Done)
    );
    let settled = worker.tick(NOW + 40_000).await.unwrap();
    assert!(settled.done);
    assert_eq!(settled.phase, "settled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_admin_close_expires_orders_settles_positions_and_delists() {
    let (_dir, _raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;
    assert!(matches!(
        submit(&mut admin, place(30, 7, OrderSide::Buy, 32)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
    );
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let mut worker = ExpiryWorker::new(
        client,
        ExpiryConfig {
            contract: 1,
            admin_close: true,
            admin_close_price: "600".to_string(),
            ..ExpiryConfig::default()
        },
        Vec::new(),
    )
    .unwrap();
    let stats = worker.tick(NOW + 1_000).await.unwrap();
    assert_eq!(stats.phase, "delisted");
    assert!(stats.done);
    assert_eq!(stats.open_orders_expired, 1);
    assert_eq!(stats.positions_settled, 2);
    assert_eq!(stats.settlement_price, Some(Fixed::from_units(600)));
    let contract: OptionContractSpec = read(&mut admin, "contract:1").await;
    assert_eq!(
        contract.status,
        matchengine_options_ledger::types::ContractStatus::Delisted
    );
    let order: matchengine_options_ledger::types::OrderView = read(&mut admin, "order:30").await;
    assert_eq!(
        order.order.state,
        matchengine_options_ledger::types::OrderState::Expired
    );
    let long: Option<matchengine_options_ledger::types::OptionPositionView> =
        read(&mut admin, "position:7:1").await;
    assert!(long.is_none());
    let short: Option<matchengine_options_ledger::types::OptionPositionView> =
        read(&mut admin, "position:8:1").await;
    assert!(short.is_none());
    let settlement: matchengine_options_ledger::types::ExpirySettlement =
        read(&mut admin, "settlement:1").await;
    assert_eq!(settlement.settlement_price, Fixed::from_units(600));
    let stats = state_machine.stats().await;
    assert_eq!(stats.positions, 0);
    assert_eq!(stats.holds, 0);
    assert_eq!(stats.contracts_settled, 1);
    // A repeated tick is an idempotent terminal no-op.
    let replay = worker.tick(NOW + 2_000).await.unwrap();
    assert_eq!(replay.phase, "delisted");
    assert!(replay.done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_promotes_listed_at_open() {
    let (_dir, _raft, _state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::Listed,
            }
        )
        .await,
        OptionOutcome::ContractStatus { .. }
    ));
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let config = ExpiryConfig {
        contract: 1,
        open_ts: NOW + 1_000,
        cutoff_before_last_trade_ms: 5_000,
        settlement_delay_ms: 0,
        delist_after_ms: 0,
        max_positions: 100,
        min_sources: 1,
        quorum_bps: 50.0,
        max_source_age_ms: 5_000,
        page_limit: 128,
        admin_close: false,
        admin_close_price: String::new(),
    };
    let mut worker = ExpiryWorker::new(
        client.clone(),
        config,
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap();
    let stats = worker.tick(NOW).await.unwrap();
    assert_eq!(stats.phase, "listed");
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Listed
    );
    let stats = worker.tick(NOW + 1_000).await.unwrap();
    assert_eq!(stats.phase, "pre_cutoff");
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Trading
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_set_drives_each_configured_contract() {
    let (_dir, _raft, _state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let template = ExpiryConfig {
        contract: 1,
        open_ts: 0,
        cutoff_before_last_trade_ms: 5_000,
        settlement_delay_ms: 0,
        delist_after_ms: 0,
        max_positions: 100,
        min_sources: 1,
        quorum_bps: 50.0,
        max_source_age_ms: 5_000,
        page_limit: 128,
        admin_close: false,
        admin_close_price: String::new(),
    };
    let mut set = ExpiryWorkerSet::from_template(
        client,
        vec![1, 2],
        template,
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap();
    assert_eq!(set.contracts(), vec![1, 2]);
    let results = set.tick(NOW).await;
    assert_eq!(results.len(), 2);
    let (contract, result) = &results[0];
    assert_eq!(*contract, 1);
    assert_eq!(result.as_ref().unwrap().phase, "pre_cutoff");
    let (contract, result) = &results[1];
    assert_eq!(*contract, 2);
    assert!(
        result.is_err(),
        "an unconfigured contract is isolated, not fatal"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_set_discovers_expired_contract_missing_from_worker_config() {
    let (_dir, _raft, _state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;
    // A resting order on contract 1 (configured in the ledger, but not in the
    // worker set below) must be cancelled/expired by the discovered worker.
    assert!(matches!(
        submit(&mut admin, place(30, 7, OrderSide::Buy, 32)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
    );

    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let template = ExpiryConfig {
        contract: 1,
        open_ts: 0,
        cutoff_before_last_trade_ms: 5_000,
        settlement_delay_ms: 0,
        delist_after_ms: 0,
        max_positions: 100,
        min_sources: 1,
        quorum_bps: 50.0,
        max_source_age_ms: 5_000,
        page_limit: 128,
        admin_close: false,
        admin_close_price: String::new(),
    };
    // The rendered config only mentions contract 2; contract 1 is absent like
    // an expired chain dropped from workers.json after a rotation.
    let mut set = ExpiryWorkerSet::from_template(
        client.clone(),
        vec![2],
        template,
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap()
    .with_discovery();
    let results = set.tick(NOW + 10_000).await;
    assert_eq!(set.contracts(), vec![2, 1]);
    let discovered = results
        .iter()
        .find(|(contract, _)| *contract == 1)
        .expect("discovered contract 1");
    assert_eq!(discovered.1.as_ref().unwrap().phase, "halting_orders");
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        matchengine_options_ledger::types::ContractStatus::ExpiryHalt
    );

    // No dispatcher/engine runs here: the expiry worker force-expires the
    // stuck working order after the cancel grace and releases its hold/outbox.
    let forced = set.tick(NOW + 40_000).await;
    let discovered = forced.iter().find(|(contract, _)| *contract == 1).unwrap();
    let forced = discovered.1.as_ref().unwrap();
    assert_eq!(forced.phase, "halting_orders");
    assert_eq!(forced.open_orders_expired, 1);
    let order: matchengine_options_ledger::types::OrderView = read(&mut admin, "order:30").await;
    assert_eq!(
        order.order.state,
        matchengine_options_ledger::types::OrderState::Expired
    );
    assert!(!order.order.cancel_pending);
    let account = client.account(7, asset_id("USD")).await.unwrap();
    assert_eq!(account.held, Fixed::ZERO);

    let settled = set.tick(NOW + 40_000).await;
    let discovered = settled.iter().find(|(contract, _)| *contract == 1).unwrap();
    let settled = discovered.1.as_ref().unwrap();
    assert!(settled.done);
    assert_eq!(settled.phase, "settled");
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );
    let stats = client.read_json("stats").await.unwrap();
    assert_eq!(stats["pending_outbox"], serde_json::json!(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dispatcher_terminalizes_expired_target_orders_after_target_removal() {
    let (_dir, _raft, _state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await,
        OptionOutcome::RiskPolicy { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: asset_id("USD"),
                amount: Fixed::from_units(100_000),
            }
        )
        .await,
        OptionOutcome::Applied { .. }
    ));

    // Order 30 rests at the engine with a pending cancel; order 40 is a
    // pending submit. Both holds remain reserved.
    assert!(matches!(
        submit(&mut admin, place(30, 7, OrderSide::Buy, 32)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
    );
    assert!(matches!(
        submit(&mut admin, place(40, 7, OrderSide::Buy, 42)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::CancelOptionIntent { order_id: 30 }
        )
        .await,
        OptionOutcome::Intent { .. }
    ));
    // The expiry worker halted the contract after its engine target was gone.
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::SetContractStatus {
                contract: 1,
                status: matchengine_options_ledger::types::ContractStatus::ExpiryHalt,
            }
        )
        .await
    );
    let account = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string())
        .unwrap()
        .account(7, asset_id("USD"))
        .await
        .unwrap();
    assert_eq!(account.available, Fixed::from_units(80_000));
    assert_eq!(account.held, Fixed::from_units(20_000));

    let ledger = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let dead_engine = || EngineTarget {
        http_addr: "127.0.0.1:1".to_string(),
        engine_id: 1,
    };
    let mut dispatcher = OptionDispatcher::new(
        ledger.clone(),
        HashMap::from([(1, dead_engine()), (2, dead_engine())]),
        128,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_await_pending(Duration::ZERO);
    // Remove contract 1's target from the dispatcher (its engine cluster is
    // gone); only target 2 remains configured.
    dispatcher
        .set_targets(HashMap::from([(2, dead_engine())]))
        .unwrap();
    dispatcher.tick().await;

    let cancelled: matchengine_options_ledger::types::OrderView =
        read(&mut admin, "order:30").await;
    assert_eq!(
        cancelled.order.state,
        matchengine_options_ledger::types::OrderState::Cancelled
    );
    assert!(!cancelled.order.cancel_pending);
    assert_eq!(
        cancelled.cancel,
        Some(matchengine_options_ledger::types::OutboxState::Done)
    );
    let rejected: matchengine_options_ledger::types::OrderView = read(&mut admin, "order:40").await;
    assert_eq!(
        rejected.order.state,
        matchengine_options_ledger::types::OrderState::Rejected
    );
    assert_eq!(
        rejected.submit,
        matchengine_options_ledger::types::OutboxState::Done
    );
    let account = ledger.account(7, asset_id("USD")).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(100_000));
    assert_eq!(account.held, Fixed::ZERO);
    let stats = ledger.read_json("stats").await.unwrap();
    assert_eq!(stats["pending_outbox"], serde_json::json!(0));
    let dispatch_stats = dispatcher.stats();
    assert_eq!(dispatch_stats.cancelled, 1);
    assert_eq!(dispatch_stats.rejected, 1);
    assert_eq!(dispatch_stats.failures, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_advances_close_only_halt_and_settlement_across_restarts() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await,
        OptionOutcome::RiskPolicy { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(matches!(
            submit(
                &mut admin,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                }
            )
            .await,
            OptionOutcome::Applied { .. }
        ));
    }

    // One long and one short, fully filled.
    assert!(matches!(
        submit(&mut admin, place(10, 7, OrderSide::Buy, 12)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(&mut admin, place(20, 8, OrderSide::Sell, 22)).await,
        OptionOutcome::Intent { .. }
    ));
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit_ok(
                &mut admin,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await
        );
    }
    let fill = OptionEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill]),
            }
        )
        .await
    );

    // A working order must be cancelled before settlement. The test applies
    // the terminal cancel directly because no dispatcher runs here.
    assert!(matches!(
        submit(&mut admin, place_at(30, 7, OrderSide::Buy, 32, 99)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 30,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await,
        OptionOutcome::Bound { .. }
    ));

    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();

    // Restart between every phase: each worker reads replicated state only.
    let mut first = worker(&client);
    let stats = first.tick(NOW + 6_000).await.unwrap();
    assert_eq!(stats.phase, "close_only");
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::CloseOnly
    );
    drop(first);
    let mut still_close_only = worker(&client);
    let stats = still_close_only.tick(NOW + 7_000).await.unwrap();
    assert_eq!(stats.phase, "close_only");
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::CloseOnly
    );
    drop(still_close_only);

    let mut second = worker(&client);
    let stats = second.tick(NOW + 10_000).await.unwrap();
    assert_eq!(stats.phase, "halting_orders");
    assert_eq!(stats.open_orders_cancelled, 1);
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::ExpiryHalt
    );
    drop(second);

    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::CancelOptionOrder { order_id: 30 }
        )
        .await,
        OptionOutcome::Applied { .. } | OptionOutcome::Intent { .. }
    ));
    let mut after_cancel = worker(&client);
    let stats = after_cancel.tick(NOW + 10_000).await.unwrap();
    assert_eq!(stats.phase, "awaiting_settlement_window");
    drop(after_cancel);

    let mut third = worker(&client);
    let stats = third.tick(NOW + 30_000).await.unwrap();
    assert!(stats.done);
    assert_eq!(stats.phase, "settled");
    assert_eq!(stats.settlement_price, Some(Fixed::from_units(600)));
    drop(third);

    // ITM call intrinsic = (600 - 500) × 100 = 10,000 per contract.
    let long: Option<matchengine_options_ledger::types::OptionPositionView> =
        read(&mut admin, "position:7:1").await;
    assert!(long.is_none());
    let short: Option<matchengine_options_ledger::types::OptionPositionView> =
        read(&mut admin, "position:8:1").await;
    assert!(short.is_none());
    assert_eq!(
        read::<matchengine_options_ledger::types::AccountView>(
            &mut admin,
            &format!("account:7:{}", asset_id("USD"))
        )
        .await
        .available,
        Fixed::from_units(100_000)
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::AccountView>(
            &mut admin,
            &format!("account:8:{}", asset_id("USD"))
        )
        .await
        .available,
        Fixed::from_units(100_000)
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::OptionSettlement>(&mut admin, "settlement:1:7")
            .await
            .value,
        Fixed::from_units(10_000)
    );
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );

    // A restart after settlement cannot settle twice: the terminal status is
    // recognized without submitting another settlement page.
    let mut fourth = worker(&client);
    let stats = fourth.tick(NOW + 60_000).await.unwrap();
    assert!(stats.done);
    assert_eq!(stats.pages_settled, 0);
    assert_eq!(
        read::<matchengine_options_ledger::types::OptionSettlement>(&mut admin, "settlement:1:7")
            .await
            .value,
        Fixed::from_units(10_000)
    );

    let _ = state_machine;
    let _ = raft;
    api.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_quorum_settles_from_file_sources_with_evidence() {
    let (dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await,
        OptionOutcome::RiskPolicy { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(matches!(
            submit(
                &mut admin,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                }
            )
            .await,
            OptionOutcome::Applied { .. }
        ));
    }
    assert!(matches!(
        submit(&mut admin, place(10, 7, OrderSide::Buy, 12)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(&mut admin, place(20, 8, OrderSide::Sell, 22)).await,
        OptionOutcome::Intent { .. }
    ));
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(
            submit_ok(
                &mut admin,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await
        );
    }
    let fill = OptionEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill]),
            }
        )
        .await
    );

    // Three files: two agree near 600.5 and the 800 outlier is dropped by the
    // 50 bps quorum. The worker fetches the files only at settlement. Keep the
    // paths short so the 240-character evidence still carries the quorum.
    let source_names = ["a", "b", "c"].map(|suffix| {
        std::env::temp_dir().join(format!("optq-{}-{suffix}.json", std::process::id()))
    });
    for (path, price) in source_names.iter().zip(["600", "601", "800"]) {
        std::fs::write(path, format!(r#"{{"price":"{price}","ts_ms":0}}"#)).unwrap();
    }
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let mut worker = ExpiryWorker::new(
        client,
        ExpiryConfig {
            contract: 1,
            open_ts: 0,
            cutoff_before_last_trade_ms: 5_000,
            settlement_delay_ms: 0,
            delist_after_ms: 0,
            max_positions: 100,
            min_sources: 2,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            page_limit: 128,
            admin_close: false,
            admin_close_price: String::new(),
        },
        source_names
            .iter()
            .map(|path| SettlementSource::File(path.clone()))
            .collect(),
    )
    .unwrap();
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "close_only");
    assert_eq!(worker.tick(NOW + 10_000).await.unwrap().phase, "halted");
    assert_eq!(
        worker.tick(NOW + 10_000).await.unwrap().phase,
        "awaiting_settlement_window"
    );
    let stats = worker.tick(NOW + 30_000).await.unwrap();
    assert!(stats.done);
    assert_eq!(stats.phase, "settled");
    assert_eq!(stats.settlement_price, Some(Fixed::from(600.5)));

    let record: matchengine_options_ledger::types::ExpirySettlement =
        read(&mut admin, "settlement:1").await;
    assert_eq!(record.settlement_price, Fixed::from(600.5));
    assert!(
        record.evidence.contains("quorum_bps=50"),
        "{}",
        record.evidence
    );
    assert!(
        record.evidence.contains("sources=file:"),
        "{}",
        record.evidence
    );
    let long: matchengine_options_ledger::types::OptionSettlement =
        read(&mut admin, "settlement:1:7").await;
    assert_eq!(long.intrinsic, Fixed::from(100.5));
    assert_eq!(long.value, Fixed::from(10_050));
    assert_eq!(long.shortfall, Fixed::ZERO);
    let short: matchengine_options_ledger::types::OptionSettlement =
        read(&mut admin, "settlement:1:8").await;
    assert_eq!(short.value, Fixed::from(10_050));
    assert_eq!(short.shortfall, Fixed::ZERO);
    assert_eq!(
        read::<matchengine_options_ledger::types::AccountView>(
            &mut admin,
            &format!("account:7:{}", asset_id("USD"))
        )
        .await
        .available,
        Fixed::from_units(100_050)
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::AccountView>(
            &mut admin,
            &format!("account:8:{}", asset_id("USD"))
        )
        .await
        .available,
        Fixed::from_units(99_950)
    );

    let _ = state_machine;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    for path in &source_names {
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_rejects_unhealthy_http_sources_then_settles_from_quorum() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;

    // One source fails HTTP, one is malformed, and one is stale. All fail the
    // freshness/parse gates before quorum, so the worker must not invent a
    // settlement price.
    let first = source_reply(503, "unavailable");
    let second = source_reply(200, "not-json");
    let stale = source_reply(200, format!(r#"{{"price":"600","tsMs":{NOW}}}"#));
    let replies = Arc::new(vec![first.clone(), second.clone(), stale.clone()]);
    let app = Router::new()
        .route("/source/{index}", get(mock_settlement_source))
        .with_state(MockSources {
            replies: replies.clone(),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let config = ExpiryConfig {
        contract: 1,
        open_ts: 0,
        cutoff_before_last_trade_ms: 5_000,
        settlement_delay_ms: 0,
        delist_after_ms: 0,
        max_positions: 100,
        min_sources: 2,
        quorum_bps: 50.0,
        max_source_age_ms: 5_000,
        page_limit: 128,
        admin_close: false,
        admin_close_price: String::new(),
    };
    let mut worker = ExpiryWorker::new(
        client.clone(),
        config.clone(),
        (0..3)
            .map(|index| SettlementSource::Http(format!("http://{address}/source/{index}")))
            .collect(),
    )
    .unwrap();
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "close_only");
    assert_eq!(worker.tick(NOW + 10_000).await.unwrap().phase, "halted");
    assert_eq!(
        worker.tick(NOW + 10_000).await.unwrap().phase,
        "awaiting_settlement_window"
    );
    let failed = worker.tick(NOW + 30_000).await;
    assert!(failed.is_err(), "unhealthy sources must fail closed");
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::ExpiryHalt
    );
    assert!(
        read::<Option<matchengine_options_ledger::types::ExpirySettlement>>(
            &mut admin,
            "settlement:1"
        )
        .await
        .is_none()
    );
    assert!(
        read::<Option<matchengine_options_ledger::types::OptionPositionView>>(
            &mut admin,
            "position:7:1"
        )
        .await
        .is_some()
    );

    // Two agreeing fresh sources survive an outlier via the quorum band.
    let fresh_ts = NOW + 30_000;
    set_source_reply(
        &first,
        200,
        format!(r#"{{"price":"600","tsMs":{fresh_ts}}}"#),
    );
    set_source_reply(
        &second,
        200,
        format!(r#"{{"price":"600","tsMs":{fresh_ts}}}"#),
    );
    set_source_reply(
        &stale,
        200,
        format!(r#"{{"price":"800","tsMs":{fresh_ts}}}"#),
    );
    let settled = worker.tick(NOW + 30_000).await.unwrap();
    assert!(settled.done);
    assert_eq!(settled.phase, "settled");
    assert_eq!(settled.pages_settled, 1);
    assert_eq!(settled.settlement_price, Some(Fixed::from_units(600)));

    let record: matchengine_options_ledger::types::ExpirySettlement =
        read(&mut admin, "settlement:1").await;
    assert_eq!(record.settlement_price, Fixed::from_units(600));
    assert!(
        record.evidence.contains("quorum_bps=50"),
        "{}",
        record.evidence
    );
    assert!(
        record.evidence.contains("sources=http:"),
        "{}",
        record.evidence
    );
    assert!(
        read::<Option<matchengine_options_ledger::types::OptionPositionView>>(
            &mut admin,
            "position:7:1"
        )
        .await
        .is_none()
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::OptionSettlement>(&mut admin, "settlement:1:7")
            .await
            .value,
        Fixed::from_units(10_000)
    );
    assert_eq!(
        read::<OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );

    // A restarted worker adopts the replicated settlement without re-pricing.
    let mut restarted = ExpiryWorker::new(
        client,
        config,
        vec![SettlementSource::Static(Fixed::from_units(700))],
    )
    .unwrap();
    let adopted = restarted.tick(NOW + 31_000).await.unwrap();
    assert!(adopted.done);
    assert_eq!(adopted.pages_settled, 0);
    assert_eq!(adopted.settlement_price, Some(Fixed::from_units(600)));
    assert_eq!(
        read::<matchengine_options_ledger::types::ExpirySettlement>(&mut admin, "settlement:1")
            .await
            .settlement_price,
        Fixed::from_units(600)
    );

    server.abort();
    let _ = state_machine;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_delists_and_adopts_the_replicated_price() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let config = ExpiryConfig {
        contract: 1,
        open_ts: 0,
        cutoff_before_last_trade_ms: 5_000,
        settlement_delay_ms: 0,
        delist_after_ms: 1_000,
        max_positions: 100,
        min_sources: 1,
        quorum_bps: 50.0,
        max_source_age_ms: 5_000,
        page_limit: 128,
        admin_close: false,
        admin_close_price: String::new(),
    };
    let mut first = ExpiryWorker::new(
        client.clone(),
        config.clone(),
        vec![SettlementSource::Static(Fixed::from_units(600))],
    )
    .unwrap();
    assert_eq!(first.tick(NOW + 6_000).await.unwrap().phase, "close_only");
    assert_eq!(first.tick(NOW + 10_000).await.unwrap().phase, "halted");
    assert_eq!(
        first.tick(NOW + 10_000).await.unwrap().phase,
        "awaiting_settlement_window"
    );
    let settled = first.tick(NOW + 30_000).await.unwrap();
    assert!(settled.done);
    assert_eq!(settled.phase, "settled");

    // A second replica has a different source price but must adopt the
    // replicated settlement instead of writing a second price.
    let mut second = ExpiryWorker::new(
        client,
        config,
        vec![SettlementSource::Static(Fixed::from_units(700))],
    )
    .unwrap();
    let adopted = second.tick(NOW + 30_000).await.unwrap();
    assert!(adopted.done);
    assert_eq!(adopted.settlement_price, Some(Fixed::from_units(600)));
    let record: matchengine_options_ledger::types::ExpirySettlement =
        read(&mut admin, "settlement:1").await;
    assert_eq!(record.settlement_price, Fixed::from_units(600));

    let delisted = first.tick(NOW + 31_000).await.unwrap();
    assert!(delisted.done);
    assert_eq!(delisted.phase, "delisted");
    assert_eq!(
        read::<matchengine_options_ledger::types::OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::Delisted
    );
    assert_eq!(
        read::<matchengine_options_ledger::types::ExpirySettlement>(&mut admin, "settlement:1")
            .await
            .settlement_price,
        Fixed::from_units(600)
    );

    let _ = state_machine;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_does_not_invent_a_price_without_a_fresh_source() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let source = std::env::temp_dir().join(format!("optq-missing-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&source);
    let mut worker = ExpiryWorker::new(
        client,
        ExpiryConfig {
            contract: 1,
            open_ts: 0,
            cutoff_before_last_trade_ms: 5_000,
            settlement_delay_ms: 0,
            delist_after_ms: 0,
            max_positions: 100,
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            page_limit: 128,
            admin_close: false,
            admin_close_price: String::new(),
        },
        vec![SettlementSource::File(source.clone())],
    )
    .unwrap();
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "close_only");
    assert_eq!(worker.tick(NOW + 10_000).await.unwrap().phase, "halted");
    assert_eq!(
        worker.tick(NOW + 10_000).await.unwrap().phase,
        "awaiting_settlement_window"
    );
    assert!(worker.tick(NOW + 30_000).await.is_err());
    assert_eq!(
        read::<matchengine_options_ledger::types::OptionContractSpec>(&mut admin, "contract:1")
            .await
            .status,
        matchengine_options_ledger::types::ContractStatus::ExpiryHalt
    );
    assert!(
        read::<Option<matchengine_options_ledger::types::ExpirySettlement>>(
            &mut admin,
            "settlement:1"
        )
        .await
        .is_none()
    );

    std::fs::write(&source, br#"{"price":"600","ts_ms":0}"#).unwrap();
    let settled = worker.tick(NOW + 30_000).await.unwrap();
    assert!(settled.done);
    assert_eq!(settled.settlement_price, Some(Fixed::from_units(600)));
    assert_eq!(
        read::<matchengine_options_ledger::types::ExpirySettlement>(&mut admin, "settlement:1")
            .await
            .settlement_price,
        Fixed::from_units(600)
    );

    let _ = std::fs::remove_file(&source);
    let _ = state_machine;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn risk_worker_skips_stale_marks_and_closes_the_short_once() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::ConfigureContract { spec: spec() }
        )
        .await,
        OptionOutcome::Configured { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskPolicy { policy: policy() }
        )
        .await,
        OptionOutcome::RiskPolicy { .. }
    ));
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(matches!(
            submit(
                &mut admin,
                OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: asset_id("USD"),
                    amount: Fixed::from_units(100_000),
                }
            )
            .await,
            OptionOutcome::Applied { .. }
        ));
    }
    assert!(matches!(
        submit(&mut admin, place(10, 7, OrderSide::Buy, 12)).await,
        OptionOutcome::Intent { .. }
    ));
    assert!(matches!(
        submit(&mut admin, place(20, 8, OrderSide::Sell, 22)).await,
        OptionOutcome::Intent { .. }
    ));
    for (order_id, sequence) in [(10, 1), (20, 2)] {
        assert!(matches!(
            submit(
                &mut admin,
                OptionCommand::BindOptionOrder {
                    order_id,
                    engine_id: 1,
                    engine_sequence: sequence,
                }
            )
            .await,
            OptionOutcome::Bound { .. }
        ));
    }
    let fill = OptionEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: OptionEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![fill]),
            }
        )
        .await
    );

    // The mark spike makes the short liquidatable; the checkpoint is fresh
    // only briefly, so a later tick skips and a fresh tick proposes once.
    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: OptionRiskCheckpoint {
                    underlying_id: asset_id("QQQ"),
                    underlying_price: Fixed::from_units(500),
                    epoch: 2,
                    ts_ms: NOW + 1_000,
                    marks: vec![OptionMark {
                        contract: 1,
                        mark: Fixed::from_units(2_000),
                        iv: Fixed::from_units(2) / Fixed::from_units(10),
                        stress_im_per_contract: Fixed::from_units(4_000_000),
                        stress_mm_per_contract: Fixed::from_units(3_000_000),
                    }],
                }
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));
    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let config = RiskConfig {
        contract: 1,
        page_limit: 16,
        max_decisions: 8,
        execution_bps: 0,
    };
    let mut stale_worker = RiskWorker::new(client.clone(), config.clone()).unwrap();
    let stats = stale_worker.tick(NOW + 10_000).await.unwrap();
    assert_eq!(stats.liquidated, 0);
    assert_eq!(stats.skipped, 1);

    let mut worker = RiskWorkerSet::new(
        client.clone(),
        RiskSetConfig {
            contracts: vec![2, 1],
            page_limit: 16,
            max_decisions: 8,
            execution_bps: 0,
        },
    )
    .unwrap();
    let stats = worker.tick(NOW + 2_000).await;
    assert_eq!(stats.contracts, 2);
    assert_eq!(stats.shorts, 1);
    assert_eq!(stats.liquidatable, 1);
    assert_eq!(stats.liquidated, 1);
    assert_eq!(
        stats.contract_errors, 1,
        "contract 2 is unknown; contract 1 still closes"
    );

    let short: Option<matchengine_options_ledger::types::OptionPositionView> =
        read(&mut admin, "position:8:1").await;
    assert!(short.is_none());
    let writer = read::<matchengine_options_ledger::types::AccountView>(
        &mut admin,
        &format!("account:8:{}", asset_id("USD")),
    )
    .await;
    assert_eq!(writer.available, Fixed::ZERO);
    assert_eq!(writer.held, Fixed::ZERO);
    let liquidations: Vec<matchengine_options_ledger::types::OptionLiquidation> =
        read(&mut admin, "liquidations:8:8").await;
    assert_eq!(liquidations.len(), 1);
    assert_eq!(liquidations[0].contracts, Fixed::from_units(1));
    assert_eq!(liquidations[0].shortfall, Fixed::from_units(90_000));
    assert_eq!(liquidations[0].insurance_draw, Fixed::ZERO);

    // A restart re-scans only open positions and never repeats the close.
    let mut restarted = RiskWorker::new(
        client,
        RiskConfig {
            contract: 1,
            page_limit: 16,
            max_decisions: 8,
            execution_bps: 0,
        },
    )
    .unwrap();
    let stats = restarted.tick(NOW + 2_000).await.unwrap();
    assert_eq!(stats.shorts, 0);
    assert_eq!(stats.liquidated, 0);
    assert_eq!(
        read::<matchengine_options_ledger::types::AccountView>(
            &mut admin,
            &format!("account:8:{}", asset_id("USD"))
        )
        .await
        .available,
        Fixed::ZERO
    );

    let _ = state_machine;
    let _ = raft;
    api.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn risk_worker_cancels_working_orders_before_liquidating() {
    let (_dir, raft, state_machine, api) = open().await;
    let mut admin =
        matchengine_options_ledger::api::pb::ledger_api_client::LedgerApiClient::connect(format!(
            "http://{}",
            api.addr
        ))
        .await
        .unwrap();
    seed_filled_contract(&mut admin).await;

    assert!(matches!(
        submit(
            &mut admin,
            OptionCommand::SetRiskCheckpoint {
                checkpoint: OptionRiskCheckpoint {
                    underlying_id: asset_id("QQQ"),
                    underlying_price: Fixed::from_units(500),
                    epoch: 2,
                    ts_ms: NOW + 1_000,
                    marks: vec![OptionMark {
                        contract: 1,
                        mark: Fixed::from_units(2_000),
                        iv: Fixed::from_units(2) / Fixed::from_units(10),
                        stress_im_per_contract: Fixed::from_units(4_000_000),
                        stress_mm_per_contract: Fixed::from_units(3_000_000),
                    }],
                }
            }
        )
        .await,
        OptionOutcome::RiskCheckpoint { .. }
    ));

    // A reduce-only buy is a legal close-only order, but it still blocks the
    // forced close until the risk worker cancels it and the ingestor retires
    // it.
    assert!(matches!(
        submit(
            &mut admin,
            place_reduce_only_at(40, 8, OrderSide::Buy, 42, 100, 2, NOW + 1_000)
        )
        .await,
        OptionOutcome::Intent { .. } | OptionOutcome::Applied { .. }
    ));
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::BindOptionOrder {
                order_id: 40,
                engine_id: 1,
                engine_sequence: 3,
            }
        )
        .await
    );

    let client = OptionLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let config = RiskConfig {
        contract: 1,
        page_limit: 16,
        max_decisions: 8,
        execution_bps: 0,
    };
    let mut worker = RiskWorker::new(client.clone(), config.clone()).unwrap();
    let first = worker.tick(NOW + 2_000).await.unwrap();
    assert_eq!(first.shorts, 1);
    assert_eq!(first.liquidatable, 1);
    assert_eq!(first.cancelled, 1);
    assert_eq!(first.liquidated, 0);

    let cancelled = OptionEvent {
        event_id: EventId {
            log_index: 2,
            ordinal: 0,
        },
        kind: OptionEventKind::Cancelled,
        order_sequence: 3,
        counterparty_sequence: None,
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    assert!(
        submit_ok(
            &mut admin,
            OptionCommand::ApplyOptionEvents {
                target: 1,
                engine_id: 1,
                events: Arc::new(vec![cancelled]),
            }
        )
        .await
    );

    let second = worker.tick(NOW + 2_000).await.unwrap();
    assert_eq!(second.shorts, 1);
    assert_eq!(second.liquidatable, 1);
    assert_eq!(second.liquidated, 1);
    assert!(
        read::<Option<matchengine_options_ledger::types::OptionPositionView>>(
            &mut admin,
            "position:8:1"
        )
        .await
        .is_none()
    );
    let liquidations: Vec<matchengine_options_ledger::types::OptionLiquidation> =
        read(&mut admin, "liquidations:8:8").await;
    assert_eq!(liquidations.len(), 1);
    assert_eq!(liquidations[0].contracts, Fixed::from_units(1));

    let _ = state_machine;
    let _ = raft;
    api.shutdown().await;
}
