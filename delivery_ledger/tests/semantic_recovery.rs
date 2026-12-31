//! Track B semantic and recovery assurance for the delivery ledger:
//! settlement-source faults, idempotent settlement, snapshot/restart and
//! replicated outbox leases.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use matchengine_delivery_ledger::DeliveryCommand;
use matchengine_delivery_ledger::DeliveryLogStore;
use matchengine_delivery_ledger::DeliveryRaft;
use matchengine_delivery_ledger::DeliveryStateMachine;
use matchengine_delivery_ledger::api;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::expiry::ExpiryConfig;
use matchengine_delivery_ledger::expiry::ExpiryWorker;
use matchengine_delivery_ledger::math;
use matchengine_delivery_ledger::network::NoopNetworkFactory;
use matchengine_delivery_ledger::types::ContractSpec;
use matchengine_delivery_ledger::types::DeliveryCommand as Command;
use matchengine_delivery_ledger::types::DeliveryContractStatus;
use matchengine_delivery_ledger::types::DeliveryContractType;
use matchengine_delivery_ledger::types::DeliveryEvent;
use matchengine_delivery_ledger::types::DeliveryEventKind;
use matchengine_delivery_ledger::types::DeliveryMarginTier;
use matchengine_delivery_ledger::types::DeliveryOutcome;
use matchengine_delivery_ledger::types::OrderSide;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use openraft::BasicNode;
use openraft::RaftSnapshotBuilder;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
const NOW: u64 = 1_800_000_000_000;

fn unique_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-delivery-{label}-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

struct Harness {
    dir: PathBuf,
    raft: DeliveryRaft,
    state_machine: DeliveryStateMachine,
    api: api::ApiHandle,
}

async fn open_at(dir: PathBuf) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        DeliveryLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = DeliveryStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "delivery-semantic-recovery-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    if state_machine.seq().await == 0 {
        let address = BTreeMap::from([(1, BasicNode::new("delivery-1"))]);
        raft.initialize(address).await.unwrap();
    }
    for _ in 0..300 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(raft.metrics().borrow_watched().current_leader, Some(1));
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

async fn open(label: &str) -> Harness {
    open_at(unique_dir(label)).await
}

impl Harness {
    fn client(&self) -> DeliveryLedgerClient {
        DeliveryLedgerClient::connect_lazy_uri(&format!("http://{}", self.api.addr)).unwrap()
    }

    async fn shutdown(self) {
        let Harness {
            dir,
            raft,
            state_machine,
            api,
        } = self;
        api.shutdown().await;
        raft.shutdown().await.unwrap();
        drop(state_machine);
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn spec(expiry_ts: u64) -> ContractSpec {
    ContractSpec {
        contract_id: 1,
        target: 1,
        symbol_id: 1,
        base_asset: 1,
        quote_asset: 2,
        contract_multiplier: Fixed::from_units(100),
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_position: Fixed::from_units(1_000_000),
        max_order: Fixed::from_units(1_000_000),
        max_leverage: 20,
        margin_tiers: vec![DeliveryMarginTier {
            max_notional_base: Fixed::from_units(1_000_000),
            max_leverage: 20,
            maintenance_margin_rate: "0.01".parse().unwrap(),
            maintenance_amount_base: Fixed::ZERO,
        }],
        liquidation_fee_rate: "0.01".parse().unwrap(),
        maker_fee_rate: "0.0005".parse().unwrap(),
        taker_fee_rate: "0.0005".parse().unwrap(),
        settlement_fee_rate: "0.0005".parse().unwrap(),
        price_band_bps: 500,
        insurance_pool: 1,
        max_mark_age_ms: 5_000,
        max_mark_deviation_bps: 500,
        // Callable window: cutoff at +2s, halt at +5s, request at +5s and
        // settlement at +25s (contract validation requires settlement_ts >=
        // expiry_ts).
        expiry_ts: expiry_ts + 20_000,
        last_trade_ts: expiry_ts + 5_000,
        settlement_ts: expiry_ts + 25_000,
        cutoff_before_expiry_ms: 18_000,
        settlement_window_ms: 60_000,
        min_settlement_samples: 3,
        settlement_sources: Vec::new(),
        delist_after_ms: 60_000,
        status: DeliveryContractStatus::Trading,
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

fn hold_for(spec: &ContractSpec, price: Fixed, volume: Fixed, leverage: u32) -> Fixed {
    let margin = spec.initial_margin(volume, price, leverage).unwrap();
    let fee = math::fee_base(
        volume,
        spec.contract_multiplier,
        price,
        spec.maker_fee_rate.max(spec.taker_fee_rate),
    )
    .unwrap();
    margin + fee
}

async fn seed_filled_position(client: &DeliveryLedgerClient, spec: &ContractSpec) {
    let configured = client
        .submit(&Command::ConfigureContract { spec: spec.clone() })
        .await
        .unwrap();
    assert!(matches!(
        configured.outcome,
        DeliveryOutcome::Configured { .. }
    ));
    for (user, transfer_id) in [(7u64, 1u128), (8u64, 2u128)] {
        let credited = client
            .credit_collateral(
                transfer_id,
                user,
                spec.base_asset,
                Fixed::from_units(1_000_000),
            )
            .await
            .unwrap();
        assert!(credited.is_ok(), "{:?}", credited.outcome);
    }
    let price = Fixed::from_units(10_000);
    let volume = Fixed::from_units(10);
    let leverage = 10;
    let hold = hold_for(spec, price, volume, leverage);
    for (order_id, user, side) in [
        (10u128, 7u64, OrderSide::Buy),
        (20u128, 8u64, OrderSide::Sell),
    ] {
        let placed = client
            .submit(&Command::PlaceDeliveryIntent {
                order_id,
                client_key: order_id,
                user,
                contract: 1,
                side,
                price,
                volume,
                leverage,
                reduce_only: false,
                hold_id: order_id,
                hold_amount: hold,
                engine_order: engine_order(side, price, volume),
            })
            .await
            .unwrap();
        assert!(
            matches!(placed.outcome, DeliveryOutcome::Intent { .. }),
            "{:?}",
            placed.outcome
        );
    }
    assert!(client.bind(10, 1, 1).await.unwrap().is_ok());
    assert!(client.bind(20, 1, 2).await.unwrap().is_ok());
    let fill = DeliveryEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: DeliveryEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        previous_sequence: None,
        side: OrderSide::Buy,
        price,
        volume,
        notional: Fixed::ZERO,
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    let applied = client
        .apply_events(1, 1, Arc::new(vec![fill]))
        .await
        .unwrap();
    assert!(applied.is_ok(), "{:?}", applied.outcome);
    assert!(client.position(7, 1).await.unwrap().is_some());
    assert!(client.position(8, 1).await.unwrap().is_some());
}

#[derive(Clone)]
struct MockSettlementReply {
    status: u16,
    body: String,
}

type SharedReply = Arc<Mutex<MockSettlementReply>>;

async fn mock_settlement(State(reply): State<SharedReply>) -> Response {
    let reply = reply.lock().unwrap().clone();
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(CONTENT_TYPE, "application/json")], reply.body).into_response()
}

fn mock_reply(status: u16, body: String) -> SharedReply {
    Arc::new(Mutex::new(MockSettlementReply { status, body }))
}

fn set_reply(reply: &SharedReply, status: u16, body: impl Into<String>) {
    *reply.lock().unwrap() = MockSettlementReply {
        status,
        body: body.into(),
    };
}

async fn spawn_mock_mark(reply: SharedReply) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/settlement/{contract}", get(mock_settlement))
        .with_state(reply);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (address, server)
}

fn settlement_json(
    price: &str,
    sample_count: u32,
    healthy: bool,
    window_start_ms: u64,
    window_end_ms: u64,
) -> String {
    serde_json::json!({
        "contract": 1,
        "price": price,
        "average": price,
        "sampleCount": sample_count,
        "windowStartMs": window_start_ms,
        "windowEndMs": window_end_ms,
        "healthy": healthy,
        "ready": healthy,
        "evidence": "window_samples=3;window_ms=60000",
        "sources": ["mock"],
        "minSamples": 3,
        "windowMs": 60000
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_fails_closed_on_mark_faults_then_settles_once() {
    let harness = open("expiry-fault").await;
    let client = harness.client();
    let spec = spec(NOW);
    seed_filled_position(&client, &spec).await;

    let reply = mock_reply(503, "unavailable".to_string());
    let (mark_addr, server) = spawn_mock_mark(reply.clone()).await;
    let config = ExpiryConfig {
        contract: 1,
        mark_addr: Some(format!("http://{mark_addr}")),
        settlement_price: None,
        admin_close: false,
        admin_close_price: None,
        settlement_window_ms: 60_000,
        settlement_samples: 3,
        max_positions: 10,
        page_limit: 128,
        cancel_grace_ms: 1_000,
    };
    let mut worker = ExpiryWorker::new(client.clone(), config.clone()).unwrap();
    assert_eq!(worker.tick(NOW + 3_000).await.unwrap().phase, "close_only");
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "halted");

    // HTTP failure fails closed: no settlement record, contract stays halted
    // and open positions are untouched.
    let error = worker.tick(NOW + 26_000).await.unwrap_err();
    assert!(error.to_string().contains("unavailable"), "{error}");
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        DeliveryContractStatus::ExpiryHalt
    );
    assert!(client.settlement(1).await.unwrap().is_none());
    assert!(client.position(7, 1).await.unwrap().is_some());

    // Decodable but unhealthy / under-sampled windows are also rejected.
    set_reply(
        &reply,
        200,
        settlement_json("10500", 2, false, NOW + 25_000, NOW + 26_000),
    );
    assert!(worker.tick(NOW + 26_000).await.is_err());
    assert!(client.settlement(1).await.unwrap().is_none());

    // A healthy quorum window recovers and settles exactly once.
    set_reply(
        &reply,
        200,
        settlement_json("10500", 3, true, NOW + 25_000, NOW + 26_000),
    );
    let settled = worker.tick(NOW + 26_000).await.unwrap();
    assert!(settled.done);
    assert_eq!(settled.phase, "settled");
    assert_eq!(settled.pages_settled, 1);
    assert_eq!(settled.settlement_price, Some(Fixed::from_units(10_500)));

    let record = client.settlement(1).await.unwrap().unwrap();
    assert_eq!(record.settlement_price, Fixed::from_units(10_500));
    assert_eq!(record.sample_count, 3);
    assert_eq!(record.window_start_ms, NOW + 25_000);
    assert_eq!(record.window_end_ms, NOW + 26_000);
    let records = client.settlement_records(1, 10).await.unwrap();
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .all(|row| row.settlement_price == Fixed::from_units(10_500))
    );
    assert!(client.position(7, 1).await.unwrap().is_none());
    assert!(client.position(8, 1).await.unwrap().is_none());
    assert_eq!(
        client.contract(1).await.unwrap().unwrap().status,
        DeliveryContractStatus::Settled
    );
    harness
        .state_machine
        .state()
        .await
        .validate()
        .expect("settled state invariants");

    // A restarted worker adopts the replicated settlement even if its own
    // mark source now returns a different price; it never submits a second
    // settlement page.
    set_reply(
        &reply,
        200,
        settlement_json("9999", 3, true, NOW + 25_000, NOW + 26_000),
    );
    let mut restarted = ExpiryWorker::new(client.clone(), config).unwrap();
    let adopted = restarted.tick(NOW + 27_000).await.unwrap();
    assert!(adopted.done);
    assert_eq!(adopted.phase, "settled");
    assert_eq!(adopted.pages_settled, 0);
    assert_eq!(adopted.settlement_price, Some(Fixed::from_units(10_500)));
    assert_eq!(
        client
            .settlement(1)
            .await
            .unwrap()
            .unwrap()
            .settlement_price,
        Fixed::from_units(10_500)
    );

    server.abort();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_worker_uses_static_fallback_only_when_mark_source_fails() {
    let harness = open("expiry-fallback").await;
    let client = harness.client();
    let spec = spec(NOW);
    let configured = client
        .submit(&DeliveryCommand::ConfigureContract { spec: spec.clone() })
        .await
        .unwrap();
    assert!(matches!(
        configured.outcome,
        DeliveryOutcome::Configured { .. }
    ));

    let reply = mock_reply(500, "down".to_string());
    let (mark_addr, server) = spawn_mock_mark(reply).await;
    let mut worker = ExpiryWorker::new(
        client.clone(),
        ExpiryConfig {
            contract: 1,
            mark_addr: Some(format!("http://{mark_addr}")),
            settlement_price: Some(Fixed::from_units(12_000)),
            admin_close: false,
            admin_close_price: None,
            settlement_window_ms: 60_000,
            settlement_samples: 3,
            max_positions: 10,
            page_limit: 128,
            cancel_grace_ms: 1_000,
        },
    )
    .unwrap();
    assert_eq!(worker.tick(NOW + 3_000).await.unwrap().phase, "close_only");
    assert_eq!(worker.tick(NOW + 6_000).await.unwrap().phase, "halted");
    let stats = worker.tick(NOW + 26_000).await.unwrap();
    assert!(stats.done);
    assert_eq!(stats.phase, "settled");
    assert_eq!(stats.settlement_price, Some(Fixed::from_units(12_000)));
    let record = client.settlement(1).await.unwrap().unwrap();
    assert_eq!(record.settlement_price, Fixed::from_units(12_000));
    assert!(
        record.evidence.contains("static_settlement_fallback"),
        "{}",
        record.evidence
    );
    assert!(record.sample_count >= spec.min_settlement_samples);

    server.abort();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_restart_preserves_outbox_lease_and_prevents_duplicate_claim() {
    let dir = unique_dir("snapshot-lease");
    let harness = open_at(dir.clone()).await;
    let client = harness.client();
    let spec = spec(NOW);
    let configured = client
        .submit(&DeliveryCommand::ConfigureContract { spec: spec.clone() })
        .await
        .unwrap();
    assert!(matches!(
        configured.outcome,
        DeliveryOutcome::Configured { .. }
    ));
    let credited = client
        .credit_collateral(1, 7, spec.base_asset, Fixed::from_units(1_000))
        .await
        .unwrap();
    assert!(credited.is_ok());
    let price = Fixed::from_units(10_000);
    let volume = Fixed::from_units(1);
    let hold = hold_for(&spec, price, volume, 10);
    let placed = client
        .submit(&Command::PlaceDeliveryIntent {
            order_id: 10,
            client_key: 10,
            user: 7,
            contract: 1,
            side: OrderSide::Buy,
            price,
            volume,
            leverage: 10,
            reduce_only: false,
            hold_id: 10,
            hold_amount: hold,
            engine_order: engine_order(OrderSide::Buy, price, volume),
        })
        .await
        .unwrap();
    assert!(matches!(placed.outcome, DeliveryOutcome::Intent { .. }));

    let claimed = client
        .claim_outbox(11, 1_000, 5_000, 10, &[])
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].order_id, 10);
    assert!(
        client
            .claim_outbox(12, 1_100, 5_000, 10, &[])
            .await
            .unwrap()
            .is_empty(),
        "an active lease must be exclusive before restart"
    );
    // Persist a snapshot containing the active outbox lease, then shut down
    // and reopen the same data directory.
    let mut snapshotter = harness.state_machine.clone();
    snapshotter.build_snapshot().await.unwrap();
    assert_eq!(
        client
            .claim_outbox(11, 1_200, 5_000, 10, &[])
            .await
            .unwrap()
            .len(),
        1,
        "same-worker renewal must remain claimable"
    );
    let pre_restart_digest = harness.state_machine.state_digest().await;

    let Harness {
        dir,
        raft,
        state_machine,
        api,
    } = harness;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    drop(state_machine);

    let restarted = open_at(dir).await;
    assert_eq!(
        restarted.state_machine.state_digest().await.hash,
        pre_restart_digest.hash
    );
    let client = restarted.client();
    assert!(
        client
            .claim_outbox(12, 1_300, 5_000, 10, &[])
            .await
            .unwrap()
            .is_empty(),
        "snapshot restart must preserve the active lease"
    );
    let reclaimed = client
        .claim_outbox(12, 6_200, 5_000, 10, &[])
        .await
        .unwrap();
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].order_id, 10);
    assert_eq!(reclaimed[0].attempts, 2);
    restarted.shutdown().await;
}
