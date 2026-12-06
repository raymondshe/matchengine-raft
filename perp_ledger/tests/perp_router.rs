//! D21 sequence→cell router: one engine stream split across two perp cells.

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
use matchengine_perp_ledger::api::ApiHandle;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::EngineTarget;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::ingest::EngineEvents;
use matchengine_perp_ledger::ingest::PerpRouter;
use matchengine_perp_ledger::ingest::RouterCell;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::PerpPosting;
use matchengine_perp_ledger::types::PostingRole;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::FeeAssetPolicy;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::SymbolConfig;
use openraft::async_runtime::WatchReceiver;

const ENGINE_ADDR: &str = "127.0.0.1:25021";
const ENGINE_ID: u64 = 1;
const TARGET: u64 = 1;
const INSTRUMENT: u32 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-perp-router-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_perp_leader(raft: &PerpRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("perp ledger did not elect itself");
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

struct Cell {
    raft: PerpRaft,
    api: ApiHandle,
    ledger: PerpLedgerClient,
}

async fn boot_cell(label: &str, user: u64, quote: u32) -> Cell {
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("perp-1"))]))
        .await
        .unwrap();
    wait_perp_leader(&raft).await;
    let api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine)
        .await
        .unwrap();
    let ledger = PerpLedgerClient::connect_lazy_uri(&api.addr.to_string()).unwrap();
    let base = matchengine_perp_ledger::types::asset_id(
        &SymbolConfig::new(1, 2, 4).unwrap().base_asset.code,
    );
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
    Cell { raft, api, ledger }
}

fn dispatcher(cell: &Cell, cell_id: u32) -> PerpDispatcher {
    PerpDispatcher::new(
        cell.ledger.clone(),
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

async fn wait_bound(ledger: &PerpLedgerClient, order_id: u128) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn router_splits_one_engine_stream_across_two_cells() {
    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);

    let cell_a = boot_cell("a", 7, quote).await;
    let cell_b = boot_cell("b", 8, quote).await;
    let cell_c = boot_cell("c", 9, quote).await;

    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&engine_dir).unwrap();
    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("perp-router"),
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

    // Maker buy rests in cell A, taker sell crosses from cell B. Each cell has
    // its own dispatcher recording its own cell on the bind.
    let mut dispatch_a = dispatcher(&cell_a, 10);
    let mut dispatch_b = dispatcher(&cell_b, 20);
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
        cell_b
            .ledger
            .submit(&place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_b.tick().await;
    wait_bound(&cell_b.ledger, 20).await;

    // The fill event id is reused below to prove a duplicate posting is skipped.
    let inspect = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let page = inspect.events(None, 500, 0).await.unwrap();
    let fill_event_id = page
        .events
        .iter()
        .find(|event| {
            event.kind == matchengine_raft::match_result::MatchEventKind::Fill
                && event.counterparty_sequence == Some(0)
        })
        .unwrap_or_else(|| panic!("cross-cell fill event: {:?}", page.events))
        .event_id;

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
                ledger: cell_b.ledger.clone(),
            },
        ],
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_unbound_grace(Duration::from_millis(200));
    router.start(false).await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        router.tick().await;
        let long = cell_a.ledger.position(7, INSTRUMENT).await.unwrap();
        let short = cell_b.ledger.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "router did not apply the cross-cell fill: {long:?} {short:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stats = router.stats();
    assert!(stats.cross_cell >= 1, "{stats:?}");
    assert!(!stats.halted, "{stats:?}");
    let cursor_a = cell_a.ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    let cursor_b = cell_b.ledger.cursor(TARGET, ENGINE_ID).await.unwrap();
    assert_eq!(cursor_a, router.cursor());
    assert_eq!(cursor_b, router.cursor());

    // A duplicate posting at the same event id is skipped, not re-applied.
    let cursor = cursor_a.expect("router cursor");
    let posting = PerpPosting {
        event_id: fill_event_id,
        kind: PerpEventKind::Fill,
        order_sequence: 0,
        counterparty_sequence: Some(1),
        previous_sequence: None,
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        fee: Fixed::ZERO,
        role: PostingRole::Maker,
    };
    let response = cell_a
        .ledger
        .apply_postings(TARGET, ENGINE_ID, cursor, vec![posting])
        .await
        .unwrap();
    let skipped = match response.outcome {
        PerpOutcome::PostingsIngested { skipped, .. } => skipped,
        other => panic!("unexpected duplicate posting outcome: {other:?}"),
    };
    assert_eq!(skipped, 1);

    // Amend a second resting order in cell A while the router follows the
    // stream. The dispatcher records the re-priced sequence and `bind_order`
    // drops the old one, so the router must resolve the Amended event through
    // the new binding instead of the old one.
    assert!(
        cell_a
            .ledger
            .submit(&place(40, 7, OrderSide::Buy, 42, 98, 2))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_a.tick().await;
    wait_bound(&cell_a.ledger, 40).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        router.tick().await;
        if cell_a.ledger.order(40).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_perp_ledger::types::OrderState::Open
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "order 40 did not rest"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let old_sequence = cell_a
        .ledger
        .order(40)
        .await
        .unwrap()
        .unwrap()
        .order
        .engine_sequence
        .unwrap();
    assert!(
        cell_a
            .ledger
            .amend_intent(
                40,
                Fixed::from_units(97),
                Fixed::from_units(2),
                Fixed::from_units(20),
            )
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_a.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = cell_a.ledger.order(40).await.unwrap().unwrap();
        if view.order.engine_sequence != Some(old_sequence) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "amend did not rebind order 40"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        router.tick().await;
        let view = cell_a.ledger.order(40).await.unwrap().unwrap();
        if view.order.price == Fixed::from_units(97)
            && view.order.state == matchengine_perp_ledger::types::OrderState::Open
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "router did not confirm the amend: {:?}",
            view.order
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!router.stats().halted, "{:?}", router.stats());

    // A sequence outside the router's cell set can never be routed: after the
    // short grace the target moves close-only on every router cell.
    let mut dispatch_c = dispatcher(&cell_c, 30);
    assert!(
        cell_c
            .ledger
            .submit(&place(30, 9, OrderSide::Buy, 32, 90, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatch_c.tick().await;
    wait_bound(&cell_c.ledger, 30).await;
    router.tick().await;
    assert!(router.stats().halted);
    for ledger in [&cell_a.ledger, &cell_b.ledger] {
        let status = ledger.target_status(TARGET).await.unwrap().unwrap();
        assert!(status.close_only, "router cell should be close-only");
    }
    assert!(cell_c.ledger.target_status(TARGET).await.unwrap().is_none());

    // A restarted router must observe the replicated close-only gate instead
    // of resuming the stream and retrying the fatal page.
    let events = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let mut restarted = PerpRouter::new(
        events,
        vec![
            RouterCell {
                cell: 10,
                ledger: cell_a.ledger.clone(),
            },
            RouterCell {
                cell: 20,
                ledger: cell_b.ledger.clone(),
            },
        ],
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_unbound_grace(Duration::from_millis(200));
    restarted.start(false).await.unwrap();
    assert!(restarted.stats().halted);

    cell_a.api.shutdown().await;
    cell_b.api.shutdown().await;
    cell_c.api.shutdown().await;
    let _ = engine.shutdown().await;
    cell_a.raft.shutdown().await.unwrap();
    cell_b.raft.shutdown().await.unwrap();
    cell_c.raft.shutdown().await.unwrap();
}
