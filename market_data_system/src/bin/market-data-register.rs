//! Supervisor-side registration gate for market-data runtime discovery.
//!
//! Writes one `MarketDataRegistration` CR (stored in etcd by the Kubernetes API
//! server) or a JetStream KV entry, then waits until every given market-data
//! instance reports the symbol `ready` (and, when requested, `history_ready`).
//! A contract-family supervisor runs this before enabling the ledger/BFF
//! target:
//!
//! ```text
//! market-data-register --k8s-namespace match-eu-1 \
//!   --registration-file btc-261225-100000-c.json \
//!   --market-data-url http://btc-marketdata.match-eu-1.svc:24800
//! ```
//!
//! `--retire` deletes the CR or KV key and waits until the live symbol is gone.
//! The tool exits 0 only when the gate passes, so a shell/`Command` caller can
//! gate target activation on it. For the durable NATS registry:
//!
//! ```text
//! market-data-register --nats-url nats://nats:4222 //!   --nats-kv-bucket md-registry --nats-kv-replicas 3 //!   --registration-file btc-261225-100000-c.json //!   --market-data-url http://btc-marketdata:24800
//! ```

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use matchengine_marketdata::K8sDiscoveryConfig;
use matchengine_marketdata::RegistrationDoc;
use serde_json::Value;
use serde_json::json;

/// How many distinct market-data instances must report the symbol ready
/// before the supervisor enables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quorum {
    All,
    Majority,
    Any,
    Fixed(usize),
}

fn parse_quorum(value: &str) -> Result<Quorum, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(Quorum::All),
        "majority" => Ok(Quorum::Majority),
        "any" => Ok(Quorum::Any),
        other => other.parse::<usize>().map(Quorum::Fixed).map_err(|_| {
            format!("quorum must be all, majority, any or a positive count, got {value}")
        }),
    }
}

impl Quorum {
    fn required(self, total: usize) -> Result<usize, String> {
        let required = match self {
            Quorum::All => total,
            Quorum::Majority => total / 2 + 1,
            Quorum::Any => 1,
            Quorum::Fixed(count) => count,
        };
        if required == 0 || required > total {
            return Err(format!(
                "quorum requires {required} instance(s), but {} distinct market-data URL(s) were supplied",
                total
            ));
        }
        Ok(required)
    }
}

fn unique_urls(urls: &[String]) -> Vec<String> {
    let mut unique = BTreeSet::new();
    for url in urls {
        let url = url.trim().trim_end_matches('/');
        if !url.is_empty() {
            unique.insert(url.to_string());
        }
    }
    unique.into_iter().collect()
}

#[derive(Debug, Default)]
struct GateSummary {
    ready: usize,
    history: usize,
    total: usize,
}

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

    /// NATS URL for the durable JetStream KV registry. Required with
    /// `--nats-kv-bucket`.
    #[clap(long, env = "NATS_URL")]
    nats_url: Option<String>,

    /// Write the registration to this JetStream KV bucket instead of a
    /// Kubernetes `MarketDataRegistration` CR.
    #[clap(long, env = "MARKET_DATA_DISCOVERY_NATS_KV_BUCKET")]
    nats_kv_bucket: Option<String>,

    /// Replica count when this command creates the KV bucket. Use 3 on the
    /// three-pod NATS cluster.
    #[clap(
        long,
        default_value_t = 1,
        env = "MARKET_DATA_DISCOVERY_NATS_KV_REPLICAS"
    )]
    nats_kv_replicas: usize,

    /// Market-data instance base URL, repeatable. Pass every replica: a
    /// Service URL only reaches one pod and cannot prove a quorum.
    #[clap(long = "market-data-url", value_name = "URL", required = true)]
    market_data_urls: Vec<String>,

    /// Distinct replicas that must report ready: all, majority, any or N.
    #[clap(
        long,
        default_value = "all",
        value_parser = parse_quorum,
        value_name = "all|majority|any|N"
    )]
    quorum: Quorum,

    /// Require at least one ready replica to report `history_ready` (default:
    /// true). Read-only replicas correctly report false.
    #[clap(long, default_value_t = true, action = clap::ArgAction::Set)]
    require_history: bool,

    /// Gate timeout in seconds.
    #[clap(long, default_value_t = 30)]
    timeout_secs: u64,

    /// Delete the registration instead of creating it.
    #[clap(long)]
    retire: bool,

    /// Print the registry object and exit without writing.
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

    let urls = unique_urls(&opt.market_data_urls);
    let required = opt.quorum.required(urls.len())?;
    if let Some(bucket) = &opt.nats_kv_bucket {
        let url = opt
            .nats_url
            .as_deref()
            .ok_or("--nats-kv-bucket requires --nats-url")?;
        let key = nats_kv_key(&doc);
        if opt.dry_run {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "registry": "nats-kv",
                    "url": url,
                    "bucket": bucket,
                    "key": key,
                    "value": doc,
                }))?
            );
            return Ok(());
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()?;
        if opt.retire {
            let (nats, store) = nats_kv_store(url, bucket, opt.nats_kv_replicas).await?;
            store.delete(key.clone()).await.map_err(|error| {
                std::io::Error::other(format!("delete KV {bucket}/{key}: {error}"))
            })?;
            let _ = nats;
            wait_for_retire(
                &client,
                &urls,
                &doc.symbol,
                Duration::from_secs(opt.timeout_secs.max(1)),
            )
            .await?;
            println!("retired: {} ({bucket}/{key})", doc.symbol);
            return Ok(());
        }
        let (nats, store) = nats_kv_store(url, bucket, opt.nats_kv_replicas).await?;
        let value = serde_json::to_vec(&doc)?;
        store
            .put(key.clone(), value.into())
            .await
            .map_err(|error| std::io::Error::other(format!("put KV {bucket}/{key}: {error}")))?;
        let _ = nats;
        let summary = wait_for_ready(
            &client,
            &urls,
            &doc.symbol,
            opt.require_history,
            required,
            Duration::from_secs(opt.timeout_secs.max(1)),
        )
        .await?;
        println!(
            "ready: {} ({bucket}/{key}) on {}/{} instance(s), quorum {required}, history writer(s) {}",
            doc.symbol, summary.ready, summary.total, summary.history
        );
        return Ok(());
    }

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
            &urls,
            &doc.symbol,
            Duration::from_secs(opt.timeout_secs.max(1)),
        )
        .await?;
        println!("retired: {} ({name})", doc.symbol);
        return Ok(());
    }

    write_registration(&client, &k8s, &doc, &name).await?;
    let summary = wait_for_ready(
        &client,
        &urls,
        &doc.symbol,
        opt.require_history,
        required,
        Duration::from_secs(opt.timeout_secs.max(1)),
    )
    .await?;
    println!(
        "ready: {} ({name}) on {}/{} instance(s), quorum {required}, history writer(s) {}",
        doc.symbol, summary.ready, summary.total, summary.history
    );
    Ok(())
}

fn nats_kv_key(doc: &RegistrationDoc) -> String {
    format!("{}.{}", doc.cell, doc.symbol)
}

async fn nats_kv_store(
    url: &str,
    bucket: &str,
    replicas: usize,
) -> Result<(async_nats::Client, async_nats::jetstream::kv::Store), Box<dyn std::error::Error>> {
    let client = async_nats::connect(url)
        .await
        .map_err(|error| std::io::Error::other(format!("connect {url}: {error}")))?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let store = match jetstream.get_key_value(bucket).await {
        Ok(store) => store,
        Err(get_error) => {
            let config = async_nats::jetstream::kv::Config {
                bucket: bucket.to_string(),
                description: "market-data discovery registry".to_string(),
                history: 1,
                max_value_size: matchengine_marketdata::discovery::MAX_REGISTRATION_BYTES as i32,
                storage: async_nats::jetstream::stream::StorageType::File,
                num_replicas: replicas.max(1),
                ..Default::default()
            };
            match jetstream.create_key_value(config).await {
                Ok(store) => store,
                Err(create_error) => match jetstream.get_key_value(bucket).await {
                    Ok(store) => store,
                    Err(_) => {
                        return Err(std::io::Error::other(format!(
                            "get KV bucket {bucket}: {get_error}; create: {create_error}"
                        ))
                        .into());
                    }
                },
            }
        }
    };
    Ok((client, store))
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

fn tally_ready(statuses: &[Value], symbol: &str) -> GateSummary {
    let mut summary = GateSummary {
        total: statuses.len(),
        ..GateSummary::default()
    };
    for status in statuses {
        let Some(entry) = status
            .get("symbols")
            .and_then(|symbols| symbols.get(symbol))
        else {
            continue;
        };
        if entry.get("state").and_then(Value::as_str) == Some("ready") {
            summary.ready += 1;
            // A read-only replica reports false; only a writer (or an
            // observer of the writer Lease) reports true.
            if entry.get("history_ready").and_then(Value::as_bool) == Some(true) {
                summary.history += 1;
            }
        }
    }
    summary
}

async fn wait_for_ready(
    client: &reqwest::Client,
    urls: &[String],
    symbol: &str,
    require_history: bool,
    required: usize,
    timeout: Duration,
) -> Result<GateSummary, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let mut statuses = Vec::new();
        let mut pending = Vec::new();
        for url in urls {
            let endpoint = format!("{}/discovery/status", url.trim_end_matches('/'));
            match client.get(&endpoint).send().await {
                Ok(response) if response.status().is_success() => {
                    match response.json::<Value>().await {
                        Ok(status) => statuses.push(status),
                        Err(error) => pending.push(format!("{url}: invalid status: {error}")),
                    }
                }
                Ok(response) => pending.push(format!("{url}: HTTP {}", response.status())),
                Err(error) => pending.push(format!("{url}: {error}")),
            }
        }
        let summary = tally_ready(&statuses, symbol);
        let quorum_ready = summary.ready >= required;
        let history_ready = !require_history || summary.history >= 1;
        if quorum_ready && history_ready {
            return Ok(summary);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "{symbol}: {ready}/{required} ready, {history} history writer(s), {total} instance(s); {}",
                pending.join("; "),
                ready = summary.ready,
                history = summary.history,
                total = summary.total
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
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
    use tokio::io::AsyncBufReadExt;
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
                // Headers and JSON may arrive in separate TCP reads.
                let mut reader = tokio::io::BufReader::new(&mut socket);
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let start = request.len();
                    let read = reader.read_line(&mut request).await.unwrap();
                    let line = &request[start..];
                    if read == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                assert!(request.len() + length <= 16_384);
                let mut payload = vec![0; length];
                reader.read_exact(&mut payload).await.unwrap();
                request.push_str(std::str::from_utf8(&payload).unwrap());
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
            "price_decimals": 2,
            "price_tick": "0.01",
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
    fn nats_kv_key_is_cell_scoped_by_symbol() {
        assert_eq!("match-eu-1.btcusdt-261225-100000-c", nats_kv_key(&doc()));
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

    #[test]
    fn quorum_policies_select_distinct_instances() {
        assert_eq!(3, Quorum::All.required(3).unwrap());
        assert_eq!(2, Quorum::Majority.required(3).unwrap());
        assert_eq!(1, Quorum::Any.required(3).unwrap());
        assert_eq!(2, Quorum::Fixed(2).required(3).unwrap());
        assert!(Quorum::Fixed(0).required(3).is_err());
        assert!(Quorum::Fixed(4).required(3).is_err());
        assert_eq!(
            vec!["http://a".to_string(), "http://b".to_string()],
            unique_urls(&[
                "http://a/".to_string(),
                "http://b".to_string(),
                "http://a".to_string()
            ])
        );
    }

    #[test]
    fn ready_tally_counts_a_quorum_and_one_history_writer() {
        let statuses = vec![
            json!({"symbols": {"dynusd": {"state": "ready", "history_ready": true}}}),
            json!({"symbols": {"dynusd": {"state": "ready", "history_ready": false}}}),
            json!({"symbols": {"dynusd": {"state": "subscribed", "history_ready": false}}}),
        ];
        let summary = tally_ready(&statuses, "dynusd");
        assert_eq!(2, summary.ready);
        assert_eq!(1, summary.history);
        assert_eq!(3, summary.total);
        assert!(summary.ready >= Quorum::Majority.required(3).unwrap());
        assert!(summary.ready < Quorum::All.required(3).unwrap());
        assert!(summary.history >= 1);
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
            1,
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
