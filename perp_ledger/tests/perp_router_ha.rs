//! D21 cross-cell router survives a perp-cell leader kill.
//!
//! The maker rests in a single-voter cell and the taker in a three-voter cell.
//! The taker binds, then that cell's elected leader is killed before the router
//! consumes the fill. The leader-aware router must follow the new leader,
//! resolve both bindings and apply the two clearing postings.

use std::collections::BTreeMap;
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
use matchengine_perp_ledger::api::ApiHandle;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::EngineTarget;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::ingest::EngineEvents;
use matchengine_perp_ledger::ingest::PerpRouter;
use matchengine_perp_ledger::ingest::RouterCell;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::network::grpc::LedgerGrpcNetworkFactory;
use matchengine_perp_ledger::network::grpc::RaftServerHandle;
use matchengine_perp_ledger::network::grpc::spawn_server_with_snapshot_limit;
use matchengine_perp_ledger::types::FundingNotional;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::FeeAssetPolicy;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::SymbolConfig;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;

const ENGINE_ADDR: &str = "127.0.0.1:25031";
const ENGINE_ID: u64 = 1;
const TARGET: u64 = 1;
const INSTRUMENT: u32 = 1;
const HA_API_BASE: u16 = 25042;
const HA_RAFT_BASE: u16 = 25052;
const API_PORT_OFFSET: u16 = 10;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-perp-router-ha-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

fn instrument(id: u32, target: u64, base: u32, quote: u32) -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: id,
        target,
        symbol_id: 1,
        base_asset: base,
        quote_asset: quote,
        settlement_asset: quote,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        max_leverage: 20,
        margin_tiers: vec![MarginTier {
            max_notional: Fixed::from_units(1_000_000),
            max_leverage: 20,
            maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
        }],
        funding_interval_ms: 8 * 60 * 60 * 1000,
        funding_notional: FundingNotional::Mark,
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

fn order(side: OrderSide, user: u64, price: i128, volume: i128) -> Order {
    let mut order = Order::new(
        match side {
            OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
            OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
        },
        Fixed::from_units(price),
        Fixed::from_units(volume),
        0,
    );
    order.symbol_id = 1;
    order.owner_id = Some(user);
    order
}

fn place(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> PerpCommand {
    PerpCommand::PlacePerpIntent {
        order_id,
        client_key: order_id,
        user,
        instrument: INSTRUMENT,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(volume),
        leverage: 10,
        reduce_only: false,
        hold_id,
        hold_amount: Fixed::from_units(price * volume / 10 + 1),
        engine_order: order(side, user, price, volume),
    }
}

async fn wait_single_leader(raft: &PerpRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("single-voter perp cell did not elect itself");
}

async fn wait_leader(voters: &[Voter], previous: Option<u64>) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        for voter in voters {
            let metrics = voter.raft.metrics();
            let current_leader = metrics.borrow_watched().current_leader;
            if current_leader == Some(voter.id) && Some(voter.id) != previous {
                return voter.id;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "perp cell did not elect a new leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_all_voters_know_leader(voters: &[Voter], leader: u64) {
    for voter in voters {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let metrics = voter.raft.metrics();
            if metrics.borrow_watched().current_leader == Some(leader) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "voter {} did not observe leader {leader}",
                voter.id
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn wait_engine_leader(client: &MatchEngineClient<MatchEngineTypeConfig>) {
    for _ in 0..200 {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(ENGINE_ID)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("engine did not elect itself");
}

async fn wait_bound(ledger: &PerpLedgerClient, order_id: u128) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if ledger
            .order(order_id)
            .await
            .unwrap()
            .is_some_and(|view| view.order.engine_sequence.is_some())
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "order {order_id} did not bind"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Cell {
    raft: PerpRaft,
    api: ApiHandle,
    ledger: PerpLedgerClient,
    dir: PathBuf,
}

async fn boot_cell(label: &str, user: u64, base: u32, quote: u32) -> Cell {
    let dir = unique_dir(label);
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: format!("perp-router-{label}"),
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
    raft.initialize(BTreeMap::from([(1, BasicNode::new("perp-1"))]))
        .await
        .unwrap();
    wait_single_leader(&raft).await;
    let api = api::spawn(raft.clone(), state_machine).await.unwrap();
    let ledger = PerpLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    assert!(
        ledger
            .submit(&PerpCommand::ConfigureInstrument {
                spec: instrument(INSTRUMENT, TARGET, base, quote)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&PerpCommand::CreditCollateral {
                transfer_id: user as u128,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
    );
    Cell {
        raft,
        api,
        ledger,
        dir,
    }
}

struct Voter {
    id: u64,
    raft: PerpRaft,
    api: Option<ApiHandle>,
    raft_server: Option<RaftServerHandle>,
    dir: PathBuf,
}

async fn open_voter(label: &str, id: u64) -> Voter {
    let dir = unique_dir(&format!("{label}-{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: format!("perp-router-ha-{label}"),
        election_timeout_min: 300,
        election_timeout_max: 600,
        heartbeat_interval: 100,
        enable_pre_vote: Some(true),
        ..Default::default()
    };
    let raft = openraft::Raft::new(
        id,
        Arc::new(config.validate().unwrap()),
        LedgerGrpcNetworkFactory::new(id),
        log,
        state_machine.clone(),
    )
    .await
    .unwrap();
    let raft_server = spawn_server_with_snapshot_limit(
        raft.clone(),
        std::net::SocketAddr::from(([127, 0, 0, 1], HA_RAFT_BASE + u16::try_from(id).unwrap())),
        1 << 20,
    )
    .await
    .unwrap();
    let api = api::spawn_at(
        raft.clone(),
        state_machine,
        std::net::SocketAddr::from(([127, 0, 0, 1], HA_API_BASE + u16::try_from(id).unwrap())),
        API_PORT_OFFSET,
    )
    .await
    .unwrap();
    Voter {
        id,
        raft,
        api: Some(api),
        raft_server: Some(raft_server),
        dir,
    }
}

async fn boot_ha_cell(label: &str, user: u64, base: u32, quote: u32) -> Vec<Voter> {
    let mut voters = Vec::new();
    for id in 1..=3 {
        voters.push(open_voter(label, id).await);
    }
    let members = voters
        .iter()
        .map(|voter| {
            (
                voter.id,
                BasicNode::new(format!(
                    "127.0.0.1:{}",
                    HA_RAFT_BASE + u16::try_from(voter.id).unwrap()
                )),
            )
        })
        .collect::<BTreeMap<_, _>>();
    voters[0].raft.initialize(members).await.unwrap();
    let leader = wait_leader(&voters, None).await;
    wait_all_voters_know_leader(&voters, leader).await;
    let addrs: Vec<String> = voters
        .iter()
        .map(|voter| {
            format!(
                "127.0.0.1:{}",
                HA_API_BASE + u16::try_from(voter.id).unwrap()
            )
        })
        .collect();
    let ledger = PerpLedgerClient::connect_lazy_uris(&addrs).unwrap();
    assert!(
        ledger
            .submit(&PerpCommand::ConfigureInstrument {
                spec: instrument(INSTRUMENT, TARGET, base, quote)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        ledger
            .submit(&PerpCommand::CreditCollateral {
                transfer_id: 1_000 + user as u128,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
    );
    voters
}

fn dispatcher(ledger: &PerpLedgerClient, cell_id: u32) -> PerpDispatcher {
    PerpDispatcher::new(
        ledger.clone(),
        BTreeMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )])
        .into_iter()
        .collect(),
        128,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_cell(cell_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_cell_router_follows_a_cell_leader_kill() {
    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);

    let base = matchengine_perp_ledger::types::asset_id(&symbol.base_asset.code);
    let cell_a = boot_cell("a", 7, base, quote).await;
    let mut cell_b = boot_ha_cell("b", 8, base, quote).await;
    let cell_b_ledger = PerpLedgerClient::connect_lazy_uris(
        &cell_b
            .iter()
            .map(|voter| {
                format!(
                    "127.0.0.1:{}",
                    HA_API_BASE + u16::try_from(voter.id).unwrap()
                )
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let old_leader = wait_leader(&cell_b, None).await;

    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&engine_dir).unwrap();
    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("perp-router-ha"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_ADDR.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut dispatch_a = dispatcher(&cell_a.ledger, 10);
    let mut dispatch_b = dispatcher(&cell_b_ledger, 20);
    assert!(
        cell_a
            .ledger
            .submit(&place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_a.tick().await;
    wait_bound(&cell_a.ledger, 10).await;
    assert!(
        cell_b_ledger
            .submit(&place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_b.tick().await;
    wait_bound(&cell_b_ledger, 20).await;

    // Force the router client to cache the leader through a follower redirect,
    // so the post-kill request starts from a known-dead cached endpoint.
    let follower_api = cell_b
        .iter()
        .find(|voter| voter.id != old_leader)
        .map(|voter| {
            format!(
                "127.0.0.1:{}",
                HA_API_BASE + u16::try_from(voter.id).unwrap()
            )
        })
        .expect("a follower survives the leader kill");
    let mut router_addrs = vec![follower_api];
    router_addrs.extend(cell_b.iter().map(|voter| {
        format!(
            "127.0.0.1:{}",
            HA_API_BASE + u16::try_from(voter.id).unwrap()
        )
    }));
    let router_ledger = PerpLedgerClient::connect_lazy_uris(&router_addrs).unwrap();
    router_ledger.account(8, quote).await.unwrap();

    // Kill the cell leader after the taker has bound but before the router
    // consumes the cross-cell fill. The router client still has that leader in
    // its cache, so every read must fall back and follow the new leader.
    let leader_index = cell_b
        .iter()
        .position(|voter| voter.id == old_leader)
        .expect("old leader is a voter");
    let mut leader = cell_b.remove(leader_index);
    leader.api.take().unwrap().shutdown().await;
    leader.raft_server.take().unwrap().shutdown().await;
    leader.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&leader.dir);
    let new_leader = wait_leader(&cell_b, Some(old_leader)).await;
    assert_ne!(new_leader, old_leader);
    wait_all_voters_know_leader(&cell_b, new_leader).await;

    let events = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let mut router = PerpRouter::new(
        events,
        vec![
            RouterCell {
                cell: 10,
                ledger: cell_a.ledger.clone(),
            },
            RouterCell {
                cell: 20,
                ledger: router_ledger.clone(),
            },
        ],
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_unbound_grace(Duration::from_millis(500));
    router.start(false).await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        router.tick().await;
        let long = cell_a.ledger.position(7, INSTRUMENT).await.unwrap();
        let short = router_ledger.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "router did not apply the fill after the leader kill: {long:?} {short:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stats = router.stats();
    assert!(stats.cross_cell >= 1, "{stats:?}");
    assert!(!stats.halted, "{stats:?}");
    let cursor_a = cell_a.ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    let cursor_b = cell_b_ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    assert_eq!(cursor_a, router.cursor());
    assert_eq!(cursor_b, router.cursor());

    // The next cross-cell fill must use the same client and the new leader
    // without falling back to the killed endpoint again.
    assert!(
        cell_a
            .ledger
            .submit(&place(30, 7, OrderSide::Buy, 32, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_a.tick().await;
    wait_bound(&cell_a.ledger, 30).await;
    assert!(
        cell_b_ledger
            .submit(&place(40, 8, OrderSide::Sell, 42, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_b.tick().await;
    wait_bound(&cell_b_ledger, 40).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        router.tick().await;
        let long = cell_a.ledger.position(7, INSTRUMENT).await.unwrap();
        let short = router_ledger.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(2))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-2))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "router did not continue after the leader kill: {long:?} {short:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let cursor_a = cell_a.ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    let cursor_b = cell_b_ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    assert_eq!(cursor_a, router.cursor());
    assert_eq!(cursor_b, router.cursor());
    assert!(router.stats().cross_cell >= 2, "{:?}", router.stats());

    cell_a.api.shutdown().await;
    let _ = engine.shutdown().await;
    cell_a.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&cell_a.dir);
    let _ = std::fs::remove_dir_all(&engine_dir);
    for mut voter in cell_b {
        voter.api.take().unwrap().shutdown().await;
        voter.raft_server.take().unwrap().shutdown().await;
        voter.raft.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(&voter.dir);
    }
}
