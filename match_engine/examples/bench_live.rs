//! Live engine write benchmark against an already-running cluster.
//!
//! ```sh
//! ENGINE_ADDR=127.0.0.1:21001 ENGINE_BENCH_CLIENTS=1,8,32,64 \
//!   cargo run --release --example bench_live
//! ```
//!
//! It writes `Place` requests through the leader-aware HTTP client, so it
//! measures the same submit -> Raft commit -> apply -> response path that the
//! order BFF uses. `ENGINE_BENCH_BATCH` > 1 sends `/write_batch` calls instead.

use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::client::ClientConfig;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::store::MatchEngineRequest;

type C = MatchEngineTypeConfig;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn request() -> MatchEngineRequest {
    MatchEngineRequest::place(Order::new(
        OrderSide::Buy,
        Fixed::from_units(1),
        Fixed::from_units(1),
        0,
    ))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 8)]
async fn main() {
    let addr = std::env::var("ENGINE_ADDR").unwrap_or_else(|_| "127.0.0.1:21001".to_string());
    let clients: Vec<usize> = std::env::var("ENGINE_BENCH_CLIENTS")
        .unwrap_or_else(|_| "1,8,32,64".to_string())
        .split(',')
        .map(|value| value.trim().parse().expect("client count"))
        .collect();
    let per_client: usize = std::env::var("ENGINE_BENCH_PER_CLIENT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(500);
    let batch: usize = env_u64("ENGINE_BENCH_BATCH", 1) as usize;
    assert!(
        batch >= 1 && per_client.is_multiple_of(batch),
        "per_client must divide by batch"
    );

    let client = Arc::new(MatchEngineClient::<C>::with_members(
        vec![
            (1, addr.clone()),
            (2, "127.0.0.1:21002".to_string()),
            (3, "127.0.0.1:21003".to_string()),
        ],
        ClientConfig {
            timeout: Duration::from_secs(30),
            ..Default::default()
        },
    ));

    for _ in 0..20 {
        client
            .write(&request())
            .await
            .expect("warmup transport")
            .expect("warmup write");
    }

    println!("live engine write benchmark: addr={addr} batch={batch} per_client={per_client}");
    for client_count in clients {
        let calls = per_client / batch;
        let mut tasks = Vec::with_capacity(client_count);
        let start = Instant::now();
        for _ in 0..client_count {
            let client = client.clone();
            tasks.push(tokio::spawn(async move {
                let mut latencies = Vec::with_capacity(calls);
                for _ in 0..calls {
                    let began = Instant::now();
                    if batch == 1 {
                        client
                            .write(&request())
                            .await
                            .expect("transport")
                            .expect("write");
                    } else {
                        let requests: Vec<MatchEngineRequest> =
                            (0..batch).map(|_| request()).collect();
                        client
                            .write_batch(&requests)
                            .await
                            .expect("transport")
                            .expect("write_batch");
                    }
                    latencies.push(began.elapsed());
                }
                latencies
            }));
        }
        let mut latencies = Vec::with_capacity(client_count * calls);
        for task in tasks {
            latencies.extend(task.await.unwrap());
        }
        let elapsed = start.elapsed();
        latencies.sort_unstable();
        let orders = client_count * per_client;
        let p50 = percentile(&latencies, 0.50);
        let p95 = percentile(&latencies, 0.95);
        let p99 = percentile(&latencies, 0.99);
        if batch == 1 {
            println!(
                "clients={client_count:>4} ops={orders:>7} {rps:>9.1} orders/s  p50={p50:>8.3?} p95={p95:>8.3?} p99={p99:>8.3?}",
                rps = orders as f64 / elapsed.as_secs_f64(),
            );
        } else {
            println!(
                "clients={client_count:>4} batches={batches:>5} orders={orders:>7} {rps:>9.1} orders/s  {batches_per_s:>9.1} batches/s  batch p50={p50:>8.3?} p99={p99:>8.3?}",
                batches = latencies.len(),
                rps = orders as f64 / elapsed.as_secs_f64(),
                batches_per_s = latencies.len() as f64 / elapsed.as_secs_f64(),
            );
        }
    }
}
