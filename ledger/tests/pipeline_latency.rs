//! End-to-end placement/settlement latency for the ledger-only pipeline.
//!
//! One ledger voter + one engine voter + a dispatcher + an ingestor. It
//! measures:
//!
//! - intent commit -> dispatcher binds the engine sequence (`Open`)
//! - taker intent commit -> engine fill -> ingestor applies the maker fill
//!
//! The first run uses the pre-watch behavior (25 ms idle poll, one event
//! stream per page). The second uses `AwaitPending` on the ledger's applied
//! watch and one persistent engine event stream. Print with `--nocapture`.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::dispatch::Dispatcher;
use matchengine_ledger::dispatch::EngineTarget;
use matchengine_ledger::ingest::GrpcEventSource;
use matchengine_ledger::ingest::IngestConfig;
use matchengine_ledger::ingest::Ingestor;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::OrderState;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use openraft::async_runtime::WatchReceiver;

const SAMPLES: u64 = 20;
const FILL_SAMPLES: u64 = 5;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-pipeline-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_ledger_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

async fn wait_engine_leader(client: &MatchEngineClient<MatchEngineTypeConfig>) {
    for _ in 0..200 {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(1)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("engine did not elect itself");
}

fn order_command(
    order_id: u128,
    side: matchengine_ledger::types::OrderSide,
    price: Fixed,
    volume: Fixed,
    hold_asset: u32,
    hold_amount: Fixed,
) -> LedgerCommand {
    let engine_side = match side {
        matchengine_ledger::types::OrderSide::Buy => OrderSide::Buy,
        matchengine_ledger::types::OrderSide::Sell => OrderSide::Sell,
    };
    let mut engine_order = Order::new(engine_side, price, volume, 0);
    engine_order.symbol_id = 1;
    LedgerCommand::PlaceIntent {
        order_id,
        client_key: order_id,
        user: 7,
        target: 1,
        side,
        base_asset: 1,
        quote_asset: 2,
        price,
        volume,
        hold_id: order_id,
        hold_asset,
        hold_amount,
        engine_order,
    }
}

async fn wait_for(
    client: &LedgerClient,
    order_id: u128,
    timeout: Duration,
    mut done: impl FnMut(&matchengine_ledger::types::OrderIntent) -> bool,
) -> Duration {
    let began = Instant::now();
    loop {
        if let Some(view) = client.order_shared(order_id).await.unwrap()
            && done(&view.order)
        {
            return began.elapsed();
        }
        assert!(
            began.elapsed() < timeout,
            "order {order_id} did not reach the expected state within {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

struct ModeResult {
    place: Vec<Duration>,
    fill: Vec<Duration>,
    await_ready: u64,
    await_timeouts: u64,
    ingestor_pages: u64,
}

async fn run_mode(
    engine_http: &str,
    await_pending: Duration,
    persistent_stream: bool,
) -> ModeResult {
    let ledger_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        LedgerLogStore::open_with_segment_size_and_sync(ledger_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = LedgerStateMachine::open(ledger_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "pipeline-latency".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_ledger_leader(&raft).await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();

    let mut client = LedgerClient::connect(api.addr).await.unwrap();
    for (asset, amount, reference) in [(2, 1_000_000, 10), (1, 10_000, 11)] {
        assert!(
            client
                .submit(&LedgerCommand::Deposit {
                    user: 7,
                    asset,
                    amount: Fixed::from_units(amount),
                    external_ref: reference,
                })
                .await
                .unwrap()
                .is_ok()
        );
    }

    let engine = build_match_engine_node(
        1,
        engine_http.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("pipeline-latency"),
    )
    .await
    .unwrap();
    let engine_client = MatchEngineClient::<MatchEngineTypeConfig>::new(1, engine_http.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(SymbolConfig::new(1, 2, 4).unwrap())
        .await
        .unwrap()
        .unwrap();

    let targets = HashMap::from([(
        1,
        EngineTarget {
            http_addr: engine_http.to_string(),
            engine_id: 1,
        },
    )]);
    let mut dispatcher = Dispatcher::new(
        LedgerClient::connect(api.addr).await.unwrap(),
        targets,
        128,
        Duration::from_millis(25),
    )
    .unwrap()
    .with_lease(700, 10_000)
    .with_grace(0)
    .with_await_pending(await_pending);
    let (dispatch_stop, dispatch_rx) = tokio::sync::oneshot::channel::<()>();
    let dispatcher_task = tokio::spawn(async move {
        dispatcher
            .run_until(async {
                let _ = dispatch_rx.await;
            })
            .await;
        dispatcher
    });

    let source = GrpcEventSource::connect(engine_http)
        .await
        .unwrap()
        .with_persistent_stream(persistent_stream);
    let sink = LedgerClient::connect(api.addr).await.unwrap();
    let mut ingest_config = IngestConfig::new(1, 1);
    ingest_config.page_limit = 100;
    ingest_config.idle_wait_ms = 50;
    let mut ingestor = Ingestor::new(source, sink, ingest_config).await.unwrap();
    let (ingest_stop, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingestor_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_rx.await;
            })
            .await;
        ingestor
    });

    // Warm-up: one resting buy and one crossing sell, so the dispatcher and
    // ingestor are fully wired before timing.
    let warm_buy = 1_000u128;
    client
        .submit_shared(&order_command(
            warm_buy,
            matchengine_ledger::types::OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            2,
            Fixed::from_units(100),
        ))
        .await
        .unwrap();
    wait_for(&client, warm_buy, Duration::from_secs(3), |order| {
        order.state == OrderState::Open
    })
    .await;
    let warm_sell = 1_001u128;
    client
        .submit_shared(&order_command(
            warm_sell,
            matchengine_ledger::types::OrderSide::Sell,
            Fixed::from_units(90),
            Fixed::from_units(1),
            1,
            Fixed::from_units(1),
        ))
        .await
        .unwrap();
    wait_for(&client, warm_buy, Duration::from_secs(3), |order| {
        order.filled_volume >= Fixed::from_units(1)
    })
    .await;

    let mut place = Vec::with_capacity(SAMPLES as usize);
    let mut makers = Vec::with_capacity(SAMPLES as usize);
    for index in 0..SAMPLES {
        let order_id = 2_000 + index as u128;
        let began = Instant::now();
        client
            .submit_shared(&order_command(
                order_id,
                matchengine_ledger::types::OrderSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(1),
                2,
                Fixed::from_units(100),
            ))
            .await
            .unwrap();
        let elapsed = wait_for(&client, order_id, Duration::from_secs(3), |order| {
            order.state == OrderState::Open
        })
        .await;
        let _ = elapsed;
        place.push(began.elapsed());
        makers.push(order_id);
    }

    let mut fill = Vec::with_capacity(FILL_SAMPLES as usize);
    // Let the ingestor drain the placement rests before timing fills, so the
    // fill sample measures the fill path rather than a pre-existing backlog.
    tokio::time::sleep(Duration::from_millis(500)).await;
    for (index, maker) in makers.iter().take(FILL_SAMPLES as usize).enumerate() {
        let taker = 3_000 + index as u128;
        let began = Instant::now();
        client
            .submit_shared(&order_command(
                taker,
                matchengine_ledger::types::OrderSide::Sell,
                Fixed::from_units(90),
                Fixed::from_units(1),
                1,
                Fixed::from_units(1),
            ))
            .await
            .unwrap();
        wait_for(&client, *maker, Duration::from_secs(3), |order| {
            order.filled_volume >= Fixed::from_units(1)
        })
        .await;
        fill.push(began.elapsed());
    }

    let _ = dispatch_stop.send(());
    let dispatcher = dispatcher_task.await.unwrap();
    let _ = ingest_stop.send(());
    let ingestor = ingestor_task.await.unwrap();
    let result = ModeResult {
        place,
        fill,
        await_ready: dispatcher.stats().await_ready,
        await_timeouts: dispatcher.stats().await_timeouts,
        ingestor_pages: ingestor.stats().pages,
    };

    engine.shutdown().await.unwrap();
    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(ledger_dir);
    let _ = std::fs::remove_dir_all(engine_dir);
    result
}

fn percentile(samples: &[Duration], p: f64) -> Duration {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn report(label: &str, result: &ModeResult) {
    println!(
        "{label}: place p50={:?} p99={:?}  fill p50={:?} p99={:?}  await_ready={} await_timeouts={} pages={}",
        percentile(&result.place, 0.50),
        percentile(&result.place, 0.99),
        percentile(&result.fill, 0.50),
        percentile(&result.fill, 0.99),
        result.await_ready,
        result.await_timeouts,
        result.ingestor_pages
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
#[ignore = "pipeline latency benchmark; run with --ignored --nocapture"]
async fn intent_to_engine_to_ledger_latency() {
    let baseline = run_mode("127.0.0.1:24996", Duration::ZERO, false).await;
    let await_only = run_mode("127.0.0.1:24997", Duration::from_millis(1_000), false).await;
    let persistent_only = run_mode("127.0.0.1:24998", Duration::ZERO, true).await;
    let watch = run_mode("127.0.0.1:24999", Duration::from_millis(1_000), true).await;

    report("baseline (poll 25ms, one stream/page)", &baseline);
    report("await only (AwaitPending, one stream/page)", &await_only);
    report("persistent only (poll 25ms, one stream)", &persistent_only);
    report("watch (AwaitPending, persistent stream)", &watch);

    assert_eq!(baseline.place.len(), SAMPLES as usize);
    assert_eq!(watch.place.len(), SAMPLES as usize);
    assert_eq!(watch.fill.len(), FILL_SAMPLES as usize);
    assert!(
        watch.await_ready > 0,
        "the dispatcher never used the AwaitPending wake"
    );
    assert!(
        watch.ingestor_pages > 0,
        "the ingestor never fetched a page"
    );
}
