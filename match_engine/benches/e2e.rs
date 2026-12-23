//! End-to-end write latency: HTTP submit -> Raft commit -> apply -> response.
//!
//! Run with `cargo bench --bench e2e`. This is a single-node benchmark, so it
//! includes HTTP, WAL append/fsync, Raft apply and response serialization but
//! excludes cross-node replication. It also sweeps `/write_batch` sizes to show
//! how one WAL fsync per entry amortizes across many orders. By default the
//! suite runs on the production multi-thread Tokio runtime; `-- current` and
//! `-- both` compare the old current-thread flavor, and `--pin <cpu>` pins the
//! process on Linux (`sched_setaffinity`) to remove scheduler noise. The
//! order-book-only costs are measured by `cargo bench --bench matchengine`.
//!
//! For sustained CPU profiling, `--duration <seconds>` keeps `--clients <n>`
//! closed-loop `/write` clients running and reports process CPU alongside
//! throughput and latency:
//!
//! ```text
//! cargo bench --bench e2e -- --duration 60 --clients 500
//! cargo bench --bench e2e -- --duration 60 --clients 500 --rate 10000
//! ```
//!
//! `--rate <requests/s>` switches to a fixed-rate open-loop schedule: each
//! client keeps an absolute send schedule and latency is measured from the
//! scheduled send time, so queueing/overload delay is included instead of being
//! hidden by a closed loop. Without `--rate` the clients remain closed-loop.
//!
//! The sustained mode uses IOC orders so the book stays bounded; it profiles
//! the HTTP/Raft/WAL/apply/event path rather than deep matching sweeps. CPU is
//! the whole process (in-process node plus load generator).
//!
//! Latency-study options (see `docs/PERFORMANCE.md` #67a):
//!
//! * `--burst <n> --burst-at-ms <ms>` adds one timed microburst of concurrent
//!   requests; the summary prints the microburst service distribution, the
//!   1-second completion buckets (P50/P90/P99/P99.9/max), the worst second and
//!   per-hop engine histogram diffs from `GET /latency/status`.
//! * `--market-data` enables the market-data feed with a wire-encode+discard
//!   sink so tap/processor/publish hops are recorded.
//! * `--grpc` sends sustained writes over the gRPC application API instead of
//!   JSON HTTP.
//! * `--ordering [--ordering-count <n>]` runs the public-market-data sink vs
//!   private HTTP response ordering study with an injected recording sink.
//! * `--bff <url> --bff-target <id> [--bff-user <id>] [--bff-engine <url>]`
//!   drives a separately started BFF with the same load shape and prints BFF
//!   and engine per-hop diffs.
//!
//! `MATCHENGINE_ASYNC_WAL=1` with `--features async-wal` and `RAFT_WAL_FSYNC_MS=0`
//! selects the prototype async WAL for the same suite.

#[path = "latency_support/mod.rs"]
mod latency_support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::future::join_all;
use latency_support::LoadOutcome;
use latency_support::LoadSample;
use latency_support::print_bucket_table;
use latency_support::print_snapshot_diff;
use latency_support::print_worst_bucket;
use latency_support::quantiles;
use matchengine_raft::MatchEngineNode;
use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::build_match_engine_node_with_sink;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::market_data::MarketDataConfig;
use matchengine_raft::market_data::MarketDataSink;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::market_data::flags;
use matchengine_raft::market_data::wire;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::TimeInForce;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_service::LatencySnapshot;
use openraft::type_config::TypeConfigExt;
use tokio::sync::Barrier;
use tonic::Code;
use tonic::transport::Channel;

type C = MatchEngineTypeConfig;

const CURRENT_THREAD_ADDR: &str = "127.0.0.1:24001";
const MULTI_THREAD_ADDR: &str = "127.0.0.1:24002";
const SEQUENTIAL_WRITES: usize = 500;
const CONCURRENT_WRITES: usize = 1_000;
/// Batch sizes swept by the sequential batch benchmark.
const BATCH_SIZES: [usize; 5] = [1, 8, 32, 64, 128];
/// Batches submitted per batch size.
const BATCHES_PER_SIZE: usize = 200;
/// In-flight batches in the concurrent batch benchmark.
const CONCURRENT_BATCHES: usize = 100;
/// Orders per concurrent batch.
const CONCURRENT_BATCH_SIZE: usize = 32;
/// Hops printed in the per-hop histogram diff after sustained runs.
const HOP_ORDER: [&str; 18] = [
    "http_edge",
    "http_egress",
    "http_total",
    "grpc_edge",
    "grpc_egress",
    "grpc_total",
    "raft_client_write",
    "raft_append_rpc",
    "wal_append",
    "wal_fsync",
    "sm_apply",
    "market_data_tap",
    "market_data_process",
    "market_data_publish",
    "bff_total",
    "bff_engine_write",
    "bff_ledger",
    "bff_outbox_wait",
];

/// Encodes each published market-data message and discards it: keeps the
/// processor's encode cost in the measured publish hop without external I/O.
struct WireDiscardSink;

impl MarketDataSink for WireDiscardSink {
    fn name(&self) -> &'static str {
        "wire-discard-bench"
    }

    fn publish(&mut self, message: &MarketMessage) -> std::io::Result<()> {
        let bytes = wire::encode(message);
        std::hint::black_box(bytes);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct PublicRecord {
    published: Instant,
    log_index: u64,
    stream: u16,
    flags: u16,
}

#[derive(Clone, Default)]
struct RecordingSink {
    records: Arc<Mutex<Vec<PublicRecord>>>,
}

impl MarketDataSink for RecordingSink {
    fn name(&self) -> &'static str {
        "recording-bench"
    }

    fn publish(&mut self, message: &MarketMessage) -> std::io::Result<()> {
        self.records
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(PublicRecord {
                published: Instant::now(),
                log_index: message.log_index,
                stream: message.stream,
                flags: message.flags,
            });
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct BffLoad {
    base_url: String,
    target: String,
    user: u64,
    engine_url: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SendStatus {
    Ok,
    Rejected,
    Failed,
}

#[derive(Clone)]
enum LoadTransport {
    Http {
        http: reqwest::Client,
        url: String,
        body: Vec<u8>,
        action: bool,
    },
    Grpc {
        client: MatchEngineApiClient<Channel>,
        payload: Vec<u8>,
    },
}

impl LoadTransport {
    async fn send(&mut self) -> SendStatus {
        match self {
            Self::Http {
                http,
                url,
                body,
                action,
            } => {
                let mut request = http
                    .post(url.as_str())
                    .header(reqwest::header::CONTENT_TYPE, "application/json");
                if *action {
                    request = request.header("X-Demo-Action", "submit");
                }
                let response = match request.body(body.clone()).send().await {
                    Ok(response) => response,
                    Err(_) => return SendStatus::Failed,
                };
                let status = response.status();
                if response.bytes().await.is_err() {
                    return SendStatus::Failed;
                }
                if status.is_success() {
                    SendStatus::Ok
                } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    SendStatus::Rejected
                } else {
                    SendStatus::Failed
                }
            }
            Self::Grpc { client, payload } => {
                match client
                    .write(WriteCommand {
                        request: payload.clone(),
                    })
                    .await
                {
                    Ok(_) => SendStatus::Ok,
                    Err(status) if status.code() == Code::ResourceExhausted => SendStatus::Rejected,
                    Err(_) => SendStatus::Failed,
                }
            }
        }
    }
}

fn signed_delta_ns(later_minus_earlier: Instant, reference: Instant) -> i128 {
    if later_minus_earlier >= reference {
        later_minus_earlier.duration_since(reference).as_nanos() as i128
    } else {
        -(reference.duration_since(later_minus_earlier).as_nanos() as i128)
    }
}

fn format_signed_us(ns: i128) -> String {
    format!("{:+.2}us", ns as f64 / 1e3)
}

fn signed_quantile(sorted: &[i128], p: f64) -> i128 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[index]
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "matchengine-bench-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn percentile(sorted: &[Duration], percentile: f64) -> Duration {
    let index = ((sorted.len() - 1) as f64 * percentile).round() as usize;
    sorted[index]
}

/// Process CPU time in seconds, including all threads. `None` on platforms
/// without `getrusage`.
#[cfg(unix)]
fn process_cpu_seconds() -> Option<f64> {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return None;
    }
    Some(
        usage.ru_utime.tv_sec as f64
            + usage.ru_utime.tv_usec as f64 / 1_000_000.0
            + usage.ru_stime.tv_sec as f64
            + usage.ru_stime.tv_usec as f64 / 1_000_000.0,
    )
}

#[cfg(not(unix))]
fn process_cpu_seconds() -> Option<f64> {
    None
}

fn logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|cores| cores.get())
        .unwrap_or(1)
}

/// Pins the process to one CPU before the runtimes start. Threads created
/// afterwards inherit the affinity mask, so this reproduces
/// `taskset -c <cpu> cargo bench --bench e2e` on Linux.
#[cfg(target_os = "linux")]
fn pin_to_cpu(cpu: usize) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let mut set = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    if cpu >= 8 * std::mem::size_of::<libc::cpu_set_t>() {
        anyhow::bail!("CPU {cpu} does not fit the affinity mask");
    }
    unsafe { libc::CPU_SET(cpu, &mut set) };
    let rc = unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context(format!("pin process to CPU {cpu}"));
    }
    Ok(())
}

/// macOS and the BSDs expose no process core-pinning API; fail loudly instead
/// of silently running unpinned.
#[cfg(not(target_os = "linux"))]
fn pin_to_cpu(cpu: usize) -> anyhow::Result<()> {
    anyhow::bail!(
        "--pin {cpu} needs Linux sched_setaffinity; this host has no process core-pinning API. \
         Run `cargo bench --bench e2e -- current` for a single-threaded runtime approximation, \
         or run the pinned pass on Linux."
    )
}

async fn wait_for_leader(client: &MatchEngineClient<C>) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(1)
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            anyhow::bail!("node 1 never became leader");
        }
        C::sleep(Duration::from_millis(50)).await;
    }
}

fn write_request(index: usize) -> MatchEngineRequest {
    // Alternating prices never cross, so the benchmark measures commit/apply
    // without sweeping the whole book.
    let (side, price) = if index.is_multiple_of(2) {
        (OrderSide::Buy, 100.0)
    } else {
        (OrderSide::Sell, 101.0)
    };
    MatchEngineRequest::place(Order::new(side, price, 1.0, 0))
}

fn sustained_write_request() -> MatchEngineRequest {
    // IOC against an empty book cancels immediately, so a multi-minute run
    // does not grow the resting book or turn into a cancel benchmark.
    let mut order = Order::new(OrderSide::Buy, 100.0, 1.0, 0);
    order.tif = TimeInForce::Ioc;
    MatchEngineRequest::place(order)
}

fn async_wal_from_env() -> bool {
    std::env::var("MATCHENGINE_ASYNC_WAL")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn read_policy_from_env() -> matchengine_raft::network::read_policy::ReadPolicyMode {
    std::env::var(matchengine_raft::network::read_policy::READ_POLICY_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_default()
}

async fn start_node(
    addr: &str,
    runtime: &str,
    market_data: Option<Box<dyn MarketDataSink>>,
) -> anyhow::Result<(MatchEngineNode, MatchEngineClient<C>, PathBuf)> {
    let dir = temp_dir(runtime);
    let fsync = matchengine_raft::store::config::wal_fsync_from_env();
    let async_wal = async_wal_from_env();
    let read_policy = read_policy_from_env();
    if async_wal {
        #[cfg(not(feature = "async-wal"))]
        anyhow::bail!("MATCHENGINE_ASYNC_WAL requires --features async-wal");
        #[cfg(feature = "async-wal")]
        if fsync != Some(Duration::ZERO) {
            anyhow::bail!("async WAL requires RAFT_WAL_FSYNC_MS=0");
        }
    }
    let mut storage = StorageConfig::new(dir.clone())
        .with_instance_prefix(format!("e2e-{runtime}"))
        .with_snapshot_interval(Duration::ZERO)
        .with_wal_fsync(fsync)
        .with_read_policy(read_policy)
        // This bench measures the unbounded write path; admission control is
        // measured by `cluster_e2e --max-inflight-writes`.
        .with_max_inflight_writes(0)
        .with_async_wal(async_wal);
    if market_data.is_some() {
        storage = storage.with_market_data(MarketDataConfig {
            log_path: None,
            heartbeat_ms: 0,
            snapshot_every_ms: 0,
            ..MarketDataConfig::default()
        });
    }
    let node = match market_data {
        Some(sink) => {
            build_match_engine_node_with_sink(
                1,
                addr.to_string(),
                default_raft_config(),
                storage,
                Some(sink),
            )
            .await?
        }
        None => {
            build_match_engine_node(1, addr.to_string(), default_raft_config(), storage).await?
        }
    };
    println!("read policy: {read_policy}");
    let client = MatchEngineClient::<C>::new(1, addr.to_string());
    client.init().await??;
    wait_for_leader(&client).await?;
    Ok((node, client, dir))
}

async fn sequential_latency(client: &MatchEngineClient<C>, runtime: &str) -> anyhow::Result<()> {
    let mut latencies = Vec::with_capacity(SEQUENTIAL_WRITES);
    let started = Instant::now();
    for index in 0..SEQUENTIAL_WRITES {
        let request = write_request(index);
        let start = Instant::now();
        client.write(&request).await??;
        latencies.push(start.elapsed());
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();

    let mean = elapsed / SEQUENTIAL_WRITES as u32;
    println!("sequential writes ({runtime}): {SEQUENTIAL_WRITES}");
    println!(
        "  throughput: {:>10.0} writes/s",
        SEQUENTIAL_WRITES as f64 / elapsed.as_secs_f64()
    );
    println!("  mean:       {mean:>10?}");
    println!("  p50:        {:>10?}", percentile(&latencies, 0.50));
    println!("  p95:        {:>10?}", percentile(&latencies, 0.95));
    println!("  p99:        {:>10?}", percentile(&latencies, 0.99));
    println!("  max:        {:>10?}", latencies.last().unwrap());
    Ok(())
}

async fn batch_throughput(client: &MatchEngineClient<C>, runtime: &str) -> anyhow::Result<()> {
    println!("sequential batches ({runtime}, HTTP /write_batch, one Raft entry each):");
    println!(
        "  {:>5}  {:>8}  {:>10}  {:>10}  {:>7}  {:>11}  {:>9}  {:>9}",
        "size", "orders", "batches/s", "orders/s", "speedup", "batch mean", "p50", "p99"
    );

    let mut next_order = 0usize;
    let mut baseline_orders_per_sec = None;
    for size in BATCH_SIZES {
        let mut latencies = Vec::with_capacity(BATCHES_PER_SIZE);
        let started = Instant::now();
        for _ in 0..BATCHES_PER_SIZE {
            let requests: Vec<MatchEngineRequest> = (0..size)
                .map(|offset| write_request(next_order + offset))
                .collect();
            next_order += size;
            let start = Instant::now();
            client.write_batch(&requests).await??;
            latencies.push(start.elapsed());
        }
        let elapsed = started.elapsed();
        latencies.sort_unstable();

        let orders = BATCHES_PER_SIZE * size;
        let batches_per_sec = BATCHES_PER_SIZE as f64 / elapsed.as_secs_f64();
        let orders_per_sec = orders as f64 / elapsed.as_secs_f64();
        let baseline = *baseline_orders_per_sec.get_or_insert(orders_per_sec);
        let mean = latencies.iter().sum::<Duration>() / BATCHES_PER_SIZE as u32;

        println!(
            "  {:>5}  {:>8}  {:>10.0}  {:>10.0}  {:>6.2}x  {:>11?}  {:>9?}  {:>9?}",
            size,
            orders,
            batches_per_sec,
            orders_per_sec,
            orders_per_sec / baseline,
            mean,
            percentile(&latencies, 0.50),
            percentile(&latencies, 0.99),
        );
    }
    Ok(())
}

async fn concurrent_batch_throughput(
    client: &MatchEngineClient<C>,
    runtime: &str,
) -> anyhow::Result<()> {
    let batches: Vec<Vec<MatchEngineRequest>> = (0..CONCURRENT_BATCHES)
        .map(|batch| {
            (0..CONCURRENT_BATCH_SIZE)
                .map(|offset| write_request(batch * CONCURRENT_BATCH_SIZE + offset))
                .collect()
        })
        .collect();
    let orders = CONCURRENT_BATCHES * CONCURRENT_BATCH_SIZE;

    let started = Instant::now();
    let responses = join_all(batches.iter().map(|requests| client.write_batch(requests))).await;
    let elapsed = started.elapsed();
    let ok = responses
        .into_iter()
        .filter(|response| matches!(response, Ok(Ok(_))))
        .count();

    println!(
        "concurrent batches ({runtime}): {CONCURRENT_BATCHES} x {CONCURRENT_BATCH_SIZE} orders ({orders} total)"
    );
    println!(
        "  throughput: {:>10.0} orders/s",
        orders as f64 / elapsed.as_secs_f64()
    );
    println!(
        "  batches:    {:>10.0} batches/s",
        CONCURRENT_BATCHES as f64 / elapsed.as_secs_f64()
    );
    println!("  completed:  {ok}/{CONCURRENT_BATCHES} batches");
    Ok(())
}

async fn concurrent_throughput(addr: &str, runtime: &str) -> anyhow::Result<()> {
    let http = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://{addr}/write");
    let body = serde_json::to_vec(&write_request(0))?;
    let started = Instant::now();
    let responses = join_all((0..CONCURRENT_WRITES).map(|_| {
        let http = http.clone();
        let url = url.clone();
        let body = body.clone();
        async move {
            http.post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
        }
    }))
    .await;
    let elapsed = started.elapsed();
    let ok = responses
        .into_iter()
        .filter(|response| response.as_ref().is_ok_and(|r| r.status().is_success()))
        .count();
    println!("concurrent writes ({runtime}): {CONCURRENT_WRITES}");
    println!(
        "  throughput: {:>10.0} writes/s",
        CONCURRENT_WRITES as f64 / elapsed.as_secs_f64()
    );
    println!("  completed:  {ok}/{CONCURRENT_WRITES}");
    Ok(())
}

async fn fetch_latency_snapshot_url(url: &str) -> anyhow::Result<LatencySnapshot> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .get(url)
        .timeout(Duration::from_secs(5))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("GET {url} returned {status}");
    }
    Ok(response.json::<LatencySnapshot>().await?)
}

async fn fetch_latency_snapshot(addr: &str) -> anyhow::Result<LatencySnapshot> {
    fetch_latency_snapshot_url(&format!("http://{addr}/latency/status")).await
}

#[allow(clippy::too_many_arguments)]
async fn sustained_load(
    addr: &str,
    runtime: &str,
    clients: usize,
    duration: Duration,
    rate: Option<u64>,
    burst: usize,
    burst_at: Duration,
    grpc_mode: bool,
    bff: Option<&BffLoad>,
) -> anyhow::Result<()> {
    let (url, body, health_url, action, label, grpc_mode) = if let Some(bff) = bff {
        let base = bff.base_url.trim_end_matches('/');
        let payload = serde_json::json!({
            "side": "Buy",
            "type": "Limit",
            "price": "1.2",
            "tif": "IOC",
            "volume": "1",
            "user_id": bff.user,
            "target": bff.target,
        });
        (
            format!("{base}/demo/api/orders"),
            serde_json::to_vec(&payload)?,
            format!("{base}/health"),
            true,
            "BFF orders",
            false,
        )
    } else {
        (
            format!("http://{addr}/write"),
            serde_json::to_vec(&sustained_write_request())?,
            format!("http://{addr}/health"),
            false,
            "sustained writes",
            grpc_mode,
        )
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(clients.max(burst))
        .timeout(Duration::from_secs(10))
        .build()?;
    match rate {
        Some(rate) => println!(
            "{label} ({runtime}): {clients} clients for {duration:?}, open-loop {rate} requests/s"
        ),
        None => println!("{label} ({runtime}): {clients} clients for {duration:?}"),
    }
    if burst > 0 {
        println!(
            "  microburst: {burst} concurrent writes scheduled at +{}ms",
            burst_at.as_millis()
        );
    }

    // Establish one keep-alive connection per client before the timed phase,
    // so connection setup does not hide the real in-flight concurrency. The
    // gRPC path shares one connected HTTP/2 channel across client tasks.
    let preconnect_started = Instant::now();
    let bff_snapshot_base =
        bff.map(|bff| format!("{}/latency/status", bff.base_url.trim_end_matches('/')));
    let engine_snapshot_url = bff
        .and_then(|bff| bff.engine_url.as_ref())
        .map(|url| format!("{}/latency/status", url.trim_end_matches('/')));
    let grpc_transport = if grpc_mode {
        let grpc_addr =
            matchengine_raft::network::raft_addr_from_http(addr).map_err(anyhow::Error::msg)?;
        let endpoint = tonic::transport::Endpoint::from_shared(format!("http://{grpc_addr}"))?
            .connect_timeout(Duration::from_secs(5));
        let channel = endpoint.connect().await?;
        let payload = postcard::to_allocvec(&sustained_write_request())?;
        let client = MatchEngineApiClient::new(channel)
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        println!(
            "  pre-connected gRPC channel to {addr} in {:?}",
            preconnect_started.elapsed()
        );
        Some(LoadTransport::Grpc { client, payload })
    } else {
        let preconnect = (0..clients).map(|_| {
            let http = http.clone();
            let health_url = health_url.clone();
            async move {
                let response = http.get(&health_url).send().await?;
                let _ = response.bytes().await?;
                Ok::<_, anyhow::Error>(())
            }
        });
        for result in join_all(preconnect).await {
            result?;
        }
        println!(
            "  pre-connected {clients} keep-alive connections in {:?}",
            preconnect_started.elapsed()
        );
        None
    };
    let latency_before = if bff.is_some() {
        None
    } else {
        fetch_latency_snapshot(addr).await.ok()
    };
    let bff_before = match &bff_snapshot_base {
        Some(url) => fetch_latency_snapshot_url(url).await.ok(),
        None => None,
    };
    let engine_before_bff = match &engine_snapshot_url {
        Some(url) => fetch_latency_snapshot_url(url).await.ok(),
        None => None,
    };

    let wall_start = Instant::now();
    let deadline = wall_start + duration;
    let barrier = Arc::new(Barrier::new(clients + 1));
    let mut handles = Vec::with_capacity(clients);
    for _ in 0..clients {
        let mut transport = grpc_transport
            .clone()
            .unwrap_or_else(|| LoadTransport::Http {
                http: http.clone(),
                url: url.clone(),
                body: body.clone(),
                action,
            });
        let barrier = barrier.clone();
        // Open-loop clients keep an absolute schedule; the interval is the
        // share of the total offered rate assigned to this client.
        let interval = rate.map(|rate| {
            Duration::from_secs_f64(clients as f64 / rate as f64).max(Duration::from_nanos(1))
        });
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut samples = Vec::new();
            let mut service_latencies = Vec::new();
            let mut dispatch_lags = Vec::new();
            let mut rejected = 0usize;
            let mut failed = 0usize;
            let mut sent = 0usize;
            match interval {
                Some(interval) => {
                    let mut scheduled = wall_start + interval;
                    while scheduled < deadline {
                        let now = Instant::now();
                        if scheduled > now {
                            tokio::time::sleep(scheduled - now).await;
                        }
                        let started = Instant::now();
                        let dispatch_lag = started.saturating_duration_since(scheduled);
                        let result = transport.send().await;
                        let completed = Instant::now();
                        let bucket = completed.saturating_duration_since(wall_start).as_secs();
                        sent += 1;
                        match result {
                            SendStatus::Ok => {
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Accepted(
                                        completed.saturating_duration_since(scheduled),
                                    ),
                                });
                                service_latencies
                                    .push(completed.saturating_duration_since(started));
                                dispatch_lags.push(dispatch_lag);
                            }
                            SendStatus::Rejected => {
                                rejected += 1;
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Rejected,
                                });
                            }
                            SendStatus::Failed => {
                                failed += 1;
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Failed,
                                });
                            }
                        }
                        scheduled += interval;
                    }
                }
                None => {
                    while Instant::now() < deadline {
                        let started = Instant::now();
                        sent += 1;
                        let result = transport.send().await;
                        let completed = Instant::now();
                        let bucket = completed.saturating_duration_since(wall_start).as_secs();
                        match result {
                            SendStatus::Ok => {
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Accepted(completed - started),
                                });
                            }
                            SendStatus::Rejected => {
                                rejected += 1;
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Rejected,
                                });
                            }
                            SendStatus::Failed => {
                                failed += 1;
                                samples.push(LoadSample {
                                    bucket,
                                    outcome: LoadOutcome::Failed,
                                });
                            }
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>((
                samples,
                service_latencies,
                dispatch_lags,
                rejected,
                failed,
                sent,
            ))
        }));
    }

    let burst_handle = (burst > 0).then(|| {
        let transport = grpc_transport
            .clone()
            .unwrap_or_else(|| LoadTransport::Http {
                http: http.clone(),
                url: url.clone(),
                body: body.clone(),
                action,
            });
        tokio::spawn(async move {
            let fire_at = wall_start + burst_at;
            let now = Instant::now();
            if fire_at > now {
                tokio::time::sleep(fire_at - now).await;
            }
            let requests = (0..burst).map(|_| {
                let mut transport = transport.clone();
                async move {
                    let started = Instant::now();
                    let result = transport.send().await;
                    let completed = Instant::now();
                    (started, completed, result)
                }
            });
            let results = join_all(requests).await;
            let mut samples = Vec::with_capacity(results.len());
            let mut service_latencies = Vec::with_capacity(results.len());
            let mut rejected = 0usize;
            let mut failed = 0usize;
            for (started, completed, result) in results {
                let bucket = completed.saturating_duration_since(wall_start).as_secs();
                match result {
                    SendStatus::Ok => {
                        service_latencies.push(completed.saturating_duration_since(started));
                        samples.push(LoadSample {
                            bucket,
                            outcome: LoadOutcome::Accepted(
                                completed.saturating_duration_since(fire_at),
                            ),
                        });
                    }
                    SendStatus::Rejected => {
                        rejected += 1;
                        samples.push(LoadSample {
                            bucket,
                            outcome: LoadOutcome::Rejected,
                        });
                    }
                    SendStatus::Failed => {
                        failed += 1;
                        samples.push(LoadSample {
                            bucket,
                            outcome: LoadOutcome::Failed,
                        });
                    }
                }
            }
            Ok::<_, anyhow::Error>((samples, service_latencies, rejected, failed))
        })
    });

    let cpu_start = process_cpu_seconds();
    let wall_start_before_barrier = Instant::now();
    barrier.wait().await;

    let mut last_cpu = cpu_start;
    let mut last_wall = wall_start_before_barrier;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(remaining.min(Duration::from_secs(1))).await;
        let now = Instant::now();
        if let (Some(start), Some(cpu), Some(previous_cpu)) =
            (cpu_start, process_cpu_seconds(), last_cpu)
        {
            let interval = now.duration_since(last_wall).as_secs_f64();
            if interval > 0.0 {
                let elapsed = wall_start.elapsed().as_secs_f64();
                println!(
                    "  [cpu] t={:>5.1}s interval={:>5.2} cores cumulative={:>5.2} cores",
                    elapsed,
                    (cpu - previous_cpu) / interval,
                    (cpu - start) / elapsed.max(f64::EPSILON)
                );
                last_cpu = Some(cpu);
                last_wall = now;
            }
        }
    }

    let mut samples = Vec::new();
    let mut service_latencies = Vec::new();
    let mut dispatch_lags = Vec::new();
    let mut rejected = 0usize;
    let mut failed = 0usize;
    let mut sent = 0usize;
    for result in join_all(handles).await {
        let (
            mut client_samples,
            mut client_service_latencies,
            mut client_dispatch_lags,
            client_rejected,
            client_failed,
            client_sent,
        ) = result??;
        samples.append(&mut client_samples);
        service_latencies.append(&mut client_service_latencies);
        dispatch_lags.append(&mut client_dispatch_lags);
        rejected += client_rejected;
        failed += client_failed;
        sent += client_sent;
    }
    if let Some(handle) = burst_handle {
        let (mut burst_samples, mut burst_service, burst_rejected, burst_failed) = handle.await??;
        let burst_service_quantiles = quantiles(&mut burst_service);
        println!(
            "  microburst result: accepted={} rejected={} failed={}; service p50/p90/p99/p99.9/max {} / {} / {} / {} / {}",
            burst_samples
                .iter()
                .filter(|sample| matches!(sample.outcome, LoadOutcome::Accepted(_)))
                .count(),
            burst_rejected,
            burst_failed,
            latency_support::format_duration(burst_service_quantiles.p50),
            latency_support::format_duration(burst_service_quantiles.p90),
            latency_support::format_duration(burst_service_quantiles.p99),
            latency_support::format_duration(burst_service_quantiles.p999),
            latency_support::format_duration(burst_service_quantiles.max),
        );
        samples.append(&mut burst_samples);
        rejected += burst_rejected;
        failed += burst_failed;
    }
    let elapsed = wall_start.elapsed();
    let cpu_used = match (cpu_start, process_cpu_seconds()) {
        (Some(start), Some(end)) => Some(end - start),
        _ => None,
    };

    let mut latencies: Vec<Duration> = samples
        .iter()
        .filter_map(|sample| match sample.outcome {
            LoadOutcome::Accepted(latency) => Some(latency),
            LoadOutcome::Rejected | LoadOutcome::Failed => None,
        })
        .collect();
    let accepted = latencies.len();
    println!("  wall:       {:>10.2}s", elapsed.as_secs_f64());
    if let Some(rate) = rate {
        let offered = rate as f64 * elapsed.as_secs_f64();
        println!(
            "  offered:    {rate} writes/s (~{offered:.0} requests); sent {sent} ({:.1}%){}",
            if offered > 0.0 {
                sent as f64 / offered * 100.0
            } else {
                0.0
            },
            if burst > 0 {
                format!(" plus microburst {burst}")
            } else {
                String::new()
            }
        );
    }
    println!("  accepted:   {accepted}");
    println!("  rejected:   {rejected}");
    println!("  failed:     {failed}");
    println!(
        "  throughput: {:>10.0} writes/s",
        accepted as f64 / elapsed.as_secs_f64().max(f64::EPSILON)
    );
    if accepted > 0 {
        let overall = quantiles(&mut latencies);
        let label = if rate.is_some() {
            if burst > 0 {
                "open-loop + microburst"
            } else {
                "open-loop"
            }
        } else if burst > 0 {
            "closed-loop + microburst"
        } else {
            "closed-loop"
        };
        println!(
            "  {label} p50/p90/p99/p99.9/max: {} / {} / {} / {} / {}",
            latency_support::format_duration(overall.p50),
            latency_support::format_duration(overall.p90),
            latency_support::format_duration(overall.p99),
            latency_support::format_duration(overall.p999),
            latency_support::format_duration(overall.max),
        );
    }
    if rate.is_some() && !dispatch_lags.is_empty() {
        let dispatch = quantiles(&mut dispatch_lags);
        println!(
            "  dispatch lag p50/p90/p99/max: {} / {} / {} / {}",
            latency_support::format_duration(dispatch.p50),
            latency_support::format_duration(dispatch.p90),
            latency_support::format_duration(dispatch.p99),
            latency_support::format_duration(dispatch.max),
        );
        let service = quantiles(&mut service_latencies);
        println!(
            "  service p50/p90/p99/p99.9/max: {} / {} / {} / {} / {} (completion - actual send)",
            latency_support::format_duration(service.p50),
            latency_support::format_duration(service.p90),
            latency_support::format_duration(service.p99),
            latency_support::format_duration(service.p999),
            latency_support::format_duration(service.max),
        );
    }
    let table = latency_support::bucket_table(&samples);
    print_bucket_table(&table);
    print_worst_bucket(
        "worst second by p99 (>=10 accepted)",
        &table,
        10.min(clients.max(1)),
    );
    if let Some(url) = &bff_snapshot_base {
        if let (Some(before), Ok(after)) = (bff_before, fetch_latency_snapshot_url(url).await) {
            println!(
                "  BFF per-hop histograms (load window; quantile/max are bucket upper bounds):"
            );
            print_snapshot_diff(
                "BFF",
                &after,
                &before,
                &[
                    "bff_total",
                    "bff_engine_write",
                    "bff_ledger",
                    "bff_outbox_wait",
                ],
            );
        }
        if let Some(engine_url) = &engine_snapshot_url
            && let (Some(before), Ok(after)) = (
                engine_before_bff,
                fetch_latency_snapshot_url(engine_url).await,
            )
        {
            println!(
                "  engine per-hop histograms (load window; quantile/max are bucket upper bounds):"
            );
            print_snapshot_diff("engine", &after, &before, &HOP_ORDER);
        }
    } else if let (Some(before), Ok(after)) = (latency_before, fetch_latency_snapshot(addr).await) {
        println!(
            "  engine per-hop histograms (load window; quantile/max are bucket upper bounds):"
        );
        print_snapshot_diff("engine", &after, &before, &HOP_ORDER);
    }
    if let Some(cpu) = cpu_used {
        let cores = cpu / elapsed.as_secs_f64().max(f64::EPSILON);
        let logical = logical_cores();
        println!(
            "  CPU:        {cpu:>10.2}s = {cores:.2} cores ({:.1}% of {logical} logical cores; node + load generator)",
            cores / logical as f64 * 100.0
        );
    } else {
        println!("  CPU:        process CPU not available on this platform");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_sustained_suite(
    runtime: &str,
    addr: &str,
    clients: usize,
    duration: Duration,
    rate: Option<u64>,
    burst: usize,
    burst_at: Duration,
    market_data: bool,
    grpc_mode: bool,
) -> anyhow::Result<()> {
    println!("\n=== {runtime} runtime, sustained ===");
    let sink: Option<Box<dyn MarketDataSink>> =
        market_data.then(|| Box::new(WireDiscardSink) as Box<dyn MarketDataSink>);
    let (node, _client, dir) = start_node(addr, runtime, sink).await?;
    sustained_load(
        addr, runtime, clients, duration, rate, burst, burst_at, grpc_mode, None,
    )
    .await?;
    node.shutdown().await?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

fn print_signed_deltas(label: &str, deltas: &mut [i128], missing: usize) {
    if deltas.is_empty() {
        println!("  {label}: no pairs (missing {missing})");
        return;
    }
    deltas.sort_unstable();
    let public_first = deltas.iter().filter(|delta| **delta < 0).count();
    let private_first = deltas.iter().filter(|delta| **delta > 0).count();
    let equal = deltas.len() - public_first - private_first;
    println!(
        "  {label}: pairs={} missing={} public_first={} ({:.1}%) private_first={} equal={}",
        deltas.len(),
        missing,
        public_first,
        public_first as f64 / deltas.len() as f64 * 100.0,
        private_first,
        equal
    );
    println!(
        "    public_minus_private p50/p90/p99/min/max: {} / {} / {} / {} / {} (negative = public first)",
        format_signed_us(signed_quantile(deltas, 0.50)),
        format_signed_us(signed_quantile(deltas, 0.90)),
        format_signed_us(signed_quantile(deltas, 0.99)),
        format_signed_us(deltas[0]),
        format_signed_us(*deltas.last().unwrap()),
    );
}

async fn run_ordering_suite(runtime: &str, addr: &str, count: usize) -> anyhow::Result<()> {
    println!("\n=== {runtime} runtime, public-vs-private publication ordering ===");
    let dir = temp_dir(&format!("ordering-{runtime}"));
    let fsync = matchengine_raft::store::config::wal_fsync_from_env();
    let read_policy = read_policy_from_env();
    let storage = StorageConfig::new(dir.clone())
        .with_instance_prefix(format!("ordering-{runtime}"))
        .with_snapshot_interval(Duration::ZERO)
        .with_wal_fsync(fsync)
        .with_read_policy(read_policy)
        .with_max_inflight_writes(0)
        .with_market_data(MarketDataConfig {
            log_path: None,
            heartbeat_ms: 0,
            snapshot_every_ms: 0,
            ..MarketDataConfig::default()
        });
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = Box::new(RecordingSink {
        records: records.clone(),
    });
    let node = build_match_engine_node_with_sink(
        1,
        addr.to_string(),
        default_raft_config(),
        storage,
        Some(sink),
    )
    .await?;
    let client = MatchEngineClient::<C>::new(1, addr.to_string());
    client.init().await??;
    wait_for_leader(&client).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seen = records
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|record| record.flags & flags::SNAPSHOT != 0);
        if seen {
            break;
        }
        if Instant::now() >= deadline {
            anyhow::bail!("market-data reset snapshot was not published");
        }
        C::sleep(Duration::from_millis(10)).await;
    }
    C::sleep(Duration::from_millis(20)).await;

    let before = node.latency.snapshot();
    let mut private = Vec::with_capacity(count);
    for index in 0..count {
        let request = write_request(index);
        let started = Instant::now();
        let response = client.write(&request).await??;
        let private_done = Instant::now();
        private.push((response.log_id.index, private_done, started.elapsed()));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ready = {
            let guard = records.lock().unwrap_or_else(|error| error.into_inner());
            private
                .iter()
                .all(|(log_index, _, _)| guard.iter().any(|record| record.log_index == *log_index))
        };
        if ready {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        C::sleep(Duration::from_millis(2)).await;
    }
    let after = node.latency.snapshot();
    let published = records
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut earliest_any: BTreeMap<u64, Instant> = BTreeMap::new();
    let mut earliest_lifecycle: BTreeMap<u64, Instant> = BTreeMap::new();
    for record in &published {
        earliest_any
            .entry(record.log_index)
            .and_modify(|earliest| {
                if record.published < *earliest {
                    *earliest = record.published;
                }
            })
            .or_insert(record.published);
        if record.stream == matchengine_raft::market_data::STREAM_LIFECYCLE {
            earliest_lifecycle
                .entry(record.log_index)
                .and_modify(|earliest| {
                    if record.published < *earliest {
                        *earliest = record.published;
                    }
                })
                .or_insert(record.published);
        }
    }
    let mut any_deltas = Vec::with_capacity(count);
    let mut lifecycle_deltas = Vec::with_capacity(count);
    let mut missing_any = 0usize;
    let mut missing_lifecycle = 0usize;
    let mut private_latencies = Vec::with_capacity(count);
    for (log_index, private_done, latency) in &private {
        private_latencies.push(*latency);
        match earliest_any.get(log_index) {
            Some(public) => any_deltas.push(signed_delta_ns(*public, *private_done)),
            None => missing_any += 1,
        }
        match earliest_lifecycle.get(log_index) {
            Some(public) => lifecycle_deltas.push(signed_delta_ns(*public, *private_done)),
            None => missing_lifecycle += 1,
        }
    }
    let q = quantiles(&mut private_latencies);
    println!(
        "  orders: {count}; private response p50/p90/p99/p99.9/max: {} / {} / {} / {} / {}",
        latency_support::format_duration(q.p50),
        latency_support::format_duration(q.p90),
        latency_support::format_duration(q.p99),
        latency_support::format_duration(q.p999),
        latency_support::format_duration(q.max),
    );
    print_signed_deltas("public(any stream) - private", &mut any_deltas, missing_any);
    print_signed_deltas(
        "public(lifecycle) - private",
        &mut lifecycle_deltas,
        missing_lifecycle,
    );
    println!("  engine per-hop histograms during ordering run:");
    print_snapshot_diff(
        "engine",
        &after,
        &before,
        &[
            "http_edge",
            "http_egress",
            "http_total",
            "raft_client_write",
            "sm_apply",
            "market_data_tap",
            "market_data_process",
            "market_data_publish",
        ],
    );
    println!(
        "  public messages recorded: {} (same-process monotonic clock; HTTP client completion vs sink publish)",
        published.len()
    );
    node.shutdown().await?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

async fn run_bff_sustained_suite(
    runtime: &str,
    bff: &BffLoad,
    clients: usize,
    duration: Duration,
    rate: Option<u64>,
    burst: usize,
    burst_at: Duration,
) -> anyhow::Result<()> {
    println!("\n=== {runtime} runtime, BFF sustained ===");
    sustained_load(
        &bff.base_url,
        runtime,
        clients,
        duration,
        rate,
        burst,
        burst_at,
        false,
        Some(bff),
    )
    .await
}

async fn run_suite(runtime: &str, addr: &str) -> anyhow::Result<()> {
    println!("\n=== {runtime} runtime ===");
    let (node, client, dir) = start_node(addr, runtime, None).await?;
    sequential_latency(&client, runtime).await?;
    batch_throughput(&client, runtime).await?;
    concurrent_throughput(addr, runtime).await?;
    concurrent_batch_throughput(&client, runtime).await?;
    node.shutdown().await?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

fn main() -> anyhow::Result<()> {
    use anyhow::Context as _;

    println!("end-to-end write benchmark (single node, HTTP + WAL + apply)");
    let mut selection = String::new();
    let mut pin = None;
    let mut duration = None;
    let mut clients = 64usize;
    let mut clients_set = false;
    let mut rate = None;
    let mut burst = 0usize;
    let mut burst_at_ms = 2_000u64;
    let mut market_data = false;
    let mut grpc_mode = false;
    let mut ordering_count: Option<usize> = None;
    let mut bff_url: Option<String> = None;
    let mut bff_target = "spot".to_string();
    let mut bff_user = 1u64;
    let mut bff_engine: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // Cargo passes `--bench` to harness-less bench binaries.
            "--bench" => {}
            "current" | "both" => selection = arg,
            "--pin" => {
                let cpu = args.next().context("--pin needs a CPU number")?;
                pin = Some(cpu.parse::<usize>()?);
            }
            other if other.starts_with("--pin=") => {
                pin = Some(other["--pin=".len()..].parse::<usize>()?);
            }
            "--duration" => {
                let seconds = args.next().context("--duration needs seconds")?;
                duration =
                    Some(Duration::from_secs(seconds.parse().context(
                        "--duration must be a positive number of seconds",
                    )?));
            }
            other if other.starts_with("--duration=") => {
                duration = Some(Duration::from_secs(
                    other["--duration=".len()..]
                        .parse()
                        .context("--duration must be a positive number of seconds")?,
                ));
            }
            "--clients" => {
                clients = args
                    .next()
                    .context("--clients needs a number")?
                    .parse()
                    .context("--clients must be a positive number")?;
                clients_set = true;
            }
            other if other.starts_with("--clients=") => {
                clients = other["--clients=".len()..]
                    .parse()
                    .context("--clients must be a positive number")?;
                clients_set = true;
            }
            "--rate" => {
                rate = Some(
                    args.next()
                        .context("--rate needs requests per second")?
                        .parse()
                        .context("--rate must be a positive integer")?,
                );
            }
            other if other.starts_with("--rate=") => {
                rate = Some(
                    other["--rate=".len()..]
                        .parse()
                        .context("--rate must be a positive integer")?,
                );
            }
            "--burst" => {
                burst = args
                    .next()
                    .context("--burst needs a request count")?
                    .parse()
                    .context("--burst must be a positive integer")?;
            }
            other if other.starts_with("--burst=") => {
                burst = other["--burst=".len()..]
                    .parse()
                    .context("--burst must be a positive integer")?;
            }
            "--burst-at-ms" => {
                burst_at_ms = args
                    .next()
                    .context("--burst-at-ms needs milliseconds")?
                    .parse()
                    .context("--burst-at-ms must be a non-negative integer")?;
            }
            other if other.starts_with("--burst-at-ms=") => {
                burst_at_ms = other["--burst-at-ms=".len()..]
                    .parse()
                    .context("--burst-at-ms must be a non-negative integer")?;
            }
            "--market-data" => market_data = true,
            "--grpc" => grpc_mode = true,
            "--bff" => {
                bff_url = Some(args.next().context("--bff needs a base URL")?);
            }
            "--bff-target" => {
                bff_target = args.next().context("--bff-target needs an id")?;
            }
            "--bff-user" => {
                bff_user = args
                    .next()
                    .context("--bff-user needs a user id")?
                    .parse()
                    .context("--bff-user must be an integer")?;
            }
            "--bff-engine" => {
                bff_engine = Some(args.next().context("--bff-engine needs a base URL")?);
            }
            "--ordering" => ordering_count = Some(ordering_count.unwrap_or(200)),
            "--ordering-count" => {
                ordering_count = Some(
                    args.next()
                        .context("--ordering-count needs a count")?
                        .parse()
                        .context("--ordering-count must be a positive integer")?,
                );
            }
            other => {
                anyhow::bail!(
                    "unknown argument {other:?}; expected current|both|--pin <cpu>|--duration <seconds>|--clients <n>|--rate <requests/s>|--burst <n>|--burst-at-ms <ms>|--market-data|--grpc|--bff <url> [--bff-target <id>] [--bff-user <id>] [--bff-engine <url>]|--ordering|--ordering-count <n>"
                )
            }
        }
    }
    if duration == Some(Duration::ZERO) {
        anyhow::bail!("--duration must be at least one second");
    }
    if clients == 0 {
        anyhow::bail!("--clients must be at least one");
    }
    if clients_set && duration.is_none() {
        anyhow::bail!("--clients needs --duration <seconds>");
    }
    if rate == Some(0) {
        anyhow::bail!("--rate must be at least one request per second");
    }
    if rate.is_some() && duration.is_none() {
        anyhow::bail!("--rate needs --duration <seconds>");
    }
    if burst > 0 && duration.is_none() {
        anyhow::bail!("--burst needs --duration <seconds>");
    }
    if ordering_count.is_some() && (duration.is_some() || burst > 0 || rate.is_some()) {
        anyhow::bail!("--ordering cannot be combined with --duration, --rate or --burst");
    }
    if bff_url.is_some() {
        if duration.is_none() {
            anyhow::bail!("--bff needs --duration <seconds>");
        }
        if grpc_mode || market_data || ordering_count.is_some() {
            anyhow::bail!("--bff cannot be combined with --grpc, --market-data or --ordering");
        }
    }
    if ordering_count == Some(0) {
        anyhow::bail!("--ordering-count must be at least 1");
    }
    if let Some(cpu) = pin {
        pin_to_cpu(cpu)?;
        println!("process pinned to CPU {cpu}");
    }
    match matchengine_raft::store::config::wal_fsync_from_env() {
        None => println!("WAL fsync disabled (RAFT_WAL_FSYNC_MS unset)"),
        Some(interval) if interval.is_zero() => println!("WAL fsync: every append"),
        Some(interval) => println!("WAL fsync: every {}ms", interval.as_millis()),
    }
    println!(
        "async WAL: {}",
        if async_wal_from_env() { "on" } else { "off" }
    );
    let run_current = matches!(selection.as_str(), "current" | "both");
    let run_multi = selection != "current";

    if let Some(count) = ordering_count {
        if run_current {
            let current = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            current.block_on(run_ordering_suite(
                "current_thread",
                CURRENT_THREAD_ADDR,
                count,
            ))?;
        }
        if run_multi {
            let multi = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            multi.block_on(run_ordering_suite("multi_thread", MULTI_THREAD_ADDR, count))?;
        }
        return Ok(());
    }
    let bff_load = bff_url.map(|base_url| BffLoad {
        base_url,
        target: bff_target,
        user: bff_user,
        engine_url: bff_engine,
    });
    if let Some(bff) = &bff_load {
        let duration = duration.expect("validated above");
        if run_current {
            let current = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            current.block_on(run_bff_sustained_suite(
                "current_thread",
                bff,
                clients,
                duration,
                rate,
                burst,
                Duration::from_millis(burst_at_ms),
            ))?;
        }
        if run_multi {
            let multi = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            multi.block_on(run_bff_sustained_suite(
                "multi_thread",
                bff,
                clients,
                duration,
                rate,
                burst,
                Duration::from_millis(burst_at_ms),
            ))?;
        }
        return Ok(());
    }
    if run_current {
        let current = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        match duration {
            Some(duration) => current.block_on(run_sustained_suite(
                "current_thread",
                CURRENT_THREAD_ADDR,
                clients,
                duration,
                rate,
                burst,
                Duration::from_millis(burst_at_ms),
                market_data,
                grpc_mode,
            ))?,
            None => current.block_on(run_suite("current_thread", CURRENT_THREAD_ADDR))?,
        }
    }
    if run_multi {
        let multi = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        match duration {
            Some(duration) => multi.block_on(run_sustained_suite(
                "multi_thread",
                MULTI_THREAD_ADDR,
                clients,
                duration,
                rate,
                burst,
                Duration::from_millis(burst_at_ms),
                market_data,
                grpc_mode,
            ))?,
            None => multi.block_on(run_suite("multi_thread", MULTI_THREAD_ADDR))?,
        }
    }
    Ok(())
}
