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
use matchengine_perp_ledger::api::pb::ReadRequest;
use matchengine_perp_ledger::api::pb::SubmitRequest;
use matchengine_perp_ledger::api::pb::ledger_api_client::LedgerApiClient;
use matchengine_perp_ledger::network::NoopNetworkFactory;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::MarkPoint;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_perp_ledger::wire;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use openraft::BasicNode;
use openraft::RaftSnapshotBuilder;
use openraft::async_runtime::WatchReceiver;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct Harness {
    dir: PathBuf,
    raft: PerpRaft,
    state_machine: PerpStateMachine,
    api: api::ApiHandle,
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-perp-ledger-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

async fn open() -> Harness {
    let dir = unique_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let log =
        PerpLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = PerpStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "perp-ledger-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    raft.initialize(BTreeMap::from([(1, BasicNode::new("perp-1"))]))
        .await
        .unwrap();
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        raft.metrics().borrow_watched().current_leader,
        Some(1),
        "perp ledger did not elect itself"
    );
    let api = api::spawn(raft.clone(), state_machine.clone())
        .await
        .unwrap();
    Harness {
        dir,
        raft,
        state_machine,
        api,
    }
}

async fn submit(
    client: &mut LedgerApiClient<tonic::transport::Channel>,
    command: PerpCommand,
) -> matchengine_perp_ledger::PerpResponse {
    let mut bytes = Vec::new();
    wire::encode_command(&command, &mut bytes).unwrap();
    let response = client
        .submit(SubmitRequest { command: bytes })
        .await
        .unwrap()
        .into_inner();
    wire::decode_response(&response.response).unwrap()
}

async fn read_json(
    client: &mut LedgerApiClient<tonic::transport::Channel>,
    key: &str,
) -> serde_json::Value {
    let response = client
        .read(ReadRequest {
            key: key.to_string(),
            min_seq: 0,
        })
        .await
        .unwrap()
        .into_inner();
    serde_json::from_slice(&response.payload).unwrap()
}

fn spec() -> InstrumentSpec {
    InstrumentSpec {
        instrument_id: 1,
        target: 1,
        symbol_id: 1,
        base_asset: 1,
        quote_asset: 2,
        settlement_asset: 2,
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

fn place(order_id: u128, user: u64, side: OrderSide, hold_id: u128) -> PerpCommand {
    PerpCommand::PlacePerpIntent {
        order_id,
        client_key: order_id,
        user,
        instrument: 1,
        side,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        leverage: 10,
        reduce_only: false,
        hold_id,
        hold_amount: Fixed::from_units(10),
        engine_order: matchengine_raft::order_book::Order::new(
            match side {
                OrderSide::Buy => matchengine_raft::order_book::OrderSide::Buy,
                OrderSide::Sell => matchengine_raft::order_book::OrderSide::Sell,
            },
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        ),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn perp_ledger_commits_collateral_intent_fill_and_reads_position() {
    let harness = open().await;
    let mut client = LedgerApiClient::connect(format!("http://{}", harness.api.addr))
        .await
        .unwrap();

    assert!(
        submit(
            &mut client,
            PerpCommand::ConfigureInstrument { spec: spec() }
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::SetMarkCheckpoint {
                epoch: 1,
                marks: vec![(
                    1,
                    MarkPoint {
                        index: Fixed::from_units(100),
                        mark: Fixed::from_units(100),
                        timestamp_ms: 1,
                    },
                )],
            },
        )
        .await
        .is_ok()
    );
    for (user, transfer) in [(7, 1), (8, 2)] {
        let response = submit(
            &mut client,
            PerpCommand::CreditCollateral {
                transfer_id: transfer,
                user,
                asset: 2,
                amount: Fixed::from_units(1_000),
            },
        )
        .await;
        assert!(response.is_ok(), "{response:?}");
    }
    assert!(
        submit(&mut client, place(10, 7, OrderSide::Buy, 12))
            .await
            .is_ok()
    );
    assert!(
        submit(&mut client, place(20, 8, OrderSide::Sell, 22))
            .await
            .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::BindPerpOrder {
                order_id: 10,
                engine_id: 1,
                engine_sequence: 1,
            },
        )
        .await
        .is_ok()
    );
    assert!(
        submit(
            &mut client,
            PerpCommand::BindPerpOrder {
                order_id: 20,
                engine_id: 1,
                engine_sequence: 2,
            },
        )
        .await
        .is_ok()
    );

    let fill = PerpEvent {
        event_id: EventId {
            log_index: 1,
            ordinal: 0,
        },
        kind: PerpEventKind::Fill,
        order_sequence: 1,
        counterparty_sequence: Some(2),
        side: OrderSide::Buy,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        notional: Fixed::from_units(100),
        taker_fee: Fixed::ZERO,
        maker_fee: Fixed::ZERO,
    };
    let response = submit(
        &mut client,
        PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: vec![fill],
        },
    )
    .await;
    assert!(response.is_ok(), "{response:?}");

    let account = read_json(&mut client, "account:7:2").await;
    assert_eq!(account["available"], serde_json::json!("990"));
    assert_eq!(account["held"], serde_json::json!("10"));

    let position = read_json(&mut client, "position:7:1").await;
    assert_eq!(position["position"]["size"], serde_json::json!("1"));
    assert_eq!(
        position["position"]["entry_price"],
        serde_json::json!("100")
    );

    let positions = read_json(&mut client, "positions:8").await;
    assert_eq!(positions[0]["position"]["size"], serde_json::json!("-1"));

    let mark = read_json(&mut client, "mark:1").await;
    assert_eq!(mark["mark"], serde_json::json!("100"));

    let outbox = read_json(&mut client, "outbox:10").await;
    assert!(outbox.is_array(), "{outbox}");

    // Persist a snapshot and prove a fresh state machine opens it with the
    // same collateral and positions. This is the perp snapshot v1 path.
    let mut builder = harness.state_machine.clone();
    builder.build_snapshot().await.unwrap();
    let reopened = PerpStateMachine::open(harness.dir.join("snapshot")).unwrap();
    let reopened_position = reopened.position_view(7, 1).await.unwrap();
    assert_eq!(reopened_position.position.size, Fixed::from_units(1));
    assert_eq!(
        reopened.account_view(7, 2).await.available,
        Fixed::from_units(990)
    );

    harness.api.shutdown().await;
    harness.raft.shutdown().await.unwrap();
    let _ = harness.state_machine;
}
