//! End-to-end grid-observer test over the real ledger gRPC API.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_grid_core::SCALE;
use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::grid::GridParams;
use matchengine_ledger::grid::GridRisk;
use matchengine_ledger::grid::GridTrigger;
use matchengine_ledger::grid::STATUS_ACTIVE;
use matchengine_ledger::grid::STATUS_ARMED;
use matchengine_ledger::grid::STATUS_STOPPING;
use matchengine_ledger::grid::TRIGGER_ABOVE;

use matchengine_ledger::grid_observer::GridObservation;
use matchengine_ledger::grid_observer::GridObserver;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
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
        "matchengine-grid-observer-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open() -> (PathBuf, matchengine_ledger::LedgerRaft, LedgerStateMachine) {
    let dir = unique_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "grid-observer-test".to_string(),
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
    raft.initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(raft.metrics().borrow_watched().current_leader, Some(1));
    (dir, raft, state_machine)
}

fn params() -> GridParams {
    GridParams {
        product: 0,
        mode: 0,
        lower_price: SCALE * 129_800 / 100_000,
        upper_price: SCALE * 130_200 / 100_000,
        grid_count: 8,
        spacing: 0,
        quantity_per_grid: SCALE * 769 / 100,
        leverage: 1,
        initial_position: 0,
        base_asset: asset_id("GBP"),
        quote_asset: asset_id("USD"),
        margin_asset: asset_id("USD"),
        price_tick: SCALE / 100_000,
        qty_step: SCALE / 100,
        transfer_step: SCALE / 100,
        min_qty: SCALE / 100,
        max_grid_count: 200,
        allow_short: false,
        allow_cross_zero: false,
        max_leverage: 1,
        fee_buffer_bps: 2,
        initial_margin_rate_bps: 0,
        min_health_buffer: 0,
    }
}

fn risk() -> GridRisk {
    GridRisk {
        take_profit: Some(SCALE * 130_200 / 100_000),
        stop_loss: Some(SCALE * 129_800 / 100_000),
        range_action: Some(0),
        exit_slippage_bps: 50,
    }
}

async fn policy(client: &mut LedgerClient, entries_enabled: bool) {
    let response = client
        .submit(&LedgerCommand::SetGridAdmissionPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 8,
            max_active_grids: 100,
            max_grids_per_symbol: 10,
            max_same_fingerprint: 10,
            max_trigger_bucket: 10,
            max_tp_sl_bucket: 10,
            price_bucket_ticks: 100,
            max_grid_children_per_user: 100,
            max_grid_children_per_symbol: 100,
            reserved_risk_slots: 2,
            entries_enabled,
        })
        .await
        .unwrap();
    assert!(matches!(response.outcome, LedgerOutcome::Empty));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn observer_activates_triggered_grids_and_keeps_risk_exits_under_entry_kill_switch() {
    let (dir, raft, state_machine) = open().await;
    let api = matchengine_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let mut admin = LedgerClient::connect(api.addr).await.unwrap();
    let observer_ledger = LedgerClient::connect(api.addr).await.unwrap();
    for (asset, external_ref) in [(asset_id("GBP"), 1u128), (asset_id("USD"), 2u128)] {
        let response = admin
            .submit(&LedgerCommand::Deposit {
                user: 7,
                asset,
                amount: Fixed::from_units(200_000),
                external_ref,
            })
            .await
            .unwrap();
        assert!(matches!(response.outcome, LedgerOutcome::Applied { .. }));
    }
    policy(&mut admin, true).await;
    let trigger = GridTrigger {
        price: SCALE * 129_500 / 100_000,
        direction: TRIGGER_ABOVE,
    };
    for (name, ts) in [("armed-a", 100u64), ("armed-b", 101u64)] {
        let response = admin
            .submit(&LedgerCommand::CreateGrid {
                client_strategy_id: name.to_string(),
                user: 7,
                target: 7,
                symbol_id: 1,
                params: params(),
                risk: risk(),
                reference_price: None,
                trigger: Some(trigger),
                created_ts_ms: ts,
            })
            .await
            .unwrap();
        assert!(matches!(response.outcome, LedgerOutcome::Grid { .. }));
    }
    // Entries kill switch blocks start triggers while armed cards remain armed.
    policy(&mut admin, false).await;
    let mut observer = GridObserver::new(observer_ledger, 7, 16);
    let observation = GridObservation {
        target: 7,
        price: Fixed::from_raw(SCALE * 130_000 / 100_000),
        epoch: 200,
        source: 0,
        healthy: true,
    };
    let blocked = observer.tick(&observation).await.unwrap();
    assert_eq!(blocked.decisions, 0);
    let grids = admin.list_grids_shared(7, 0).await.unwrap().grids;
    assert!(grids.iter().all(|grid| grid.status == STATUS_ARMED));

    policy(&mut admin, true).await;
    let activated = observer.tick(&observation).await.unwrap();
    assert_eq!(activated.submitted, 2, "{activated:?}");
    assert_eq!(state_machine.state().await.orders().len(), 16);
    let grids = admin.list_grids_shared(7, 0).await.unwrap().grids;
    assert!(
        grids
            .iter()
            .all(|grid| grid.status == STATUS_ACTIVE && grid.revision == 2)
    );

    // Replaying the same observation is a no-op and creates no duplicate
    // children.
    let replay = observer.tick(&observation).await.unwrap();
    assert_eq!(replay.decisions, 0);
    assert_eq!(state_machine.state().await.orders().len(), 16);

    // Entries stay disabled, but TP/SL risk exits still evaluate and fence.
    policy(&mut admin, false).await;
    let take_profit = GridObservation {
        price: Fixed::from_raw(SCALE * 130_200 / 100_000),
        epoch: 300,
        ..observation
    };
    let exited = observer.tick(&take_profit).await.unwrap();
    assert_eq!(exited.submitted, 2, "{exited:?}");
    let grids = admin.list_grids_shared(7, 0).await.unwrap().grids;
    assert!(grids.iter().all(|grid| grid.status == STATUS_STOPPING));
    assert!(
        grids
            .iter()
            .all(|grid| { grid.pending_action.is_some_and(|action| action.kind == 2) })
    );

    api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
