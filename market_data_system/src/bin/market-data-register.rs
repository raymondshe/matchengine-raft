//! Supervisor-side registration gate for market-data runtime discovery.
//!
//! Writes one `MarketDataRegistration` CR (stored in etcd by the Kubernetes API
//! server), then waits until every given market-data instance reports the
//! symbol `ready` (and, when requested, `history_ready`). A contract-family
//! supervisor runs this before enabling the ledger/BFF target:
//!
//! ```text
//! market-data-register --k8s-namespace match-eu-1 \
//!   --registration-file btc-261225-100000-c.json \
//!   --market-data-url http://btc-marketdata.match-eu-1.svc:24800
//! ```
//!
//! `--retire` deletes the CR and waits until the live symbol is gone. The tool
//! exits 0 only when the gate passes, so a shell/`Command` caller can gate
//! target activation on it.

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use matchengine_marketdata::K8sDiscoveryConfig;
use matchengine_marketdata::RegistrationDoc;
use serde_json::Value;
use serde_json::json;

#[derive(Parser, Debug)]
#[clap(about = "Register a market-data symbol and wait for the discovery ready gate")]
struct Opt {
    /// Registration document (the same JSON shape as the CR `spec`).
    #[clap(long, value_name = "FILE")]
    registration_file: PathBuf,

    /// Optional CR name; defaults to a DNS-1123 form of `registration_id`.
    #[clap(long)]
    name: Option<String>,

    /// Kubernetes API URL; defaults to the in-cluster service.
    #[clap(long)]
    k8s_api: Option<String>,

    /// Namespace holding the registration CR.
    #[clap(long, env = "POD_NAMESPACE", default_value = "default")]
    k8s_namespace: String,

    /// ServiceAccount bearer-token file for the Kubernetes API.
    #[clap(long)]
    k8s_token_file: Option<String>,

    /// CA bundle for the Kubernetes API.
    #[clap(long)]
    k8s_ca_file: Option<String>,

    /// Market-data instance base URL, repeatable. The gate requires every
    /// listed instance to report ready.
    #[clap(long = "market-data-url", value_name = "URL", required = true)]
    market_data_urls: Vec<String>,

    /// Require `history_ready` in the gate (default: true).
    #[clap(long, default_value_t = true, action = clap::ArgAction::Set)]
    require_history: bool,

    /// Gate timeout in seconds.
    #[clap(long, default_value_t = 30)]
    timeout_secs: u64,

    /// Delete the registration instead of creating it.
    #[clap(long)]
    retire: bool,

    /// Print the CR object and exit without writing.
    #[clap(long)]
    dry_run: bool,
}

impl Opt {
    fn k8s(&self) -> K8sDiscoveryConfig {
        let mut config = K8sDiscoveryConfig::in_cluster();
        if let Some(api) = &self.k8s_api {
            config.api_url = api.clone();
        }
        if let Some(token) = &self.k8s_token_file {
            config.token_file = token.clone();
        }
        if let Some(ca) = &self.k8s_ca_file {
            config.ca_file = Some(ca.clone());
        }
        config.namespace = self.k8s_namespace.clone();
        config
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let opt = Opt::parse();
    let bytes = std::fs::read(&opt.registration_file)?;
    let doc: RegistrationDoc = serde_json::from_slice(&bytes)
        .map_err(|error| format!("registration file is invalid: {error}"))?;
    let name = opt.name.clone().unwrap_or_else(|| registration_name(&doc));

    if opt.dry_run {
        println!(
            "{}",
            serde_json::to_string_pretty(&registration_object(&doc, &opt.k8s_namespace, &name))?
        );
        return Ok(());
    }

    let k8s = opt.k8s();
    let client = build_client(&k8s)?;
    if opt.retire {
        delete_registration(&client, &k8s, &name).await?;
        wait_for_retire(
            &client,
            &opt.market_data_urls,
            &doc.symbol,
            Duration::from_secs(opt.timeout_secs.max(1)),
        )
        .await?;
        println!("retired: {} ({name})", doc.symbol);
        return Ok(());
    }

    write_registration(&client, &k8s, &doc, &name).await?;
    wait_for_ready(
        &client,
        &opt.market_data_urls,
        &doc.symbol,
        opt.require_history,
        Duration::from_secs(opt.timeout_secs.max(1)),
    )
    .await?;
    println!(
        "ready: {} ({name}) on {} instance(s)",
        doc.symbol,
        opt.market_data_urls.len()
    );
    Ok(())
}

/// DNS-1123 form of a registration id, used as the CR name.
fn registration_name(doc: &RegistrationDoc) -> String {
    let mut name: String = doc
        .registration_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    name = name.trim_matches('-').to_string();
    if name.is_empty() {
        name.push_str("registration");
    }
    name.truncate(253);
    name
}

fn registration_object(doc: &RegistrationDoc, namespace: &str, name: &str) -> Value {
    json!({
        "apiVersion": "matching.io/v1",
        "kind": "MarketDataRegistration",
        "metadata": {
            "name": name,
            "namespace": namespace,
        },
        "spec": doc,
    })
}

fn build_client(k8s: &K8sDiscoveryConfig) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
    if let Some(path) = k8s.ca_file.as_deref() {
        match std::fs::read(path) {
            Ok(pem) => {
                let certificate = reqwest::Certificate::from_pem(&pem)
                    .map_err(|error| format!("invalid API server CA bundle {path}: {error}"))?;
                builder = builder.add_root_certificate(certificate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if k8s.api_url.starts_with("https://") {
                    return Err(format!("API server CA bundle {path} is missing"));
                }
            }
            Err(error) => return Err(format!("API server CA bundle {path}: {error}")),
        }
    }
    builder
        .build()
        .map_err(|error| format!("build Kubernetes HTTP client: {error}"))
}

fn collection_url(k8s: &K8sDiscoveryConfig, name: Option<&str>) -> String {
    let base = format!(
        "{}/apis/matching.io/v1/namespaces/{}/marketdataregistrations",
        k8s.api_url.trim_end_matches('/'),
        k8s.namespace
    );
    match name {
        Some(name) => format!("{base}/{name}"),
        None => base,
    }
}

async fn bearer_request(
    k8s: &K8sDiscoveryConfig,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, String> {
    let token = tokio::fs::read_to_string(&k8s.token_file)
        .await
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    let request = if let Some(token) = token {
        request.bearer_auth(token)
    } else {
        request
    };
    request
        .send()
        .await
        .map_err(|error| format!("Kubernetes API request failed: {error}"))
}

async fn write_registration(
    client: &reqwest::Client,
    k8s: &K8sDiscoveryConfig,
    doc: &RegistrationDoc,
    name: &str,
) -> Result<(), String> {
    let mut object = registration_object(doc, &k8s.namespace, name);
    let existing = bearer_request(k8s, client.get(collection_url(k8s, Some(name)))).await?;
    if existing.status().is_success() {
        let current: Value = existing
            .json()
            .await
            .map_err(|error| format!("decode existing registration: {error}"))?;
        // Preserve the API-server version for an optimistic update so a
        // re-run of the gate updates the CR instead of failing with 409.
        object["metadata"]["resourceVersion"] = current["metadata"]["resourceVersion"].clone();
        let response = bearer_request(
            k8s,
            client.put(collection_url(k8s, Some(name))).json(&object),
        )
        .await?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("update registration returned {status}: {body}"));
    }
    if existing.status() != reqwest::StatusCode::NOT_FOUND {
        let status = existing.status();
        let body = existing.text().await.unwrap_or_default();
        return Err(format!("read registration returned {status}: {body}"));
    }
    let response =
        bearer_request(k8s, client.post(collection_url(k8s, None)).json(&object)).await?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("create registration returned {status}: {body}"));
    }
    Ok(())
}

async fn delete_registration(
    client: &reqwest::Client,
    k8s: &K8sDiscoveryConfig,
    name: &str,
) -> Result<(), String> {
    let response = bearer_request(k8s, client.delete(collection_url(k8s, Some(name)))).await?;
    if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(());
    }
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    Err(format!("delete registration returned {status}: {body}"))
}

async fn wait_for_ready(
    _client: &reqwest::Client,
    urls: &[String],
    symbol: &str,
    require_history: bool,
    timeout: Duration,
) -> Result<(), String> {
    wait_for_gate(_client, urls, timeout, |status| {
        status
            .get("symbols")
            .and_then(|symbols| symbols.get(symbol))
            .is_some_and(|entry| {
                entry.get("state").and_then(Value::as_str) == Some("ready")
                    && (!require_history
                        || entry.get("history_ready").and_then(Value::as_bool) == Some(true))
            })
    })
    .await
    .map_err(|error| format!("{symbol} did not become ready: {error}"))
}

async fn wait_for_retire(
    client: &reqwest::Client,
    urls: &[String],
    symbol: &str,
    timeout: Duration,
) -> Result<(), String> {
    wait_for_gate(client, urls, timeout, |status| {
        let retired = status
            .get("retired")
            .and_then(|retired| retired.get(symbol))
            .is_some();
        let absent = status
            .get("symbols")
            .and_then(|symbols| symbols.get(symbol))
            .is_none();
        retired && absent
    })
    .await
    .map_err(|error| format!("{symbol} did not retire: {error}"))
}

async fn wait_for_gate(
    client: &reqwest::Client,
    urls: &[String],
    timeout: Duration,
    ready: impl Fn(&Value) -> bool,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let mut pending = Vec::new();
        for url in urls {
            let endpoint = format!("{}/discovery/status", url.trim_end_matches('/'));
            match client.get(&endpoint).send().await {
                Ok(response) if response.status().is_success() => {
                    match response.json::<Value>().await {
                        Ok(status) => {
                            if !ready(&status) {
                                pending.push(format!("{url}: not ready {status}"));
                            }
                        }
                        Err(error) => pending.push(format!("{url}: invalid status: {error}")),
                    }
                }
                Ok(response) => pending.push(format!("{url}: HTTP {}", response.status())),
                Err(error) => pending.push(format!("{url}: {error}")),
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(pending.join("; "));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncWriteExt;

    fn serve_once<F>(listener: tokio::net::TcpListener, handler: F)
    where
        F: Fn(&str) -> (String, String) + Send + Sync + 'static,
    {
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = vec![0u8; 16_384];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let (status, body) = handler(&request);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
    }

    fn doc() -> RegistrationDoc {
        serde_json::from_value(json!({
            "schema": 1,
            "kind": "register",
            "registration_id": "me-options-BTCUSDT-261225-100000-C",
            "generation": 1,
            "cell": "match-eu-1",
            "family": "btcusdt-261225",
            "product": "option",
            "symbol": "btcusdt-261225-100000-c",
            "symbol_id": 101,
            "base_asset": "BTC",
            "quote_asset": "USDT",
            "feed": {
                "transport": "nats",
                "subject_prefix": "md.match-eu-1.btc",
                "stream_base": 2011,
                "wire_version": 7
            },
            "heartbeat_ms": 1000,
            "contract": {
                "underlying": "BTC",
                "expiry_ts": 1_798_761_600_000_i64,
                "strike": "100000",
                "right": "call",
                "multiplier": "1"
            }
        }))
        .unwrap()
    }

    #[test]
    fn registration_names_are_dns1123_safe() {
        let name = registration_name(&doc());
        assert_eq!("me-options-btcusdt-261225-100000-c", name);
        assert!(
            name.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        );
    }

    #[test]
    fn registration_object_carries_the_document_as_spec() {
        let object = registration_object(&doc(), "match-eu-1", "me-options");
        assert_eq!("MarketDataRegistration", object["kind"]);
        assert_eq!("match-eu-1", object["metadata"]["namespace"]);
        assert_eq!("btcusdt-261225-100000-c", object["spec"]["symbol"]);
        assert_eq!(101, object["spec"]["symbol_id"]);
    }

    #[test]
    fn gate_accepts_ready_and_optionally_history() {
        let status = json!({
            "symbols": {
                "dynusd": { "state": "ready", "history_ready": true }
            }
        });
        assert!(gate(&status, "dynusd", false));
        assert!(gate(&status, "dynusd", true));
        let no_history = json!({
            "symbols": { "dynusd": { "state": "ready", "history_ready": false } }
        });
        assert!(gate(&no_history, "dynusd", false));
        assert!(!gate(&no_history, "dynusd", true));
    }

    fn gate(status: &Value, symbol: &str, require_history: bool) -> bool {
        status
            .get("symbols")
            .and_then(|symbols| symbols.get(symbol))
            .is_some_and(|entry| {
                entry.get("state").and_then(Value::as_str) == Some("ready")
                    && (!require_history
                        || entry.get("history_ready").and_then(Value::as_bool) == Some(true))
            })
    }

    #[tokio::test]
    async fn registration_update_preserves_the_api_server_version() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        serve_once(listener, move |request| {
            seen.lock().unwrap().push(request.to_string());
            let method = request.split_whitespace().next().unwrap_or_default();
            if method == "GET" {
                (
                    "200 OK".to_string(),
                    json!({"metadata": {"resourceVersion": "7"}, "spec": {}}).to_string(),
                )
            } else {
                let body = request
                    .split_once("\r\n\r\n")
                    .map_or("{}", |(_, body)| body)
                    .to_string();
                ("200 OK".to_string(), body)
            }
        });
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: "/nonexistent/token".to_string(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: None,
        };
        write_registration(&reqwest::Client::new(), &config, &doc(), "me-options")
            .await
            .expect("write registration");
        let requests = requests.lock().unwrap();
        assert_eq!(2, requests.len(), "{requests:?}");
        assert!(requests[0].starts_with("GET "), "{:?}", requests[0]);
        assert!(requests[1].starts_with("PUT "), "{:?}", requests[1]);
        assert!(
            requests[1].contains("\"resourceVersion\":\"7\""),
            "{:?}",
            requests[1]
        );
        assert!(
            requests[1].contains("btcusdt-261225-100000-c"),
            "{:?}",
            requests[1]
        );
    }

    #[tokio::test]
    async fn gate_polls_until_ready_and_history_are_reported() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        serve_once(listener, move |_request| {
            let call = counter.fetch_add(1, Ordering::Relaxed);
            let body = if call < 2 {
                json!({"symbols": {"dynusd": {"state": "subscribed", "history_ready": false}}})
            } else {
                json!({"symbols": {"dynusd": {"state": "ready", "history_ready": true}}})
            };
            ("200 OK".to_string(), body.to_string())
        });
        wait_for_ready(
            &reqwest::Client::new(),
            &[format!("http://{addr}")],
            "dynusd",
            true,
            Duration::from_secs(5),
        )
        .await
        .expect("ready gate");
        assert!(calls.load(Ordering::Relaxed) >= 3);
    }

    #[tokio::test]
    async fn retire_gate_requires_both_retired_and_absent() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        serve_once(listener, move |_request| {
            let call = counter.fetch_add(1, Ordering::Relaxed);
            let body = if call == 0 {
                json!({
                    "symbols": {"dynusd": {"state": "retired"}},
                    "retired": {"dynusd": {"reason": "retired"}}
                })
            } else {
                json!({"symbols": {}, "retired": {"dynusd": {"reason": "retired"}}})
            };
            ("200 OK".to_string(), body.to_string())
        });
        wait_for_retire(
            &reqwest::Client::new(),
            &[format!("http://{addr}")],
            "dynusd",
            Duration::from_secs(5),
        )
        .await
        .expect("retire gate");
        assert!(calls.load(Ordering::Relaxed) >= 2);
    }
}
