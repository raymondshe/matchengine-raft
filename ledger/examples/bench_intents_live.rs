//! Live ledger intent-write benchmark.
//!
//! ```sh
//! LEDGER_ADDR=127.0.0.1:7100 LEDGER_USER=9001 LEDGER_TARGET=12 \
//!   cargo run --release --example bench_intents_live
//! ```
//!
//! It writes `PlaceIntent` directly through `LedgerClient` (gRPC), so it
//! isolates the ledger from the BFF and the engine read that precedes a
//! placement in the lab. `LEDGER_BENCH_BATCH=N` sends N intents per
//! `SubmitBatch` RPC; `LEDGER_BENCH_PER_CLIENT` is then the number of batches
//! per client, not the number of commands.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::types::LedgerCommand;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn intent(order_id: u128, user: u64, target: u64) -> LedgerCommand {
    let mut order = Order::new(
        OrderSide::Buy,
        Fixed::from_units(1),
        Fixed::from_units(1),
        0,
    );
    order.symbol_id = 1;
    LedgerCommand::PlaceIntent {
        order_id,
        client_key: order_id,
        user,
        target,
        side: matchengine_ledger::types::OrderSide::Buy,
        base_asset: env_u64("LEDGER_BASE_ASSET", 1) as u32,
        quote_asset: env_u64("LEDGER_QUOTE_ASSET", 2) as u32,
        price: Fixed::from_units(1),
        volume: Fixed::from_units(1),
        hold_id: order_id,
        hold_asset: env_u64("LEDGER_QUOTE_ASSET", 2) as u32,
        hold_amount: Fixed::from_units(1),
        engine_order: order,
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

#[tokio::main(flavor = "multi_thread", worker_threads = 8)]
async fn main() {
    let addr = std::env::var("LEDGER_ADDR").unwrap_or_else(|_| "127.0.0.1:17100".to_string());
    let user = env_u64("LEDGER_USER", 9001);
    let target = env_u64("LEDGER_TARGET", 12);
    let clients: Vec<usize> = std::env::var("LEDGER_BENCH_CLIENTS")
        .unwrap_or_else(|_| "1,8,32,64".to_string())
        .split(',')
        .map(|value| value.trim().parse().expect("client count"))
        .collect();
    let per_client: usize = std::env::var("LEDGER_BENCH_PER_CLIENT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let batch: usize = env_u64("LEDGER_BENCH_BATCH", 1).max(1) as usize;

    let client = Arc::new(
        LedgerClient::connect_uri(&addr)
            .await
            .expect("connect ledger"),
    );
    let next_id = Arc::new(AtomicU64::new(env_u64("LEDGER_ID_BASE", 1_000_000_000)));

    for _ in 0..20 {
        let order_id = next_id.fetch_add(1, Ordering::Relaxed) as u128;
        client
            .submit_shared(&intent(order_id, user, target))
            .await
            .expect("warmup intent");
    }

    println!("live ledger intent benchmark: addr={addr} user={user} target={target} batch={batch}");
    for client_count in clients {
        let mut tasks = Vec::with_capacity(client_count);
        let start = Instant::now();
        for _ in 0..client_count {
            let client = client.clone();
            let next_id = next_id.clone();
            tasks.push(tokio::spawn(async move {
                let mut latencies = Vec::with_capacity(per_client);
                for _ in 0..per_client {
                    let mut commands = Vec::with_capacity(batch);
                    for _ in 0..batch {
                        let order_id = next_id.fetch_add(1, Ordering::Relaxed) as u128;
                        commands.push(intent(order_id, user, target));
                    }
                    let began = Instant::now();
                    if batch == 1 {
                        client.submit_shared(&commands[0]).await.expect("intent");
                    } else {
                        let responses = client
                            .submit_batch_shared(&commands)
                            .await
                            .expect("intent batch");
                        assert_eq!(responses.len(), batch);
                    }
                    // One sample per RPC; for batch>1 this is the whole
                    // batch's latency, not a per-command latency.
                    latencies.push(began.elapsed());
                }
                latencies
            }));
        }
        let mut latencies = Vec::with_capacity(client_count * per_client);
        for task in tasks {
            latencies.extend(task.await.unwrap());
        }
        let elapsed = start.elapsed();
        latencies.sort_unstable();
        let ops = latencies.len() * batch;
        println!(
            "batch={batch:>3} clients={client_count:>4} ops={ops:>7} {rps:>9.1} intents/s  p50={p50:>8.3?} p95={p95:>8.3?} p99={p99:>8.3?}",
            rps = ops as f64 / elapsed.as_secs_f64(),
            p50 = percentile(&latencies, 0.50),
            p95 = percentile(&latencies, 0.95),
            p99 = percentile(&latencies, 0.99),
        );
    }
}
