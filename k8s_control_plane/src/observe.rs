//! Live observation assembly for reconcile plans and dry-runs.
//!
//! The manager can read CR status, pods and Deployments through the Kubernetes API (read-only)
//! and probe the engine and market-data HTTP endpoints. This module combines those live sources
//! with the last operator-written CR status so a plan reflects what the operator would do right
//! now. Offline stores (memory/JSON) can still call the status-only helpers; their observation is
//! labelled `catalog-status` so the UI never presents it as a cluster probe.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, ListParams};
use serde_json::Value;

use crate::crd::DEFAULT_NAMESPACE;
use crate::model::{
    DeploymentState, MarketDataService, MarketDataSymbolStatus, Phase, Release, ShardSymbolStatus,
    SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, desired_config_hash, dns_label,
};
use crate::operator::{
    PodObservation, RELEASE_MIXED_SAFE_ANNOTATION, RELEASE_SNAPSHOT_ANNOTATION,
    RELEASE_WIRE_ANNOTATION, deployment_observation, desired_symbol_config, observe_pod,
};
use crate::reconcile::{MarketDataObservation, ProcessObservation, ShardObservation};
use crate::render::MARKET_DATA_LABEL;
use crate::store::Catalog;

/// Live observation plus where it came from and any degraded fallbacks.
#[derive(Debug, Clone)]
pub struct LiveObservation<T> {
    pub observation: T,
    /// `kubernetes` for pods/probes, or `catalog-status` for CR-status-only stores.
    pub origin: &'static str,
    pub warnings: Vec<String>,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn namespace_or_default(namespace: &str) -> &str {
    if namespace.trim().is_empty() {
        DEFAULT_NAMESPACE
    } else {
        namespace
    }
}

fn probe_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

const PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Parse pod ordinals from a status leader pod name (`workload-2`) or address host.
fn pod_ordinal(value: &str, workload: &str, replicas: u8) -> Option<u8> {
    let value = value.trim();
    if value.is_empty() || replicas == 0 {
        return None;
    }
    let suffix = value
        .strip_prefix(workload)
        .and_then(|rest| rest.strip_prefix('-'))
        .or_else(|| value.rsplit_once('-').map(|(_, pod)| pod))
        .unwrap_or(value);
    let pod: u8 = suffix.parse().ok()?;
    (pod < replicas).then_some(pod)
}

fn pod_ordinal_from_addr(value: &str, workload: &str, replicas: u8) -> Option<u8> {
    let host = value.split_whitespace().next()?;
    let host = host.rsplit('/').next().unwrap_or(host);
    let host = host.rsplit_once(':').map(|(host, _)| host).unwrap_or(host);
    let label = host.split('.').next().unwrap_or(host);
    pod_ordinal(label, workload, replicas)
}

fn route_for_deployment<'a>(
    catalog: &'a Catalog,
    deployment: &SymbolDeployment,
) -> Option<&'a SymbolRoute> {
    let matching = || {
        catalog
            .routes
            .values()
            .filter(|route| route.spec.symbol_ref == deployment.spec.symbol_ref)
    };
    matching()
        .find(|route| {
            route.spec.active_deployment_ref == deployment.name
                || route.status.active_deployment_ref == deployment.name
        })
        .or_else(|| matching().next())
}

fn status_leader(
    catalog: &Catalog,
    shard: &SymbolShard,
    deployment: &SymbolDeployment,
    symbol_status: Option<&ShardSymbolStatus>,
) -> (Option<u8>, bool) {
    let workload = shard.workload_name();
    let replicas = shard.spec.replicas;
    let route = route_for_deployment(catalog, deployment);
    let name_candidates = [
        symbol_status.and_then(|status| status.leader_pod.as_deref()),
        deployment.status.leader_pod.as_deref(),
    ];
    let addr_candidates = [
        symbol_status.and_then(|status| status.leader_addr.as_deref()),
        deployment.status.leader_addr.as_deref(),
        route.and_then(|route| route.status.leader_addr.as_deref()),
    ];
    let mut pod = None;
    for candidate in name_candidates.into_iter().flatten() {
        if let Some(ordinal) = pod_ordinal(candidate, workload, replicas) {
            pod = Some(ordinal);
            break;
        }
    }
    if pod.is_none() {
        for candidate in addr_candidates.into_iter().flatten() {
            if let Some(ordinal) = pod_ordinal_from_addr(candidate, workload, replicas) {
                pod = Some(ordinal);
                break;
            }
        }
    }
    let has_addr = addr_candidates
        .into_iter()
        .flatten()
        .any(|candidate| !candidate.trim().is_empty());
    let bootstrapped = pod.is_some() || has_addr || deployment.status.bootstrapped_at.is_some();
    (pod, bootstrapped)
}

fn status_configured(
    deployment: &SymbolDeployment,
    symbol_status: Option<&ShardSymbolStatus>,
) -> bool {
    symbol_status.is_some_and(|status| status.ready)
        || deployment
            .status
            .conditions
            .iter()
            .any(|condition| condition.kind == "Configured" && condition.status == "True")
}

/// Build a shard observation from operator-written CR status alone.
///
/// This is the truthful fallback for offline stores and for a CRD manager whose pod/HTTP
/// observation failed. Voters/config are inferred conservatively: a bootstrapped deployment is
/// assumed to match the desired member count, and the config hash is only reported as matching
/// when the deployment status says `Configured`.
pub fn status_shard_observation(catalog: &Catalog, shard: &SymbolShard) -> ShardObservation {
    let mut processes = Vec::new();
    for deployment in catalog.shard_deployments(&shard.name) {
        if deployment.spec.desired_state == DeploymentState::Disabled {
            continue;
        }
        let Some(symbol) = catalog.symbols.get(&deployment.spec.symbol_ref) else {
            continue;
        };
        let symbol_status = shard.status.symbols.iter().find(|status| {
            status.deployment_ref == deployment.name || status.name == deployment.spec.symbol_ref
        });
        let (leader_pod, bootstrapped) = status_leader(catalog, shard, deployment, symbol_status);
        let ready = symbol_status
            .map(|status| status.ready)
            .unwrap_or(deployment.status.ready);
        let image = deployment
            .spec
            .image
            .clone()
            .filter(|image| !image.trim().is_empty())
            .unwrap_or_else(|| shard.spec.image.clone());
        let config_hash = if status_configured(deployment, symbol_status) {
            desired_config_hash(deployment, symbol)
        } else {
            String::new()
        };
        let voters: Vec<u8> = if bootstrapped {
            (0..shard.spec.replicas).collect()
        } else {
            Vec::new()
        };
        for pod in 0..shard.spec.replicas {
            let is_leader = leader_pod == Some(pod);
            let node_ready = shard
                .status
                .nodes
                .iter()
                .find(|node| node.id == pod)
                .map(|node| node.ready);
            let pod_ready = if is_leader {
                ready
            } else {
                node_ready.unwrap_or(deployment.status.ready)
            };
            processes.push(ProcessObservation {
                symbol: deployment.spec.symbol_ref.clone(),
                deployment: deployment.name.clone(),
                pod,
                ready: pod_ready,
                leader: is_leader,
                bootstrapped,
                voters: voters.clone(),
                config_hash: config_hash.clone(),
                image: image.clone(),
                applied_index: symbol_status
                    .and_then(|status| status.applied_index)
                    .or(deployment.status.applied_index),
                release: None,
            });
        }
    }
    ShardObservation {
        shard: shard.name.clone(),
        processes,
        last_backup_at: None,
        now: now_epoch(),
    }
}

#[derive(Debug, Clone, Default)]
struct PodSnapshot {
    ready: bool,
    images: BTreeMap<String, String>,
    release: Option<Release>,
}

fn release_from_annotations(annotations: Option<&BTreeMap<String, String>>) -> Option<Release> {
    let annotations = annotations?;
    let wire = annotations
        .get(RELEASE_WIRE_ANNOTATION)
        .and_then(|value| value.parse::<u16>().ok());
    let snapshot = annotations
        .get(RELEASE_SNAPSHOT_ANNOTATION)
        .and_then(|value| value.parse::<u16>().ok());
    if wire.is_none() && snapshot.is_none() {
        return None;
    }
    let default = Release::default();
    Some(Release {
        wire_version: wire.unwrap_or(default.wire_version),
        snapshot_version: snapshot.unwrap_or(default.snapshot_version),
        mixed_version_safe: annotations
            .get(RELEASE_MIXED_SAFE_ANNOTATION)
            .is_some_and(|value| value == "true"),
    })
}

fn pod_snapshot(pod: &Pod) -> Option<(String, PodSnapshot)> {
    let name = pod.metadata.name.clone()?;
    let status = pod.status.as_ref();
    let ready = status.is_some_and(|status| {
        status.phase.as_deref() == Some("Running")
            && status
                .conditions
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|condition| condition.type_ == "Ready" && condition.status == "True")
    });
    let mut images = BTreeMap::new();
    if let Some(spec) = pod.spec.as_ref() {
        for container in &spec.containers {
            if let Some(image) = container.image.as_ref() {
                images.insert(container.name.clone(), image.clone());
            }
        }
    }
    if let Some(status) = status {
        for container in status.container_statuses.as_deref().unwrap_or_default() {
            if !container.image.is_empty() {
                images.insert(container.name.clone(), container.image.clone());
            }
        }
    }
    let release = release_from_annotations(pod.metadata.annotations.as_ref());
    Some((
        name,
        PodSnapshot {
            ready,
            images,
            release,
        },
    ))
}

fn process_image(
    snapshots_available: bool,
    snap: Option<&PodSnapshot>,
    shard: &SymbolShard,
    deployment: &SymbolDeployment,
    symbol: &TradingSymbol,
    fallback: &str,
) -> String {
    if let Some(snap) = snap {
        let supervisor = shard.spec.packing.mode == crate::model::PackingMode::Supervisor;
        if supervisor {
            if let Some(image) = snap.images.get("supervisor") {
                return image.clone();
            }
        } else {
            let container = dns_label(&symbol.name);
            if let Some(image) = snap.images.get(&container) {
                return image.clone();
            }
        }
        if let Some(image) = snap.images.values().next() {
            return image.clone();
        }
        return deployment
            .spec
            .image
            .clone()
            .filter(|image| !image.trim().is_empty())
            .unwrap_or_else(|| shard.spec.image.clone());
    }
    if snapshots_available {
        return String::new();
    }
    if fallback.is_empty() {
        deployment
            .spec
            .image
            .clone()
            .filter(|image| !image.trim().is_empty())
            .unwrap_or_else(|| shard.spec.image.clone())
    } else {
        fallback.to_string()
    }
}

/// Observe one shard from Kubernetes pods + engine HTTP probes, falling back per-row to CR status.
pub async fn observe_shard(
    client: Option<&Client>,
    catalog: &Catalog,
    shard: &SymbolShard,
) -> LiveObservation<ShardObservation> {
    let status = status_shard_observation(catalog, shard);
    let Some(client) = client else {
        return LiveObservation {
            observation: status,
            origin: "catalog-status",
            warnings: Vec::new(),
        };
    };

    let mut warnings = Vec::new();
    let namespace = namespace_or_default(&shard.namespace);
    let workload = shard.workload_name();
    let mut snapshots: BTreeMap<String, PodSnapshot> = BTreeMap::new();
    let mut snapshots_available = false;
    let pod_api = Api::<Pod>::namespaced(client.clone(), namespace);
    match pod_api
        .list(&ListParams::default().labels(&format!("matching.io/cluster={workload}")))
        .await
    {
        Ok(list) => {
            snapshots_available = true;
            for pod in list.items {
                if let Some((name, snapshot)) = pod_snapshot(&pod) {
                    snapshots.insert(name, snapshot);
                }
            }
        }
        Err(error) => warnings.push(format!(
            "list pods for shard {} (workload {workload}): {error}",
            shard.name
        )),
    }

    struct Job {
        deployment_index: usize,
        deployment: SymbolDeployment,
        pod: u8,
    }
    let deployments: Vec<&SymbolDeployment> = catalog
        .shard_deployments(&shard.name)
        .into_iter()
        .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        .collect();
    let mut jobs = Vec::new();
    for (deployment_index, deployment) in deployments.iter().enumerate() {
        for pod in 0..shard.spec.replicas {
            // Only probe pods Kubernetes reports as running/Ready; a missing pod is already
            // represented as an unready process row from pod state/CR status.
            if snapshots_available {
                let pod_name = format!("{workload}-{pod}");
                if !snapshots
                    .get(&pod_name)
                    .is_some_and(|snapshot| snapshot.ready)
                {
                    continue;
                }
            }
            jobs.push(Job {
                deployment_index,
                deployment: (*deployment).clone(),
                pod,
            });
        }
    }
    let shard_clone = shard.clone();
    let http = probe_http();
    let results: Vec<(usize, PodObservation)> =
        futures::stream::iter(jobs.into_iter().map(|job| {
            let http = http.clone();
            let shard = shard_clone.clone();
            async move {
                let observation =
                    observe_pod(&http, &shard, &job.deployment, job.pod, PROBE_TIMEOUT).await;
                (job.deployment_index, observation)
            }
        }))
        .buffer_unordered(32)
        .collect()
        .await;

    let mut probed: Vec<Vec<PodObservation>> = vec![Vec::new(); deployments.len()];
    let mut probe_failures = 0usize;
    let mut any_probe_ok = false;
    for (deployment_index, observation) in results {
        if observation.error.is_some() {
            probe_failures += 1;
        } else {
            any_probe_ok = true;
        }
        probed[deployment_index].push(observation);
    }
    if probe_failures > 0 {
        warnings.push(format!(
            "live engine /health probe unavailable for {probe_failures} process(es) on shard {}; those rows fall back to CR status and pod state",
            shard.name
        ));
    }

    let mut processes = Vec::new();
    for (deployment_index, deployment) in deployments.iter().enumerate() {
        let Some(symbol) = catalog.symbols.get(&deployment.spec.symbol_ref) else {
            continue;
        };
        let desired_config = desired_symbol_config(symbol);
        let pod_rows = std::mem::take(&mut probed[deployment_index]);
        let deployment_obs =
            deployment_observation(shard, deployment, pod_rows, Some(&desired_config));
        let probes_ok = deployment_obs.pods.iter().any(|pod| pod.error.is_none());
        let desired_hash = desired_config_hash(deployment, symbol);
        for pod in 0..shard.spec.replicas {
            let fallback = status.process(&symbol.name, pod).cloned();
            let probe = deployment_obs.pods.iter().find(|row| row.pod == pod);
            let pod_name = format!("{workload}-{pod}");
            let snap = snapshots.get(&pod_name);
            let fallback_image = fallback
                .as_ref()
                .map(|row| row.image.as_str())
                .unwrap_or("");
            let image = process_image(
                snapshots_available,
                snap,
                shard,
                deployment,
                symbol,
                fallback_image,
            );
            let (ready, leader, bootstrapped, voters, config_hash) = match probe {
                Some(probe) if probe.error.is_none() => {
                    let bootstrapped = !probe.voters.is_empty() || probe.leader_id.is_some();
                    let voters: Vec<u8> = probe
                        .voters
                        .iter()
                        .filter(|id| **id <= u8::MAX as u64)
                        .map(|id| *id as u8)
                        .collect();
                    let config_hash = if probe.symbol_config.as_ref() == Some(&desired_config) {
                        desired_hash.clone()
                    } else if let Some(observed) = &probe.symbol_config {
                        crate::model::fingerprint(observed)
                    } else {
                        String::new()
                    };
                    let leader = if probes_ok {
                        deployment_obs.leader_pod == Some(pod)
                    } else {
                        fallback.as_ref().is_some_and(|row| row.leader)
                    };
                    (
                        probe.ready && probe.healthy,
                        leader,
                        bootstrapped,
                        voters,
                        config_hash,
                    )
                }
                _ => {
                    let fallback = fallback.clone().unwrap_or_else(|| ProcessObservation {
                        symbol: symbol.name.clone(),
                        deployment: deployment.name.clone(),
                        pod,
                        ready: false,
                        leader: false,
                        bootstrapped: false,
                        voters: Vec::new(),
                        config_hash: String::new(),
                        image: image.clone(),
                        applied_index: None,
                        release: None,
                    });
                    let pod_ready = if snapshots_available {
                        snap.is_some_and(|snapshot| snapshot.ready)
                    } else {
                        true
                    };
                    let ready = fallback.ready && pod_ready;
                    let leader = if probes_ok {
                        deployment_obs.leader_pod == Some(pod)
                    } else {
                        fallback.leader
                    };
                    (
                        ready,
                        leader,
                        fallback.bootstrapped,
                        fallback.voters.clone(),
                        fallback.config_hash.clone(),
                    )
                }
            };
            let release = snap.and_then(|snapshot| snapshot.release.clone());
            processes.push(ProcessObservation {
                symbol: symbol.name.clone(),
                deployment: deployment.name.clone(),
                pod,
                ready,
                leader,
                bootstrapped,
                voters,
                config_hash,
                image,
                applied_index: probe
                    .and_then(|row| row.applied_index)
                    .or_else(|| fallback.as_ref().and_then(|row| row.applied_index)),
                release,
            });
        }
    }
    let origin = if snapshots_available || any_probe_ok {
        "kubernetes"
    } else {
        "catalog-status"
    };
    LiveObservation {
        observation: ShardObservation {
            shard: shard.name.clone(),
            processes,
            last_backup_at: None,
            now: now_epoch(),
        },
        origin,
        warnings,
    }
}

/// Namespace for a market-data service (explicit namespace, cell namespace, then default).
pub fn market_data_namespace(catalog: &Catalog, service: &MarketDataService) -> String {
    if !service.namespace.trim().is_empty() {
        return service.namespace.clone();
    }
    catalog
        .cells
        .get(&service.spec.cell)
        .map(|cell| cell.namespace.clone())
        .filter(|namespace| !namespace.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string())
}

/// In-cluster Service URL for a market-data service's HTTP endpoints.
pub fn market_data_base_url(catalog: &Catalog, service: &MarketDataService) -> String {
    format!(
        "http://{}.{}.svc.cluster.local:{}",
        service.name,
        market_data_namespace(catalog, service),
        service.spec.websocket.port
    )
}

fn status_market_data_observation(
    _catalog: &Catalog,
    service: &MarketDataService,
) -> MarketDataObservation {
    let status = &service.status;
    let deployment_exists = matches!(
        status.phase,
        Phase::Ready | Phase::Progressing | Phase::Degraded | Phase::Failed
    ) || status.replicas > 0
        || status.ready_replicas > 0
        || !status.symbols.is_empty();
    let symbols = status.symbols.clone();
    let feed_ready = !symbols.is_empty() && symbols.iter().all(|symbol| symbol.ready);
    MarketDataObservation {
        service: service.name.clone(),
        cell: service.spec.cell.clone(),
        image: if deployment_exists {
            service.spec.image.clone()
        } else {
            String::new()
        },
        release: deployment_exists.then(|| service.spec.release.clone()),
        replicas: status.replicas,
        ready_replicas: status.ready_replicas,
        updated_replicas: status.replicas,
        available: status.ready_replicas > 0 || status.phase == Phase::Ready,
        deployment_exists,
        paused: service.spec.paused,
        symbols,
        feed_ready,
        hpa_min_replicas: None,
        hpa_max_replicas: None,
        message: status.message.clone(),
        error: None,
        now: now_epoch(),
    }
}

fn market_data_synthetic_names(service: &MarketDataService) -> BTreeSet<String> {
    let mut names = BTreeSet::from([
        "!index".to_string(),
        "!optionsymbol".to_string(),
        "!miniticker".to_string(),
        "!ticker".to_string(),
    ]);
    if let Some(options) = &service.spec.options_mark {
        let underlying = options.underlying.trim().to_ascii_lowercase();
        if !underlying.is_empty() {
            names.insert(underlying);
        }
    }
    names
}

async fn fetch_json(url: &str) -> Result<Value, String> {
    let response = probe_http()
        .get(url)
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    let body = response
        .text()
        .await
        .map_err(|error| format!("{url}: {error}"))?;
    serde_json::from_str(&body).map_err(|error| format!("{url}: invalid JSON: {error}"))
}

fn ready_symbol_ready(entry: &Value) -> bool {
    let quarantined = entry.get("quarantined").and_then(Value::as_bool) == Some(true)
        || entry.get("semantic_error").is_some_and(Value::is_string)
        || entry.get("state").and_then(Value::as_str) == Some("quarantined");
    if quarantined {
        return false;
    }
    if entry.get("discovered").and_then(Value::as_bool) == Some(true) {
        entry.get("state").and_then(Value::as_str) == Some("ready")
    } else {
        entry.get("ready").and_then(Value::as_bool) == Some(true)
            || entry.get("state").and_then(Value::as_str) == Some("ready")
    }
}

fn core_market_data_symbols(
    catalog: &Catalog,
    service: &MarketDataService,
    ready: Option<&Value>,
    discovery: Option<&Value>,
) -> Vec<String> {
    let synthetic = market_data_synthetic_names(service);
    if service.spec.discovery.k8s {
        let mut names = BTreeSet::new();
        for source in [ready, discovery].into_iter().flatten() {
            if let Some(symbols) = source.get("symbols").and_then(Value::as_object) {
                for name in symbols.keys() {
                    if !name.starts_with('!') && !synthetic.contains(&name.to_ascii_lowercase()) {
                        names.insert(name.clone());
                    }
                }
            }
        }
        if !names.is_empty() {
            return names.into_iter().collect();
        }
        let from_status: Vec<String> = service
            .status
            .symbols
            .iter()
            .filter(|symbol| {
                !symbol.name.starts_with('!')
                    && !synthetic.contains(&symbol.name.to_ascii_lowercase())
            })
            .map(|symbol| symbol.name.clone())
            .collect();
        if !from_status.is_empty() {
            return from_status;
        }
    }
    catalog.market_data_symbols(service)
}

fn live_market_data_symbols(
    catalog: &Catalog,
    service: &MarketDataService,
    ready: &Value,
    metrics: Option<&Value>,
    discovery: Option<&Value>,
    now_ms: u64,
) -> Option<Vec<MarketDataSymbolStatus>> {
    let ready_map = ready.get("symbols")?.as_object()?;
    let names = core_market_data_symbols(catalog, service, Some(ready), discovery);
    let status_by_name: BTreeMap<&str, &MarketDataSymbolStatus> = service
        .status
        .symbols
        .iter()
        .map(|symbol| (symbol.name.as_str(), symbol))
        .collect();
    let mut symbols = Vec::with_capacity(names.len());
    for name in names {
        let entry = ready_map.get(&name);
        let fallback = status_by_name.get(name.as_str()).copied();
        let ready_flag = entry.is_some_and(ready_symbol_ready);
        let last_ts = entry
            .and_then(|entry| entry.get("last_ts_ms"))
            .and_then(Value::as_u64)
            .or_else(|| {
                metrics
                    .and_then(|value| value.get("symbols"))
                    .and_then(Value::as_object)
                    .and_then(|symbols| symbols.get(&name))
                    .and_then(|entry| entry.get("last_ts_ms"))
                    .and_then(Value::as_u64)
            });
        let age = last_ts
            .filter(|ts| *ts > 0)
            .map(|ts| now_ms.saturating_sub(ts))
            .or_else(|| fallback.map(|symbol| symbol.last_frame_age_ms))
            .unwrap_or(0);
        let subscribers = metrics
            .and_then(|value| value.get("symbols"))
            .and_then(Value::as_object)
            .and_then(|symbols| symbols.get(&name))
            .and_then(|entry| entry.get("subscribers"))
            .and_then(Value::as_u64)
            .or_else(|| {
                entry
                    .and_then(|entry| entry.get("subscribers"))
                    .and_then(Value::as_u64)
            })
            .or_else(|| fallback.map(|symbol| symbol.subscribers))
            .unwrap_or(0);
        let drops = metrics
            .and_then(|value| value.get("gaps"))
            .and_then(Value::as_u64)
            .or_else(|| fallback.map(|symbol| symbol.drops))
            .unwrap_or(0);
        symbols.push(MarketDataSymbolStatus {
            name,
            ready: ready_flag,
            feed_lag: age,
            last_frame_age_ms: age,
            subscribers,
            drops,
        });
    }
    Some(symbols)
}

fn summarize_unready(symbols: &[MarketDataSymbolStatus], limit: usize) -> String {
    let unready: Vec<&str> = symbols
        .iter()
        .filter(|symbol| !symbol.ready)
        .map(|symbol| symbol.name.as_str())
        .collect();
    if unready.is_empty() {
        return "no symbol reported ready".to_string();
    }
    if unready.len() <= limit {
        unready.join(", ")
    } else {
        format!(
            "{} (+{} more)",
            unready[..limit].join(", "),
            unready.len() - limit
        )
    }
}

/// Observe one market-data service from its Deployment/pods and live `/ready` + `/metrics` +
/// `/discovery/status` endpoints, falling back to CR status when a probe is unavailable.
pub async fn observe_market_data(
    client: Option<&Client>,
    catalog: &Catalog,
    service: &MarketDataService,
) -> LiveObservation<MarketDataObservation> {
    let status_obs = status_market_data_observation(catalog, service);
    let Some(client) = client else {
        return LiveObservation {
            observation: status_obs,
            origin: "catalog-status",
            warnings: Vec::new(),
        };
    };

    let mut warnings = Vec::new();
    let mut live_used = false;
    let namespace = market_data_namespace(catalog, service);
    let mut observation = status_obs;
    observation.service = service.name.clone();
    observation.cell = service.spec.cell.clone();
    observation.paused = service.spec.paused;
    observation.now = now_epoch();
    // Reset fields that will be filled from the Deployment/pods/probes; keep CR status symbols as
    // the fallback until the live `/ready` response replaces them.
    observation.message.clear();
    observation.error = None;

    let deployment_api = Api::<Deployment>::namespaced(client.clone(), &namespace);
    match deployment_api.get(&service.name).await {
        Ok(deployment) => {
            live_used = true;
            observation.deployment_exists = true;
            if let Some(status) = deployment.status.as_ref() {
                observation.replicas = status.replicas.unwrap_or(0).max(0) as u16;
                observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
                observation.updated_replicas = status.updated_replicas.unwrap_or(0).max(0) as u16;
                observation.available = status
                    .conditions
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|condition| {
                        condition.type_.as_deref() == Some("Available")
                            && condition.status.as_deref() == Some("True")
                    });
            }
            let template = &deployment.spec.template;
            if observation.release.is_none() {
                observation.release = template
                    .metadata
                    .as_ref()
                    .and_then(|metadata| release_from_annotations(metadata.annotations.as_ref()));
            }
            if observation.image.is_empty() {
                observation.image = template
                    .spec
                    .as_ref()
                    .and_then(|spec| spec.containers.first())
                    .and_then(|container| container.image.clone())
                    .unwrap_or_default();
            }
        }
        Err(kube::Error::Api(error)) if error.code == 404 => {
            observation.deployment_exists = false;
            observation.replicas = 0;
            observation.ready_replicas = 0;
            observation.available = false;
            observation.image.clear();
            observation.release = None;
            observation.message = "Deployment has not been created yet".to_string();
        }
        Err(error) => {
            let message = format!("get Deployment {namespace}/{}: {error}", service.name);
            observation.error = Some(message.clone());
            warnings.push(message);
        }
    }

    let mut running_pods = 0u16;
    let pod_api = Api::<Pod>::namespaced(client.clone(), &namespace);
    match pod_api
        .list(&ListParams::default().labels(&format!("{MARKET_DATA_LABEL}={}", service.name)))
        .await
    {
        Ok(list) => {
            live_used = true;
            for pod in list.items {
                let status = pod.status.as_ref();
                let running = status.is_some_and(|status| {
                    status.pod_ip.as_ref().is_some_and(|ip| !ip.is_empty())
                        && status.phase.as_deref() == Some("Running")
                });
                if !running {
                    continue;
                }
                running_pods = running_pods.saturating_add(1);
                if let Some(status) = status {
                    if let Some(container) =
                        status.container_statuses.as_deref().and_then(|statuses| {
                            statuses
                                .iter()
                                .find(|container| !container.image.is_empty())
                        })
                    {
                        observation.image = container.image.clone();
                    } else if let Some(spec) = pod.spec.as_ref()
                        && let Some(image) = spec
                            .containers
                            .first()
                            .and_then(|container| container.image.clone())
                    {
                        observation.image = image;
                    }
                }
                if let Some(release) = release_from_annotations(pod.metadata.annotations.as_ref()) {
                    observation.release = Some(release);
                }
            }
        }
        Err(error) => warnings.push(format!(
            "list market-data pods for {} in {namespace}: {error}",
            service.name
        )),
    }
    if running_pods == 0 && !observation.deployment_exists {
        observation.symbols = Vec::new();
        observation.feed_ready = false;
        if service.spec.paused {
            observation.message = "paused by spec".to_string();
        } else if observation.message.is_empty() {
            observation.message = "Deployment has not been created yet".to_string();
        }
        return LiveObservation {
            observation,
            origin: if live_used {
                "kubernetes"
            } else {
                "catalog-status"
            },
            warnings,
        };
    }

    let base = market_data_base_url(catalog, service);
    let ready_url = format!("{base}/ready");
    let metrics_url = format!("{base}/metrics");
    let discovery_url = format!("{base}/discovery/status");
    let (ready, metrics, discovery) = tokio::join!(
        fetch_json(&ready_url),
        fetch_json(&metrics_url),
        fetch_json(&discovery_url),
    );
    match &ready {
        Ok(value) => {
            if let Some(symbols) = live_market_data_symbols(
                catalog,
                service,
                value,
                metrics.as_ref().ok(),
                discovery.as_ref().ok(),
                now_ms(),
            ) {
                observation.symbols = symbols;
                observation.feed_ready =
                    !observation.symbols.is_empty() && observation.symbols.iter().all(|s| s.ready);
                live_used = true;
            } else {
                warnings.push(format!(
                    "live /ready response for {} has no symbols map",
                    service.name
                ));
            }
        }
        Err(error) => warnings.push(format!("live /ready probe failed: {error}")),
    }
    if let Err(error) = &metrics {
        warnings.push(format!("live /metrics probe failed: {error}"));
    }
    if service.spec.discovery.k8s
        && let Err(error) = &discovery
    {
        warnings.push(format!("live /discovery/status probe failed: {error}"));
    }
    if ready.is_err() {
        observation.feed_ready = !observation.symbols.is_empty()
            && observation.symbols.iter().all(|symbol| symbol.ready);
    }
    if service.spec.paused {
        observation.message = "paused by spec".to_string();
    } else if observation.feed_ready {
        observation.message.clear();
    } else if !service.status.message.is_empty() && ready.is_err() {
        observation.message = service.status.message.clone();
    } else {
        observation.message = format!(
            "feed not ready: {}",
            summarize_unready(&observation.symbols, 12)
        );
    }
    LiveObservation {
        observation,
        origin: if live_used {
            "kubernetes"
        } else {
            "catalog-status"
        },
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ShardStatus;
    use crate::store::demo_catalog;

    fn market_data_with_symbols(count: usize) -> (Catalog, MarketDataService) {
        let catalog = demo_catalog();
        let cell = catalog.cells.keys().next().cloned().unwrap_or_default();
        let symbols: Vec<MarketDataSymbolStatus> = (0..count)
            .map(|index| MarketDataSymbolStatus {
                name: format!("sym-{index}"),
                ready: index < count.saturating_sub(2),
                last_frame_age_ms: 1_000,
                subscribers: 1,
                ..MarketDataSymbolStatus::default()
            })
            .collect();
        let service: MarketDataService = serde_json::from_value(serde_json::json!({
            "name": "dynamic-marketdata",
            "namespace": "match-eu-1",
            "spec": {
                "cell": cell,
                "image": "registry.example.com/matchengine-marketdata@sha256:abc",
                "discovery": { "k8s": true }
            },
            "status": {
                "phase": "Degraded",
                "replicas": 2,
                "readyReplicas": 2,
                "symbols": symbols,
                "message": "feed not ready"
            }
        }))
        .unwrap();
        (catalog, service)
    }

    #[test]
    fn status_market_data_observation_keeps_dynamic_symbol_count() {
        let (catalog, service) = market_data_with_symbols(148);
        let observation = status_market_data_observation(&catalog, &service);
        assert!(observation.deployment_exists);
        assert_eq!(observation.replicas, 2);
        assert_eq!(observation.symbols.len(), 148);
        assert!(!observation.feed_ready);
        assert_eq!(
            observation
                .symbols
                .iter()
                .filter(|symbol| symbol.ready)
                .count(),
            146
        );
    }

    #[test]
    fn live_ready_map_excludes_synthetic_streams_and_marks_quarantine_unready() {
        let (catalog, service) = market_data_with_symbols(0);
        let mut service = service;
        service.spec.options_mark = Some(
            serde_json::from_value(serde_json::json!({
                "underlying": "QQQ",
                "underlyingId": 1
            }))
            .unwrap(),
        );
        let ready = serde_json::json!({
            "symbols": {
                "!index": { "ready": true },
                "qqq": { "ready": true },
                "eurusd": { "ready": true, "discovered": true, "state": "ready", "last_ts_ms": 1_000_000 },
                "btcusdt-perp": {
                    "ready": true,
                    "discovered": true,
                    "state": "ready",
                    "quarantined": true,
                    "quarantine_reason": "history unavailable",
                    "last_ts_ms": 1_000_000
                }
            }
        });
        let metrics = serde_json::json!({
            "symbols": {
                "eurusd": { "subscribers": 7, "last_ts_ms": 1_000_500 },
                "btcusdt-perp": { "subscribers": 2 }
            },
            "gaps": 3
        });
        let symbols =
            live_market_data_symbols(&catalog, &service, &ready, Some(&metrics), None, 2_000_000)
                .unwrap();
        assert_eq!(symbols.len(), 2, "{symbols:?}");
        let eurusd = symbols.iter().find(|s| s.name == "eurusd").unwrap();
        assert!(eurusd.ready);
        assert_eq!(eurusd.last_frame_age_ms, 1_000_000);
        assert_eq!(eurusd.subscribers, 7);
        assert_eq!(eurusd.drops, 3);
        let perp = symbols.iter().find(|s| s.name == "btcusdt-perp").unwrap();
        assert!(!perp.ready);
        assert_eq!(perp.subscribers, 2);
    }

    #[test]
    fn status_shard_observation_is_conservative_without_configured_status() {
        let catalog = demo_catalog();
        let shard = catalog.shards.get("fx-eu-01").unwrap();
        let observation = status_shard_observation(&catalog, shard);
        assert!(!observation.processes.is_empty());
        assert!(observation.processes.iter().all(|row| !row.bootstrapped));
        assert!(
            observation
                .processes
                .iter()
                .all(|row| row.voters.is_empty())
        );

        let mut ready = catalog.clone();
        let deployments = ready.shard_deployments("fx-eu-01");
        let replicas = ready.shards.get("fx-eu-01").unwrap().spec.replicas;
        let symbols = deployments
            .iter()
            .map(|deployment| ShardSymbolStatus {
                name: deployment.spec.symbol_ref.clone(),
                deployment_ref: deployment.name.clone(),
                generation: 1,
                slot: deployment.spec.placement.slot,
                http_port: deployment.spec.placement.http_port,
                leader_pod: Some("fx-eu-01-0".to_string()),
                leader_addr: None,
                ready: true,
                applied_index: Some(10),
                lag: None,
                config_hash: String::new(),
            })
            .collect();
        let shard = ready.shards.get_mut("fx-eu-01").unwrap();
        shard.status = ShardStatus {
            phase: Phase::Ready,
            symbols,
            nodes: (0..replicas)
                .map(|id| crate::model::ShardNodeStatus {
                    name: format!("fx-eu-01-{id}"),
                    id,
                    ready: true,
                    processes: 2,
                })
                .collect(),
            ..Default::default()
        };
        let shard = ready.shards.get("fx-eu-01").unwrap();
        let observation = status_shard_observation(&ready, shard);
        assert!(
            observation
                .processes
                .iter()
                .all(|row| row.bootstrapped && !row.voters.is_empty())
        );
    }
}
