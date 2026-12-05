//! End-to-end acceptance for the BFF serving a perpetual target from the
//! perp ledger while the spot path remains available.
//!
//! The BFF reserves perp margin through `PlacePerpIntent`, performs the engine
//! write inline (until the standalone perp dispatcher lands), binds the engine
//! sequence, and exposes the perp account/position through the state and
//! assets APIs.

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
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderState as PerpOrderState;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::order_book::FeeAssetPolicy;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::OrderType;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::order_book::VolumeUnit;
use openraft::async_runtime::WatchReceiver;

use crate::freeze::Product;
use crate::state::CancelTicket;
use crate::state::DemoApp;
use crate::state::OrderEntryMode;
use crate::state::PlaceOutcome;
use crate::state::PlaceTicket;
use crate::state::TargetSpec;

const ENGINE_ADDR: &str = "127.0.0.1:24996";
const ENGINE_ID: u64 = 1;
const PERP_TARGET: u64 = 1;
const PERP_INSTRUMENT: u32 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-bff-perp-{label}-{}-{nanos}-{counter}",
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

fn instrument(base_asset: u32, quote_asset: u32) -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: PERP_INSTRUMENT,
        target: PERP_TARGET,
        symbol_id: 1,
        base_asset,
        quote_asset,
        settlement_asset: quote_asset,
        price_tick: Fixed::from_units(1),
        qty_step: Fixed::from_units(1),
        max_leverage: 20,
        margin_tiers: vec![MarginTier {
            max_notional: Fixed::from_units(1_000_000),
            max_leverage: 20,
            maintenance_margin_rate: Fixed::from_units(1) / Fixed::from_units(100),
        }],
        funding_interval_ms: 8 * 60 * 60 * 1000,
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

fn ticket(client_order_id: &str) -> PlaceTicket {
    PlaceTicket {
        side: OrderSide::Buy,
        user_id: 7,
        target: "btcusdt".to_string(),
        leverage: Some(10),
        order_type: OrderType::Limit,
        tif: "GTC".to_string(),
        price: Some(Fixed::from_units(100)),
        volume: Fixed::from_units(1),
        volume_unit: VolumeUnit::Base,
        post_only: false,
        stop_price: None,
        display_volume: None,
        expiry_ms: None,
        maker_fee_rate: Fixed::ZERO,
        taker_fee_rate: Fixed::ZERO,
        client_order_id: Some(client_order_id.to_string()),
    }
}

fn accepted(outcome: PlaceOutcome) -> crate::state::OrderResult {
    match outcome {
        PlaceOutcome::Accepted(result) => result,
        PlaceOutcome::Pending(pending) => panic!(
            "expected a bound perp order, got state={} message={}",
            pending.state, pending.message
        ),
    }
}

async fn engine_orders(client: &MatchEngineClient<MatchEngineTypeConfig>) -> Vec<Order> {
    let raw = client.read(&"orderbook_orders".to_string()).await.unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bff_serves_a_perp_target_and_binds_the_perp_intent() {
    let perp_dir = unique_dir("ledger");
    let engine_dir = unique_dir("engine");
    std::fs::create_dir_all(&perp_dir).unwrap();
    std::fs::create_dir_all(&engine_dir).unwrap();

    let log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "bff-perp-order-entry".to_string(),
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
    let base = matchengine_ledger::types::asset_id(&symbol.base_asset.code);
    let quote = matchengine_ledger::types::asset_id(&symbol.quote_asset.code);
    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(base, quote)
        })
        .await
        .unwrap()
        .is_ok()
    );
    assert!(
        perp.submit(&PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: quote,
            amount: Fixed::from_units(1_000),
        })
        .await
        .unwrap()
        .is_ok()
    );

    let engine = build_match_engine_node(
        ENGINE_ID,
        ENGINE_ADDR.to_string(),
        default_raft_config(),
        StorageConfig::new(&engine_dir).with_instance_prefix("bff-perp-order-entry"),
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

    let targets = vec![TargetSpec {
        id: "btcusdt".to_string(),
        label: "BTC/USDT".to_string(),
        engine: ENGINE_ADDR.to_string(),
        engine_id: ENGINE_ID,
        product: Product::Perpetual,
        engine_members: Vec::new(),
        ledger_addr: None,
        ledger_target: None,
        perp_ledger_addr: Some(perp_api.addr.to_string()),
        perp_instrument: Some(PERP_INSTRUMENT),
        perp_target: Some(PERP_TARGET),
        order_entry: Some(OrderEntryMode::Inline),
    }];
    let app = DemoApp::new_with_config(targets, OrderEntryMode::Auto, Duration::from_secs(2));

    let first = accepted(app.place(ticket("perp-1")).await.unwrap());
    let sequence = first.sequence.expect("bound perp sequence");
    let intent_id: u128 = first.intent_id.as_deref().unwrap().parse().unwrap();
    let view = perp.order(intent_id).await.unwrap().unwrap();
    assert_eq!(view.order.state, PerpOrderState::Open);
    assert_eq!(view.order.engine_sequence, Some(sequence));
    assert_eq!(
        perp.account(7, quote).await.unwrap().held,
        Fixed::from_units(10)
    );

    let orders = engine_orders(&engine_client).await;
    assert_eq!(1, orders.len());
    assert_eq!(sequence, orders[0].sequence);

    // A retry with the same client key returns the existing perp intent and
    // must not write the engine a second time.
    let retry = app.place(ticket("perp-1")).await.unwrap();
    assert!(matches!(retry, PlaceOutcome::Pending(_)));
    assert_eq!(1, engine_orders(&engine_client).await.len());

    let state = app.state("btcusdt", 10, Some(7)).await.unwrap();
    let perp_state = state.perp.expect("perp state is present");
    assert_eq!(perp_state.instrument, PERP_INSTRUMENT);
    assert_eq!(perp_state.account.held, Fixed::from_units(10));
    let assets = app.assets("btcusdt", 7).await.unwrap();
    assert!(assets.enforced);
    assert_eq!(assets.balances[0].locked, Fixed::from_units(10));

    let cancel = app
        .cancel(CancelTicket {
            user_id: 7,
            target: "btcusdt".to_string(),
            side: OrderSide::Buy,
            price: Fixed::from_units(100),
            sequence,
        })
        .await
        .unwrap();
    assert!(cancel.error.is_none());
    assert!(engine_orders(&engine_client).await.is_empty());
    let view = perp.order(intent_id).await.unwrap().unwrap();
    assert!(view.order.state.is_terminal());
    assert_eq!(perp.account(7, quote).await.unwrap().held, Fixed::ZERO);

    perp_api.shutdown().await;
    let _ = engine.shutdown().await;
    raft.shutdown().await.unwrap();
}
