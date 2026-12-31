use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::Outcome;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

struct Harness {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open(dir: PathBuf) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();

    Harness {
        raft,
        state_machine,
    }
}

async fn wait_for_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn engine_order(side: matchengine_ledger::types::OrderSide, price: i128, volume: i128) -> Order {
    let side = match side {
        matchengine_ledger::types::OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
        matchengine_ledger::types::OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
    };
    let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

async fn write(raft: &LedgerRaft, command: LedgerCommand) -> matchengine_ledger::Response {
    raft.client_write(command).await.unwrap().data
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_follower_cannot_serve_a_read_before_its_min_seq_barrier() {
    use matchengine_ledger::api::pb::AccountRequest;
    use matchengine_ledger::api::pb::ledger_api_client::LedgerApiClient;
    use openraft::RaftSnapshotBuilder;

    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let mut snapshotter = harness.state_machine.clone();
    snapshotter.build_snapshot().await.unwrap();
    let stale_root = unique_dir();
    let stale_snapshot_dir = stale_root.join("snapshot");
    std::fs::create_dir_all(&stale_snapshot_dir).unwrap();
    std::fs::copy(
        dir.join("snapshot").join("current.snap"),
        stale_snapshot_dir.join("current.snap"),
    )
    .unwrap();
    let stale_state = LedgerStateMachine::open(&stale_snapshot_dir).unwrap();
    assert_eq!(stale_state.ledger_seq().await, 0);
    let stale_api = matchengine_ledger::api::spawn(harness.raft.clone(), stale_state)
        .await
        .unwrap();

    let response = write(
        &harness.raft,
        LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
            external_ref: 1,
        },
    )
    .await;
    assert!(response.is_ok(), "{response}");
    assert_eq!(response.seq, 1);
    assert_eq!(harness.state_machine.ledger_seq().await, 1);

    let mut stale_client = LedgerApiClient::connect(format!("http://{}", stale_api.addr))
        .await
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        stale_client.get_account(AccountRequest {
            user: 7,
            asset: 2,
            min_seq: response.seq,
        }),
    )
    .await
    .expect("the stale read barrier should settle");
    let error = result.expect_err("stale follower must not return a stale account view");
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
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&stale_root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn await_pending_wakes_on_a_new_intent_and_times_out() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = Arc::new(
        matchengine_ledger::client::LedgerClient::connect(api.addr)
            .await
            .unwrap(),
    );

    // Nothing pending: the call waits the full deadline and returns empty.
    let began = Instant::now();
    let empty = client
        .await_pending(1, now_ms(), 16, &[], 100)
        .await
        .unwrap();
    assert!(empty.is_empty());
    assert!(
        began.elapsed() >= Duration::from_millis(90),
        "returned after {:?}",
        began.elapsed()
    );

    client
        .submit_shared(&LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(500),
            external_ref: 1,
        })
        .await
        .unwrap();

    // Start waiting before the intent exists; the applied-sequence watch must
    // wake it as soon as the reservation is committed.
    let waiting = {
        let client = client.clone();
        tokio::spawn(async move { client.await_pending(1, now_ms(), 16, &[], 5_000).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let placed = client
        .submit_shared(&LedgerCommand::PlaceIntent {
            order_id: 100,
            client_key: 101,
            user: 7,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 110,
            hold_asset: 2,
            hold_amount: Fixed::from_units(100),
            engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 1),
        })
        .await
        .unwrap();
    assert!(placed.is_ok(), "{placed}");

    let records = waiting.await.unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].order_id, 100);

    // A record leased by worker 1 is not claimable by worker 2, so the second
    // wait times out instead of spinning on a merely-pending record.
    let claimed = client
        .claim_outbox(1, now_ms(), 30_000, 16, &[])
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    let began = Instant::now();
    let empty = client
        .await_pending(2, now_ms(), 16, &[], 100)
        .await
        .unwrap();
    assert!(empty.is_empty());
    assert!(
        began.elapsed() >= Duration::from_millis(90),
        "leased record woke the waiter after {:?}",
        began.elapsed()
    );

    // The lease owner's own idle wait must not spin on its in-flight claim
    // either; it wakes only after the lease expires or the record settles.
    let began = Instant::now();
    let empty = client
        .await_pending(1, now_ms(), 16, &[], 100)
        .await
        .unwrap();
    assert!(empty.is_empty());
    assert!(
        began.elapsed() >= Duration::from_millis(90),
        "owner's active lease woke its own wait after {:?}",
        began.elapsed()
    );

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_orders_wakes_on_completion_and_times_out() {
    use matchengine_ledger::types::OrderState;
    use matchengine_ledger::types::OutboxKind;
    use matchengine_ledger::types::WaitOrder;

    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = Arc::new(
        matchengine_ledger::client::LedgerClient::connect(api.addr)
            .await
            .unwrap(),
    );
    client
        .submit_shared(&LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(500),
            external_ref: 1,
        })
        .await
        .unwrap();
    for order_id in [100u128, 101, 102] {
        client
            .submit_shared(&LedgerCommand::PlaceIntent {
                order_id,
                client_key: order_id,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id: order_id + 10,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 1),
            })
            .await
            .unwrap();
    }

    // A pending submit wakes as soon as the bind is replicated.
    let waiting = {
        let client = client.clone();
        tokio::spawn(async move {
            client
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
    client
        .submit_shared(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 7,
        })
        .await
        .unwrap();
    let views = waiting.await.unwrap().unwrap();
    let view = views[0].as_ref().expect("bound view");
    assert_eq!(view.order.state, OrderState::Open);
    assert_eq!(view.order.engine_sequence, Some(7));

    // A rejected submit also resolves the wait.
    let waiting = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .wait_orders(&[WaitOrder {
                    order_id: 101,
                    kind: OutboxKind::Submit,
                    wait_ms: 5_000,
                }])
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    client
        .submit_shared(&LedgerCommand::RejectOrder { order_id: 101 })
        .await
        .unwrap();
    let views = waiting.await.unwrap().unwrap();
    assert_eq!(
        views[0].as_ref().expect("rejected view").order.state,
        OrderState::Rejected
    );

    // A still-pending item returns its latest pending view at the deadline.
    let began = Instant::now();
    let views = client
        .wait_orders(&[WaitOrder {
            order_id: 102,
            kind: OutboxKind::Submit,
            wait_ms: 60,
        }])
        .await
        .unwrap();
    assert!(
        began.elapsed() >= Duration::from_millis(50),
        "returned after {:?}",
        began.elapsed()
    );
    assert_eq!(
        views[0].as_ref().expect("pending view").order.state,
        OrderState::PendingSubmit
    );

    // A missing order with a zero wait returns `None` immediately.
    let missing = client
        .wait_orders(&[WaitOrder {
            order_id: 9_999,
            kind: OutboxKind::Submit,
            wait_ms: 0,
        }])
        .await
        .unwrap();
    assert!(missing[0].is_none());

    // Cancel and amend waits follow the same watch.
    client
        .submit_shared(&LedgerCommand::BindOrder {
            order_id: 102,
            engine_id: 1,
            engine_sequence: 8,
        })
        .await
        .unwrap();
    for (kind, begin, complete) in [
        (
            OutboxKind::Amend,
            LedgerCommand::AmendIntent {
                order_id: 102,
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                new_hold_amount: Fixed::from_units(100),
            },
            LedgerCommand::ConfirmAmend { order_id: 102 },
        ),
        (
            OutboxKind::Cancel,
            LedgerCommand::CancelIntent { order_id: 102 },
            LedgerCommand::CancelOrder { order_id: 102 },
        ),
    ] {
        client.submit_shared(&begin).await.unwrap();
        let waiting = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .wait_orders(&[WaitOrder {
                        order_id: 102,
                        kind,
                        wait_ms: 5_000,
                    }])
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !waiting.is_finished(),
            "{kind:?} wait returned before completion"
        );
        client.submit_shared(&complete).await.unwrap();
        let views = waiting.await.unwrap().unwrap();
        assert!(views[0].is_some(), "{kind:?} wait returned none");
    }

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_orders_honors_the_min_seq_barrier() {
    use matchengine_ledger::api::pb::WaitOrdersRequest;
    use matchengine_ledger::api::pb::ledger_api_client::LedgerApiClient;
    use matchengine_ledger::types::OutboxKind;
    use matchengine_ledger::types::WaitOrder;

    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();
    client
        .submit_shared(&LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(500),
            external_ref: 1,
        })
        .await
        .unwrap();
    client
        .submit_shared(&LedgerCommand::PlaceIntent {
            order_id: 100,
            client_key: 100,
            user: 7,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 110,
            hold_asset: 2,
            hold_amount: Fixed::from_units(100),
            engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 1),
        })
        .await
        .unwrap();
    let waits = vec![WaitOrder {
        order_id: 100,
        kind: OutboxKind::Submit,
        wait_ms: 500,
    }];
    let mut payload = Vec::new();
    matchengine_ledger::wire::encode_value(&waits, &mut payload).unwrap();
    let seq = harness.state_machine.ledger_seq().await;
    let mut raw = LedgerApiClient::connect(format!("http://{}", api.addr))
        .await
        .unwrap();

    // A zero wait cannot satisfy a future barrier and redirects (a single
    // node has no other leader, so the redirect is unavailable).
    let refused = raw
        .wait_orders(WaitOrdersRequest {
            payload: payload.clone().into(),
            min_seq: seq + 10,
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::Unavailable);

    // A positive wait watches the applied sequence and resolves once the
    // barrier is crossed, returning a watermark at or above it.
    let mut request_payload = Vec::new();
    matchengine_ledger::wire::encode_value(&waits, &mut request_payload).unwrap();
    let pending = tokio::spawn(async move {
        raw.wait_orders(WaitOrdersRequest {
            payload: request_payload.into(),
            min_seq: seq + 1,
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!pending.is_finished(), "future barrier returned early");
    client
        .submit_shared(&LedgerCommand::BindOrder {
            order_id: 100,
            engine_id: 1,
            engine_sequence: 9,
        })
        .await
        .unwrap();
    let response = pending.await.unwrap().unwrap().into_inner();
    assert!(response.seq > seq);
    let views: Vec<Option<matchengine_ledger::types::OrderView>> =
        matchengine_ledger::wire::decode_value(&response.payload).unwrap();
    assert_eq!(views[0].as_ref().unwrap().order.engine_sequence, Some(9));

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_node_ledger_applies_reserves_and_recovers() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let deposit = write(
        &harness.raft,
        LedgerCommand::Deposit {
            user: 7,
            asset: 1,
            amount: Fixed::from_units(1_000),
            external_ref: 1,
        },
    )
    .await;
    assert!(matches!(deposit.outcome, Outcome::Applied { .. }));

    let reserve = write(
        &harness.raft,
        LedgerCommand::Reserve {
            hold_id: 1,
            user: 7,
            asset: 1,
            amount: Fixed::from_units(400),
        },
    )
    .await;
    assert!(matches!(reserve.outcome, Outcome::Applied { .. }));

    let release = write(
        &harness.raft,
        LedgerCommand::Release {
            hold_id: 1,
            amount: Fixed::from_units(100),
        },
    )
    .await;
    assert!(matches!(release.outcome, Outcome::Applied { .. }));

    let state = harness.state_machine.state().await;
    assert_eq!(state.available(7, 1), Fixed::from_units(700));
    assert_eq!(state.held(7, 1), Fixed::from_units(300));
    assert_eq!(state.holds()[&1].remaining, Fixed::from_units(300));
    state.validate().unwrap();

    let hash_before = state.state_hash().unwrap();
    harness.raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    drop(harness.raft);

    let recovered = open(dir.clone()).await;
    recovered
        .raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let recovered_state = recovered.state_machine.state().await;
    assert_eq!(recovered_state.available(7, 1), Fixed::from_units(700));
    assert_eq!(recovered_state.held(7, 1), Fixed::from_units(300));
    assert_eq!(recovered_state.state_hash().unwrap(), hash_before);
    recovered_state.validate().unwrap();

    recovered.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_only_and_quarantine_survive_restart_with_a_replicated_lease() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    assert!(matches!(
        write(
            &harness.raft,
            LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(2_000),
                external_ref: 1,
            },
        )
        .await
        .outcome,
        Outcome::Applied { .. }
    ));

    for (order_id, client_key, hold_id) in [(100, 101, 110), (200, 201, 210)] {
        let placed = write(
            &harness.raft,
            LedgerCommand::PlaceIntent {
                order_id,
                client_key,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 1),
            },
        )
        .await;
        assert!(placed.is_ok(), "{placed}");
    }

    assert!(
        write(
            &harness.raft,
            LedgerCommand::QuarantineOutbox {
                order_id: 200,
                kind: matchengine_ledger::types::OutboxKind::Submit,
                reason: "restart matrix".to_string(),
            },
        )
        .await
        .is_ok()
    );

    let claimed = write(
        &harness.raft,
        LedgerCommand::ClaimOutbox {
            worker: 9,
            now_ms: 1_000,
            lease_ms: 60_000,
            limit: 10,
            targets: vec![1],
        },
    )
    .await;
    assert!(claimed.is_ok(), "{claimed}");
    assert_eq!(1, claimed.records.len(), "{claimed:?}");

    assert!(
        write(
            &harness.raft,
            LedgerCommand::SetTargetStatus {
                target: 1,
                close_only: true,
                reason: "restart matrix".to_string(),
            },
        )
        .await
        .is_ok()
    );

    let hash_before = harness.state_machine.state().await.state_hash().unwrap();
    harness.raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    drop(harness.raft);

    let recovered = open(dir.clone()).await;
    recovered
        .raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let state = recovered.state_machine.state().await;
    assert_eq!(state.state_hash().unwrap(), hash_before);
    let status = state.target_status().get(&1).expect("close-only gate");
    assert!(status.close_only);
    assert_eq!("restart matrix", status.reason);
    assert_eq!(
        state.order(200).unwrap().state,
        matchengine_ledger::types::OrderState::Unknown
    );
    assert_eq!(
        state.outbox()[&(200, matchengine_ledger::types::OutboxKind::Submit)].state,
        matchengine_ledger::types::OutboxState::Quarantined
    );
    assert_eq!(
        state.order(100).unwrap().state,
        matchengine_ledger::types::OrderState::PendingSubmit
    );
    let lease = state
        .outbox_lease(100, matchengine_ledger::types::OutboxKind::Submit)
        .expect("lease survives snapshot/restart");
    assert_eq!(9, lease.owner);
    assert_eq!(61_000, lease.expires_at_ms);
    assert_eq!(state.held(7, 2), Fixed::from_units(200));
    assert!(state.engine_cursor(1, 1).is_none());
    state.validate().unwrap();

    // Another worker cannot take the recovered lease; the owner can renew it.
    let denied = write(
        &recovered.raft,
        LedgerCommand::ClaimOutbox {
            worker: 10,
            now_ms: 2_000,
            lease_ms: 60_000,
            limit: 10,
            targets: vec![1],
        },
    )
    .await;
    assert!(denied.records.is_empty(), "{denied:?}");
    let renewed = write(
        &recovered.raft,
        LedgerCommand::ClaimOutbox {
            worker: 9,
            now_ms: 2_000,
            lease_ms: 60_000,
            limit: 10,
            targets: vec![1],
        },
    )
    .await;
    assert_eq!(1, renewed.records.len(), "{renewed:?}");

    recovered.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insufficient_funds_and_duplicate_external_ref_are_rejected() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let rejected = write(
        &harness.raft,
        LedgerCommand::Reserve {
            hold_id: 2,
            user: 9,
            asset: 1,
            amount: Fixed::from_units(1),
        },
    )
    .await;
    assert!(matches!(rejected.outcome, Outcome::Rejected { .. }));

    let deposit = LedgerCommand::Deposit {
        user: 9,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 2,
    };
    assert!(matches!(
        write(&harness.raft, deposit.clone()).await.outcome,
        Outcome::Applied { .. }
    ));
    assert!(matches!(
        write(&harness.raft, deposit.clone()).await.outcome,
        Outcome::Rejected { .. }
    ));

    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_api_submits_commands_and_queries_accounts() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let mut client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    let deposit = client
        .submit(&LedgerCommand::Deposit {
            user: 11,
            asset: 1,
            amount: Fixed::from_units(500),
            external_ref: 100,
        })
        .await
        .unwrap();
    assert!(deposit.is_ok());

    let reserve = client
        .submit(&LedgerCommand::Reserve {
            hold_id: 10,
            user: 11,
            asset: 1,
            amount: Fixed::from_units(200),
        })
        .await
        .unwrap();
    assert!(reserve.is_ok());

    let account = client.account(11, 1).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(300));
    assert_eq!(account.held, Fixed::from_units(200));

    let closed = client
        .submit(&LedgerCommand::SetTargetStatus {
            target: 1,
            close_only: true,
            reason: "grpc test".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        closed.outcome,
        matchengine_ledger::types::LedgerOutcome::TargetStatus {
            target: 1,
            close_only: true
        }
    );
    let status = client
        .target_status(1)
        .await
        .unwrap()
        .expect("close-only status is readable over gRPC");
    assert!(status.close_only);
    assert_eq!(status.reason, "grpc test");
    let blocked = client
        .submit(&LedgerCommand::PlaceIntent {
            order_id: 50,
            client_key: 51,
            user: 11,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Sell,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 52,
            hold_asset: 1,
            hold_amount: Fixed::from_units(1),
            engine_order: engine_order(matchengine_ledger::types::OrderSide::Sell, 100, 1),
        })
        .await
        .unwrap();
    assert_eq!(
        blocked.outcome,
        matchengine_ledger::types::LedgerOutcome::Rejected {
            code: matchengine_ledger::types::LedgerErrorCode::TargetClosed
        }
    );

    let reopened = client
        .submit(&LedgerCommand::SetTargetStatus {
            target: 1,
            close_only: false,
            reason: String::new(),
        })
        .await
        .unwrap();
    assert!(reopened.is_ok());
    assert_eq!(client.target_status(1).await.unwrap(), None);
    let allowed = client
        .submit(&LedgerCommand::PlaceIntent {
            order_id: 50,
            client_key: 51,
            user: 11,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Sell,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            hold_id: 52,
            hold_asset: 1,
            hold_amount: Fixed::from_units(1),
            engine_order: engine_order(matchengine_ledger::types::OrderSide::Sell, 100, 1),
        })
        .await
        .unwrap();
    assert!(matches!(
        allowed.outcome,
        matchengine_ledger::types::LedgerOutcome::Intent { .. }
    ));

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ledger_cli_resync_replays_a_bridge_archive() {
    use matchengine_raft::match_result::EventId;
    use matchengine_raft::match_result::MatchEvent;
    use matchengine_raft::match_result::MatchEventKind;
    use matchengine_raft::order_book::MatchErrors;
    use matchengine_raft::order_book::OrderSide;
    use matchengine_raft::order_book::VolumeUnit;

    fn rested(log_index: u64, sequence: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index,
                ordinal: 0,
            },
            kind: MatchEventKind::Rested,
            order_sequence: sequence,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: None,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: MatchErrors::NONE,
            reason: None,
        }
    }

    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let mut client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    let archive = dir.join("bridge.jsonl");
    let lines = [rested(1, 10), rested(2, 11)]
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&archive, format!("{lines}\n")).unwrap();

    // Dry-run validates the archive without moving the cursor.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ledger-cli"))
        .args([
            "--addr",
            &api.addr.to_string(),
            "resync",
            "--archive",
            archive.to_str().unwrap(),
            "--target",
            "1",
            "--engine-id",
            "1",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "resync dry-run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(None, client.cursor(1, 1).await.unwrap());

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ledger-cli"))
        .args([
            "--addr",
            &api.addr.to_string(),
            "resync",
            "--archive",
            archive.to_str().unwrap(),
            "--target",
            "1",
            "--engine-id",
            "1",
            "--batch",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "resync failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        Some(EventId {
            log_index: 2,
            ordinal: 0
        }),
        client.cursor(1, 1).await.unwrap()
    );

    // Replaying the same archive is a no-op: the reader starts at the ledger
    // cursor and submits nothing.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ledger-cli"))
        .args([
            "--addr",
            &api.addr.to_string(),
            "resync",
            "--archive",
            archive.to_str().unwrap(),
            "--target",
            "1",
            "--engine-id",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "second resync failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        Some(EventId {
            log_index: 2,
            ordinal: 0
        }),
        client.cursor(1, 1).await.unwrap()
    );

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_intent_lifecycle_settles_a_fill_and_survives_snapshot_restart() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let mut client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    for (user, asset, amount, external_ref) in
        [(11, 2u32, 10_000i128, 200u128), (12, 1u32, 10i128, 201u128)]
    {
        let response = client
            .submit(&LedgerCommand::Deposit {
                user,
                asset,
                amount: Fixed::from_units(amount),
                external_ref,
            })
            .await
            .unwrap();
        assert!(response.is_ok());
    }

    let buy = LedgerCommand::PlaceIntent {
        order_id: 5_000,
        client_key: 77_000,
        user: 11,
        target: 1,
        side: matchengine_ledger::types::OrderSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(10),
        hold_id: 6_000,
        hold_asset: 2,
        hold_amount: Fixed::from_units(1_000),
        engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 10),
    };
    let buy_response = client.submit(&buy).await.unwrap();
    assert!(matches!(
        buy_response.outcome,
        matchengine_ledger::types::LedgerOutcome::Intent {
            state: matchengine_ledger::types::OrderState::PendingSubmit,
            ..
        }
    ));
    // Retrying the identical command must not reserve a second hold.
    let duplicate = client.submit(&buy).await.unwrap();
    assert_eq!(duplicate.outcome, buy_response.outcome);

    let sell = LedgerCommand::PlaceIntent {
        order_id: 5_001,
        client_key: 77_001,
        user: 12,
        target: 1,
        side: matchengine_ledger::types::OrderSide::Sell,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(10),
        hold_id: 6_001,
        hold_asset: 1,
        hold_amount: Fixed::from_units(10),
        engine_order: engine_order(matchengine_ledger::types::OrderSide::Sell, 100, 10),
    };
    assert!(client.submit(&sell).await.unwrap().is_ok());

    let outbox = client.pending_outbox(10).await.unwrap();
    assert_eq!(outbox.len(), 2);
    assert_eq!(outbox[0].order_id, 5_000);
    assert_eq!(outbox[1].order_id, 5_001);

    let order = client.order(5_000).await.unwrap().unwrap();
    assert_eq!(
        order.order.state,
        matchengine_ledger::types::OrderState::PendingSubmit
    );
    assert_eq!(
        order.submit,
        matchengine_ledger::types::OutboxState::Pending
    );

    // A dispatcher lease is exclusive across workers, renewable by its owner,
    // scoped to the claimed targets, and reclaimable after expiry.
    let claimed_at = now_ms();
    let first = client
        .claim_outbox(11, claimed_at, 500, 10, &[1])
        .await
        .unwrap();
    assert_eq!(first.len(), 2);
    assert!(
        client
            .claim_outbox(12, claimed_at + 100, 500, 10, &[1])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .claim_outbox(12, claimed_at + 100, 500, 10, &[2])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        client
            .claim_outbox(11, claimed_at + 100, 500, 10, &[1])
            .await
            .unwrap()
            .len(),
        2
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        client
            .claim_outbox(12, now_ms(), 500, 10, &[1])
            .await
            .unwrap()
            .len(),
        2
    );

    let fill = LedgerCommand::SettleFill {
        event: (1, 1, 7, 0),
        taker_order: 5_000,
        maker_order: 5_001,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(10),
        notional: Fixed::from_units(1_000),
        taker_fee: Fixed::ZERO,
        taker_fee_asset: 2,
        maker_fee: Fixed::ZERO,
        maker_fee_asset: 2,
    };
    let filled = client.submit(&fill).await.unwrap();
    assert!(matches!(
        filled.outcome,
        matchengine_ledger::types::LedgerOutcome::Settled {
            taker_state: matchengine_ledger::types::OrderState::Filled,
            maker_state: matchengine_ledger::types::OrderState::Filled,
            ..
        }
    ));
    assert_eq!(
        client.order(5_000).await.unwrap().unwrap().order.state,
        matchengine_ledger::types::OrderState::Filled
    );
    assert!(client.pending_outbox(10).await.unwrap().is_empty());
    let buyer_quote = client.account(11, 2).await.unwrap();
    assert_eq!(buyer_quote.available, Fixed::from_units(9_000));
    assert_eq!(buyer_quote.held, Fixed::ZERO);
    let buyer_base = client.account(11, 1).await.unwrap();
    assert_eq!(buyer_base.available, Fixed::from_units(10));
    let seller_quote = client.account(12, 2).await.unwrap();
    assert_eq!(seller_quote.available, Fixed::from_units(1_000));

    let state_hash = harness.state_machine.state().await.state_hash().unwrap();
    harness.raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    drop(harness.raft);

    let recovered = open(dir.clone()).await;
    recovered
        .raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let state = recovered.state_machine.state().await;
    assert_eq!(state.state_hash().unwrap(), state_hash);
    assert_eq!(state.available(11, 1), Fixed::from_units(10));
    assert_eq!(state.available(12, 2), Fixed::from_units(1_000));
    assert_eq!(
        state.order(5_000).unwrap().state,
        matchengine_ledger::types::OrderState::Filled
    );
    assert_eq!(
        state.order(5_000).unwrap().filled_volume,
        Fixed::from_units(10)
    );
    assert!(state.order(5_000).unwrap().hold_amount == Fixed::ZERO);
    state.validate().unwrap();

    recovered.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_ingests_engine_events_and_restores_the_cursor() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let mut client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    for (user, asset, amount, external_ref) in
        [(21, 2u32, 10_000i128, 300u128), (22, 1u32, 10i128, 301u128)]
    {
        client
            .submit(&LedgerCommand::Deposit {
                user,
                asset,
                amount: Fixed::from_units(amount),
                external_ref,
            })
            .await
            .unwrap();
    }
    for (order_id, client_key, user, side, hold_asset, hold_amount) in [
        (
            7_000u128,
            88_000u128,
            21u64,
            matchengine_ledger::types::OrderSide::Buy,
            2u32,
            1_000i128,
        ),
        (
            7_001u128,
            88_001u128,
            22u64,
            matchengine_ledger::types::OrderSide::Sell,
            1u32,
            10i128,
        ),
    ] {
        assert!(
            client
                .submit(&LedgerCommand::PlaceIntent {
                    order_id,
                    client_key,
                    user,
                    target: 1,
                    side,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(10),
                    hold_id: order_id + 1_000,
                    hold_asset,
                    hold_amount: Fixed::from_units(hold_amount),
                    engine_order: engine_order(side, 100, 10),
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    client
        .submit(&LedgerCommand::BindOrder {
            order_id: 7_000,
            engine_id: 9,
            engine_sequence: 40,
        })
        .await
        .unwrap();
    client
        .submit(&LedgerCommand::BindOrder {
            order_id: 7_001,
            engine_id: 9,
            engine_sequence: 41,
        })
        .await
        .unwrap();

    let event = matchengine_ledger::types::EngineEvent {
        event_id: matchengine_raft::match_result::EventId {
            log_index: 5,
            ordinal: 0,
        },
        kind: matchengine_ledger::types::EngineEventKind::Fill,
        order_sequence: 40,
        counterparty_sequence: Some(41),
        previous_sequence: None,
        side: matchengine_ledger::types::OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(4),
        notional: Fixed::from_units(400),
        taker_fee: Fixed::ZERO,
        taker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
        maker_fee: Fixed::ZERO,
        maker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
    };
    let ingested = client
        .submit(&LedgerCommand::ApplyEngineEvents {
            target: 1,
            engine_id: 9,
            events: vec![event],
        })
        .await
        .unwrap();
    assert!(matches!(
        ingested.outcome,
        matchengine_ledger::types::LedgerOutcome::Ingested {
            applied: 1,
            skipped: 0,
            ..
        }
    ));
    assert_eq!(
        client.cursor(1, 9).await.unwrap(),
        Some(matchengine_raft::match_result::EventId {
            log_index: 5,
            ordinal: 0
        })
    );
    let order = client.order_by_sequence(1, 40).await.unwrap().unwrap();
    assert_eq!(
        order.order.state,
        matchengine_ledger::types::OrderState::PartiallyFilled
    );
    assert_eq!(order.order.filled_volume, Fixed::from_units(4));

    let state_hash = harness.state_machine.state().await.state_hash().unwrap();
    harness.raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    drop(harness.state_machine);
    drop(harness.raft);

    let recovered = open(dir.clone()).await;
    recovered
        .raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let state = recovered.state_machine.state().await;
    assert_eq!(state.state_hash().unwrap(), state_hash);
    assert_eq!(
        state.engine_cursor(1, 9),
        Some(matchengine_raft::match_result::EventId {
            log_index: 5,
            ordinal: 0
        })
    );
    assert_eq!(state.order_by_sequence(1, 40).unwrap().id, 7_000);
    assert_eq!(
        state.order_by_sequence(1, 40).unwrap().filled_volume,
        Fixed::from_units(4)
    );
    state.validate().unwrap();

    recovered.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_and_restore_preserve_the_ledger_state_digest() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    assert!(
        write(
            &harness.raft,
            LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
                external_ref: 1,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        write(
            &harness.raft,
            LedgerCommand::PlaceIntent {
                order_id: 100,
                client_key: 101,
                user: 7,
                target: 1,
                side: matchengine_ledger::types::OrderSide::Buy,
                base_asset: 1,
                quote_asset: 2,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                hold_id: 110,
                hold_asset: 2,
                hold_amount: Fixed::from_units(100),
                engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 1),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        write(
            &harness.raft,
            LedgerCommand::QuarantineOutbox {
                order_id: 100,
                kind: matchengine_ledger::types::OutboxKind::Submit,
                reason: "backup drill".to_string(),
            },
        )
        .await
        .is_ok()
    );
    // Advance a replicated engine cursor with an unbound lifecycle event: it
    // carries no postings but is part of the canonical state and must survive.
    assert!(
        write(
            &harness.raft,
            LedgerCommand::ApplyEngineEvents {
                target: 1,
                engine_id: 0,
                events: vec![matchengine_ledger::types::EngineEvent {
                    event_id: EventId {
                        log_index: 9,
                        ordinal: 0,
                    },
                    kind: matchengine_ledger::types::EngineEventKind::Rested,
                    order_sequence: 999,
                    counterparty_sequence: None,
                    previous_sequence: None,
                    side: matchengine_ledger::types::OrderSide::Buy,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(1),
                    notional: Fixed::from_units(100),
                    taker_fee: Fixed::ZERO,
                    taker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
                    maker_fee: Fixed::ZERO,
                    maker_fee_leg: matchengine_ledger::types::FeeLeg::Quote,
                }],
            },
        )
        .await
        .is_ok()
    );
    let cursor = EventId {
        log_index: 9,
        ordinal: 0,
    };
    assert_eq!(
        harness.state_machine.engine_cursor(1, 0).await,
        Some(cursor),
        "source cursor was not recorded"
    );
    let before = harness.state_machine.state_digest().await;
    harness.raft.shutdown().await.unwrap();
    drop(harness);

    let bundle = unique_dir();
    let restored_dir = unique_dir();
    let manifest = matchengine_raft::store::backup::create_data_backup(
        "ledger",
        &dir,
        &bundle,
        Some(before.clone()),
    )
    .unwrap();
    assert_eq!(manifest.state.as_ref(), Some(&before));
    matchengine_raft::store::backup::verify_data_backup(&bundle).unwrap();
    matchengine_raft::store::backup::restore_data_backup(&bundle, &restored_dir).unwrap();

    let restored = open(restored_dir.clone()).await;
    wait_for_leader(&restored.raft).await;
    let after = restored.state_machine.state_digest().await;
    assert_eq!(after, before, "restored ledger state digest differs");
    assert_eq!(
        restored.state_machine.engine_cursor(1, 0).await,
        Some(cursor),
        "restored cursor differs"
    );
    restored.raft.shutdown().await.unwrap();
    drop(restored);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bundle);
    let _ = std::fs::remove_dir_all(&restored_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projection_feed_rpc_tails_committed_batches_and_resyncs() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    assert!(
        write(
            &harness.raft,
            LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(100),
                external_ref: 1,
            },
        )
        .await
        .is_ok()
    );
    let batch = write(
        &harness.raft,
        LedgerCommand::Batch {
            commands: vec![
                LedgerCommand::Deposit {
                    user: 8,
                    asset: 2,
                    amount: Fixed::from_units(50),
                    external_ref: 2,
                },
                LedgerCommand::Withdraw {
                    user: 7,
                    asset: 2,
                    amount: Fixed::from_units(10),
                    external_ref: 3,
                },
            ],
        },
    )
    .await;
    assert!(batch.is_ok(), "{batch}");
    assert_eq!(batch.seq, 3);

    let page = client.projection_feed(0, 16).await.unwrap();
    assert_eq!(page.head_seq, 3);
    assert!(page.snapshot.is_none());
    assert_eq!(
        page.entries
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    let mut materialized = matchengine_ledger::projection::ProjectionSnapshot {
        seq: 0,
        accounts: Vec::new(),
        holds: Vec::new(),
        orders: Vec::new(),
        outbox: Vec::new(),
    };
    for entry in &page.entries {
        materialized.apply_entry(entry);
    }
    let authoritative = harness.state_machine.projection_feed(0, 16).await;
    assert!(authoritative.entries.len() == 3);

    let tail = client.projection_feed(2, 16).await.unwrap();
    assert_eq!(
        tail.entries
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>(),
        vec![3]
    );
    assert!(client.projection_feed(3, 16).await.unwrap().is_up_to_date());

    // Asking past the applied head returns a full snapshot at the head.
    let resync = client.projection_feed(99, 16).await.unwrap();
    let snapshot = resync.snapshot.expect("ahead checkpoint resyncs");
    assert_eq!(snapshot.seq, 3);
    assert_eq!(snapshot.accounts.len(), 3);
    assert_eq!(materialized.seq, 3);
    assert_eq!(materialized.accounts, snapshot.accounts);
    assert_eq!(materialized.holds, snapshot.holds);
    assert_eq!(materialized.orders, snapshot.orders);
    assert_eq!(materialized.outbox, snapshot.outbox);

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projection_feed_response_exceeds_default_grpc_limit() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;
    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = matchengine_ledger::client::LedgerClient::connect(api.addr)
        .await
        .unwrap();

    assert!(
        write(
            &harness.raft,
            LedgerCommand::Deposit {
                user: 7,
                asset: 2,
                amount: Fixed::from_units(1_000),
                external_ref: 1,
            },
        )
        .await
        .is_ok()
    );
    // A durable client order id is part of the command payload and the
    // projected order row, so one entry easily exceeds tonic's 4 MiB default
    // response frame.
    let oversized = "x".repeat(5 * 1024 * 1024);
    let placed = write(
        &harness.raft,
        LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 10,
            client_key: 101,
            user: 7,
            target: 1,
            side: matchengine_ledger::types::OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 11,
            hold_asset: 2,
            hold_amount: Fixed::from_units(200),
            client_order_id: oversized,
            engine_order: engine_order(matchengine_ledger::types::OrderSide::Buy, 100, 2),
        },
    )
    .await;
    assert!(placed.is_ok(), "{placed}");

    let page = client.projection_feed(0, 16).await.unwrap();
    assert_eq!(page.entries.len(), 2);
    assert!(page.entries[1].command_payload.len() > 4 * 1024 * 1024);
    assert_eq!(page.head_seq, 2);

    api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
