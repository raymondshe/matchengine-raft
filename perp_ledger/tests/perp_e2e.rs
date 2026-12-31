use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_perp_ledger::PerpCommand;
use matchengine_perp_ledger::PerpLogStore;
use matchengine_perp_ledger::PerpRaft;
use matchengine_perp_ledger::PerpStateMachine;
use matchengine_perp_ledger::api;
use matchengine_perp_ledger::api::pb::OutboxClaimRequest;
use matchengine_perp_ledger::api::pb::ReadRequest;
use matchengine_perp_ledger::api::pb::SubmitRequest;
use matchengine_perp_ledger::api::pb::ledger_api_client::LedgerApiClient;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::MarkPoint;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::wire;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::RaftSnapshotBuilder;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Harness {
    dir: PathBuf,
    raft: PerpRaft,
    state_machine: PerpStateMachine,
    api: api::ApiHandle,
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-perp-ledger-{}-{stamp}-{counter}",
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
        PerpLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-ledger-test".to_string(),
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
        raft.initialize(BTreeMap::from([(1, BasicNode::new("perp-1"))]))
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
        "perp ledger did not elect itself"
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
    command: PerpCommand,
) -> matchengine_perp_ledger::PerpResponse {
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

async fn read_json(
    client: &mut LedgerApiClient<tonic::transport::Channel>,
    key: &str,
) -> serde_json::Value {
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
        funding_notional: matchengine_perp_ledger::types::FundingNotional::Mark,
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

fn place(order_id: u128, user: u64, side: OrderSide, hold_id: u128) -> PerpCommand {
    PerpCommand::PlacePerpIntent {
        order_id,
        client_key: order_id,
        user,
        instrument: 1,
        side,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id,
        hold_amount: Fixed::from_units(10),
        engine_order: {
            let mut order = matchengine_raft::order_book::Order::new(
                match side {
                    OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                    OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
                },
                Fixed::from_units(100),
                Fixed::from_units(1),
                0,
            );
            order.symbol_id = 1;
            order
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn perp_ledger_commits_collateral_intent_fill_and_reads_position() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();

    assert!(
        submit(
            &mut client,
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::SetMarkCheckpoint {
                epoch: 1,
                marks: vec![(
                    1,
                    MarkPoint {
                        index: Fixed::from_units(100),
                        mark: Fixed::from_units(100),
                        timestamp_ms: 1,
                    },
                )],
            },
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        let response = submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await;
        assert!(response.is_ok(), "{response:?}");
    }
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22))
            .await
            .is_ok()
    );
    // Read keys serialize u128 ids as strings; serde_json::Value cannot hold
    // a full-width u128 number.
    let outbox = read_json(&mut client, "outbox:10").await;
    let outbox = outbox.as_array().expect("outbox array");
    assert_eq!(outbox.len(), 2);
    assert!(outbox.iter().all(|record| record["order_id"].is_string()));
    assert!(outbox.iter().any(|record| record["order_id"] == "10"));
    let claim = |worker: u64, now_ms: u64| {
        let mut client = client.clone();
        async move {
            let response = client
                .claim_outbox(OutboxClaimRequest {
                    worker,
                    now_ms,
                    lease_ms: 500,
                    limit: 10,
                    targets: vec![],
                })
                .await
                .unwrap()
                .into_inner();
            wire::decode_value::<Vec<matchengine_perp_ledger::types::OutboxRecord>>(
                &response.payload,
            )
            .unwrap()
        }
    };
    let first = claim(99, 1_000).await;
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|record| record.attempts == 0));
    assert!(claim(7, 1_200).await.is_empty());
    let expired = claim(7, 1_500).await;
    assert_eq!(expired.len(), 2);
    assert!(expired.iter().all(|record| record.attempts == 1));

    assert!(
        submit(
            &mut client,
            PerpCommand::BindPerpOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
                cell: 0,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::BindPerpOrder {
                order_id: 20,
                engine_id: 1,
                engine_sequence: 2,
                cell: 0,
            },
        )
        .await
        .is_ok()
    );
    let binding = read_json(&mut client, "binding:1:1").await;
    assert_eq!(binding["order_id"], "10");
    assert_eq!(binding["user"], 7);
    let bindings = read_json(&mut client, "bindings:0:10").await;
    let bindings = bindings.as_array().expect("bindings array");
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0]["order_id"], "10");
    let page = read_json(&mut client, "bindings_page:0:10").await;
    assert_eq!(page["bindings"][1]["order_id"], "20");
    // The client decodes the JSON-safe views back into u128 order ids.
    let ledger_client =
        PerpLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    let resolved = ledger_client.binding(1, 1).await.unwrap().unwrap();
    assert_eq!(resolved.order_id, 10);
    assert_eq!(ledger_client.bindings_since(0, 10).await.unwrap().len(), 2);
    let page = ledger_client.binding_page(0, 10).await.unwrap();
    assert_eq!(page.bindings.len(), 2);
    assert_eq!(page.bindings[1].order_id, 20);

    let fill = PerpEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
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
    let response = submit(
        &mut client,
        PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: std::sync::Arc::new(vec![fill]),
        },
    )
    .await;
    assert!(response.is_ok(), "{response:?}");

    let account = read_json(&mut client, "account:7:2").await;
    assert_eq!(account["available"], serde_json::json!("990"));
    assert_eq!(account["held"], serde_json::json!("10"));

    let position = read_json(&mut client, "position:7:1").await;
    assert_eq!(position["position"]["size"], serde_json::json!("1"));
    assert_eq!(
        position["position"]["entry_price"],
        serde_json::json!("100")
    );

    let positions = read_json(&mut client, "positions:8").await;
    assert_eq!(positions[0]["position"]["size"], serde_json::json!("-1"));

    let mark = read_json(&mut client, "mark:1").await;
    assert_eq!(mark["mark"], serde_json::json!("100"));

    let risk = read_json(&mut client, "risk:7:1:95").await;
    assert_eq!(risk["user"], serde_json::json!(7));
    assert_eq!(risk["size"], serde_json::json!("1"));
    assert_eq!(risk["margin"], serde_json::json!("10"));
    assert!(
        risk["liquidation_price"]
            .as_str()
            .unwrap()
            .starts_with("90.909"),
        "{risk}"
    );

    let instrument_risk = read_json(&mut client, "instrument_risk:1").await;
    assert_eq!(instrument_risk["open_interest"], serde_json::json!("2"));
    assert_eq!(instrument_risk["positions"], serde_json::json!(2));
    assert_eq!(
        instrument_risk["insurance"]["balance"],
        serde_json::json!("0")
    );
    assert_eq!(instrument_risk["funding"]["index"], serde_json::json!("0"));

    let candidates = read_json(&mut client, "liquidations:1:90:10").await;
    assert!(candidates.is_array(), "{candidates}");
    assert_eq!(candidates.as_array().unwrap().len(), 1);
    assert_eq!(candidates[0]["user"], serde_json::json!(7));

    // Chunked funding settlement moves the index into each position's basis.
    assert!(
        submit(
            &mut client,
            PerpCommand::BeginFundingSweep {
                instrument: 1,
                funding_epoch: 1,
                funding_index: Fixed::from_units(1),
                timestamp_ms: 2,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::SettleFundingChunk {
                instrument: 1,
                funding_epoch: 1,
                chunk_id: 1,
                funding_index: Fixed::from_units(1),
                max_positions: 10,
            },
        )
        .await
        .is_ok()
    );
    let sweep = read_json(&mut client, "funding_sweep:1:1").await;
    assert_eq!(sweep["settled"], serde_json::json!(2));
    assert_eq!(sweep["done"], serde_json::json!(true));
    let funding = read_json(&mut client, "funding:1").await;
    assert_eq!(funding["epoch"], serde_json::json!(1));
    assert_eq!(funding["index"], serde_json::json!("1"));
    // Funding is paid from/credited to isolated position margin, so the
    // account's available bucket is unchanged.
    let long_account = read_json(&mut client, "account:7:2").await;
    assert_eq!(long_account["available"], serde_json::json!("990"));
    assert_eq!(long_account["held"], serde_json::json!("9"));
    let short_account = read_json(&mut client, "account:8:2").await;
    assert_eq!(short_account["available"], serde_json::json!("990"));
    assert_eq!(short_account["held"], serde_json::json!("11"));
    let long_risk = read_json(&mut client, "risk:7:1").await;
    assert_eq!(long_risk["margin"], serde_json::json!("9"));
    let insurance = read_json(&mut client, "insurance:1").await;
    assert_eq!(insurance["balance"], serde_json::json!("0"));

    let outbox = read_json(&mut client, "outbox:10").await;
    assert!(outbox.is_array(), "{outbox}");
    let stats = read_json(&mut client, "stats").await;
    assert_eq!(stats["outbox_leases"], serde_json::json!(0));

    // Persist a snapshot and prove a fresh state machine opens it with the
    // same collateral, positions, mark and funding state. Snapshot v5.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = PerpStateMachine::open(harness.dir.join("snapshot")).unwrap();
    let reopened_position = reopened.position_view(7, 1).await.unwrap();
    assert_eq!(reopened_position.position.size, Fixed::from_units(1));
    assert_eq!(reopened_position.position.margin, Fixed::from_units(9));
    assert_eq!(
        reopened_position.position.funding_index,
        Fixed::from_units(1)
    );
    assert_eq!(
        reopened.account_view(7, 2).await.available,
        Fixed::from_units(990)
    );
    assert_eq!(reopened.account_view(7, 2).await.held, Fixed::from_units(9));
    assert_eq!(
        reopened.mark_view(1).await.unwrap().mark,
        Fixed::from_units(100)
    );
    assert_eq!(
        reopened.funding_view(1).await.unwrap().index,
        Fixed::from_units(1)
    );
    assert_eq!(
        reopened.instrument_risk(1).await.unwrap().open_interest,
        Fixed::from_units(2)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = harness.state_machine;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bootstrap_configures_instruments_idempotently() {
    let harness = open().await;
    let spec = spec();
    tokio::time::timeout(
        Duration::from_secs(5),
        matchengine_perp_ledger::bootstrap::apply(harness.raft.clone(), 1, vec![spec.clone()]),
    )
    .await
    .expect("bootstrap should configure the instrument");
    let configured = harness
        .state_machine
        .instrument_view(spec.instrument_id)
        .await
        .expect("instrument is configured");
    assert_eq!(configured.target, spec.target);
    assert_eq!(configured.price_tick, spec.price_tick);

    // A second bootstrap run sees InstrumentExists and completes without a
    // duplicate write.
    tokio::time::timeout(
        Duration::from_secs(5),
        matchengine_perp_ledger::bootstrap::apply(harness.raft.clone(), 1, vec![spec]),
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
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await
        .is_ok()
    );

    let ledger =
        PerpLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    let view = ledger.user_state(7, 2, 1, 8, 8).await.unwrap();
    assert_eq!(view.user, 7);
    assert_eq!(view.account.available, Fixed::from_units(1_000));
    assert!(view.positions.is_empty());
    assert!(view.conditionals.is_empty());
    assert!(view.transfers.is_empty());
    assert_eq!(view.seq, harness.state_machine.seq().await);

    let mut dispatcher =
        PerpDispatcher::new(ledger, HashMap::new(), 128, Duration::from_millis(10))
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
        submit(&mut client, place(100, 7, OrderSide::Buy, 101))
            .await
            .outcome,
        PerpOutcome::Intent { .. }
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
async fn wait_orders_wakes_on_perp_bind_and_cancel() {
    use matchengine_perp_ledger::types::OrderState;
    use matchengine_perp_ledger::types::OutboxKind;
    use matchengine_perp_ledger::types::WaitOrder;

    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await
        .is_ok()
    );
    let ledger =
        PerpLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    for order_id in [100u128, 101] {
        assert!(matches!(
            submit(
                &mut client,
                place(order_id, 7, OrderSide::Buy, order_id + 10)
            )
            .await
            .outcome,
            PerpOutcome::Intent { .. }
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
            PerpCommand::BindPerpOrder {
                order_id: 100,
                engine_id: 1,
                engine_sequence: 1,
                cell: 0,
            },
        )
        .await
        .is_ok()
    );
    let views = waiting.await.unwrap().unwrap();
    let view = views[0].as_ref().expect("bound perp view");
    assert_eq!(view.order.state, OrderState::Open);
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
            PerpCommand::BindPerpOrder {
                order_id: 101,
                engine_id: 1,
                engine_sequence: 2,
                cell: 0,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, PerpCommand::CancelPerpIntent { order_id: 101 })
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
        submit(&mut client, PerpCommand::CancelPerpOrder { order_id: 101 })
            .await
            .is_ok()
    );
    let views = waiting.await.unwrap().unwrap();
    assert_eq!(
        views[0].as_ref().expect("cancelled view").order.state,
        OrderState::Cancelled
    );

    let missing = ledger
        .wait_orders(&[WaitOrder {
            order_id: 9_999,
            kind: OutboxKind::Submit,
            wait_ms: 0,
        }])
        .await
        .unwrap();
    assert!(missing[0].is_none());

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_follower_cannot_serve_a_read_before_its_min_seq_barrier() {
    use matchengine_perp_ledger::api::pb::OrderRequest;

    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await
        .is_ok()
    );

    // Copy the applied state at S - 1 commands into a separate state machine
    // and serve it on its own API port, like a follower that has not applied
    // the next command yet.
    let mut snapshotter = harness.state_machine.clone();
    snapshotter.build_snapshot().await.unwrap();
    let stale_root = unique_dir();
    let stale_snapshot_dir = stale_root.join("snapshot");
    std::fs::create_dir_all(&stale_snapshot_dir).unwrap();
    std::fs::copy(
        harness.dir.join("snapshot").join("current.snap"),
        stale_snapshot_dir.join("current.snap"),
    )
    .unwrap();
    let stale_state = PerpStateMachine::open(&stale_snapshot_dir).unwrap();
    let stale_seq = stale_state.seq().await;
    let stale_api = api::spawn(harness.raft.clone(), stale_state).await.unwrap();

    // Command S advances the leader; the stale follower is still at S - 1.
    let placed = submit(&mut client, place(10, 7, OrderSide::Buy, 12)).await;
    assert!(placed.is_ok(), "{:?}", placed.outcome);
    let s = placed.seq;
    assert_eq!(
        stale_seq + 1,
        s,
        "command sequence must name its apply watermark"
    );
    assert_eq!(s, harness.state_machine.seq().await);

    let mut order_id = Vec::new();
    wire::encode_value(&10u128, &mut order_id).unwrap();
    let mut stale_client = LedgerApiClient::connect(format!("http://{}", stale_api.addr))
        .await
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        stale_client.get_order(OrderRequest {
            order_id: order_id.into(),
            min_seq: s,
            leader_only: false,
        }),
    )
    .await
    .expect("the stale read barrier should settle");
    let error = result.expect_err("stale follower must not return a stale order view");
    assert!(
        error.message().contains("below min_seq"),
        "unexpected stale-read result: {error:?}"
    );
    assert!(
        matches!(
            error.code(),
            tonic::Code::Unavailable | tonic::Code::FailedPrecondition
        ),
        "unexpected stale-read status: {error:?}"
    );

    stale_api.shutdown().await;
    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&harness.dir);
    let _ = std::fs::remove_dir_all(&stale_root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_and_restore_preserve_the_perp_state_digest() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();
    assert!(
        submit(
            &mut client,
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: 1,
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12))
            .await
            .is_ok()
    );
    let before_value = read_json(&mut client, "state_hash").await;
    let before: matchengine_raft::store::backup::StateDigest =
        serde_json::from_value(before_value.clone()).unwrap();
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
        "perp-ledger",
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
    let after_value = read_json(&mut restored_client, "state_hash").await;
    let after: matchengine_raft::store::backup::StateDigest =
        serde_json::from_value(after_value).unwrap();
    assert_eq!(after, before, "restored perp state digest differs");
    restored.api.shutdown().await;
    restored.raft.shutdown().await.unwrap();
    drop(restored.state_machine);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bundle);
    let _ = std::fs::remove_dir_all(&restored_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projection_feed_rpc_tails_entries_and_returns_snapshot_ahead() {
    let harness = open().await;
    let client =
        PerpLedgerClient::connect_lazy_uri(&format!("http://{}", harness.api.addr)).unwrap();
    let response = client.submit(&PerpCommand::Noop).await.unwrap();
    assert_eq!(response.seq, 1);
    let page = client.projection_feed(0, 10).await.unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].seq, 1);
    assert!(page.snapshot.is_none());
    let up_to_date = client.projection_feed(1, 10).await.unwrap();
    assert!(up_to_date.is_up_to_date());
    let ahead = client.projection_feed(99, 10).await.unwrap();
    assert_eq!(ahead.snapshot.as_ref().unwrap().seq, 1);
    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    let _ = std::fs::remove_dir_all(&harness.dir);
}
