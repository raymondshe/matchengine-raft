//! Per-hop latency instrumentation and custom market-data sink seam.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use matchengine_raft::MatchEngineTypeConfig;
use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node_with_sink;
use matchengine_raft::client::MatchEngineClient;
use matchengine_raft::default_raft_config;
use matchengine_raft::market_data::MarketDataConfig;
use matchengine_raft::market_data::MarketDataSink;
use matchengine_raft::market_data::MarketMessage;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::store::MatchEngineRequest;
use openraft::type_config::TypeConfigExt;

use crate::common::TempDir;
use crate::common::TestAddr;

type C = MatchEngineTypeConfig;

const ADDR: TestAddr = TestAddr::new(22910);

#[derive(Default)]
struct CountingSink {
    messages: Arc<AtomicU64>,
    log_indices: Arc<Mutex<Vec<u64>>>,
}

impl MarketDataSink for CountingSink {
    fn name(&self) -> &'static str {
        "counting-test"
    }

    fn publish(&mut self, message: &MarketMessage) -> std::io::Result<()> {
        self.messages.fetch_add(1, Ordering::Relaxed);
        self.log_indices
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(message.log_index);
        Ok(())
    }
}

async fn wait_for_leader(client: &MatchEngineClient<C>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(metrics) = client.metrics().await
            && metrics.current_leader == Some(1)
        {
            return;
        }
        assert!(Instant::now() < deadline, "node did not become leader");
        C::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn per_hop_latency_histograms_and_status() {
    C::run(async {
        let temp = TempDir::new("latency");
        let messages = Arc::new(AtomicU64::new(0));
        let log_indices = Arc::new(Mutex::new(Vec::new()));
        let sink = Box::new(CountingSink {
            messages: messages.clone(),
            log_indices: log_indices.clone(),
        });
        let storage = StorageConfig::new(temp.path())
            .with_instance_prefix("latency")
            .with_market_data(MarketDataConfig {
                log_path: None,
                heartbeat_ms: 0,
                snapshot_every_ms: 0,
                ..MarketDataConfig::default()
            });
        let node = build_match_engine_node_with_sink(
            1,
            ADDR.to_string(),
            default_raft_config(),
            storage,
            Some(sink),
        )
        .await
        .unwrap();
        let client = MatchEngineClient::<C>::new(1, ADDR.to_string());
        client.init().await.unwrap().unwrap();
        wait_for_leader(&client).await;

        let request = MatchEngineRequest::place(Order::new(OrderSide::Buy, 100.0, 1.0, 0));
        let response = client.write(&request).await.unwrap().unwrap();
        let log_index = response.log_id.index;

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = messages.load(Ordering::Relaxed) > 0
                && log_indices
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .contains(&log_index);
            if seen {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "custom market-data sink did not receive entry {log_index}"
            );
            C::sleep(Duration::from_millis(10)).await;
        }

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let status: matchengine_service::LatencySnapshot = http
            .get(format!("http://{ADDR}/latency/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for hop in [
            "http_edge",
            "http_egress",
            "http_total",
            "raft_client_write",
            "wal_append",
            "sm_apply",
            "market_data_tap",
            "market_data_process",
            "market_data_publish",
        ] {
            let count = status
                .hops
                .get(hop)
                .unwrap_or_else(|| panic!("missing hop {hop}"))
                .count;
            assert!(count > 0, "hop {hop} recorded no observation");
        }

        let metrics: serde_json::Value = http
            .get(format!("http://{ADDR}/metrics"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let latency = &metrics["Ok"]["latency"]["hops"];
        assert!(latency["sm_apply"]["count"].as_u64().unwrap_or(0) > 0);
        assert!(latency["http_total"]["p999_ns"].as_u64().unwrap_or(0) > 0);

        node.shutdown().await.unwrap();
    });
}
