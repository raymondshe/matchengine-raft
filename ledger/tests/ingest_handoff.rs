//! Fail-closed ingest gate across Lease handoff and snapshot/restart.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::ingest::EngineEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::IngestError;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::ingest::RaftLedgerSink;
use matchengine_ledger::lease::LeasedLedger;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::OrderSide as LedgerSide;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEvent;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsResponse;
use matchengine_raft::order_book::FeeAsset;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::MatchErrors;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::VolumeUnit;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-ingest-handoff-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open(dir: &PathBuf) -> (LedgerRaft, LedgerStateMachine) {
    std::fs::create_dir_all(dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-ingest-handoff".to_string(),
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
    (raft, state_machine)
}

async fn wait_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

fn engine_order(side: LedgerSide, price: i128, volume: i128) -> Order {
    let side = match side {
        LedgerSide::Buy => OrderSide::Buy,
        LedgerSide::Sell => OrderSide::Sell,
    };
    let mut order = Order::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

fn fill_event(log_index: u64, taker: u64, maker: u64) -> MatchEvent {
    MatchEvent {
        event_id: EventId {
            log_index,
            ordinal: 0,
        },
        kind: MatchEventKind::Fill,
        order_sequence: taker,
        side: OrderSide::Buy,
        counterparty_sequence: Some(maker),
        previous_sequence: None,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(4),
        quote_volume: Fixed::from_units(400),
        volume_unit: VolumeUnit::Base,
        taker_fee_asset: Some(FeeAsset::Quote),
        maker_fee_asset: Some(FeeAsset::Quote),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
        error: MatchErrors::NONE,
        reason: None,
    }
}

fn page(events: Vec<MatchEvent>) -> EventsResponse {
    let last = events.last().map(|event| event.event_id);
    EventsResponse {
        events,
        next_after: last,
        oldest_event_id: Some(EventId {
            log_index: 1,
            ordinal: 0,
        }),
        last_event_id: last,
        has_more: false,
    }
}

struct StubSource {
    page: EventsResponse,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl EngineEventSource for StubSource {
    async fn page(
        &mut self,
        _after: Option<EventId>,
        _limit: usize,
        _wait_ms: u64,
    ) -> Result<EventsResponse, IngestError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(self.page.clone())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_only_gate_survives_lease_handoff_and_restart_fail_closed() {
    let dir = unique_dir();
    let (raft, state_machine) = open(&dir).await;
    raft.initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let client = LedgerClient::connect(api.addr).await.unwrap();

    let write = |command: LedgerCommand| {
        let raft = raft.clone();
        async move {
            let response = raft.client_write(command).await.unwrap().data;
            assert!(response.is_ok(), "{response}");
        }
    };
    write(LedgerCommand::Deposit {
        user: 7,
        asset: 2,
        amount: Fixed::from_units(1_000),
        external_ref: 1,
    })
    .await;
    write(LedgerCommand::Deposit {
        user: 8,
        asset: 1,
        amount: Fixed::from_units(10),
        external_ref: 2,
    })
    .await;
    write(LedgerCommand::PlaceIntent {
        order_id: 100,
        client_key: 101,
        user: 7,
        target: 1,
        side: LedgerSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(10),
        hold_id: 1_001,
        hold_asset: 2,
        hold_amount: Fixed::from_units(1_000),
        engine_order: engine_order(LedgerSide::Buy, 100, 10),
    })
    .await;
    write(LedgerCommand::PlaceIntent {
        order_id: 200,
        client_key: 201,
        user: 8,
        target: 1,
        side: LedgerSide::Sell,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(10),
        hold_id: 2_001,
        hold_asset: 1,
        hold_amount: Fixed::from_units(10),
        engine_order: engine_order(LedgerSide::Sell, 100, 10),
    })
    .await;
    // The taker is bound; the maker sequence 999 is not bound yet.
    write(LedgerCommand::BindOrder {
        order_id: 100,
        engine_id: 7,
        engine_sequence: 10,
    })
    .await;

    let source_calls = Arc::new(AtomicUsize::new(0));
    let owned_first = Arc::new(AtomicBool::new(true));
    let sink = LeasedLedger::new(
        RaftLedgerSink {
            raft: raft.clone(),
            state_machine: state_machine.clone(),
        },
        owned_first.clone(),
    );
    let mut config = IngestConfig::new(1, 7);
    config.unknown_sequence_grace = Duration::from_millis(50);
    let mut first = Ingestor::new(
        StubSource {
            page: page(vec![fill_event(1, 10, 999)]),
            calls: source_calls.clone(),
        },
        sink,
        config,
    )
    .await
    .unwrap();
    assert_eq!(first.cursor(), None);

    // First observation is inside the bind grace and must not close anything.
    let error = first.run_once().await.unwrap_err();
    assert!(matches!(
        error,
        IngestError::Rejected(matchengine_ledger::types::LedgerErrorCode::UnknownSequence)
    ));
    assert_eq!(source_calls.load(Ordering::Acquire), 1);
    assert_eq!(client.target_status(1).await.unwrap(), None);
    assert_eq!(first.stats().unknown_sequence_retries, 1);
    assert_eq!(first.stats().close_only_publishes, 0);

    // Still unbound after the grace -> publish the close-only gate.
    tokio::time::sleep(Duration::from_millis(80)).await;
    let error = first.run_once().await.unwrap_err();
    assert!(matches!(
        error,
        IngestError::Rejected(matchengine_ledger::types::LedgerErrorCode::UnknownSequence)
    ));
    let status = client
        .target_status(1)
        .await
        .unwrap()
        .expect("expired grace publishes the gate");
    assert!(status.close_only);
    assert!(status.reason.contains("unknown_sequence"));
    assert_eq!(first.stats().unknown_sequence_grace_expired, 1);
    assert_eq!(first.stats().close_only_publishes, 1);
    assert!(first.stats().close_only_active);

    // The holder loses the Kubernetes Lease: it stops reading, and a standby
    // cannot clear or advance anything.
    owned_first.store(false, Ordering::Release);
    let report = first.run_once().await.unwrap();
    assert_eq!(report.fetched, 0);
    assert_eq!(report.applied, 0);
    assert_eq!(
        source_calls.load(Ordering::Acquire),
        2,
        "standby did not fetch"
    );
    assert_eq!(first.stats().standby_polls, 1);
    assert!(
        client
            .target_status(1)
            .await
            .unwrap()
            .is_some_and(|status| status.close_only)
    );

    // A new Lease holder restores the cursor without clearing the replicated
    // gate; its own grace timer is fresh, but the gate remains latched.
    let owned_second = Arc::new(AtomicBool::new(true));
    let mut second = Ingestor::new(
        StubSource {
            page: page(vec![fill_event(1, 10, 999)]),
            calls: source_calls.clone(),
        },
        LeasedLedger::new(
            RaftLedgerSink {
                raft: raft.clone(),
                state_machine: state_machine.clone(),
            },
            owned_second.clone(),
        ),
        config,
    )
    .await
    .unwrap();
    let error = second.run_once().await.unwrap_err();
    assert!(matches!(
        error,
        IngestError::Rejected(matchengine_ledger::types::LedgerErrorCode::UnknownSequence)
    ));
    assert_eq!(second.stats().unknown_sequence_grace_expired, 0);
    assert_eq!(second.stats().close_only_publishes, 0);
    assert!(
        client
            .target_status(1)
            .await
            .unwrap()
            .is_some_and(|status| status.close_only),
        "the new holder must inherit the fail-closed gate"
    );

    // The late bind arrives. The page settles, but the gate stays closed until
    // the operator explicitly opens the target.
    write(LedgerCommand::BindOrder {
        order_id: 200,
        engine_id: 7,
        engine_sequence: 999,
    })
    .await;
    let report = second.run_once().await.unwrap();
    assert_eq!(report.fetched, 1);
    assert_eq!(report.applied, 1);
    assert_eq!(
        report.cursor,
        Some(EventId {
            log_index: 1,
            ordinal: 0
        })
    );
    assert!(
        client
            .target_status(1)
            .await
            .unwrap()
            .is_some_and(|status| status.close_only),
        "a late bind must not auto-open a closed target"
    );
    let state = state_machine.state().await;
    assert_eq!(
        state.order(100).unwrap().filled_volume,
        Fixed::from_units(4)
    );
    assert_eq!(
        state.order(200).unwrap().filled_volume,
        Fixed::from_units(4)
    );
    assert_eq!(state.engine_cursor(1, 7).map(|id| id.log_index), Some(1));
    let hash_before = state.state_hash().unwrap();
    state.validate().unwrap();
    drop(state);
    drop(second);
    drop(first);

    // Snapshot + restart preserves the gate, cursor and settled fills.
    raft.trigger().snapshot().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = owned_second;
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    drop(state_machine);
    drop(raft);

    let (recovered_raft, recovered_state_machine) = open(&dir).await;
    recovered_raft
        .wait_for_recovery(Some(Duration::from_secs(10)))
        .await
        .unwrap();
    let recovered_api =
        matchengine_ledger::api::spawn(recovered_raft.clone(), recovered_state_machine.clone())
            .await
            .unwrap();
    let recovered_client = LedgerClient::connect(recovered_api.addr).await.unwrap();
    let state = recovered_state_machine.state().await;
    assert_eq!(state.state_hash().unwrap(), hash_before);
    assert_eq!(
        state.engine_cursor(1, 7),
        Some(EventId {
            log_index: 1,
            ordinal: 0
        })
    );
    let status = state
        .target_status()
        .get(&1)
        .expect("gate survives restart");
    assert!(status.close_only);
    assert!(status.reason.contains("unknown_sequence"));
    state.validate().unwrap();
    drop(state);
    assert!(
        recovered_client
            .target_status(1)
            .await
            .unwrap()
            .is_some_and(|status| status.close_only),
        "recovered voter still reports the latch"
    );

    // A fresh holder after restart starts from the persisted cursor, cannot
    // apply the already-consumed page again, and still cannot clear the gate.
    let mut third = Ingestor::new(
        StubSource {
            page: page(vec![fill_event(1, 10, 999)]),
            calls: source_calls.clone(),
        },
        LeasedLedger::new(
            RaftLedgerSink {
                raft: recovered_raft.clone(),
                state_machine: recovered_state_machine.clone(),
            },
            Arc::new(AtomicBool::new(true)),
        ),
        config,
    )
    .await
    .unwrap();
    assert_eq!(
        third.cursor(),
        Some(EventId {
            log_index: 1,
            ordinal: 0
        })
    );
    let report = third.run_once().await.unwrap();
    assert_eq!(report.applied, 0, "retained cursor skips the consumed page");
    assert_eq!(report.skipped, 1);
    assert!(
        recovered_client
            .target_status(1)
            .await
            .unwrap()
            .is_some_and(|status| status.close_only)
    );

    // Only the operator open action clears the gate.
    let opened = recovered_raft
        .client_write(LedgerCommand::SetTargetStatus {
            target: 1,
            close_only: false,
            reason: String::new(),
        })
        .await
        .unwrap()
        .data;
    assert!(opened.is_ok(), "{opened}");
    assert_eq!(recovered_client.target_status(1).await.unwrap(), None);

    drop(third);
    recovered_api.shutdown().await;
    recovered_raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
