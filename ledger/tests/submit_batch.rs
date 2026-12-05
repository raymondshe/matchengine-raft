//! Concurrent submit coalescing: many `Submit` RPCs share one Raft entry.
//!
//! This is a dedicated test binary so the process-global batch counters are
//! not polluted by the other single-node tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::StreamExt;
use matchengine_ledger::LedgerCommand;
use matchengine_ledger::LedgerLogStore;
use matchengine_ledger::LedgerRaft;
use matchengine_ledger::LedgerStateMachine;
use matchengine_ledger::Outcome;
use matchengine_ledger::client::ClientError;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::network::NoopNetworkFactory;
use matchengine_ledger::types::OrderSide;
use matchengine_ledger::types::OrderState;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::raft::WriteOption;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
/// The API tests share the process-global submit counters, so they must not
/// run their bursts concurrently.
static API_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let counter = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "matchengine-ledger-batch-{}-{stamp}-{counter}",
        std::process::id()
    ))
}

struct Harness {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
}

async fn open(dir: PathBuf) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    // Durable every-append fsync, the profile the lab runs. It makes each Raft
    // entry slow enough that concurrent callers reliably queue behind it,
    // which is exactly the case the coalescer exists for.
    let log =
        LedgerLogStore::open_with_segment_size_and_sync(dir.join("log"), 1 << 20, true).unwrap();
    let state_machine = LedgerStateMachine::open(dir.join("snapshot")).unwrap();
    let config = openraft::Config {
        cluster_name: "ledger-batch-test".to_string(),
        election_timeout_min: 100,
        election_timeout_max: 200,
        heartbeat_interval: 50,
        ..Default::default()
    };
    let config = Arc::new(config.validate().unwrap());
    let raft = openraft::Raft::new(1, config, NoopNetworkFactory, log, state_machine.clone())
        .await
        .unwrap();
    Harness {
        raft,
        state_machine,
    }
}

async fn wait_for_leader(raft: &LedgerRaft) {
    for _ in 0..200 {
        if raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ledger did not elect itself");
}

fn place(order_id: u128, user: u64) -> LedgerCommand {
    let mut engine_order = Order::new(
        matchengine_raft::order_book::OrderSide::Buy,
        Fixed::from_units(100),
        Fixed::from_units(1),
        0,
    );
    engine_order.symbol_id = 1;
    LedgerCommand::PlaceIntent {
        order_id,
        client_key: order_id,
        user,
        target: 1,
        side: OrderSide::Buy,
        base_asset: 1,
        quote_asset: 2,
        price: Fixed::from_units(100),
        volume: Fixed::from_units(1),
        hold_id: order_id,
        hold_asset: 2,
        hold_amount: Fixed::from_units(100),
        engine_order,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_placements_coalesce_and_keep_their_own_response() {
    let _guard = API_TEST.lock().await;
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = Arc::new(LedgerClient::connect(api.addr).await.unwrap());

    let deposit = client
        .submit_shared(&LedgerCommand::Deposit {
            user: 21,
            asset: 2,
            amount: Fixed::from_units(100_000),
            external_ref: 1,
        })
        .await
        .unwrap();
    assert!(deposit.is_ok(), "{deposit}");

    let batches_before = matchengine_ledger::submit::SUBMIT_BATCHES.load(Ordering::Relaxed);
    let commands_before = matchengine_ledger::submit::SUBMIT_COMMANDS.load(Ordering::Relaxed);

    const ORDERS: u128 = 256;
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..ORDERS {
        let client = client.clone();
        tasks.spawn(async move {
            client
                .submit_shared(&place(1_000 + index, 21))
                .await
                .expect("place intent")
        });
    }

    let mut intents = Vec::new();
    while let Some(result) = tasks.join_next().await {
        let response = result.unwrap();
        match response.outcome {
            Outcome::Intent {
                order_id, state, ..
            } => {
                assert_eq!(state, OrderState::PendingSubmit);
                intents.push((order_id, response.seq));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    let batches =
        matchengine_ledger::submit::SUBMIT_BATCHES.load(Ordering::Relaxed) - batches_before;
    let commands =
        matchengine_ledger::submit::SUBMIT_COMMANDS.load(Ordering::Relaxed) - commands_before;

    assert_eq!(intents.len(), ORDERS as usize);
    assert_eq!(commands, ORDERS as u64);
    // A concurrent burst must not be one entry per caller. The multi-entry
    // grouping inside one `client_write_many` call is covered deterministically
    // by `submit::tests::planner_fills_entries_in_dequeue_order`, and
    // `many_payloads_apply_in_submission_order` proves the payload order.
    assert!(
        batches < 16,
        "expected coalesced entries, got {batches} batches for {commands} commands"
    );

    // Every intent is its own order with its own state sequence. Arrival
    // order is nondeterministic, so compare the sets, not the pairing.
    let mut order_ids: Vec<u128> = intents.iter().map(|(order_id, _)| *order_id).collect();
    order_ids.sort_unstable();
    assert_eq!(order_ids, (1_000..1_000 + ORDERS).collect::<Vec<_>>());
    let mut seqs: Vec<u64> = intents.iter().map(|(_, seq)| *seq).collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=ORDERS as u64).collect::<Vec<_>>());

    let account = client.account_shared(21, 2).await.unwrap();
    assert_eq!(account.held, Fixed::from_units(ORDERS as i128 * 100));
    assert_eq!(
        account.available,
        Fixed::from_units(100_000 - ORDERS as i128 * 100)
    );

    let view = client.order_shared(1_000).await.unwrap().expect("intent");
    assert_eq!(view.order.state, OrderState::PendingSubmit);

    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_batch_api_returns_one_response_per_command() {
    let _guard = API_TEST.lock().await;
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let api = matchengine_ledger::api::spawn(harness.raft.clone(), harness.state_machine.clone())
        .await
        .unwrap();
    let client = Arc::new(LedgerClient::connect(api.addr).await.unwrap());

    // The warm-up write consumes sequence 0 and is fully applied before the
    // counter snapshot.
    client
        .submit_shared(&LedgerCommand::Deposit {
            user: 23,
            asset: 2,
            amount: Fixed::from_units(1_000),
            external_ref: 0,
        })
        .await
        .unwrap();
    let batches_before = matchengine_ledger::submit::SUBMIT_BATCHES.load(Ordering::Relaxed);
    let commands_before = matchengine_ledger::submit::SUBMIT_COMMANDS.load(Ordering::Relaxed);
    let writes_before = matchengine_ledger::submit::SUBMIT_WRITES.load(Ordering::Relaxed);

    let deposits: Vec<LedgerCommand> = (1..=4)
        .map(|reference| LedgerCommand::Deposit {
            user: 23,
            asset: 2,
            amount: Fixed::from_units(10),
            external_ref: reference,
        })
        .collect();
    let responses = client.submit_batch_shared(&deposits).await.unwrap();
    assert_eq!(responses.len(), deposits.len());
    for (index, response) in responses.iter().enumerate() {
        assert!(response.is_ok(), "{response}");
        // The warm-up deposit consumed 0, so the batch consumes 1..=4 in
        // request order.
        assert_eq!(response.seq, index as u64 + 1);
    }

    // One RPC, one coalesced `Batch` entry, four ordinary commands.
    assert_eq!(
        matchengine_ledger::submit::SUBMIT_BATCHES.load(Ordering::Relaxed) - batches_before,
        1
    );
    assert_eq!(
        matchengine_ledger::submit::SUBMIT_COMMANDS.load(Ordering::Relaxed) - commands_before,
        deposits.len() as u64
    );
    assert_eq!(
        matchengine_ledger::submit::SUBMIT_WRITES.load(Ordering::Relaxed) - writes_before,
        1
    );

    let account = client.account_shared(23, 2).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(1_040));
    assert_eq!(account.held, Fixed::ZERO);

    // Edge validation happens before the batcher, so these never consume a
    // sequence or touch the counters.
    let empty = client.submit_batch_shared(&[]).await.unwrap_err();
    assert!(
        matches!(&empty, ClientError::Status(status) if status.code() == tonic::Code::InvalidArgument),
        "{empty}"
    );
    let oversized: Vec<LedgerCommand> = (0..=matchengine_ledger::submit::MAX_BATCH_COMMANDS)
        .map(|reference| LedgerCommand::Deposit {
            user: 23,
            asset: 2,
            amount: Fixed::from_units(1),
            external_ref: reference as u128,
        })
        .collect();
    let oversized = client.submit_batch_shared(&oversized).await.unwrap_err();
    assert!(
        matches!(&oversized, ClientError::Status(status) if status.code() == tonic::Code::InvalidArgument),
        "{oversized}"
    );
    let nested = client
        .submit_batch_shared(&[LedgerCommand::Batch {
            commands: vec![LedgerCommand::Deposit {
                user: 23,
                asset: 2,
                amount: Fixed::from_units(1),
                external_ref: 99,
            }],
        }])
        .await
        .unwrap_err();
    assert!(
        matches!(&nested, ClientError::Status(status) if status.code() == tonic::Code::InvalidArgument),
        "{nested}"
    );
    assert_eq!(
        matchengine_ledger::submit::SUBMIT_BATCHES.load(Ordering::Relaxed) - batches_before,
        1
    );
    let account = client.account_shared(23, 2).await.unwrap();
    assert_eq!(account.available, Fixed::from_units(1_040));

    // A per-command rejection does not fail the RPC: the valid deposit applies
    // and the unfunded reserve reports its own rejection in order.
    let mixed = client
        .submit_batch_shared(&[
            LedgerCommand::Deposit {
                user: 23,
                asset: 2,
                amount: Fixed::from_units(1),
                external_ref: 200,
            },
            LedgerCommand::Reserve {
                hold_id: 999,
                user: 24,
                asset: 2,
                amount: Fixed::from_units(1),
            },
        ])
        .await
        .unwrap();
    assert_eq!(mixed.len(), 2);
    assert!(mixed[0].is_ok(), "{}", mixed[0]);
    assert!(
        matches!(mixed[1].outcome, Outcome::Rejected { .. }),
        "{}",
        mixed[1]
    );

    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_payloads_apply_in_submission_order() {
    let dir = unique_dir();
    let harness = open(dir.clone()).await;
    harness
        .raft
        .initialize(BTreeMap::from([(1, BasicNode::new("ledger-1"))]))
        .await
        .unwrap();
    wait_for_leader(&harness.raft).await;

    let payloads: Vec<LedgerCommand> = (0..3)
        .map(|index| LedgerCommand::Batch {
            commands: vec![LedgerCommand::Deposit {
                user: 22,
                asset: 2,
                amount: Fixed::from_units(1),
                external_ref: index,
            }],
        })
        .collect();

    let mut stream = harness
        .raft
        .client_write_many(payloads, WriteOption::default())
        .await
        .unwrap();

    // One result per payload, in payload order. Each batch consumes one state
    // sequence, so the wrapper reports the post-apply watermark (1, 2, 3) and
    // the sub-response reports the sequence that command consumed (0, 1, 2).
    let mut watermarks = Vec::new();
    let mut consumed = Vec::new();
    while let Some(result) = stream.next().await {
        let write = result.unwrap().unwrap();
        watermarks.push(write.response.seq);
        assert_eq!(write.response.batch.len(), 1);
        consumed.push(write.response.batch[0].seq);
    }
    assert_eq!(watermarks, vec![1, 2, 3]);
    assert_eq!(consumed, vec![0, 1, 2]);

    harness.raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}
