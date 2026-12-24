//! Spot <-> perp collateral bridge: exactly-once deposits/withdrawals, crash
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
use matchengine_perp_ledger::PerpLogStore;
use matchengine_perp_ledger::PerpRaft;
use matchengine_perp_ledger::PerpStateMachine;
use matchengine_perp_ledger::bridge::BridgeWorker;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeState;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide as PerpSide;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpErrorCode;
use matchengine_perp_ledger::types::PerpOutcome;
use matchengine_perp_ledger::types::bridge_external_ref;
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
        "matchengine-perp-bridge-{label}-{}-{nanos}-{counter}",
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

async fn wait_perp_leader(raft: &PerpRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("perp ledger did not elect itself");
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

fn engine_order(side: PerpSide, user: u64, price: i128, volume: i128) -> Order {
    let mut order = Order::new(
        match side {
            PerpSide::Buy => EngineSide::Buy,
            PerpSide::Sell => EngineSide::Sell,
        },
        Fixed::from_units(price),
        Fixed::from_units(volume),
        0,
    );
    order.symbol_id = 1;
    order.owner_id = Some(user);
    order
}

struct Harness {
    perp_raft: PerpRaft,
    perp_api: matchengine_perp_ledger::api::ApiHandle,
    spot_raft: LedgerRaft,
    spot_api: matchengine_ledger::api::ApiHandle,
    perp_addr: String,
    spot_addr: String,
}

async fn boot() -> Harness {
    let perp_dir = unique_dir("perp");
    std::fs::create_dir_all(&perp_dir).unwrap();
    let perp_log =
        PerpLogStore::open_with_segment_size_and_sync(perp_dir.join("log"), 1 << 20, true).unwrap();
    let perp_state = PerpStateMachine::open(perp_dir.join("snapshot")).unwrap();
    let perp_raft = openraft::Raft::new(
        1,
        Arc::new(raft_config("perp-bridge").validate().unwrap()),
        NoopNetworkFactory,
        perp_log,
        perp_state.clone(),
    )
    .await
    .unwrap();
    perp_raft
        .initialize(BTreeMap::from([(1, openraft::BasicNode::new("perp-1"))]))
        .await
        .unwrap();
    wait_perp_leader(&perp_raft).await;
    let perp_api = matchengine_perp_ledger::api::spawn(perp_raft.clone(), perp_state)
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
        perp_addr: perp_api.addr.to_string(),
        spot_addr: spot_api.addr.to_string(),
        perp_raft,
        perp_api,
        spot_raft,
        spot_api,
    }
}

async fn drive(
    worker: &mut BridgeWorker,
    perp: &PerpLedgerClient,
    transfer_id: u128,
    expected: BridgeState,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        worker.tick().await;
        let transfer = perp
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
    let perp = PerpLedgerClient::connect_lazy_uri(&harness.perp_addr).unwrap();
    let mut spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();

    assert!(
        perp.submit(&PerpCommand::ConfigureInstrument {
            spec: instrument(INSTRUMENT, TARGET, 1, ASSET),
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
    let mut worker = BridgeWorker::new(perp.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    let mut next_id = 1u128;

    // Lose the acknowledgement after a full spot debit, before recording
    // SpotSourceApplied. Exercise both the user and escrow as the source.
    for (id, direction, source) in [
        (10_001, BridgeDirection::Deposit, 7),
        (10_002, BridgeDirection::Withdraw, escrow_user),
    ] {
        let amount = Fixed::from_units(1_000);
        assert!(
            perp.begin_bridge_transfer(id, 7, ASSET, amount, direction, 500)
                .await
                .unwrap()
                .is_ok()
        );
        if direction == BridgeDirection::Withdraw {
            worker.tick().await;
            assert_eq!(
                perp.bridge_transfer(id).await.unwrap().unwrap().state,
                BridgeState::PerpApplied
            );
        }
        assert!(
            spot.submit(&LedgerCommand::BridgeWithdraw {
                user: source,
                asset: ASSET,
                amount,
                external_ref: bridge_external_ref(id),
            })
            .await
            .unwrap()
            .is_ok()
        );
        assert_eq!(spot_available(&mut spot, source).await, Fixed::ZERO);
        drive(&mut worker, &perp, id, BridgeState::Complete).await;
        let collateral = if direction == BridgeDirection::Deposit {
            amount
        } else {
            Fixed::ZERO
        };
        assert_eq!(spot_available(&mut spot, escrow_user).await, collateral);
        assert_eq!(perp.account(7, ASSET).await.unwrap().available, collateral);
    }
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(1_000));

    // Deposit 100: spot user 900, escrow 100, perp 100.
    assert!(
        perp.begin_bridge_transfer(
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
    drive(&mut worker, &perp, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(900));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(100)
    );
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(100)
    );
    next_id += 1;

    // Crash after the spot source leg. A new worker must not debit the user
    // twice; the spot duplicate is treated as already applied.
    assert!(
        perp.begin_bridge_transfer(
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
    let transfer = perp.bridge_transfer(next_id).await.unwrap().unwrap();
    assert_eq!(transfer.state, BridgeState::SpotSourceApplied);
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(850));
    assert_eq!(
        perp.bridge_stats().await.unwrap().pending,
        1,
        "in-progress deposits count as pending"
    );
    // A transfer that has not advanced within the stuck window is reported.
    let probe_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut probe = BridgeWorker::new(perp.clone(), probe_spot, escrow_user, ASSET)
        .with_stuck_after(Duration::ZERO);
    let reconcile = probe.reconcile().await.unwrap();
    assert_eq!(reconcile.pending, 1);
    assert_eq!(reconcile.stuck, 1);
    drop(worker);

    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut worker = BridgeWorker::new(perp.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    drive(&mut worker, &perp, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(850));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(150)
    );
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(150)
    );
    next_id += 1;

    // Crash after the spot escrow deposit, before the perp credit.
    assert!(
        perp.begin_bridge_transfer(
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
    let transfer = perp.bridge_transfer(next_id).await.unwrap().unwrap();
    assert_eq!(transfer.state, BridgeState::SpotDestinationApplied);
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(175)
    );
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(150)
    );
    drop(worker);

    let worker_spot = LedgerClient::connect_uri(&format!("http://{}", harness.spot_addr))
        .await
        .unwrap();
    let mut worker = BridgeWorker::new(perp.clone(), worker_spot, escrow_user, ASSET)
        .with_poll(Duration::from_millis(5));
    drive(&mut worker, &perp, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(825));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(175)
    );
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(175)
    );
    next_id += 1;

    // Withdraw 40: perp and escrow both drop to 135; the user gets 40 back.
    assert!(
        perp.begin_bridge_transfer(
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
    drive(&mut worker, &perp, next_id, BridgeState::Complete).await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(865));
    assert_eq!(
        spot_available(&mut spot, escrow_user).await,
        Fixed::from_units(135)
    );
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(135)
    );
    next_id += 1;

    let reconcile = worker.reconcile().await.unwrap();
    assert_eq!(reconcile.spot_escrow, Fixed::from_units(135));
    assert_eq!(reconcile.liability, Fixed::from_units(135));
    assert!(reconcile.backed);
    assert_eq!(reconcile.pending, 0);
    assert!(perp.bridge_backing(ASSET).await.unwrap().unwrap().backed);

    // A completed transfer is never re-applied.
    worker.tick().await;
    assert_eq!(spot_available(&mut spot, 7).await, Fixed::from_units(865));
    assert_eq!(
        perp.account(7, ASSET).await.unwrap().available,
        Fixed::from_units(135)
    );

    // An over-sized withdrawal fails at the perp leg without moving spot funds.
    assert!(
        perp.begin_bridge_transfer(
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
    drive(&mut worker, &perp, next_id, BridgeState::Failed).await;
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
    assert!(!perp.bridge_backing(ASSET).await.unwrap().unwrap().backed);

    let place = PerpCommand::PlacePerpIntent {
        order_id: 10,
        client_key: 10,
        user: 7,
        instrument: INSTRUMENT,
        side: PerpSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id: 10,
        hold_amount: Fixed::from_units(10),
        engine_order: engine_order(PerpSide::Buy, 7, 100, 1),
    };
    assert!(matches!(
        perp.submit(&place).await.unwrap().outcome,
        PerpOutcome::Rejected {
            code: PerpErrorCode::BridgeNotBacked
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
        perp.submit(&place).await.unwrap().outcome,
        PerpOutcome::Intent { order_id: 10, .. }
    ));

    let _ = next_id;
    harness.perp_api.shutdown().await;
    harness.spot_api.shutdown().await;
    harness.perp_raft.shutdown().await.unwrap();
    harness.spot_raft.shutdown().await.unwrap();
}
