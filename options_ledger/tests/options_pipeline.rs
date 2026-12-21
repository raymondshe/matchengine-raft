//! Vertical slice: option intent → dispatcher → engine → ingestor → position.
//!
//! One in-process engine trades the QQQ/USD reference shape while the option
//! ledger owns premium, collateral and the signed position. The dispatcher is
//! the only engine writer; the ingestor applies ordered fills and lifecycle
//! events, and the ledger settles the contract at expiry.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_options_ledger::OptionCommand;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::EngineTarget;
use matchengine_options_ledger::dispatch::OptionDispatcher;
use matchengine_options_ledger::ingest::EngineEvents;
use matchengine_options_ledger::ingest::OptionIngestor;
use matchengine_options_ledger::network::NoopNetworkFactory;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionMark;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionResponse;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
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

const ENGINE_ADDR: &str = "127.0.0.1:25001";
const ENGINE_ID: u64 = 1;
const TARGET: u64 = 1;
const CONTRACT: u32 = 1;
const SYMBOL: u32 = 1;
const NOW: u64 = 1_799_998_500_000;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-options-pipeline-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

async fn wait_options_leader(raft: &OptionRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("option ledger did not elect itself");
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

fn contract(quote: u32) -> OptionContractSpec {
    OptionContractSpec {
        contract_id: CONTRACT,
        target: TARGET,
        symbol_id: SYMBOL,
        underlying_id: asset_id("QQQ"),
        contract_multiplier: Fixed::from_units(100),
        quote_asset: quote,
        settlement_asset: quote,
        premium_asset: quote,
        expiry_ts: 1_800_000_000_000,
        last_trade_ts: 1_799_999_000_000,
        settlement_ts: 1_800_000_100_000,
        strike: Fixed::from_units(500),
        right: OptionRight::Call,
        exercise_style: ExerciseStyle::European,
        settlement_style: SettlementStyle::Cash,
        price_tick: Fixed::from_units(1) / Fixed::from_units(100),
        qty_step: Fixed::from_units(1),
        min_order: Fixed::from_units(1),
        max_order: Fixed::from_units(1_000),
        max_position: Fixed::from_units(1_000),
        max_exercise: Fixed::from_units(1_000),
        status: matchengine_options_ledger::types::ContractStatus::Trading,
        auto_exercise: true,
        price_band_bps: 500,
        max_leverage: 5,
        margin_tiers: Vec::new(),
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        exercise_fee_rate: Fixed::ZERO,
        settlement_fee_rate: Fixed::ZERO,
        insurance_pool: 1,
    }
}

fn policy() -> OptionRiskPolicy {
    OptionRiskPolicy {
        underlying_id: asset_id("QQQ"),
        max_leverage_standard: 5,
        max_leverage_market_maker: 8,
        im_floor_rate: Fixed::from_units(5) / Fixed::from_units(100),
        mm_floor_rate: Fixed::from_units(3) / Fixed::from_units(100),
        im_buffer: Fixed::from_units(1),
        mm_buffer: Fixed::from_units(1),
        max_short_notional_per_account: Fixed::ZERO,
        max_short_contracts_per_contract: Fixed::ZERO,
        max_open_interest_per_contract: Fixed::ZERO,
        close_only_health: Fixed::from_units(5) / Fixed::from_units(10),
        liquidation_health: Fixed::from_units(2) / Fixed::from_units(10),
        liquidation_penalty: Fixed::ZERO,
        max_risk_age_ms: 5_000,
    }
}

fn checkpoint() -> OptionRiskCheckpoint {
    OptionRiskCheckpoint {
        underlying_id: asset_id("QQQ"),
        underlying_price: Fixed::from_units(500),
        epoch: 1,
        ts_ms: NOW,
        marks: vec![OptionMark {
            contract: CONTRACT,
            mark: Fixed::from_units(100),
            iv: Fixed::from_units(2) / Fixed::from_units(10),
            stress_im_per_contract: Fixed::from_units(5_000),
            stress_mm_per_contract: Fixed::from_units(3_000),
        }],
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
    order.symbol_id = SYMBOL;
    order.owner_id = Some(user);
    order
}

fn place_post_only(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> OptionCommand {
    let mut command = place(order_id, user, side, hold_id, price, volume);
    if let OptionCommand::PlaceOptionIntent { engine_order, .. } = &mut command {
        engine_order.post_only = true;
    }
    command
}

fn place(
    order_id: u128,
    user: u64,
    side: OrderSide,
    hold_id: u128,
    price: i128,
    volume: i128,
) -> OptionCommand {
    OptionCommand::PlaceOptionIntent {
        order_id,
        client_key: order_id,
        user,
        contract: CONTRACT,
        side,
        price: Fixed::from_units(price),
        volume: Fixed::from_units(volume),
        margin_mode: MarginMode::Standard,
        requested_leverage: 5,
        expected_risk_epoch: 1,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id,
        now_ms: NOW,
        engine_order: order(side, user, price, volume),
    }
}

async fn wait_for<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatcher_and_ingestor_turn_fills_into_positions_then_settle() {
    let options_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&options_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    // Option ledger on a single voter.
    let log =
        OptionLogStore::open_with_segment_size_and_sync(options_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = OptionStateMachine::open(options_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-pipeline".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("options-1"))]))
        .await
        .unwrap();
    wait_options_leader(&raft).await;
    let options_api = matchengine_options_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let option = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(SYMBOL, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let quote = asset_id(&symbol.quote_asset.code);
    assert!(
        option
            .submit(&OptionCommand::ConfigureContract {
                spec: contract(quote)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskPolicy { policy: policy() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            })
            .await
            .unwrap()
            .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            option
                .submit(&OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                })
                .await
                .unwrap()
                .is_ok()
        );
    }

    // Real match engine for the contract's symbol.
    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("options-pipeline"),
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

    // Ordered ingestor from the current engine tail.
    let events = EngineEvents::connect(ENGINE_ADDR).unwrap();
    let mut ingestor = OptionIngestor::new(
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap(),
        events.clone(),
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

    let dispatcher_ledger =
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    let mut dispatcher = OptionDispatcher::new(
        dispatcher_ledger,
        HashMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR.to_string(),
                engine_id: ENGINE_ID,
            },
        )]),
        128,
        Duration::from_millis(10),
    )
    .unwrap();

    // The writer rests a sell and the buyer crosses it inside one engine Batch.
    assert!(
        option
            .submit(&place(10, 8, OrderSide::Sell, 12, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&place(20, 7, OrderSide::Buy, 22, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    let dispatch_stats = dispatcher.stats();
    assert_eq!(dispatch_stats.submitted, 2);
    assert_eq!(dispatch_stats.batches, 1);

    wait_for("both option positions", || async {
        let long = option.position(7, CONTRACT).await.unwrap();
        let short = option.position(8, CONTRACT).await.unwrap();
        long.is_some_and(|view| view.position.size == Fixed::from_units(1))
            && short.is_some_and(|view| view.position.size == Fixed::from_units(-1))
    })
    .await;

    let long = option.position(7, CONTRACT).await.unwrap().unwrap();
    assert_eq!(long.position.entry_price, Fixed::from_units(100));
    assert_eq!(long.position.margin, Fixed::ZERO);
    let short = option.position(8, CONTRACT).await.unwrap().unwrap();
    assert_eq!(short.position.entry_price, Fixed::from_units(100));
    assert_eq!(short.position.margin, Fixed::from_units(10_000));

    let buyer = option.account(7, quote).await.unwrap();
    assert_eq!(buyer.available, Fixed::from_units(90_000));
    assert_eq!(buyer.held, Fixed::ZERO);
    let writer = option.account(8, quote).await.unwrap();
    assert_eq!(writer.available, Fixed::from_units(100_000));
    assert_eq!(writer.held, Fixed::from_units(10_000));

    // A fully filled order keeps its executed quantity: the terminal transition
    // must not reset `filled_volume` from a stale pre-increment copy.
    let buyer_order = option.order(20).await.unwrap().unwrap();
    assert_eq!(buyer_order.order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        buyer_order.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );
    let writer_order = option.order(10).await.unwrap().unwrap();
    assert_eq!(writer_order.order.filled_volume, Fixed::from_units(1));
    assert_eq!(
        writer_order.order.state,
        matchengine_options_ledger::types::OrderState::Filled
    );

    let stats = option.read_json("stats").await.unwrap();
    assert_eq!(stats["pending_outbox"], serde_json::json!(0));
    let risk = option.contract_risk(CONTRACT).await.unwrap().unwrap();
    assert_eq!(risk.open_interest, Fixed::from_units(2));

    // A new resting buy binds and then amends through the engine. The ledger
    // hold shrinks from 9,900 to 9,800 as the price drops from 99 to 98.
    assert!(
        option
            .submit(&place(30, 7, OrderSide::Buy, 102, 99, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("order 30 to bind", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Open
        })
    })
    .await;
    let resting = option.account(7, quote).await.unwrap();
    assert_eq!(resting.available, Fixed::from_units(80_100));
    assert_eq!(resting.held, Fixed::from_units(9_900));

    let before_amend = dispatcher.stats();
    assert!(
        option
            .amend_intent(30, Fixed::from_units(98), Fixed::from_units(1), NOW)
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .order(30)
            .await
            .unwrap()
            .unwrap()
            .order
            .pending_amend
            .is_some()
    );
    dispatcher.tick().await;
    assert_eq!(dispatcher.stats().amended, before_amend.amended + 1);
    wait_for(
        "the amended price to confirm through the ingestor",
        || async {
            option.order(30).await.unwrap().is_some_and(|view| {
                view.order.price == Fixed::from_units(98)
                    && view.order.pending_amend.is_none()
                    && view.amend == Some(matchengine_options_ledger::types::OutboxState::Done)
            })
        },
    )
    .await;
    let amended_account = option.account(7, quote).await.unwrap();
    assert_eq!(amended_account.available, Fixed::from_units(80_200));
    assert_eq!(amended_account.held, Fixed::from_units(9_800));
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

    // A crossing amend is rejected by the engine (`amend_would_cross`) while
    // the original resting order stays live. The rejected event carries the
    // resting sequence, so the ingestor must not terminate the ledger order;
    // the dispatcher's RejectAmend clears pending terms and restores the hold.
    assert!(
        option
            .submit(&place(35, 8, OrderSide::Sell, 36, 102, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("order 35 to bind", || async {
        option.order(35).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Open
        })
    })
    .await;
    assert!(
        option
            .amend_intent(30, Fixed::from_units(102), Fixed::from_units(1), NOW)
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("the rejected amend to retire", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.order.pending_amend.is_none()
                && view.amend == Some(matchengine_options_ledger::types::OutboxState::Done)
        })
    })
    .await;
    let after_rejected_amend = option.order(30).await.unwrap().unwrap();
    assert_eq!(
        after_rejected_amend.order.state,
        matchengine_options_ledger::types::OrderState::Open,
        "a rejected amend must not terminate the resting order: {after_rejected_amend:?}"
    );
    assert_eq!(after_rejected_amend.order.price, Fixed::from_units(98));
    assert_eq!(after_rejected_amend.order.filled_volume, Fixed::ZERO);
    let after_rejected_account = option.account(7, quote).await.unwrap();
    assert_eq!(after_rejected_account.available, Fixed::from_units(80_200));
    assert_eq!(after_rejected_account.held, Fixed::from_units(9_800));
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(
        orders
            .iter()
            .any(|order| order.price == Fixed::from_units(98) && order.owner_id == Some(7)),
        "the engine book must still contain the original resting buy: {orders:?}"
    );

    assert!(option.cancel_intent(35).await.unwrap().is_ok());
    dispatcher.tick().await;
    wait_for("order 35 to cancel", || async {
        option.order(35).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
        })
    })
    .await;

    // Cancel the resting order; the engine Cancelled event releases the hold.
    assert!(option.cancel_intent(30).await.unwrap().is_ok());
    dispatcher.tick().await;
    wait_for("order 30 to cancel", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
                && view.cancel == Some(matchengine_options_ledger::types::OutboxState::Done)
        })
    })
    .await;
    let cancelled = option.account(7, quote).await.unwrap();
    assert_eq!(cancelled.available, Fixed::from_units(90_000));
    assert_eq!(cancelled.held, Fixed::ZERO);

    // An engine-side rejection must terminate the ledger intent and release
    // its hold. A post-only buy crossing the resting sell is rejected by the
    // real engine before it can rest.
    assert!(
        option
            .submit(&place(40, 8, OrderSide::Sell, 42, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("order 40 to bind", || async {
        option.order(40).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Open
        })
    })
    .await;
    assert!(
        option
            .submit(&place_post_only(50, 7, OrderSide::Buy, 52, 100, 1))
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        option.account(7, quote).await.unwrap().held,
        Fixed::from_units(10_000)
    );
    dispatcher.tick().await;
    wait_for("order 50 to reject", || async {
        option.order(50).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Rejected
        })
    })
    .await;
    let rejected = option.account(7, quote).await.unwrap();
    assert_eq!(rejected.available, Fixed::from_units(90_000));
    assert_eq!(rejected.held, Fixed::ZERO);

    // Leave the book empty before the ledger-only expiry settlement.
    assert!(option.cancel_intent(40).await.unwrap().is_ok());
    dispatcher.tick().await;
    wait_for("order 40 to cancel", || async {
        option.order(40).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
        })
    })
    .await;

    // Expiry settlement pays the long intrinsic and charges the short.
    let response: OptionResponse = option
        .submit(&OptionCommand::SettleExpiryBatch {
            contract: CONTRACT,
            epoch: 1,
            settlement_price: Fixed::from_units(600),
            settlement_ts: 1_800_000_100_000,
            evidence: "pipeline call settlement".to_string(),
            max_positions: 0,
        })
        .await
        .unwrap();
    assert!(
        matches!(
            response.outcome,
            OptionOutcome::ExpirySettled { done: true, .. }
        ),
        "{:?}",
        response.outcome
    );
    let buyer = option.account(7, quote).await.unwrap();
    assert_eq!(buyer.available, Fixed::from_units(100_000));
    assert_eq!(buyer.held, Fixed::ZERO);
    let writer = option.account(8, quote).await.unwrap();
    assert_eq!(writer.available, Fixed::from_units(100_000));
    assert_eq!(writer.held, Fixed::ZERO);
    assert!(option.position(7, CONTRACT).await.unwrap().is_none());
    assert_eq!(
        option.contract(CONTRACT).await.unwrap().unwrap().status,
        matchengine_options_ledger::types::ContractStatus::Settled
    );
    let settlement = option
        .settlement_record(CONTRACT, 8)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settlement.value, Fixed::from_units(10_000));
    assert_eq!(settlement.shortfall, Fixed::ZERO);

    // The engine book is empty and no option outbox record is left pending.
    let raw = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let orders: Vec<Order> = serde_json::from_str(&raw).unwrap();
    assert!(orders.is_empty(), "engine book not empty: {orders:?}");
    let stats = option.read_json("stats").await.unwrap();
    assert_eq!(stats["pending_outbox"], serde_json::json!(0));

    // A persisted cursor older than the engine's retained window must close
    // the target instead of silently skipping events.
    let mut stale = OptionIngestor::new(
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap(),
        events,
        TARGET,
        ENGINE_ID,
        500,
        Duration::from_millis(25),
    );
    stale.set_cursor(Some(matchengine_raft::match_result::EventId {
        log_index: 0,
        ordinal: 0,
    }));
    stale.tick().await;
    let target: serde_json::Value = option.read_json("target:1").await.unwrap();
    assert_eq!(target["close_only"], true, "{target}");
    assert!(stale.stats().halted);

    // Operator reopen clears the gate; the halted ingestor resumes without a
    // worker restart and replays from the replicated cursor.
    let reopen = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    reopen
        .set_target_status(TARGET, false, "test reopen")
        .await
        .unwrap();
    let cursor = reopen.cursor(TARGET, ENGINE_ID).await.unwrap();
    stale.set_cursor(cursor);
    stale.tick().await;
    assert!(
        !stale.stats().halted,
        "ingestor must resume after open-target"
    );
    let target: serde_json::Value = option.read_json("target:1").await.unwrap();
    assert_eq!(target["close_only"], false, "{target}");

    let _ = ingest_tx.send(());
    let _ = ingest_task.await;
    options_api.shutdown().await;
    raft.shutdown().await.unwrap();
    let _ = engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&options_dir);
    let _ = std::fs::remove_dir_all(&engine_dir);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_after_acknowledged_amend_survives_lost_amended_event() {
    const ENGINE_ADDR2: &str = "127.0.0.1:25002";
    let options_dir = unique_dir("ledger-no-ingest");
    let engine_dir = unique_dir("engine-no-ingest");
    std::fs::create_dir_all(&options_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        OptionLogStore::open_with_segment_size_and_sync(options_dir.join("log"), 1 << 20, true)
            .unwrap();
    let state_machine = OptionStateMachine::open(options_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "options-no-ingest".to_string(),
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
    raft.initialize(BTreeMap::from([(1, openraft::BasicNode::new("options-1"))]))
        .await
        .unwrap();
    wait_options_leader(&raft).await;
    let options_api = matchengine_options_ledger::api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    let option = OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();

    let symbol = SymbolConfig::new(SYMBOL, 2, 4)
        .unwrap()
        .with_fee_asset_policy(FeeAssetPolicy::Quote);
    let quote = asset_id(&symbol.quote_asset.code);
    assert!(
        option
            .submit(&OptionCommand::ConfigureContract {
                spec: contract(quote)
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskPolicy { policy: policy() })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        option
            .submit(&OptionCommand::SetRiskCheckpoint {
                checkpoint: checkpoint()
            })
            .await
            .unwrap()
            .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        assert!(
            option
                .submit(&OptionCommand::CreditCollateral {
                    transfer_id: transfer,
                    user,
                    asset: quote,
                    amount: Fixed::from_units(100_000),
                })
                .await
                .unwrap()
                .is_ok()
        );
    }
    let _engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR2.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("options-no-ingest"),
    )
    .await
    .unwrap();
    let engine_client =
        MatchEngineClient::<MatchEngineTypeConfig>::new(ENGINE_ID, ENGINE_ADDR2.to_string());
    engine_client.init().await.unwrap().unwrap();
    wait_engine_leader(&engine_client).await;
    engine_client
        .provision_symbol(symbol.clone())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // No ingestor runs, so the dispatcher's `Amended` response is never
    // applied as an ordered event. Acknowledging the new sequence still lets
    // a cancel address the amended engine order and retire the ledger order.
    let dispatcher_ledger =
        OptionLedgerClient::connect_lazy_uri(&options_api.addr.to_string()).unwrap();
    let mut dispatcher = OptionDispatcher::new(
        dispatcher_ledger,
        HashMap::from([(
            TARGET,
            EngineTarget {
                http_addr: ENGINE_ADDR2.to_string(),
                engine_id: ENGINE_ID,
            },
        )]),
        128,
        Duration::from_millis(10),
    )
    .unwrap();
    assert!(
        option
            .submit(&place(30, 7, OrderSide::Buy, 32, 99, 2))
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("order 30 to bind", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Open
        })
    })
    .await;
    let bound = option.order(30).await.unwrap().unwrap();
    assert_eq!(bound.order.engine_sequence, Some(0));

    assert!(
        option
            .amend_intent(30, Fixed::from_units(98), Fixed::from_units(1), NOW)
            .await
            .unwrap()
            .is_ok()
    );
    dispatcher.tick().await;
    wait_for("amend ack to record the new sequence", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.amend == Some(matchengine_options_ledger::types::OutboxState::Done)
                && view.order.pending_amend.is_some()
                && view.order.engine_sequence == Some(1)
        })
    })
    .await;
    let engine_order = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let engine_orders: Vec<Order> = serde_json::from_str(&engine_order).unwrap();
    assert!(
        engine_orders
            .iter()
            .any(|order| order.price == Fixed::from_units(98) && order.sequence == 1),
        "engine did not amend: {engine_orders:?}"
    );

    assert!(option.cancel_intent(30).await.unwrap().is_ok());
    dispatcher.tick().await;
    wait_for("cancel to retire the amended order", || async {
        option.order(30).await.unwrap().is_some_and(|view| {
            view.order.state == matchengine_options_ledger::types::OrderState::Cancelled
                && view.order.pending_amend.is_none()
                && view.cancel == Some(matchengine_options_ledger::types::OutboxState::Done)
        })
    })
    .await;
    let cancelled = option.account(7, quote).await.unwrap();
    assert_eq!(cancelled.held, Fixed::ZERO);
    let remaining = engine_client
        .read(&"orderbook_orders".to_string())
        .await
        .unwrap();
    let remaining: Vec<Order> = serde_json::from_str(&remaining).unwrap();
    assert!(
        remaining.is_empty(),
        "engine order still live: {remaining:?}"
    );
}
