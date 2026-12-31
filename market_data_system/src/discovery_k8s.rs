//! Kubernetes `MarketDataRegistration` discovery.
//!
//! Registrations are Custom Resources stored in etcd through the Kubernetes
//! API server. The market-data service only lists them (read-only) and never
//! talks to etcd directly, matching the control-plane rule that desired state
//! goes through the API server. Any lifecycle owner — the options
//! contract-family supervisor, the operator or a future operations plan — can
//! create the same registration object.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::discovery::DiscoveryCommand;
use crate::discovery::DiscoveryState;
use crate::discovery::K8sDiscoveryConfig;
use crate::discovery::REGISTRATION_SCHEMA;
use crate::discovery::RegistrationDoc;

/// Group/version/resource of the registration CRD.
pub const REGISTRATION_API_VERSION: &str = "matching.io/v1";
pub const REGISTRATION_RESOURCE: &str = "marketdataregistrations";
const REGISTRATION_PAGE_LIMIT: &str = "500";

/// Polls the registration CRs until the service stops.
pub(crate) async fn run(
    config: K8sDiscoveryConfig,
    commands: mpsc::Sender<DiscoveryCommand>,
    mut stop: watch::Receiver<bool>,
    state: Arc<DiscoveryState>,
) {
    let client = match build_client(&config) {
        Ok(client) => client,
        Err(error) => {
            state.set_connected(false);
            tracing::error!(%error, "Kubernetes discovery client could not be built");
            return;
        }
    };
    let mut tick = tokio::time::interval(Duration::from_millis(config.poll_ms.max(250)));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut backoff = Duration::from_secs(1);
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            _ = tick.tick() => {
                match list_registrations(&client, &config).await {
                    Ok(docs) => {
                        state.set_connected(true);
                        backoff = Duration::from_secs(1);
                        if commands.send(DiscoveryCommand::K8sSet(docs)).await.is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        state.set_connected(false);
                        let _ = commands.send(DiscoveryCommand::K8sError(error.clone())).await;
                        tracing::warn!(
                            api = %config.api_url,
                            namespace = %config.namespace,
                            %error,
                            "Kubernetes registration list failed; retrying"
                        );
                        tokio::select! {
                            _ = stop.changed() => return,
                            _ = tokio::time::sleep(backoff) => {}
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
            }
        }
    }
}

fn build_client(config: &K8sDiscoveryConfig) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
    if let Some(path) = config.ca_file.as_deref() {
        match std::fs::read(path) {
            Ok(pem) => {
                let certificate = reqwest::Certificate::from_pem(&pem)
                    .map_err(|error| format!("invalid API server CA bundle {path}: {error}"))?;
                builder = builder.add_root_certificate(certificate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A test/HTTP endpoint may not need TLS or a CA.
                if config.api_url.starts_with("https://") {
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

async fn list_registrations(
    client: &reqwest::Client,
    config: &K8sDiscoveryConfig,
) -> Result<Vec<RegistrationDoc>, String> {
    let url = format!(
        "{}/apis/{REGISTRATION_API_VERSION}/namespaces/{}/{}",
        config.api_url.trim_end_matches('/'),
        config.namespace,
        REGISTRATION_RESOURCE
    );
    let selector = config
        .label_selector
        .as_deref()
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
        .map(str::to_string);
    let token = tokio::fs::read_to_string(&config.token_file)
        .await
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    let mut docs = Vec::new();
    let mut continue_token: Option<String> = None;
    let mut seen_continue = HashSet::new();
    loop {
        let mut request = client
            .get(&url)
            .query(&[("limit", REGISTRATION_PAGE_LIMIT)]);
        if let Some(selector) = selector.as_deref() {
            request = request.query(&[("labelSelector", selector)]);
        }
        if let Some(token) = continue_token.as_deref() {
            request = request.query(&[("continue", token)]);
        }
        if let Some(token) = token.as_deref() {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|error| {
            if continue_token.is_some() {
                format!("continue registration list: {error}")
            } else {
                format!("list registration CRs: {error}")
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail = body.chars().take(256).collect::<String>();
            return Err(format!("registration list returned {status}: {detail}"));
        }
        let value: Value = response
            .json()
            .await
            .map_err(|error| format!("decode registration list: {error}"))?;
        let page = parse_registration_page(&value)?;
        docs.extend(page.docs);
        let Some(next) = page.continue_token else {
            break;
        };
        if !seen_continue.insert(next.clone()) {
            return Err(format!(
                "registration list pagination repeated continue token {next:?}"
            ));
        }
        continue_token = Some(next);
    }
    Ok(docs)
}

/// Parses one Kubernetes list response page into registration documents.
///
/// The complete registration set is assembled by the paginated lister, which
/// follows `metadata.continue`; this helper intentionally ignores that token.
pub fn parse_registration_list(value: &Value) -> Result<Vec<RegistrationDoc>, String> {
    Ok(parse_registration_page(value)?.docs)
}

struct RegistrationPage {
    docs: Vec<RegistrationDoc>,
    continue_token: Option<String>,
}

fn parse_registration_page(value: &Value) -> Result<RegistrationPage, String> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or("registration list has no items array")?;
    let continue_token = match value
        .get("metadata")
        .and_then(|metadata| metadata.get("continue"))
    {
        None | Some(Value::Null) => None,
        Some(Value::String(token)) if token.is_empty() => None,
        Some(Value::String(token)) => Some(token.clone()),
        Some(_) => return Err("registration list metadata.continue is not a string".to_string()),
    };
    let mut docs = Vec::with_capacity(items.len());
    for item in items {
        let name = item
            .get("metadata")
            .and_then(|metadata| metadata.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let spec = item
            .get("spec")
            .cloned()
            .ok_or_else(|| format!("registration {name:?} has no spec"))?;
        docs.push(normalize_spec(spec, name)?);
    }
    Ok(RegistrationPage {
        docs,
        continue_token,
    })
}

/// `MarketDataRegistration` specs are deliberately ergonomic: a controller may
/// omit `schema`, `kind`, `registration_id` (the CR name is used),
/// `generation` and `heartbeat_ms`.
fn normalize_spec(mut spec: Value, name: &str) -> Result<RegistrationDoc, String> {
    let object = spec
        .as_object_mut()
        .ok_or_else(|| format!("registration {name:?} spec is not an object"))?;
    object
        .entry("schema")
        .or_insert(Value::from(REGISTRATION_SCHEMA));
    object.entry("kind").or_insert(Value::from("register"));
    if name.is_empty() {
        return Err("registration CR has no metadata.name".to_string());
    }
    object.entry("registration_id").or_insert(Value::from(name));
    object.entry("generation").or_insert(Value::from(1));
    object.entry("heartbeat_ms").or_insert(Value::from(1_000));
    serde_json::from_value(spec)
        .map_err(|error| format!("registration {name:?} spec is invalid: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::FeedTransport;
    use crate::discovery::Product;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::Mutex;
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncWriteExt;

    async fn spawn_http(status: &'static str, body: String, seen: Arc<Mutex<String>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0u8; 8192];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            *seen.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        addr
    }

    async fn spawn_sequence_http(
        responses: Vec<(&'static str, String)>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            for (status, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = vec![0u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        addr
    }

    fn token_file(contents: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "md-discovery-token-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn item(name: &str) -> Value {
        json!({
            "metadata": { "name": name },
            "spec": {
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
                    "wire_version": matchengine_raft::market_data::wire::VERSION
                },
                "contract": {
                    "underlying": "BTC",
                    "expiry_ts": 1_798_761_600_000_i64,
                    "strike": "100000",
                    "right": "call",
                    "multiplier": "1"
                }
            }
        })
    }

    #[test]
    fn cr_spec_defaults_come_from_metadata() {
        let value = json!({ "items": [item("btc-261225-100000-c")] });
        let docs = parse_registration_list(&value).unwrap();
        assert_eq!(1, docs.len());
        let doc = &docs[0];
        assert_eq!("btc-261225-100000-c", doc.registration_id);
        assert_eq!(REGISTRATION_SCHEMA, doc.schema);
        assert_eq!(1, doc.generation);
        assert_eq!(1_000, doc.heartbeat_ms);
        assert_eq!(Product::Option, doc.product);
        assert_eq!(FeedTransport::Nats, doc.feed.transport);
    }

    #[test]
    fn malformed_items_are_rejected_with_the_cr_name() {
        let value =
            json!({ "items": [{ "metadata": { "name": "broken" }, "spec": { "symbol": 1 } }] });
        let error = parse_registration_list(&value).unwrap_err();
        assert!(error.contains("broken"), "{error}");

        let value = json!({ "items": [{ "metadata": { "name": "empty" } }] });
        assert!(
            parse_registration_list(&value)
                .unwrap_err()
                .contains("spec")
        );
        assert!(parse_registration_list(&json!({})).is_err());
        let value = json!({ "items": [], "metadata": { "continue": 7 } });
        assert!(parse_registration_list(&value).is_err());
    }

    #[tokio::test]
    async fn list_sends_the_bearer_token_and_label_selector() {
        let seen = Arc::new(Mutex::new(String::new()));
        let body = json!({ "items": [item("cr-dynusd")] }).to_string();
        let addr = spawn_http("200 OK", body, seen.clone()).await;
        let token = token_file("secret-token\n");
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: token.to_string_lossy().into_owned(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: Some("matching.io/cell=match-eu-1".to_string()),
        };
        let docs = list_registrations(&reqwest::Client::new(), &config)
            .await
            .expect("list");
        assert_eq!(1, docs.len());
        let request = seen.lock().unwrap().clone();
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer secret-token"),
            "{request}"
        );
        assert!(request.contains("labelSelector="), "{request}");
        assert!(request.contains("cell"), "{request}");
        std::fs::remove_file(token).ok();
    }

    #[tokio::test]
    async fn a_missing_crd_is_reported_without_a_partial_list() {
        let seen = Arc::new(Mutex::new(String::new()));
        let addr = spawn_http("404 Not Found", "{}".to_string(), seen).await;
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: "/nonexistent/token".to_string(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: None,
        };
        let error = list_registrations(&reqwest::Client::new(), &config)
            .await
            .expect_err("missing CRD");
        assert!(error.contains("404"), "{error}");
    }

    #[tokio::test]
    async fn list_follows_continue_until_every_page_is_assembled() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let addr = spawn_sequence_http(
            vec![
                (
                    "200 OK",
                    json!({
                        "metadata": { "continue": "next-page" },
                        "items": [item("cr-first")]
                    })
                    .to_string(),
                ),
                (
                    "200 OK",
                    json!({ "items": [item("cr-second")] }).to_string(),
                ),
            ],
            seen.clone(),
        )
        .await;
        let token = token_file("secret-token\n");
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: token.to_string_lossy().into_owned(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: Some("matching.io/cell=match-eu-1".to_string()),
        };
        let docs = list_registrations(&reqwest::Client::new(), &config)
            .await
            .expect("paged list");
        let ids: Vec<&str> = docs
            .iter()
            .map(|doc| doc.registration_id.as_str())
            .collect();
        assert_eq!(vec!["cr-first", "cr-second"], ids);
        let requests = seen.lock().unwrap();
        assert_eq!(2, requests.len());
        for request in requests.iter() {
            assert!(request.contains("limit=500"), "{request}");
            assert!(request.contains("labelSelector="), "{request}");
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: bearer secret-token"),
                "{request}"
            );
        }
        assert!(!requests[0].contains("continue="), "{}", requests[0]);
        assert!(
            requests[1].contains("continue=next-page"),
            "{}",
            requests[1]
        );
        std::fs::remove_file(token).ok();
    }

    #[tokio::test]
    async fn list_fails_without_returning_a_partial_set_when_a_page_fails() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let addr = spawn_sequence_http(
            vec![
                (
                    "200 OK",
                    json!({
                        "metadata": { "continue": "next-page" },
                        "items": [item("cr-first")]
                    })
                    .to_string(),
                ),
                (
                    "500 Internal Server Error",
                    "{\"message\":\"boom\"}".to_string(),
                ),
            ],
            seen.clone(),
        )
        .await;
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: "/nonexistent/token".to_string(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: None,
        };
        let error = list_registrations(&reqwest::Client::new(), &config)
            .await
            .expect_err("failed continuation page");
        assert!(error.contains("500"), "{error}");
        assert!(error.contains("boom"), "{error}");
        assert_eq!(2, seen.lock().unwrap().len());
    }

    #[tokio::test]
    async fn list_rejects_a_continue_token_that_does_not_advance() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let addr = spawn_sequence_http(
            vec![
                (
                    "200 OK",
                    json!({
                        "metadata": { "continue": "same-page" },
                        "items": [item("cr-first")]
                    })
                    .to_string(),
                ),
                (
                    "200 OK",
                    json!({
                        "metadata": { "continue": "same-page" },
                        "items": [item("cr-second")]
                    })
                    .to_string(),
                ),
            ],
            seen.clone(),
        )
        .await;
        let config = K8sDiscoveryConfig {
            api_url: format!("http://{addr}"),
            namespace: "test".to_string(),
            token_file: "/nonexistent/token".to_string(),
            ca_file: None,
            poll_ms: 1_000,
            label_selector: None,
        };
        let error = list_registrations(&reqwest::Client::new(), &config)
            .await
            .expect_err("repeated continue token");
        assert!(error.contains("repeated continue token"), "{error}");
        assert_eq!(2, seen.lock().unwrap().len());
    }
}
