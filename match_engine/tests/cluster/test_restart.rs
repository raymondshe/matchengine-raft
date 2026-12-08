//! Full-node restart recovery tests.
//!
//! Each test boots a single-node cluster on its own port, places orders, stops the
//! node through [`MatchEngineNode::shutdown`], then builds a new node on the same
//! storage directory and verifies that the order book, sequence counter, event
//! window and idempotency map came back. The snapshot + WAL-tail case loads the
//! latest snapshot first and then applies entries newer than its last log id.

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_raft::MatchEngineNode;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::match_result::EventId;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::api::EventsRequest;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::store::MatchEngineRequest;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::type_config::TypeConfigExt;

use crate::common::TestAddr;

type C = MatchEngineTypeConfig;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "matchengine-restart-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_config(snapshot_policy: SnapshotPolicy) -> Config {
    Config {
        heartbeat_interval: 150,
        heartbeat_min_interval: None,
        election_timeout_min: 400,
        election_timeout_max: 800,
        snapshot_policy,
        max_in_snapshot_log_to_keep: 0,
        ..default_raft_config()
    }
}

async fn wait_for_leader(client: &MatchEngineClient<C>) -> anyhow::Result<()> {
    let deadline = Instant::now() + crate::common::wait_secs(15);
    loop {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(1)
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            anyhow::bail!("node 1 never became leader");
        }
        C::sleep(Duration::from_millis(100)).await;
    }
}

async fn start(
    addr: impl std::fmt::Display,
    storage: &StorageConfig,
    config: Config,
) -> anyhow::Result<MatchEngineNode> {
    let node = build_match_engine_node(1, addr.to_string(), config, storage.clone()).await?;
    Ok(node)
}

fn make_client(addr: impl std::fmt::Display) -> MatchEngineClient<C> {
    MatchEngineClient::<C>::new(1, addr.to_string())
}

/// Places three non-crossing orders so the book keeps all of them and the
/// sequence counter advances deterministically.
async fn place_orders(client: &MatchEngineClient<C>) -> anyhow::Result<()> {
    let orders = [
        Order::new(OrderSide::Buy, 10.0, 2.0, 0),
        Order::new(OrderSide::Buy, 9.0, 3.0, 0),
        Order::new(OrderSide::Sell, 20.0, 4.0, 0),
    ];

    for order in orders {
        let response = client.write(&MatchEngineRequest::place(order)).await??;
        assert!(response.data.value.is_some());
    }
    Ok(())
}

/// Places `count` resting asks at distinct prices above every bid the tests use,
/// purely to generate log entries (the snapshot test needs more entries than the
/// snapshot policy threshold).
async fn place_resting_orders(client: &MatchEngineClient<C>, count: u64) -> anyhow::Result<()> {
    for i in 0..count {
        client
            .write(&MatchEngineRequest::place(Order::new(
                OrderSide::Sell,
                100.0 + i as f64,
                1.0,
                0,
            )))
            .await??;
    }
    Ok(())
}

async fn assert_order_state(
    client: &MatchEngineClient<C>,
    expected_orders: usize,
    expected_sequence: &str,
) -> anyhow::Result<()> {
    let orders_json = client.read(&"orderbook_orders".to_string()).await?;
    let orders: Vec<Order> = serde_json::from_str(&orders_json)?;
    assert_eq!(
        expected_orders,
        orders.len(),
        "order book lost orders across restart: {orders_json}"
    );

    let sequence = client.read(&"orderbook_sequence".to_string()).await?;
    assert_eq!(
        expected_sequence, sequence,
        "sequence counter not recovered"
    );
    Ok(())
}

/// Log-replay recovery: no snapshot is taken, so the restarted node must rebuild
/// its state by replaying the durable WAL.
#[test]
fn restart_recovers_from_log_replay() {
    C::run(async {
        let addr = TestAddr::new(21201);
        let temp = TempDir::new("replay");
        let storage = StorageConfig::new(temp.0.clone()).with_instance_prefix("replay");

        // A snapshot policy high enough that this test never creates one.
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        place_orders(&client).await.unwrap();
        assert_order_state(&client, 3, "3").await.unwrap();

        node.shutdown().await.unwrap();

        // Nothing should have been snapshotted, so recovery is pure WAL replay.
        assert!(
            !storage.snapshot_dir(1).join("current.snap").exists(),
            "test must not rely on a snapshot"
        );

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();
        assert_order_state(&client, 3, "3").await.unwrap();

        // The recovered node is still writable.
        client
            .write(&MatchEngineRequest::place(Order::new(
                OrderSide::Buy,
                8.0,
                1.0,
                0,
            )))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            "4",
            client
                .read(&"orderbook_sequence".to_string())
                .await
                .unwrap()
        );
        let orders: Vec<Order> =
            serde_json::from_str(&client.read(&"orderbook_orders".to_string()).await.unwrap())
                .unwrap();
        assert_eq!(4, orders.len());

        node.shutdown().await.unwrap();
    });
}

/// Snapshot recovery: the log covered by the snapshot is purged, so the restarted
/// node must boot from `current.snap` and only replay the tail.
#[test]
fn restart_recovers_from_snapshot() {
    C::run(async {
        let addr = TestAddr::new(21202);
        let temp = TempDir::new("snapshot");
        let storage = StorageConfig::new(temp.0.clone()).with_instance_prefix("snapshot");

        let config = test_config(SnapshotPolicy::LogsSinceLast(5));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        place_resting_orders(&client, 30).await.unwrap();
        place_orders(&client).await.unwrap();
        assert_order_state(&client, 33, "33").await.unwrap();

        // Wait until a snapshot exists and the log it covers has been purged.
        let deadline = Instant::now() + crate::common::wait_secs(15);
        loop {
            let metrics = client.metrics().await.unwrap();
            let snapshot = metrics.snapshot.map(|log_id| log_id.index);
            let purged = metrics.purged.map(|log_id| log_id.index);

            if let (Some(snapshot), Some(purged)) = (snapshot, purged)
                && purged >= snapshot
            {
                break;
            }
            if Instant::now() > deadline {
                panic!("snapshot/purge did not happen: snapshot={snapshot:?}, purged={purged:?}");
            }
            C::sleep(Duration::from_millis(100)).await;
        }

        let snapshot_file = storage.snapshot_dir(1).join("current.snap");
        assert!(snapshot_file.exists(), "snapshot file was not persisted");
        let snapshot_size = std::fs::metadata(&snapshot_file).unwrap().len();
        assert!(snapshot_size > 0);

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();

        // The snapshot carried the whole book, including the 30 orders whose log
        // entries were purged.
        assert_order_state(&client, 33, "33").await.unwrap();

        node.shutdown().await.unwrap();
    });
}

/// Directory size, used to prove a test actually produced a large log or snapshot.
fn directory_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.metadata().map(|meta| meta.len()).unwrap_or(0))
        .sum()
}

/// A large WAL with no snapshot: restart must replay every committed entry.
#[test]
fn restart_recovers_large_log() {
    C::run(async {
        let addr = TestAddr::new(21203);
        let temp = TempDir::new("large-log");
        let storage = StorageConfig::new(temp.0.clone()).with_instance_prefix("large-log");

        // High enough that this test never snapshots; recovery is pure WAL replay.
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));
        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        place_resting_orders(&client, 2_000).await.unwrap();
        assert_order_state(&client, 2_000, "2000").await.unwrap();

        let log_size = directory_size(&storage.log_dir(1));
        assert!(
            log_size > 100_000,
            "expected a large WAL, got {log_size} bytes"
        );
        assert!(
            !storage.snapshot_dir(1).join("current.snap").exists(),
            "large-log test must exercise replay, not snapshot boot"
        );

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();
        assert_order_state(&client, 2_000, "2000").await.unwrap();

        // The recovered node remains writable.
        client
            .write(&MatchEngineRequest::place(Order::new(
                OrderSide::Buy,
                1.0,
                1.0,
                0,
            )))
            .await
            .unwrap()
            .unwrap();
        assert_order_state(&client, 2_001, "2001").await.unwrap();

        node.shutdown().await.unwrap();
    });
}

/// A large snapshot: restart must boot from the snapshot file, not the purged log.
#[test]
fn restart_recovers_large_snapshot() {
    C::run(async {
        let addr = TestAddr::new(21204);
        let temp = TempDir::new("large-snapshot");
        let storage = StorageConfig::new(temp.0.clone()).with_instance_prefix("large-snapshot");

        let config = test_config(SnapshotPolicy::LogsSinceLast(100));
        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        place_resting_orders(&client, 2_000).await.unwrap();
        assert_order_state(&client, 2_000, "2000").await.unwrap();

        // Wait until a large snapshot exists and its log is purged.
        let deadline = Instant::now() + crate::common::wait_secs(30);
        loop {
            let metrics = client.metrics().await.unwrap();
            let snapshot = metrics.snapshot.map(|log_id| log_id.index);
            let purged = metrics.purged.map(|log_id| log_id.index);
            if let (Some(snapshot), Some(purged)) = (snapshot, purged)
                && purged >= snapshot
            {
                break;
            }
            if Instant::now() > deadline {
                panic!("snapshot/purge did not happen: snapshot={snapshot:?}, purged={purged:?}");
            }
            C::sleep(Duration::from_millis(100)).await;
        }

        let snapshot_file = storage.snapshot_dir(1).join("current.snap");
        let snapshot_size = std::fs::metadata(&snapshot_file).unwrap().len();
        assert!(
            snapshot_size > 100_000,
            "expected a multi-chunk-sized snapshot, got {snapshot_size} bytes"
        );

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();
        assert_order_state(&client, 2_000, "2000").await.unwrap();

        node.shutdown().await.unwrap();
    });
}

/// Snapshot + WAL-tail recovery: load the latest snapshot, then apply the
/// retained entries whose log index is greater than the snapshot's last log id.
/// The event window and idempotency map must include both parts.
#[test]
fn restart_loads_snapshot_then_replays_newer_wal_events() {
    C::run(async {
        let addr = TestAddr::new(21205);
        let temp = TempDir::new("snapshot-tail-events");
        let storage =
            StorageConfig::new(temp.0.clone()).with_instance_prefix("snapshot-tail-events");

        // Disable automatic snapshots; this test creates one explicitly and
        // then appends newer entries that must come from the WAL tail.
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        for i in 0..3 {
            let response = client
                .write(&MatchEngineRequest::place_with_client_id(
                    Order::new(OrderSide::Buy, 10.0 - i as f64, 1.0, 0),
                    format!("pre-snapshot-{i}"),
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(Some(i), response.data.sequence);
        }

        node.raft.trigger().snapshot().await.unwrap();
        let deadline = Instant::now() + crate::common::wait_secs(15);
        let snapshot_index = loop {
            let metrics = client.metrics().await.unwrap();
            let snapshot = metrics.snapshot.map(|log_id| log_id.index);
            let purged = metrics.purged.map(|log_id| log_id.index);
            if let (Some(snapshot), Some(purged)) = (snapshot, purged)
                && purged >= snapshot
                && snapshot >= 3
            {
                break snapshot;
            }
            if Instant::now() > deadline {
                panic!("snapshot/purge did not happen: snapshot={snapshot:?}, purged={purged:?}");
            }
            C::sleep(Duration::from_millis(50)).await;
        };

        // These two entries are newer than the snapshot and must be replayed
        // from the WAL after the snapshot is loaded.
        for i in 0..2 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    5.0 - i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        assert_order_state(&client, 5, "5").await.unwrap();

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();

        // Snapshot state (3 orders/events) plus WAL tail (2 orders/events).
        assert_order_state(&client, 5, "5").await.unwrap();
        let page = client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(5, page.events.len(), "missing snapshot or tail events");
        let tail: Vec<_> = page
            .events
            .iter()
            .filter(|event| event.event_id.log_index > snapshot_index)
            .collect();
        assert_eq!(2, tail.len(), "newer WAL events were not replayed");
        assert!(
            tail.iter()
                .all(|event| event.kind == MatchEventKind::Rested),
            "unexpected tail events: {tail:?}"
        );

        // The snapshot's idempotency map is restored too: retrying a
        // pre-snapshot key must not place another order.
        let duplicate = client
            .write(&MatchEngineRequest::place_with_client_id(
                Order::new(OrderSide::Buy, 99.0, 1.0, 0),
                "pre-snapshot-0",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Some(0), duplicate.data.sequence);
        assert_order_state(&client, 5, "5").await.unwrap();

        node.shutdown().await.unwrap();
    });
}

/// A cursor taken before a snapshot still resumes exactly after the snapshot is
/// loaded and the WAL tail is replayed: same event ids, no duplicates and no
/// missing events.
#[test]
fn event_cursor_resumes_across_snapshot_and_restart() {
    C::run(async {
        let addr = TestAddr::new(21206);
        let temp = TempDir::new("event-cursor-snapshot");
        let storage = StorageConfig::new(temp.0.clone())
            .with_instance_prefix("event-cursor-snapshot")
            .with_max_events(64);
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        // Three events before the snapshot.
        for i in 0..3u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    10.0 + i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        let page = client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(3, page.events.len());
        let cursor = page.next_after.expect("tail cursor");
        let pre_snapshot_ids: Vec<EventId> =
            page.events.iter().map(|event| event.event_id).collect();

        node.raft.trigger().snapshot().await.unwrap();
        let deadline = Instant::now() + crate::common::wait_secs(15);
        loop {
            let metrics = client.metrics().await.unwrap();
            let snapshot = metrics.snapshot.map(|log_id| log_id.index);
            let purged = metrics.purged.map(|log_id| log_id.index);
            if let (Some(snapshot), Some(purged)) = (snapshot, purged)
                && purged >= snapshot
            {
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "snapshot/purge did not happen: snapshot={snapshot:?}, purged={purged:?}"
            );
            C::sleep(Duration::from_millis(50)).await;
        }
        assert!(storage.snapshot_dir(1).join("current.snap").exists());

        // Two events after the snapshot. They must be replayed from the WAL
        // tail when the node restarts.
        for i in 0..2u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    20.0 + i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        let page = client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(5, page.events.len());
        let pre_restart_ids: Vec<EventId> =
            page.events.iter().map(|event| event.event_id).collect();
        assert_eq!(pre_snapshot_ids.as_slice(), &pre_restart_ids[..3]);
        let tail_cursor = page.next_after.expect("tail cursor");

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();

        let restored = client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        let restored_ids: Vec<EventId> =
            restored.events.iter().map(|event| event.event_id).collect();
        assert_eq!(
            pre_restart_ids, restored_ids,
            "snapshot + WAL-tail restore changed event ids"
        );
        assert_eq!(Some(pre_restart_ids[0]), restored.oldest_event_id);
        assert_eq!(
            Some(*pre_restart_ids.last().unwrap()),
            restored.last_event_id
        );

        // Two events after the restart. Resuming from the pre-restart cursor
        // must return the two WAL-tail events and the two new ones, in order.
        for i in 0..2u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    30.0 + i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        let resumed = client
            .events(&EventsRequest {
                after: Some(cursor),
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        let resumed_ids: Vec<EventId> = resumed.events.iter().map(|event| event.event_id).collect();
        assert_eq!(4, resumed_ids.len(), "unexpected resumed page");
        assert_eq!(&pre_restart_ids[3..], &resumed_ids[..2]);
        assert!(
            resumed_ids.windows(2).all(|pair| pair[0] < pair[1]),
            "resumed ids are not strictly increasing: {resumed_ids:?}"
        );
        assert!(
            resumed_ids.iter().all(|id| *id > cursor),
            "a resumed event did not follow the cursor"
        );

        // The tail cursor is exact: only the post-restart events follow it.
        let tail = client
            .events(&EventsRequest {
                after: Some(tail_cursor),
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(2, tail.events.len());
        assert_eq!(
            &resumed_ids[2..],
            &tail
                .events
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>()[..]
        );
        assert!(
            tail.events
                .iter()
                .all(|event| event.kind == MatchEventKind::Rested),
            "unexpected post-restart events: {:?}",
            tail.events
        );

        node.shutdown().await.unwrap();
    });
}

/// If retention evicts the cursor, the gap is explicit: the page reports an
/// `oldest_event_id` after the cursor. The retained tail is gap-free and keeps
/// the same ids across a snapshot/restart; a cursor at the tail still resumes
/// exactly.
#[test]
fn event_cursor_reports_retention_gap_across_restart() {
    C::run(async {
        let addr = TestAddr::new(21207);
        let temp = TempDir::new("event-cursor-retention");
        let storage = StorageConfig::new(temp.0.clone())
            .with_instance_prefix("event-cursor-retention")
            .with_max_events(6);
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();

        // Three events, then snapshot them before overflow.
        for i in 0..3u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    10.0 + i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        let page = client
            .events(&EventsRequest {
                after: None,
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(3, page.events.len());
        let stale_cursor = page.next_after.expect("tail cursor");

        node.raft.trigger().snapshot().await.unwrap();
        let deadline = Instant::now() + crate::common::wait_secs(15);
        loop {
            let metrics = client.metrics().await.unwrap();
            let snapshot = metrics.snapshot.map(|log_id| log_id.index);
            let purged = metrics.purged.map(|log_id| log_id.index);
            if let (Some(snapshot), Some(purged)) = (snapshot, purged)
                && purged >= snapshot
            {
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "snapshot/purge did not happen: snapshot={snapshot:?}, purged={purged:?}"
            );
            C::sleep(Duration::from_millis(50)).await;
        }

        // Six more events overflow the six-event window and evict the three
        // events that include `stale_cursor`.
        for i in 0..6u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    9.0 - i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }

        let status = client.events_status().await.unwrap();
        assert_eq!(6, status.retained_events);
        assert_eq!(3, status.evictions_total);
        let oldest = status.oldest_event_id.expect("retained events");
        assert!(
            oldest > stale_cursor,
            "the evicted cursor must be older than the retained window"
        );

        let page = client
            .events(&EventsRequest {
                after: Some(stale_cursor),
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(6, page.events.len());
        assert_eq!(Some(oldest), page.oldest_event_id);
        assert_eq!(
            Some(oldest),
            page.events.first().map(|event| event.event_id)
        );
        assert_eq!(
            Some(page.events.last().unwrap().event_id),
            page.last_event_id
        );
        assert!(
            page.events
                .windows(2)
                .all(|pair| pair[0].event_id < pair[1].event_id),
            "retained events are not strictly increasing"
        );
        let retained_ids: Vec<EventId> = page.events.iter().map(|event| event.event_id).collect();
        let tail_cursor = page.next_after.expect("retained tail cursor");

        node.shutdown().await.unwrap();

        let node = start(addr, &storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();

        let status = client.events_status().await.unwrap();
        assert_eq!(6, status.retained_events);
        assert_eq!(3, status.evictions_total);
        assert_eq!(Some(oldest), status.oldest_event_id);

        // The retained tail is stable across restart and the eviction gap is
        // still explicit.
        let page = client
            .events(&EventsRequest {
                after: Some(stale_cursor),
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(6, page.events.len());
        assert_eq!(
            retained_ids,
            page.events
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>()
        );
        assert!(page.oldest_event_id.unwrap() > stale_cursor);

        // A cursor at the retained tail still resumes exactly after restart.
        for i in 0..2u64 {
            client
                .write(&MatchEngineRequest::place(Order::new(
                    OrderSide::Buy,
                    6.0 + i as f64,
                    1.0,
                    0,
                )))
                .await
                .unwrap()
                .unwrap();
        }
        let resumed = client
            .events(&EventsRequest {
                after: Some(tail_cursor),
                limit: Some(100),
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(2, resumed.events.len());
        assert!(
            resumed
                .events
                .iter()
                .all(|event| event.event_id > tail_cursor),
            "resumed events did not follow the tail cursor"
        );

        node.shutdown().await.unwrap();
    });
}

/// Backup/restore drill: capture a stopped node's `log/` and `snapshot/`
/// directories into a checksummed bundle, restore them into a fresh storage
/// root, boot a new node and compare the canonical state digest.
#[test]
fn backup_and_restore_preserve_the_engine_state_digest() {
    C::run(async {
        let addr = TestAddr::new(21208);
        let source = TempDir::new("backup-source");
        let restored_root = TempDir::new("backup-restored");
        let bundle = TempDir::new("backup-bundle");
        let bundle_path = bundle.0.join("raft-bundle");
        let storage = StorageConfig::new(source.0.clone()).with_instance_prefix("backup-drill");
        let restored_storage =
            StorageConfig::new(restored_root.0.clone()).with_instance_prefix("backup-drill");
        let config = test_config(SnapshotPolicy::LogsSinceLast(1_000_000));

        let node = start(addr, &storage, config.clone()).await.unwrap();
        let client = make_client(addr);
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await.unwrap();
        place_orders(&client).await.unwrap();
        // Persist a snapshot so the bundle really carries `snapshot/current.snap`
        // plus the WAL tail, not just a replayable log.
        node.state_machine.persist_snapshot().await.unwrap();
        let before: serde_json::Value =
            serde_json::from_str(&client.read(&"state_hash".to_string()).await.unwrap()).unwrap();
        node.shutdown().await.unwrap();

        let manifest = matchengine_raft::store::backup::create_data_backup(
            "engine",
            &storage.node_dir(1),
            &bundle_path,
            Some(serde_json::from_value(before.clone()).unwrap()),
        )
        .unwrap();
        assert_eq!(manifest.service, "engine");
        assert!(
            manifest
                .files
                .iter()
                .any(|file| file.path == "snapshot/current.snap"),
            "bundle must contain the persisted snapshot"
        );
        matchengine_raft::store::backup::verify_data_backup(&bundle_path).unwrap();
        matchengine_raft::store::backup::restore_data_backup(
            &bundle_path,
            &restored_storage.node_dir(1),
        )
        .unwrap();

        let node = start(addr, &restored_storage, config).await.unwrap();
        let client = make_client(addr);
        wait_for_leader(&client).await.unwrap();
        let after: serde_json::Value =
            serde_json::from_str(&client.read(&"state_hash".to_string()).await.unwrap()).unwrap();
        assert_eq!(after, before, "restored engine state digest differs");
        assert_eq!(
            "3",
            client
                .read(&"orderbook_sequence".to_string())
                .await
                .unwrap()
        );
        node.shutdown().await.unwrap();
    });
}
