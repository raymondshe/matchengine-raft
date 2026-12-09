//! Spot <-> option collateral bridge: exactly-once deposits/withdrawals, crash
//! recovery and escrow-vs-liability reconciliation.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::types::LedgerCommand;
use matchengine_options_ledger::OptionLogStore;
use matchengine_options_ledger::OptionRaft;
use matchengine_options_ledger::OptionStateMachine;
use matchengine_options_ledger::bridge::BridgeWorker;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::network::NoopNetworkFactory;
use matchengine_options_ledger::types::BridgeDirection;
use matchengine_options_ledger::types::BridgeState;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionCommand;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionErrorCode;
use matchengine_options_ledger::types::OptionOutcome;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OrderSide as OptionSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;
use openraft::async_runtime::WatchReceiver;

const ASSET: u32 = 2;
const INSTRUMENT: u32 = 1;
const TARGET: u64 = 1;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-options-bridge-{label}-{}-{nanos}-{counter}",
        std::process::id()
    ))
}

fn raft_config(name: &str) -> openraft::Config {
    openraft::Config {
        cluster_name: name.to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    }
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

async fn wait_spot_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("spot ledger did not elect itself");
}

fn contract(id: u32, target: u64, base: u32, quote: u32) -> OptionContractSpec {
    OptionContractSpec {
        contract_id: id,
        target,
        symbol_id: 1,
        underlying_id: base,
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

fn engine_order(side: OptionSide, user: u64, price: Fixed) -> Order {
    let mut order = Order::new(
        match side {
            OptionSide::Buy => EngineSide::Buy,
            OptionSide::Sell => EngineSide::Sell,
        },
        price,
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    order.owner_id = Some(user);
    order
}

struct Harness {
    options_raft: OptionRaft,
    options_api: matchengine_options_ledger::api::ApiHandle,
    spot_raft: LedgerRaft,
    spot_api: matchengine_ledger::api::ApiHandle,
    options_addr: String,
    spot_addr: String,
}

async fn boot() -> Harness {
    let options_dir = unique_dir("option");
    std::fs::create_dir_all(&options_dir).unwrap();
    let options_log =
        OptionLogStore::open_with_segment_size_and_sync(options_dir.join("log"), 1 << 20, true)
            .unwrap();
    let options_state = OptionStateMachine::open(options_dir.join("snapshot")).unwrap();
    let options_raft = openraft::Raft::new(
        1,
        Arc::new(raft_config("options-bridge").validate().unwrap()),
        NoopNetworkFactory,
        options_log,
        options_state.clone(),
    )
    .await
    .unwrap();
    options_raft
        .initialize(BTreeMap::from([(1, openraft::BasicNode::new("options-1"))]))
        .await
        .unwrap();
    wait_options_leader(&options_raft).await;
    let options_api = matchengine_options_ledger::api::spawn(options_raft.clone(), options_state)
        .await
        .unwrap();

    let spot_dir = unique_dir("spot");
    std::fs::create_dir_all(&spot_dir).unwrap();
    let spot_log =
        LedgerLogStore::open_with_segment_size_and_sync(spot_dir.join("log"), 1 << 20, true)
            .unwrap();
    let spot_state = LedgerStateMachine::open(spot_dir.join("snapshot")).unwrap();
    let spot_raft = openraft::Raft::new(
        1,
        Arc::new(raft_config("spot-bridge").validate().unwrap()),
        matchengine_ledger::network::NoopNetworkFactory,
        spot_log,
        spot_state.clone(),
    )
    .await
    .unwrap();
    spot_raft
        .initialize(BTreeMap::from([(1, openraft::BasicNode::new("spot-1"))]))
        .await
        .unwrap();
    wait_spot_leader(&spot_raft).await;
    let spot_api = matchengine_ledger::api::spawn(spot_raft.clone(), spot_state)
        .await
        .unwrap();

    Harness {
        options_addr: options_api.addr.to_string(),
        spot_addr: spot_api.addr.to_string(),
        options_raft,
        options_api,
        spot_raft,
        spot_api,
    }
}

async fn drive(
    worker: &mut BridgeWorker,
    option: &OptionLedgerClient,
    transfer_id: u128,
    expected: BridgeState,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        worker.tick().await;
        let transfer = option
            .bridge_transfer(transfer_id)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("transfer {transfer_id} disappeared"));
        if transfer.state == expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "transfer {transfer_id} did not reach {expected:?}: {transfer:?} stats={:?}",
            worker.stats()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn spot_available(spot: &mut LedgerClient, user: u64) -> Fixed {
    spot.account(user, ASSET).await.unwrap().available
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deposits_withdrawals_and_reconciliation_are_exactly_once() {
    let harness = boot().await;
    let option = OptionLedgerClient::connect_lazy_uri(&harness.options_addr).unwrap();
    let mut spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();

    assert!(
        option
            .submit(&OptionCommand::ConfigureContract {
                spec: contract(INSTRUMENT, TARGET, asset_id("QQQ"), ASSET),
            })
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        spot.submit(&LedgerCommand::Deposit {
            user: 7,
            asset: ASSET,
            amount: Fixed::from_units(1_000),
            external_ref: 1,
        })
        .await
        .unwrap()
        .is_ok()
    );

    let escrow_user = 9_000_007;
    let mut worker = BridgeWorker::new(option.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    let mut next_id = 1u128;

    // Deposit 100: spot user 900, escrow 100, option 100.
    assert!(
        option
            .begin_bridge_transfer(
                next_id,
                7,
                ASSET,
                Fixed::from_units(100),
                BridgeDirection::Deposit,
                1_000,
            )
            .await
            .unwrap()
            .is_ok()
    );
    drive(&mut worker, &option, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(900));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(100)
    );
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(100)
    );
    next_id += 1;

    // Crash after the spot source leg. A new worker must not debit the user
    // twice; the spot duplicate is treated as already applied.
    assert!(
        option
            .begin_bridge_transfer(
                next_id,
                7,
                ASSET,
                Fixed::from_units(50),
                BridgeDirection::Deposit,
                2_000,
            )
            .await
            .unwrap()
            .is_ok()
    );
    worker.tick().await;
    let transfer = option.bridge_transfer(next_id).await.unwrap().unwrap();
    assert_eq!(transfer.state, BridgeState::SpotSourceApplied);
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(850));
    assert_eq!(
        option.bridge_stats().await.unwrap().pending,
        1,
        "in-progress deposits count as pending"
    );
    // A transfer that has not advanced within the stuck window is reported.
    let probe_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut probe = BridgeWorker::new(option.clone(), probe_spot, escrow_user, ASSET)
        .with_stuck_after(Duration::ZERO);
    let reconcile = probe.reconcile().await.unwrap();
    assert_eq!(reconcile.pending, 1);
    assert_eq!(reconcile.stuck, 1);
    drop(worker);

    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut worker = BridgeWorker::new(option.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    drive(&mut worker, &option, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(850));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(150)
    );
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(150)
    );
    next_id += 1;

    // Crash after the spot escrow deposit, before the option credit.
    assert!(
        option
            .begin_bridge_transfer(
                next_id,
                7,
                ASSET,
                Fixed::from_units(25),
                BridgeDirection::Deposit,
                3_000,
            )
            .await
            .unwrap()
            .is_ok()
    );
    worker.tick().await;
    worker.tick().await;
    let transfer = option.bridge_transfer(next_id).await.unwrap().unwrap();
    assert_eq!(transfer.state, BridgeState::SpotDestinationApplied);
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(175)
    );
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(150)
    );
    drop(worker);

    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut worker = BridgeWorker::new(option.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    drive(&mut worker, &option, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(825));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(175)
    );
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(175)
    );
    next_id += 1;

    // Withdraw 40: option and escrow both drop to 135; the user gets 40 back.
    assert!(
        option
            .begin_bridge_transfer(
                next_id,
                7,
                ASSET,
                Fixed::from_units(40),
                BridgeDirection::Withdraw,
                4_000,
            )
            .await
            .unwrap()
            .is_ok()
    );
    drive(&mut worker, &option, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(865));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(135)
    );
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(135)
    );
    next_id += 1;

    let reconcile = worker.reconcile().await.unwrap();
    assert_eq!(reconcile.spot_escrow, Fixed::from_units(135));
    assert_eq!(reconcile.liability, Fixed::from_units(135));
    assert!(reconcile.backed);
    assert_eq!(reconcile.pending, 0);
    assert!(option.bridge_backing(ASSET).await.unwrap().unwrap().backed);

    // A completed transfer is never re-applied.
    worker.tick().await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(865));
    assert_eq!(
        option.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(135)
    );

    // An over-sized withdrawal fails at the option leg without moving spot funds.
    assert!(
        option
            .begin_bridge_transfer(
                next_id,
                7,
                ASSET,
                Fixed::from_units(1_000),
                BridgeDirection::Withdraw,
                5_000,
            )
            .await
            .unwrap()
            .is_ok()
    );
    drive(&mut worker, &option, next_id, BridgeState::Failed).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(865));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(135)
    );
    next_id += 1;

    // Simulate an escrow leak: reconciliation under-backs the collateral and
    // blocks new risk until the backing is restored.
    assert!(
        spot.submit(&LedgerCommand::Withdraw {
            user: escrow_user,
            asset: ASSET,
            amount: Fixed::from_units(1),
            external_ref: 900,
        })
        .await
        .unwrap()
        .is_ok()
    );
    let reconcile = worker.reconcile().await.unwrap();
    assert!(!reconcile.backed);
    assert_eq!(reconcile.spot_escrow, Fixed::from_units(134));
    assert_eq!(reconcile.liability, Fixed::from_units(135));
    assert!(!option.bridge_backing(ASSET).await.unwrap().unwrap().backed);

    let premium_price = Fixed::from_units(1) / Fixed::from_units(100);
    let place = OptionCommand::PlaceOptionIntent {
        order_id: 10,
        client_key: 10,
        user: 7,
        contract: INSTRUMENT,
        side: OptionSide::Buy,
        price: premium_price,
        volume: Fixed::from_units(1),
        margin_mode: MarginMode::Standard,
        requested_leverage: 0,
        expected_risk_epoch: 0,
        max_initial_margin: Fixed::ZERO,
        reduce_only: false,
        hold_id: 10,
        now_ms: 1_799_998_500_000,
        engine_order: engine_order(OptionSide::Buy, 7, premium_price),
    };
    assert!(matches!(
        option.submit(&place).await.unwrap().outcome,
        OptionOutcome::Rejected {
            code: OptionErrorCode::BridgeNotBacked
        }
    ));

    assert!(
        spot.submit(&LedgerCommand::Deposit {
            user: escrow_user,
            asset: ASSET,
            amount: Fixed::from_units(1),
            external_ref: 901,
        })
        .await
        .unwrap()
        .is_ok()
    );
    let reconcile = worker.reconcile().await.unwrap();
    assert!(reconcile.backed);
    assert!(matches!(
        option.submit(&place).await.unwrap().outcome,
        OptionOutcome::Intent { order_id: 10, .. }
    ));

    let _ = next_id;
    harness.options_api.shutdown().await;
    harness.spot_api.shutdown().await;
    harness.options_raft.shutdown().await.unwrap();
    harness.spot_raft.shutdown().await.unwrap();
}
