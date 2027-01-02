//! Optional PostgreSQL integration test for the #38a projector.
//!
//! Runs when `PROJECTOR_TEST_POSTGRES_URL` is set; otherwise it is a no-op so
//! the default unit matrix stays database-free. The live lab drill exercises
//! the same schema and transaction path against the deployed database.

use matchengine_ledger::LedgerState;
use matchengine_ledger::projection::ProjectionEntry;
use matchengine_ledger::projection::ProjectionFeedPage;
use matchengine_ledger::projection::ProjectionSnapshot;
use matchengine_ledger::projector;
use matchengine_ledger::state::AccountKey;
use matchengine_ledger::state::Bucket;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::OrderSide;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order as EngineOrder;
use matchengine_raft::order_book::OrderSide as EngineSide;
use tokio_postgres::Client;

fn engine_order(side: OrderSide, price: i128, volume: i128) -> EngineOrder {
    let side = match side {
        OrderSide::Buy => EngineSide::Buy,
        OrderSide::Sell => EngineSide::Sell,
    };
    let mut order = EngineOrder::new(side, Fixed::from_units(price), Fixed::from_units(volume), 0);
    order.symbol_id = 1;
    order
}

fn ledger_entries() -> (LedgerState, Vec<ProjectionEntry>) {
    let mut state = LedgerState::default();
    state.enable_projection_journal();
    let mut entries = Vec::new();
    let commands = vec![
        LedgerCommand::Deposit {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(10_000),
            external_ref: 1,
        },
        LedgerCommand::Deposit {
            user: 8,
            asset: 1,
            amount: Fixed::from_units(1_000),
            external_ref: 2,
        },
        LedgerCommand::PlaceIntentWithClientOrderId {
            order_id: 10,
            client_key: 101,
            user: 7,
            target: 1,
            side: OrderSide::Buy,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 11,
            hold_asset: 2,
            hold_amount: Fixed::from_units(200),
            client_order_id: "buy-10".to_string(),
            engine_order: engine_order(OrderSide::Buy, 100, 2),
        },
        LedgerCommand::PlaceIntent {
            order_id: 20,
            client_key: 201,
            user: 8,
            target: 1,
            side: OrderSide::Sell,
            base_asset: 1,
            quote_asset: 2,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            hold_id: 21,
            hold_asset: 1,
            hold_amount: Fixed::from_units(2),
            engine_order: engine_order(OrderSide::Sell, 100, 2),
        },
        LedgerCommand::BindOrder {
            order_id: 10,
            engine_id: 1,
            engine_sequence: 10,
        },
        LedgerCommand::BindOrder {
            order_id: 20,
            engine_id: 1,
            engine_sequence: 20,
        },
        LedgerCommand::SettleFill {
            event: (1, 1, 1, 0),
            taker_order: 10,
            maker_order: 20,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(1),
            notional: Fixed::from_units(100),
            taker_fee: Fixed::from_raw(100_000_000_000_000_000),
            taker_fee_asset: 2,
            maker_fee: Fixed::from_raw(50_000_000_000_000_000),
            maker_fee_asset: 1,
        },
        LedgerCommand::Withdraw {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(100),
            external_ref: 3,
        },
        LedgerCommand::Withdraw {
            user: 7,
            asset: 2,
            amount: Fixed::from_units(999_999),
            external_ref: 99,
        },
        // A placement batch with one invalid reservation rolls back every
        // order/hold/outbox row. Its projection entries must not leave those
        // rows behind in PostgreSQL.
        LedgerCommand::Batch {
            commands: vec![
                LedgerCommand::PlaceIntentWithClientOrderId {
                    order_id: 30,
                    client_key: 301,
                    user: 7,
                    target: 1,
                    side: OrderSide::Buy,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(2),
                    hold_id: 31,
                    hold_asset: 2,
                    hold_amount: Fixed::from_units(200),
                    client_order_id: "batch-good".to_string(),
                    engine_order: engine_order(OrderSide::Buy, 100, 2),
                },
                LedgerCommand::PlaceIntentWithClientOrderId {
                    order_id: 32,
                    client_key: 302,
                    user: 7,
                    target: 1,
                    side: OrderSide::Buy,
                    base_asset: 1,
                    quote_asset: 2,
                    price: Fixed::from_units(100),
                    volume: Fixed::from_units(2),
                    hold_id: 33,
                    hold_asset: 2,
                    hold_amount: Fixed::from_units(199),
                    client_order_id: "batch-bad".to_string(),
                    engine_order: engine_order(OrderSide::Buy, 100, 2),
                },
            ],
        },
    ];
    for command in commands {
        let _ = state.apply(&command);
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
async fn projector_transaction_is_atomic_idempotent_and_exact_decimal() {
    let Ok(url) = std::env::var("PROJECTOR_TEST_POSTGRES_URL") else {
        eprintln!("PROJECTOR_TEST_POSTGRES_URL not set; skipping PostgreSQL projector test");
        return;
    };
    let mut client = projector::connect(&url).await.unwrap();
    projector::migrate(&mut client).await.unwrap();
    // Running migrations a second time must be a no-op.
    projector::migrate(&mut client).await.unwrap();

    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let stream = format!("test-stream-{suffix}");
    let (state, entries) = ledger_entries();
    assert_eq!(entries.len() as u64, state.seq());

    let first = fetch_page(&entries[..4]);
    let progress = projector::apply_page(&mut client, &stream, &first)
        .await
        .unwrap();
    assert_eq!(progress.checkpoint, 4);
    assert_eq!(progress.applied_entries, 4);
    assert!(!progress.replaced);
    assert_eq!(
        projector::checkpoint(&client, &stream).await.unwrap(),
        Some(4)
    );

    // Retrying the same committed page is a no-op.
    let retry = projector::apply_page(&mut client, &stream, &first)
        .await
        .unwrap();
    assert_eq!(retry.checkpoint, 4);
    assert_eq!(retry.applied_entries, 0);
    assert!(!retry.did_work());

    let rest = fetch_page(&entries[4..]);
    let progress = projector::apply_page(&mut client, &stream, &rest)
        .await
        .unwrap();
    assert_eq!(progress.checkpoint, state.seq());
    assert_eq!(progress.applied_entries, entries.len() - 4);
    assert_eq!(
        projector::checkpoint(&client, &stream).await.unwrap(),
        Some(state.seq())
    );

    // Replaying a stale page after the checkpoint advanced still does nothing.
    let replay = projector::apply_page(&mut client, &stream, &rest)
        .await
        .unwrap();
    assert_eq!(replay.applied_entries, 0);
    assert_eq!(replay.checkpoint, state.seq());

    let journal_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM ledger_journal WHERE stream = $1",
        &stream,
    )
    .await;
    let entry_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM ledger_entries WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(journal_count, entries.len() as i64);
    assert_eq!(entry_count, entries.len() as i64);

    let snapshot = state.projection_snapshot();
    let account_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM account_balances WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(account_count, snapshot.accounts.len() as i64);
    let hold_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM holds WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(hold_count, snapshot.holds.len() as i64);
    let order_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM ledger_orders WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(order_count, snapshot.orders.len() as i64);
    let intent_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM order_intents WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(intent_count, snapshot.orders.len() as i64);
    let outbox_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM dispatch_outbox WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(outbox_count, snapshot.outbox.len() as i64);

    // Durable history rows are written in the same transaction. One fill
    // produced two user legs and the rolled-back batch left no ghost history.
    let history_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM spot_order_history WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(history_count, snapshot.orders.len() as i64);
    let fill_count = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM spot_fills WHERE stream = $1",
        &stream,
    )
    .await;
    assert_eq!(fill_count, 2);
    let history_row = client
        .query_one(
            "SELECT client_order_id, state, engine_timestamp, order_kind, post_only,\n\
                    time_in_force, display_volume::text, last_seq\n\
             FROM spot_order_history\n\
             WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39,0))",
            &[&stream, &"10".to_string()],
        )
        .await
        .unwrap();
    assert_eq!(
        history_row.get::<_, Option<String>>(0).as_deref(),
        Some("buy-10")
    );
    assert_eq!(history_row.get::<_, String>(1), "partially_filled");
    assert!(history_row.get::<_, i64>(2) > 0);
    assert_eq!(history_row.get::<_, i16>(3), 0);
    assert!(!history_row.get::<_, bool>(4));
    assert_eq!(history_row.get::<_, String>(5), "GTC");
    assert_eq!(history_row.get::<_, String>(6), "0.000000000000000000");
    assert!(history_row.get::<_, i64>(7) > 0);
    let taker = client
        .query_one(
            "SELECT order_id::text, order_sequence::text, client_order_id, is_maker,\n\
                    fee::text, fee_asset, trade_id::text, time_ms\n\
             FROM spot_fills\n\
             WHERE stream = $1 AND is_maker = false",
            &[&stream],
        )
        .await
        .unwrap();
    assert_eq!(taker.get::<_, String>(0), "10");
    assert_eq!(taker.get::<_, String>(1), "10");
    assert_eq!(taker.get::<_, Option<String>>(2).as_deref(), Some("buy-10"));
    assert_eq!(taker.get::<_, String>(4), "0.100000000000000000");
    assert_eq!(taker.get::<_, i64>(5), 2);
    assert_eq!(taker.get::<_, String>(6), "1000");
    let taker_time = taker.get::<_, i64>(7);
    assert!(taker_time > 0);
    let maker = client
        .query_one(
            "SELECT order_id::text, is_maker, fee::text, fee_asset, time_ms\n\
             FROM spot_fills\n\
             WHERE stream = $1 AND is_maker = true",
            &[&stream],
        )
        .await
        .unwrap();
    assert_eq!(maker.get::<_, String>(0), "20");
    assert_eq!(maker.get::<_, String>(2), "0.050000000000000000");
    assert_eq!(maker.get::<_, i64>(3), 1);
    assert_eq!(maker.get::<_, i64>(4), taker_time);

    // Exact 18-scale decimal and client-order-id round trip.
    let exact = client
        .query_one(
            "SELECT count(*)::bigint FROM account_balances\n\
             WHERE stream = $1 AND owner_kind = 0 AND owner_user = 8 AND asset_id = 1\n\
               AND bucket = 0 AND balance = CAST($2::text AS numeric(39,18))",
            &[&stream, &"998".to_string()],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    assert_eq!(exact, 1);
    let fee_exact = client
        .query_one(
            "SELECT count(*)::bigint FROM account_balances\n\
             WHERE stream = $1 AND owner_kind = 3 AND asset_id = 2 AND bucket = 0\n\
               AND balance = CAST($2::text AS numeric(39,18))",
            &[&stream, &"0.1".to_string()],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    assert_eq!(fee_exact, 1);
    let client_id = client
        .query_one(
            "SELECT client_order_id FROM ledger_orders\n\
             WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39,0))",
            &[&stream, &"10".to_string()],
        )
        .await
        .unwrap()
        .get::<_, Option<String>>(0);
    assert_eq!(client_id.as_deref(), Some("buy-10"));

    // Snapshot replacement on a fresh stream projects the full authoritative
    // view and is idempotent when replayed.
    let snapshot_stream = format!("test-snapshot-{suffix}");
    let page = ProjectionFeedPage {
        after_seq: 0,
        head_seq: snapshot.seq,
        floor_seq: snapshot.seq,
        entries: Vec::new(),
        snapshot: Some(snapshot.clone()),
    };
    let progress = projector::apply_page(&mut client, &snapshot_stream, &page)
        .await
        .unwrap();
    assert!(progress.replaced);
    assert_eq!(progress.checkpoint, snapshot.seq);
    let replaced_accounts = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM account_balances WHERE stream = $1",
        &snapshot_stream,
    )
    .await;
    assert_eq!(replaced_accounts, snapshot.accounts.len() as i64);
    let replay = projector::apply_page(&mut client, &snapshot_stream, &page)
        .await
        .unwrap();
    assert!(!replay.did_work());
    assert_eq!(replay.checkpoint, snapshot.seq);

    // Malformed page / divergence is rejected without advancing the checkpoint.
    let bad = ProjectionFeedPage {
        after_seq: 0,
        head_seq: 0,
        floor_seq: 0,
        entries: Vec::new(),
        snapshot: Some(ProjectionSnapshot {
            seq: snapshot.seq - 1,
            ..snapshot.clone()
        }),
    };
    let error = projector::apply_page(&mut client, &snapshot_stream, &bad)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("behind projection checkpoint"));
    assert_eq!(
        projector::checkpoint(&client, &snapshot_stream)
            .await
            .unwrap(),
        Some(page.snapshot.as_ref().unwrap().seq)
    );

    // A failure after some rows were written rolls back the whole transaction:
    // no partial journal, entry, row-delta or checkpoint state survives.
    let atomic_stream = format!("test-atomic-{suffix}");
    let mut invalid_second = entries[1].clone();
    invalid_second.entry_no = u32::MAX;
    let broken = fetch_page(&[entries[0].clone(), invalid_second]);
    let error = projector::apply_page(&mut client, &atomic_stream, &broken)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("entry_no"));
    assert_eq!(
        projector::checkpoint(&client, &atomic_stream)
            .await
            .unwrap(),
        None
    );
    for table in ["ledger_journal", "ledger_entries", "account_balances"] {
        let count = scalar_i64(
            &client,
            &format!("SELECT count(*)::bigint FROM {table} WHERE stream = $1"),
            &atomic_stream,
        )
        .await;
        assert_eq!(count, 0, "{table} must roll back with the failed batch");
    }

    // The rolled-back placement batch left no projected orders or holds.
    for order_id in ["30", "32"] {
        let phantom = client
            .query_one(
                "SELECT count(*)::bigint FROM ledger_orders\n\
                 WHERE stream = $1 AND order_id = CAST($2::text AS numeric(39, 0))",
                &[&stream, &order_id],
            )
            .await
            .unwrap()
            .get::<_, i64>(0);
        assert_eq!(phantom, 0);
    }

    // Replaying a sequence that already has a journal row but a rewound
    // checkpoint (for example after a database restore) accepts an identical
    // payload and rejects a conflicting one without advancing the checkpoint.
    let conflict_stream = format!("test-conflict-{suffix}");
    let first_entry = fetch_page(&entries[..1]);
    projector::apply_page(&mut client, &conflict_stream, &first_entry)
        .await
        .unwrap();
    client
        .execute(
            "UPDATE projector_checkpoint SET projected_seq = 0 WHERE stream = $1",
            &[&conflict_stream],
        )
        .await
        .unwrap();
    let replay = projector::apply_page(&mut client, &conflict_stream, &first_entry)
        .await
        .unwrap();
    assert_eq!(replay.checkpoint, 1);
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM ledger_journal WHERE stream = $1",
            &conflict_stream,
        )
        .await,
        1
    );
    client
        .execute(
            "UPDATE projector_checkpoint SET projected_seq = 0 WHERE stream = $1",
            &[&conflict_stream],
        )
        .await
        .unwrap();
    let mut conflicting = entries[0].clone();
    conflicting.command_payload.push(0xff);
    let error = projector::apply_page(&mut client, &conflict_stream, &fetch_page(&[conflicting]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("payload hash mismatch"));
    assert_eq!(
        projector::checkpoint(&client, &conflict_stream)
            .await
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM ledger_journal WHERE stream = $1",
            &conflict_stream,
        )
        .await,
        1
    );

    // A snapshot resync on an existing stream replaces every current-state
    // table and advances the checkpoint, while journal/entry history stays as
    // the append-only record of what the projector actually received.
    let journal_before = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM ledger_journal WHERE stream = $1",
        &stream,
    )
    .await;
    let entries_before = scalar_i64(
        &client,
        "SELECT count(*)::bigint FROM ledger_entries WHERE stream = $1",
        &stream,
    )
    .await;
    let resync_seq = state.seq() + 5;
    let resync_page = ProjectionFeedPage {
        after_seq: state.seq(),
        head_seq: resync_seq,
        floor_seq: resync_seq,
        entries: Vec::new(),
        snapshot: Some(ProjectionSnapshot {
            seq: resync_seq,
            accounts: vec![(
                AccountKey::user(7, 2, Bucket::Available),
                Fixed::from_units(42),
            )],
            holds: Vec::new(),
            orders: Vec::new(),
            outbox: Vec::new(),
        }),
    };
    let progress = projector::apply_page(&mut client, &stream, &resync_page)
        .await
        .unwrap();
    assert!(progress.replaced);
    assert_eq!(progress.checkpoint, resync_seq);
    assert_eq!(
        projector::checkpoint(&client, &stream).await.unwrap(),
        Some(resync_seq)
    );
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM account_balances WHERE stream = $1",
            &stream,
        )
        .await,
        1
    );
    for table in ["holds", "ledger_orders", "order_intents", "dispatch_outbox"] {
        assert_eq!(
            scalar_i64(
                &client,
                &format!("SELECT count(*)::bigint FROM {table} WHERE stream = $1"),
                &stream,
            )
            .await,
            0,
            "{table} must be empty after snapshot replacement"
        );
    }
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM ledger_journal WHERE stream = $1",
            &stream,
        )
        .await,
        journal_before
    );
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM ledger_entries WHERE stream = $1",
            &stream,
        )
        .await,
        entries_before
    );
    // History is append-only and survives snapshot replacement while the
    // current-state tables were replaced.
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM spot_order_history WHERE stream = $1",
            &stream,
        )
        .await,
        history_count
    );
    assert_eq!(
        scalar_i64(
            &client,
            "SELECT count(*)::bigint FROM spot_fills WHERE stream = $1",
            &stream,
        )
        .await,
        fill_count
    );
}
