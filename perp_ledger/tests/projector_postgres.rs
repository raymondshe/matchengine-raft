//! Optional PostgreSQL integration test for the perp history projector.
//!
//! Set `PROJECTOR_TEST_POSTGRES_URL` to run; otherwise the test skips so the
//! default matrix remains database-free.

use std::sync::Arc;

use matchengine_perp_ledger::PerpState;
use matchengine_perp_ledger::projection::ProjectionEntry;
use matchengine_perp_ledger::projection::ProjectionFeedPage;
use matchengine_perp_ledger::projection::ProjectionSnapshot;
use matchengine_perp_ledger::projector;
use matchengine_perp_ledger::types::BridgeDirection;
use matchengine_perp_ledger::types::BridgeState;
use matchengine_perp_ledger::types::FundingNotional;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::OrderSide;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::PerpEvent;
use matchengine_perp_ledger::types::PerpEventKind;
use matchengine_raft::match_result::EventId;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide as EngineSide;
use tokio_postgres::Client;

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

fn engine_order(side: OrderSide, price: i128, volume: i128) -> Order {
    let mut order = Order::new(
        match side {
            OrderSide::Buy => EngineSide::Buy,
            OrderSide::Sell => EngineSide::Sell,
        },
        Fixed::from_units(price),
        Fixed::from_units(volume),
        0,
    );
    order.symbol_id = 1;
    order
}

fn place(order_id: u128, user: u64, side: OrderSide, client_order_id: Option<&str>) -> PerpCommand {
    if let Some(client_order_id) = client_order_id {
        PerpCommand::PlacePerpIntentWithClientOrderId {
            order_id,
            client_key: order_id,
            user,
            instrument: 1,
            side,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            leverage: 10,
            reduce_only: false,
            hold_id: order_id + 1,
            hold_amount: Fixed::from_units(10),
            client_order_id: client_order_id.to_string(),
            engine_order: engine_order(side, 100, 1),
        }
    } else {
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
            hold_id: order_id + 1,
            hold_amount: Fixed::from_units(10),
            engine_order: engine_order(side, 100, 1),
        }
    }
}

fn ledger_entries() -> (PerpState, Vec<ProjectionEntry>) {
    let mut state = PerpState::default();
    state.enable_projection_journal();
    let mut entries = Vec::new();
    let commands = vec![
        PerpCommand::ConfigureInstrument { spec: spec() },
        PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(1_000),
        },
        PerpCommand::CreditCollateral {
            transfer_id: 2,
            user: 8,
            asset: 2,
            amount: Fixed::from_units(1_000),
        },
        place(10, 7, OrderSide::Buy, Some("perp-buy")),
        place(20, 8, OrderSide::Sell, Some("perp-sell")),
        PerpCommand::BindPerpOrder {
            order_id: 10,
            engine_id: 1,
            engine_sequence: 10,
            cell: 0,
        },
        PerpCommand::BindPerpOrder {
            order_id: 20,
            engine_id: 1,
            engine_sequence: 20,
            cell: 0,
        },
        PerpCommand::ApplyPerpEvents {
            target: 1,
            engine_id: 1,
            events: Arc::new(vec![PerpEvent {
                event_id: EventId {
                    log_index: 5,
                    ordinal: 0,
                },
                kind: PerpEventKind::Fill,
                order_sequence: 10,
                counterparty_sequence: Some(20),
                previous_sequence: None,
                side: OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(1),
                notional: Fixed::from_units(100),
                taker_fee: Fixed::from_raw(100_000_000_000_000_000),
                maker_fee: Fixed::from_raw(50_000_000_000_000_000),
            }]),
        },
        PerpCommand::BeginBridgeTransfer {
            transfer_id: 30,
            user: 7,
            asset: 2,
            amount: Fixed::from_units(25),
            direction: BridgeDirection::Deposit,
            now_ms: 1_700_000_000_000,
        },
        PerpCommand::AdvanceBridgeTransfer {
            transfer_id: 30,
            to: BridgeState::SpotSourceApplied,
            now_ms: 1_700_000_000_005,
        },
        PerpCommand::AdvanceBridgeTransfer {
            transfer_id: 30,
            to: BridgeState::SpotDestinationApplied,
            now_ms: 1_700_000_000_008,
        },
        PerpCommand::AdvanceBridgeTransfer {
            transfer_id: 30,
            to: BridgeState::Complete,
            now_ms: 1_700_000_000_010,
        },
    ];
    for command in commands {
        let response = state.apply(&command);
        assert!(response.is_ok(), "{response:?}");
        entries.extend(state.take_projection_entries());
    }
    (state, entries)
}

fn fetch_page(entries: &[ProjectionEntry]) -> ProjectionFeedPage {
    ProjectionFeedPage {
        after_seq: entries.first().map_or(0, |entry| entry.seq - 1),
        head_seq: entries.last().map_or(0, |entry| entry.seq),
        floor_seq: 0,
        entries: entries.to_vec(),
        snapshot: None,
    }
}

async fn scalar_i64(client: &Client, sql: &str, stream: &str) -> i64 {
    client
        .query_one(sql, &[&stream])
        .await
        .unwrap()
        .get::<_, i64>(0)
}

#[tokio::test]
async fn perp_projector_writes_history_and_survives_snapshot_resync() {
    let Ok(url) = std::env::var("PROJECTOR_TEST_POSTGRES_URL") else {
        eprintln!("PROJECTOR_TEST_POSTGRES_URL not set; skipping perp PostgreSQL test");
        return;
    };
    let mut client = projector::connect(&url).await.unwrap();
    projector::migrate(&mut client).await.unwrap();
    projector::migrate(&mut client).await.unwrap();

    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let stream = format!("test-perp-{suffix}");
    let (state, entries) = ledger_entries();
    assert_eq!(entries.len() as u64, state.seq());

    let first = fetch_page(&entries[..6]);
    let progress = projector::apply_page(&mut client, &stream, &first)
        .await
        .unwrap();
    assert_eq!(progress.checkpoint, 6);
    let rest = fetch_page(&entries[6..]);
    let progress = projector::apply_page(&mut client, &stream, &rest)
        .await
        .unwrap();
    assert_eq!(progress.checkpoint, state.seq());
    let replay = projector::apply_page(&mut client, &stream, &rest)
        .await
        .unwrap();
    assert!(!replay.did_work());
    assert_eq!(
        projector::checkpoint(&client, &stream).await.unwrap(),
        Some(state.seq())
    );

    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM perp_ledger_journal WHERE stream = $1",
            &stream,
        )
        .await,
        entries.len() as i64
    );
    let snapshot = state.projection_snapshot();
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM perp_order_history WHERE stream = $1",
            &stream,
        )
        .await,
        snapshot.orders.len() as i64
    );
    let order = client
        .query_one(
            "SELECT client_order_id, state, target_id::text, instrument_id::text,\n\
                    leverage, engine_timestamp, time_in_force, last_seq\n\
             FROM perp_order_history\n\
             WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39,0))",
            &[&stream, &"10".to_string()],
        )
        .await
        .unwrap();
    assert_eq!(
        order.get::<_, Option<String>>(0).as_deref(),
        Some("perp-buy")
    );
    assert_eq!(order.get::<_, String>(1), "filled");
    assert_eq!(order.get::<_, String>(2), "1");
    assert_eq!(order.get::<_, String>(3), "1");
    assert_eq!(order.get::<_, i32>(4), 10);
    assert!(order.get::<_, i64>(5) > 0);
    assert_eq!(order.get::<_, String>(6), "GTC");
    assert!(order.get::<_, i64>(7) > 0);

    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM perp_fills WHERE stream = $1",
            &stream,
        )
        .await,
        2
    );
    let taker = client
        .query_one(
            "SELECT order_id::text, order_sequence::text, client_order_id, is_maker,\n\
                    fee::text, fee_asset, realized_pnl::text, trade_id::text,\n\
                    instrument_id::text, time_ms\n\
             FROM perp_fills\n\
             WHERE stream = $1 AND is_maker = false",
            &[&stream],
        )
        .await
        .unwrap();
    assert_eq!(taker.get::<_, String>(0), "10");
    assert_eq!(taker.get::<_, String>(1), "10");
    assert_eq!(
        taker.get::<_, Option<String>>(2).as_deref(),
        Some("perp-buy")
    );
    assert_eq!(taker.get::<_, String>(4), "0.100000000000000000");
    assert_eq!(taker.get::<_, i64>(5), 2);
    assert_eq!(taker.get::<_, String>(6), "0.000000000000000000");
    assert_eq!(taker.get::<_, String>(7), "5000");
    assert_eq!(taker.get::<_, String>(8), "1");
    let taker_time = taker.get::<_, i64>(9);
    assert!(taker_time > 0);
    let maker = client
        .query_one(
            "SELECT order_id::text, order_sequence::text, is_maker, fee::text, realized_pnl::text\n\
             FROM perp_fills WHERE stream = $1 AND is_maker = true",
            &[&stream],
        )
        .await
        .unwrap();
    assert_eq!(maker.get::<_, String>(0), "20");
    assert_eq!(maker.get::<_, String>(1), "20");
    assert_eq!(maker.get::<_, String>(3), "0.050000000000000000");
    assert_eq!(maker.get::<_, String>(4), "0.000000000000000000");

    let transfer = client
        .query_one(
            "SELECT transfer_id::text, state, amount::text, direction\n\
             FROM perp_transfers WHERE stream = $1",
            &[&stream],
        )
        .await
        .unwrap();
    assert_eq!(transfer.get::<_, String>(0), "30");
    assert_eq!(transfer.get::<_, String>(1), "complete");
    assert_eq!(transfer.get::<_, String>(2), "25.000000000000000000");
    assert_eq!(transfer.get::<_, String>(3), "deposit");

    // A snapshot resync keeps append-only history and fills intact.
    let resync_seq = state.seq() + 3;
    let resync = ProjectionFeedPage {
        after_seq: state.seq(),
        head_seq: resync_seq,
        floor_seq: resync_seq,
        entries: Vec::new(),
        snapshot: Some(ProjectionSnapshot {
            seq: resync_seq,
            orders: Vec::new(),
            transfers: Vec::new(),
        }),
    };
    let progress = projector::apply_page(&mut client, &stream, &resync)
        .await
        .unwrap();
    assert!(progress.replaced);
    assert_eq!(progress.checkpoint, resync_seq);
    for table in ["perp_order_history", "perp_fills", "perp_transfers"] {
        assert!(
            scalar_i64(
                &client,
                &format!("SELECT count(*)::bigint FROM {table} WHERE stream = $1"),
                &stream,
            )
            .await
                > 0,
            "{table} history must survive snapshot replacement"
        );
    }
}
