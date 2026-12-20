//! Vertical slice: perp intent → dispatcher → engine → ingestor → position.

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
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::dispatch::EngineTarget;
use matchengine_perp_ledger::dispatch::PerpDispatcher;
use matchengine_perp_ledger::ingest::EngineEvents;
use matchengine_perp_ledger::ingest::PerpIngestor;
use matchengine_perp_ledger::ingest::PerpIngestorSet;
use matchengine_perp_ledger::mark::MarkView;
use matchengine_perp_ledger::mark::trigger_once;
use matchengine_perp_ledger::network::NoopNetworkFactory;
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
use matchengine_raft::order_book::OrderSide as EngineOrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::store::MatchEngineRequest;
use openraft::async_runtime::WatchReceiver;

const ENGINE_ADDR: &str = "127.0.0.1:25001";
const ENGINE_ID: u64 = 1;
const TARGET: u64 = 1;
const INSTRUMENT: u32 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-perp-pipeline-{label}-{}-{nanos}-{counter}",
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

fn order_fixed(side: OrderSide, user: u64, price: Fixed, volume: Fixed) -> Order {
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
    order.owner_id = Some(user);
    order
}

fn order(side: OrderSide, user: u64, price: i128, volume: i128) -> Order {
    order_fixed(
        side,
        user,
        Fixed::from_units(price),
        Fixed::from_units(volume),
    )
}

fn place(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> PerpCommand {
    place_on(INSTRUMENT, order_id, user, side, hold_id, price, volume)
}

fn place_on(
    instrument: u32,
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
        instrument,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatcher_and_ingestor_turn_a_fill_into_positions() {
    let perp_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-pipeline".to_string(),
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
    let perp_api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let perp = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let base = matchengine_perp_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);
    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(INSTRUMENT, TARGET, base, quote)
        })
        .await
        .unwrap()
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            perp.submit(&PerpCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
        );
    }

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("perp-pipeline"),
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

    let events = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let mut ingestor = PerpIngestor::new(
        PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap(),
        events,
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(25),
    );
    ingestor.start(true).await.unwrap();
    let (ingest_tx, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingest_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_rx.await;
            })
            .await;
    });

    let dispatcher_ledger = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();
    let mut dispatcher = PerpDispatcher::new(
        dispatcher_ledger,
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
    .unwrap();
    assert!(
        perp.submit(&place(10, 8, OrderSide::Sell, 12, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        perp.submit(&place(20, 7, OrderSide::Buy, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );

    // Both pending submit records are claimed together and coalesced into one
    // engine Batch for this target.
    dispatcher.tick().await;
    let dispatch_stats = dispatcher.stats();
    assert_eq!(dispatch_stats.submitted, 2);
    assert_eq!(dispatch_stats.batches, 1);
    let ledger_stats = perp.read_json("stats").await.unwrap();
    assert_eq!(ledger_stats["pending_outbox"], serde_json::json!(0));
    assert_eq!(ledger_stats["outbox_leases"], serde_json::json!(0));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let long = perp.position(7, INSTRUMENT).await.unwrap();
        let short = perp.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "fill did not reach both positions"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let long = perp.position(7, INSTRUMENT).await.unwrap().unwrap();
    assert_eq!(long.position.entry_price, Fixed::from_units(100));
    let short = perp.position(8, INSTRUMENT).await.unwrap().unwrap();
    assert_eq!(short.position.entry_price, Fixed::from_units(100));

    // Amend path: the dispatcher writes the engine amend but deliberately
    // leaves confirmation to the ingestor, so a fill ordered before the
    // Amended event still applies the old terms.
    assert!(
        perp.submit(&place(30, 7, OrderSide::Buy, 102, 99, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let order = perp.order(30).await.unwrap().unwrap();
        if order.order.state == matchengine_perp_ledger::types::OrderState::Open {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "per-30 order did not bind before amend"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let before_amend = dispatcher.stats();
    assert!(
        perp.amend_intent(
            30,
            Fixed::from_units(98),
            Fixed::from_units(1),
            Fixed::from_units(10)
        )
        .await
        .is_ok()
    );
    assert!(
        perp.order(30)
            .await
            .unwrap()
            .unwrap()
            .order
            .pending_amend
            .is_some()
    );
    dispatcher.tick().await;
    assert_eq!(dispatcher.stats().amended, before_amend.amended + 1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = perp.order(30).await.unwrap().unwrap();
        if view.order.price == Fixed::from_units(98)
            && view.order.pending_amend.is_none()
            && view.amend == Some(matchengine_perp_ledger::types::OutboxState::Done)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "amend did not confirm through the ingestor"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders
            .iter()
            .any(|order| order.price == Fixed::from_units(98)),
        "engine book did not reflect the amended price: {orders:?}"
    );

    // TP/SL path: a mark-triggered reduce-only conditional is a logged
    // decision, then an ordinary outbox submit. The trigger service never
    // writes an untracked engine order.
    assert!(
        perp.submit(&PerpCommand::PlacePerpConditional {
            order_id: 40,
            client_key: 40,
            user: 7,
            instrument: INSTRUMENT,
            side: OrderSide::Sell,
            price: Fixed::from_units(120),
            volume: Fixed::from_units(1),
            leverage: 10,
            reduce_only: true,
            trigger_kind: matchengine_perp_ledger::types::TriggerKind::TakeProfit,
            trigger_price: Fixed::from_units(110),
            trigger_source: matchengine_perp_ledger::types::TriggerSource::Mark,
            engine_order: order(OrderSide::Sell, 7, 120, 1),
        })
        .await
        .unwrap()
        .is_ok()
    );
    assert_eq!(
        perp.conditional(40).await.unwrap().unwrap().state,
        "pending"
    );
    assert_eq!(
        perp.triggerable(INSTRUMENT, Fixed::from_units(109), 10)
            .await
            .unwrap()
            .len(),
        0
    );
    let view = MarkView::from_mark(
        INSTRUMENT,
        1,
        Fixed::from_units(111),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
    );
    let triggered = trigger_once(&perp, INSTRUMENT, &view, 10).await.unwrap();
    assert_eq!(triggered, 1);
    let conditional = perp.conditional(40).await.unwrap().unwrap();
    assert_eq!(conditional.state, "triggered");
    let decision_id = conditional
        .decision_id
        .expect("mark trigger decision")
        .parse::<u128>()
        .unwrap();
    assert_eq!(
        perp.decision(decision_id).await.unwrap().unwrap().mark,
        Fixed::from_units(111)
    );
    dispatcher.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = perp.order(40).await.unwrap();
        if view.as_ref().is_some_and(|view| {
            view.order.state == matchengine_perp_ledger::types::OrderState::Open
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "triggered conditional did not bind: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders
            .iter()
            .any(|order| order.price == Fixed::from_units(120)),
        "engine book did not contain the triggered take-profit: {orders:?}"
    );

    // A 256-conditional burst is drained in two 128-command ledger batches.
    let qty = Fixed::from_units(1) / Fixed::from_units(1_000);
    let mut burst = Vec::with_capacity(256);
    for offset in 0..256u128 {
        let order_id = 1_000 + offset;
        burst.push(PerpCommand::PlacePerpConditional {
            order_id,
            client_key: order_id,
            user: 7,
            instrument: INSTRUMENT,
            side: OrderSide::Sell,
            price: Fixed::from_units(115),
            volume: qty,
            leverage: 10,
            reduce_only: false,
            trigger_kind: matchengine_perp_ledger::types::TriggerKind::TakeProfit,
            trigger_price: Fixed::from_units(100),
            trigger_source: matchengine_perp_ledger::types::TriggerSource::Mark,
            engine_order: order_fixed(OrderSide::Sell, 7, Fixed::from_units(115), qty),
        });
    }
    for chunk in burst.chunks(128) {
        let responses = perp.submit_batch(chunk).await.unwrap();
        assert!(
            responses.iter().all(|response| response.is_ok()),
            "conditional burst was rejected: {responses:?}"
        );
    }
    let burst_triggered = trigger_once(&perp, INSTRUMENT, &view, 256).await.unwrap();
    assert_eq!(burst_triggered, 256);
    assert!(
        perp.triggerable(INSTRUMENT, view.mark, 300)
            .await
            .unwrap()
            .is_empty()
    );

    // Close-only gate: a new place is rejected while cancels continue.
    assert!(
        perp.set_target_status(TARGET, true, "test close-only")
            .await
            .unwrap()
            .is_ok()
    );
    let rejected = perp
        .submit(&place(50, 7, OrderSide::Buy, 52, 90, 1))
        .await
        .unwrap();
    assert!(
        matches!(
            rejected.outcome,
            matchengine_perp_ledger::types::PerpOutcome::Rejected {
                code: matchengine_perp_ledger::types::PerpErrorCode::TargetClosed
            }
        ),
        "close-only target should reject a new place: {rejected:?}"
    );

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}

const ENGINE_RISK: &str = "127.0.0.1:25013";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn liquidation_pipeline_closes_at_the_bankruptcy_waterfall() {
    let perp_dir = unique_dir("ledger-risk");
    let engine_dir = unique_dir("engine-risk");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-risk".to_string(),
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
    let perp_api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let perp = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let base = matchengine_perp_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);
    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(INSTRUMENT, TARGET, base, quote)
        })
        .await
        .unwrap()
        .is_ok()
    );
    for (index, user) in [7u64, 8, 9].into_iter().enumerate() {
        assert!(
            perp.submit(&PerpCommand::CreditCollateral {
                transfer_id: index as u128 + 1,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
        );
    }

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_RISK.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("perp-risk"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_RISK.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let events = EngineEvents::connect(ENGINE_RISK).unwrap();
    let mut ingestor = PerpIngestor::new(
        PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap(),
        events,
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(25),
    );
    ingestor.start(true).await.unwrap();
    let (ingest_tx, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingest_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_rx.await;
            })
            .await;
    });

    let dispatcher_ledger = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();
    let mut dispatcher = PerpDispatcher::new(
        dispatcher_ledger,
        BTreeMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_RISK.to_string(),
                engine_id: ENGINE_ID,
            },
        )])
        .into_iter()
        .collect(),
        128,
        Duration::from_millis(10),
    )
    .unwrap();

    // Open a 10x long for user 7 against user 8's short.
    assert!(
        perp.submit(&place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        perp.submit(&place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let long = perp.position(7, INSTRUMENT).await.unwrap();
        let short = perp.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "initial perp fill did not reach the positions"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Funding: a 1-unit cumulative index makes the long pay the short one
    // unit of margin. The bounded sweep is driven through the public client.
    assert!(
        perp.begin_funding_sweep(INSTRUMENT, 1, Fixed::from_units(1), now_ms())
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        perp.settle_funding_chunk(INSTRUMENT, 1, 1, Fixed::from_units(1), 10)
            .await
            .unwrap()
            .is_ok()
    );
    assert!(perp.end_funding_sweep(INSTRUMENT, 1).await.unwrap().is_ok());
    assert_eq!(
        perp.position(7, INSTRUMENT)
            .await
            .unwrap()
            .unwrap()
            .position
            .margin,
        Fixed::from_units(9)
    );
    assert_eq!(
        perp.position(8, INSTRUMENT)
            .await
            .unwrap()
            .unwrap()
            .position
            .margin,
        Fixed::from_units(11)
    );

    // The only bid is a fresh user 9 at 89. The liquidation IOC sell at the
    // 500 bps band edge (84.55) fills at 89, one unit worse than the
    // position's 90 bankruptcy price.
    assert!(
        perp.submit(&place(30, 9, OrderSide::Buy, 32, 89, 1))
            .await
            .unwrap()
            .is_ok()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        dispatcher.tick().await;
        let view = perp.order(30).await.unwrap().unwrap();
        if view.order.state == matchengine_perp_ledger::types::OrderState::Open {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "liquidation bid did not bind: {view:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        perp.set_mark_checkpoint(
            2,
            vec![(
                INSTRUMENT,
                matchengine_perp_ledger::types::MarkPoint {
                    index: Fixed::from_units(89),
                    mark: Fixed::from_units(89),
                    timestamp_ms: now_ms(),
                },
            )],
        )
        .await
        .unwrap()
        .is_ok()
    );
    let position_seq = perp
        .position(7, INSTRUMENT)
        .await
        .unwrap()
        .unwrap()
        .position
        .updated_seq;
    let decision_id =
        matchengine_perp_ledger::liquidation::liquidation_decision_id(INSTRUMENT, position_seq, 2);
    let liquidation = perp
        .start_liquidation(
            decision_id,
            7,
            INSTRUMENT,
            position_seq,
            Fixed::from_units(1),
            2,
            Fixed::from_units(89),
            "risk pipeline",
            "test",
        )
        .await
        .unwrap();
    assert!(
        matches!(
            liquidation.outcome,
            matchengine_perp_ledger::types::PerpOutcome::Liquidation { .. }
        ),
        "liquidation decision: {liquidation:?}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        dispatcher.tick().await;
        let long = perp.position(7, INSTRUMENT).await.unwrap();
        let maker = perp.position(9, INSTRUMENT).await.unwrap();
        let long_closed = long.as_ref().is_none_or(|view| !view.position.is_open());
        if long_closed && maker.is_some_and(|view| view.position.size == Fixed::from_units(1)) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "liquidation fill did not reach the positions: long={long:?} maker={maker:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let closed = perp.position(7, INSTRUMENT).await.unwrap();
    assert!(closed.is_none_or(|view| !view.position.is_open()));
    let maker = perp.position(9, INSTRUMENT).await.unwrap().unwrap();
    assert_eq!(maker.position.entry_price, Fixed::from_units(89));
    assert_eq!(
        perp.insurance(1).await.unwrap().unwrap().balance,
        Fixed::ZERO
    );
    // User 8's profitable short absorbs the one-unit deficit in margin.
    let short = perp.position(8, INSTRUMENT).await.unwrap().unwrap();
    assert_eq!(short.position.margin, Fixed::from_units(9));
    let status = perp.target_status(TARGET).await.unwrap();
    assert!(
        status.as_ref().is_none_or(|status| !status.close_only),
        "liquidation closed the target: {status:?}"
    );

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}

const ENGINE_AUCTION: &str = "127.0.0.1:25014";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn liquidation_auction_pairs_engine_adl_before_the_book() {
    let perp_dir = unique_dir("ledger-auction");
    let engine_dir = unique_dir("engine-auction");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-auction".to_string(),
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
    let perp_api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let perp = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let base = matchengine_perp_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);
    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(INSTRUMENT, TARGET, base, quote)
        })
        .await
        .unwrap()
        .is_ok()
    );
    for (index, user) in [7u64, 8, 9].into_iter().enumerate() {
        assert!(
            perp.submit(&PerpCommand::CreditCollateral {
                transfer_id: index as u128 + 1,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
        );
    }

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_AUCTION.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("perp-auction"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_AUCTION.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let events = EngineEvents::connect(ENGINE_AUCTION).unwrap();
    let mut ingestor = PerpIngestor::new(
        PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap(),
        events,
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(25),
    );
    ingestor.start(true).await.unwrap();
    let (ingest_tx, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingest_task = tokio::spawn(async move {
        ingestor
            .run_until(async {
                let _ = ingest_rx.await;
            })
            .await;
    });

    let dispatcher_ledger = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();
    let mut dispatcher = PerpDispatcher::new(
        dispatcher_ledger,
        BTreeMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_AUCTION.to_string(),
                engine_id: ENGINE_ID,
            },
        )])
        .into_iter()
        .collect(),
        128,
        Duration::from_millis(10),
    )
    .unwrap();

    assert!(
        perp.submit(&place(10, 7, OrderSide::Buy, 12, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        perp.submit(&place(20, 8, OrderSide::Sell, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let long = perp.position(7, INSTRUMENT).await.unwrap();
        let short = perp.position(8, INSTRUMENT).await.unwrap();
        if long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "initial auction positions did not fill"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A competing bid at 89 gives the book liquidity, but the bankruptcy-price
    // ADL buy at 90 must win the liquidation IOC.
    assert!(
        perp.submit(&place(30, 9, OrderSide::Buy, 32, 89, 1))
            .await
            .unwrap()
            .is_ok()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        dispatcher.tick().await;
        if perp.order(30).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_perp_ledger::types::OrderState::Open
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "competing bid did not rest"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        perp.set_mark_checkpoint(
            2,
            vec![(
                INSTRUMENT,
                matchengine_perp_ledger::types::MarkPoint {
                    index: Fixed::from_units(89),
                    mark: Fixed::from_units(89),
                    timestamp_ms: now_ms(),
                },
            )],
        )
        .await
        .unwrap()
        .is_ok()
    );
    let position_seq = perp
        .position(7, INSTRUMENT)
        .await
        .unwrap()
        .unwrap()
        .position
        .updated_seq;
    let decision_id =
        matchengine_perp_ledger::liquidation::liquidation_decision_id(INSTRUMENT, position_seq, 2);
    let liquidation = perp
        .start_liquidation_auction(
            decision_id,
            7,
            INSTRUMENT,
            position_seq,
            Fixed::from_units(1),
            2,
            Fixed::from_units(89),
            "auction pipeline",
            "test",
        )
        .await
        .unwrap();
    assert!(
        matches!(
            liquidation.outcome,
            matchengine_perp_ledger::types::PerpOutcome::Liquidation { .. }
        ),
        "auction liquidation decision: {liquidation:?}"
    );
    // The ADL counterparty order is durable before the dispatcher writes it.
    let risk = perp.risk_orders(INSTRUMENT, 10).await.unwrap();
    assert_eq!(risk.len(), 1, "expected one engine ADL order: {risk:?}");
    assert_eq!(risk[0].user, 8);
    assert_eq!(risk[0].side, OrderSide::Buy);
    assert!(risk[0].reduce_only);
    assert_eq!(risk[0].price, Fixed::from_units(90));
    assert_eq!(risk[0].volume, Fixed::from_units(1));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        dispatcher.tick().await;
        let long = perp.position(7, INSTRUMENT).await.unwrap();
        let short = perp.position(8, INSTRUMENT).await.unwrap();
        let long_closed = long.as_ref().is_none_or(|view| !view.position.is_open());
        let short_closed = short.as_ref().is_none_or(|view| !view.position.is_open());
        if long_closed && short_closed {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            let risk = perp.risk_orders(INSTRUMENT, 10).await.unwrap();
            let user9 = perp.position(9, INSTRUMENT).await.unwrap();
            let order30 = perp.order(30).await.unwrap();
            panic!(
                "auction fill did not close both sides: long={long:?} short={short:?} \
                 risk={risk:?} user9={user9:?} order30={order30:?} stats={:?}",
                dispatcher.stats()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(perp.risk_orders(INSTRUMENT, 10).await.unwrap().is_empty());
    assert_eq!(
        perp.insurance(1).await.unwrap().unwrap().balance,
        Fixed::ZERO
    );
    // The competing user-9 bid was not touched.
    assert!(
        perp.order(30).await.unwrap().is_some_and(
            |view| view.order.state == matchengine_perp_ledger::types::OrderState::Open
        )
    );
    assert!(
        perp.target_status(TARGET)
            .await
            .unwrap()
            .as_ref()
            .is_none_or(|status| !status.close_only)
    );

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}

const ENGINE_A: &str = "127.0.0.1:25011";
const ENGINE_B: &str = "127.0.0.1:25012";
const ENGINE_LEADER_A: &str = "127.0.0.1:25015";
const ENGINE_LEADER_B: &str = "127.0.0.1:25016";
const ENGINE_LEADER_C: &str = "127.0.0.1:25017";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_target_dispatcher_and_ingestor_set_share_one_process() {
    let perp_dir = unique_dir("ledger-multi");
    std::fs::create_dir_all(&perp_dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-pipeline-multi".to_string(),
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
    let perp_api = matchengine_perp_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let perp = PerpLedgerClient::connect_lazy_uri(&perp_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let base = matchengine_perp_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_perp_ledger::types::asset_id(&symbol.quote_asset.code);
    for id in [1u32, 2] {
        assert!(
            perp.submit(&PerpCommand::ConfigureInstrument {
                spec: instrument(id, u64::from(id), base, quote),
            })
            .await
            .unwrap()
            .is_ok()
        );
    }
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            perp.submit(&PerpCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: quote,
                amount: Fixed::from_units(1_000),
            })
            .await
            .unwrap()
            .is_ok()
        );
    }

    let engine_a_dir = unique_dir("engine-a");
    let engine_b_dir = unique_dir("engine-b");
    std::fs::create_dir_all(&engine_a_dir).unwrap();
    std::fs::create_dir_all(&engine_b_dir).unwrap();
    let engine_a = build_match_engine_node(
        1,
        ENGINE_A.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_a_dir).with_instance_prefix("perp-pipeline-a"),
    )
    .await
    .unwrap();
    let engine_b = build_match_engine_node(
        1,
        ENGINE_B.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_b_dir).with_instance_prefix("perp-pipeline-b"),
    )
    .await
    .unwrap();
    let client_a = MatchEngineClient::<MatchEngineTypeConfig>::new(1, ENGINE_A.to_string());
    let client_b = MatchEngineClient::<MatchEngineTypeConfig>::new(1, ENGINE_B.to_string());
    client_a.init().await.unwrap().unwrap();
    client_b.init().await.unwrap().unwrap();
    wait_engine_leader(&client_a).await;
    wait_engine_leader(&client_b).await;
    client_a
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    client_b.provision_symbol(symbol).await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut set = PerpIngestorSet::new(vec![
        PerpIngestor::new(
            perp.clone(),
            EngineEvents::connect(ENGINE_A).unwrap(),
            1,
            1,
            500,
            Duration::from_millis(20),
        ),
        PerpIngestor::new(
            perp.clone(),
            EngineEvents::connect(ENGINE_B).unwrap(),
            2,
            1,
            500,
            Duration::from_millis(20),
        ),
    ]);
    set.start(true).await.unwrap();
    assert_eq!(set.len(), 2);
    let (ingest_tx, ingest_rx) = tokio::sync::oneshot::channel::<()>();
    let ingest_task = tokio::spawn(async move {
        set.run_until(async {
            let _ = ingest_rx.await;
        })
        .await;
    });

    let mut dispatcher = PerpDispatcher::new(
        perp.clone(),
        BTreeMap::from([
            (
                1,
                EngineTarget {
                    http_addr: ENGINE_A.to_string(),
                    engine_id: 1,
                },
            ),
            (
                2,
                EngineTarget {
                    http_addr: ENGINE_B.to_string(),
                    engine_id: 1,
                },
            ),
        ])
        .into_iter()
        .collect(),
        128,
        Duration::from_millis(10),
    )
    .unwrap()
    .with_lease(555, 5_000);

    // Two resting orders per target, so each target group is a real engine
    // batch and the two targets are dispatched by the same process.
    for (instrument, sell_id, buy_id) in [(1u32, 10u128, 11u128), (2, 20, 21)] {
        assert!(
            perp.submit(&place_on(
                instrument,
                sell_id,
                8,
                OrderSide::Sell,
                12,
                101,
                1
            ))
            .await
            .unwrap()
            .is_ok()
        );
        assert!(
            perp.submit(&place_on(instrument, buy_id, 7, OrderSide::Buy, 22, 99, 1))
                .await
                .unwrap()
                .is_ok()
        );
    }

    dispatcher.tick().await;
    let stats = dispatcher.stats();
    assert_eq!(stats.submitted, 4, "{stats:?}");
    assert_eq!(stats.batches, 2, "one engine batch per target: {stats:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut open = true;
        for order_id in [10u128, 11, 20, 21] {
            let view = perp.order(order_id).await.ok().flatten();
            if !view.is_some_and(|view| {
                view.order.state == matchengine_perp_ledger::types::OrderState::Open
            }) {
                open = false;
                break;
            }
        }
        if open {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "multi-target orders did not bind/open"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    loop {
        let mut cursors = true;
        for target in [1u64, 2] {
            if perp.cursor(target, 1).await.unwrap().is_none() {
                cursors = false;
                break;
            }
        }
        if cursors {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "multi-target ingestors did not advance both cursors"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    perp_api.shutdown().await;
    let _ = engine_a.shutdown().await;
    let _ = engine_b.shutdown().await;
    raft.shutdown().await.unwrap();
}

async fn wait_engine_cluster_leader(nodes: &[Option<matchengine_raft::MatchEngineNode>]) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        for node in nodes.iter().flatten() {
            let metrics = node.raft.metrics();
            let guard = metrics.borrow_watched();
            if let Some(leader) = guard.current_leader
                && guard.state == openraft::ServerState::Leader
            {
                return leader;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "engine cluster did not elect a leader"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ingestor_event_client_follows_leader_redirect_and_transport_reset() {
    let addrs = [ENGINE_LEADER_A, ENGINE_LEADER_B, ENGINE_LEADER_C];
    let engine_dir = unique_dir("engine-leader-redirect");
    std::fs::create_dir_all(&engine_dir).unwrap();
    let storage = StorageConfig::new(&engine_dir).with_instance_prefix("perp-ingest-leader");
    let mut nodes: Vec<Option<matchengine_raft::MatchEngineNode>> = Vec::new();
    for (index, addr) in addrs.iter().enumerate() {
        nodes.push(Some(
            build_match_engine_node(
                index as u64 + 1,
                addr.to_string(),
                default_raft_config(),
                storage.clone(),
            )
            .await
            .unwrap(),
        ));
    }
    let members: BTreeMap<u64, openraft::BasicNode> = addrs
        .iter()
        .enumerate()
        .map(|(index, addr)| (index as u64 + 1, openraft::BasicNode::new(addr.to_string())))
        .collect();
    nodes[0]
        .as_ref()
        .unwrap()
        .raft
        .initialize(members)
        .await
        .unwrap();
    let leader_id = wait_engine_cluster_leader(&nodes).await;
    let leader_addr = addrs[(leader_id - 1) as usize];
    let symbol = SymbolConfig::new(1, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let leader_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(leader_id, leader_addr.to_string());
    let provisioned = leader_client.provision_symbol(symbol).await.unwrap();
    assert!(provisioned.is_ok(), "provision failed: {provisioned:?}");

    let mut first_order = Order::new(EngineOrderSide::Buy, 100.0, 1.0, 0);
    first_order.symbol_id = 1;
    leader_client
        .write(&MatchEngineRequest::place(first_order))
        .await
        .unwrap()
        .unwrap();

    let events = EngineEvents::connect(leader_addr).unwrap();
    let first = events.events(None, 10, 0).await.unwrap();
    assert!(!first.events.is_empty());
    let cursor = first.next_after.or(first.last_event_id).expect("cursor");

    // Transfer leadership while the old leader stays alive as a follower, so
    // the ingestor gets the leader-addr redirect from the cached channel.
    let target_id = if leader_id == 1 { 2 } else { 1 };
    let transfer = nodes[(leader_id - 1) as usize]
        .as_ref()
        .unwrap()
        .raft
        .trigger()
        .transfer_leader(target_id)
        .await;
    assert!(transfer.is_ok(), "transfer failed: {transfer:?}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let target_ready = {
            let metrics = nodes[(target_id - 1) as usize]
                .as_ref()
                .unwrap()
                .raft
                .metrics();
            let guard = metrics.borrow_watched();
            guard.current_leader == Some(target_id) && guard.state == openraft::ServerState::Leader
        };
        let old_ready = {
            let metrics = nodes[(leader_id - 1) as usize]
                .as_ref()
                .unwrap()
                .raft
                .metrics();
            let guard = metrics.borrow_watched();
            guard.current_leader == Some(target_id)
        };
        if target_ready && old_ready {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "leader transfer did not settle"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let target_addr = addrs[(target_id - 1) as usize];
    let target_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(target_id, target_addr.to_string());
    let mut second_order = Order::new(EngineOrderSide::Sell, 101.0, 1.0, 0);
    second_order.symbol_id = 1;
    let second = target_client
        .write(&MatchEngineRequest::place(second_order))
        .await
        .unwrap()
        .unwrap();
    let second_sequence = second.data.sequence.expect("second sequence");
    let page = events.events(Some(cursor), 10, 0).await.unwrap();
    assert!(
        page.events
            .iter()
            .any(|event| event.order_sequence == second_sequence),
        "redirected ingestor did not see the new leader's event"
    );
    let cursor = page.next_after.or(page.last_event_id).expect("cursor");

    // Kill the endpoint the ingestor switched to. The transport failure must
    // rebuild the channel from the seed address and then follow any redirect
    // to the surviving leader.
    let target_index = (target_id - 1) as usize;
    let target_node = nodes[target_index].take().unwrap();
    target_node.shutdown().await.unwrap();
    let next_leader = wait_engine_cluster_leader(&nodes).await;
    assert_ne!(next_leader, target_id);
    let next_addr = addrs[(next_leader - 1) as usize];
    let next_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(next_leader, next_addr.to_string());
    let mut third_order = Order::new(EngineOrderSide::Buy, 99.0, 1.0, 0);
    third_order.symbol_id = 1;
    let third = next_client
        .write(&MatchEngineRequest::place(third_order))
        .await
        .unwrap()
        .unwrap();
    let third_sequence = third.data.sequence.expect("third sequence");
    let page = events.events(Some(cursor), 10, 0).await.unwrap();
    assert!(
        page.events
            .iter()
            .any(|event| event.order_sequence == third_sequence),
        "ingestor did not reset to the seed after a transport failure"
    );

    for node in nodes.into_iter().flatten() {
        node.shutdown().await.unwrap();
    }
    let _ = std::fs::remove_dir_all(&engine_dir);
}
