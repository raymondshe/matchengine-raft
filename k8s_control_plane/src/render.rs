//! Deterministic rendering of a shard's Kubernetes objects.
//!
//! The output is a JSON object list (valid for `kubectl apply -f <file>` as a `List`). It is a
//! pure function of the catalog so the GUI, the CLI and the future operator all render the same
//! manifests.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bundle::ShardBundle;
use crate::error::ApiError;
use crate::feed;
use crate::model::{
    Cell, DELIVERY_MARK_PORT, DeliveryContractSpec, DeliveryContractStatus, DeliveryLedgerService,
    DeploymentState, LedgerService, LiveContract, LiveProduct, MarketDataService,
    MarketDataTransportMode, OptionContractBinding, OptionExpiry, OptionLedgerService,
    OptionSeries, OptionUnderlying, OptionWorkerMode, OptionsRiskPolicy, OrderSystem,
    OrderSystemProduct, PERP_MARK_PORT, PackingMode, PerpLedgerService, Phase, RAFT_PORT_OFFSET,
    Resources, ShardClass, SymbolDeployment, SymbolShard, TradingSymbol, TradingTerminal,
    aeron_channel_endpoint, dns_label, fingerprint, is_multicast_ipv4, option_expiry_phase,
    perp_mark_service_name, perp_mark_service_url, perp_worker_name, port_name,
};
use crate::store::Catalog;
use crate::validate::validate_bundle;

pub const MANAGED_BY: &str = "match-engine-operator";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Production,
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderOptions {
    #[serde(default)]
    pub profile: Profile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_pull_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_root: Option<bool>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            profile: Profile::Production,
            namespace: None,
            image_pull_policy: None,
            storage_class: None,
            replicas: None,
            non_root: None,
        }
    }
}

struct Ctx<'a> {
    shard: &'a SymbolShard,
    cell: &'a Cell,
    deployments: Vec<(&'a SymbolDeployment, &'a TradingSymbol)>,
    /// Engine-side market-data egress derived from a matching `MarketDataService`.
    market_data: BTreeMap<String, MarketDataEgress>,
    /// Minimum `listing.retention.keepDataDays` across option cells on this
    /// shard; `0` disables supervisor data-directory pruning.
    data_retention_days: u32,
    opts: &'a RenderOptions,
    namespace: String,
}

#[derive(Debug, Clone)]
struct MarketDataEgress {
    mode: MarketDataTransportMode,
    channel: Option<String>,
    nats_url: Option<String>,
    nats_subject_prefix: Option<String>,
    stream_base: u16,
}

impl<'a> Ctx<'a> {
    fn local(&self) -> bool {
        self.opts.profile == Profile::Local
    }

    /// Kubernetes workload name; a renamed catalog shard can pin the previous
    /// workload so its StatefulSet, Services, PVCs and pod DNS are adopted
    /// rather than recreated.
    fn workload(&self) -> &str {
        self.shard.workload_name()
    }

    fn replicas(&self) -> u8 {
        if self.shard.spec.paused && self.deployments.is_empty() {
            // A paused template keeps its spec for future per-expiry clones but
            // must not keep empty supervisor pods running. A paused shard with
            // deployments keeps its configured replica count; `paused` only
            // suppresses the rollout in that case.
            0
        } else {
            self.opts.replicas.unwrap_or(self.shard.spec.replicas)
        }
    }

    fn non_root(&self) -> bool {
        self.opts.non_root.unwrap_or(true)
    }

    fn supervisor(&self) -> bool {
        self.shard.spec.packing.mode == PackingMode::Supervisor
    }

    /// Whether any symbol in this shard publishes through Aeron and therefore
    /// needs the in-memory media-driver volume.
    fn uses_aeron(&self) -> bool {
        self.market_data
            .values()
            .any(|egress| egress.mode == MarketDataTransportMode::Multicast)
    }

    fn storage_class(&self) -> String {
        self.opts
            .storage_class
            .clone()
            .unwrap_or_else(|| self.shard.spec.storage.class_name.clone())
    }

    fn image_pull_policy(&self) -> String {
        self.opts
            .image_pull_policy
            .clone()
            .unwrap_or_else(|| "IfNotPresent".to_string())
    }

    fn http_range(&self) -> (u16, u16) {
        let base = self.shard.spec.network.http_base_port;
        let last = base.saturating_add(
            self.shard
                .spec
                .packing
                .max_processes_per_pod
                .saturating_sub(1),
        );
        (base, last)
    }

    fn raft_range(&self) -> (u16, u16) {
        let (base, last) = self.http_range();
        (
            base.saturating_add(RAFT_PORT_OFFSET),
            last.saturating_add(RAFT_PORT_OFFSET),
        )
    }

    fn labels(&self) -> BTreeMap<String, String> {
        let mut labels = BTreeMap::new();
        labels.insert(
            "app.kubernetes.io/name".to_string(),
            "match-engine".to_string(),
        );
        labels.insert(
            "app.kubernetes.io/instance".to_string(),
            self.workload().to_string(),
        );
        labels.insert(
            "app.kubernetes.io/managed-by".to_string(),
            MANAGED_BY.to_string(),
        );
        labels.insert("matching.io/shard".to_string(), self.workload().to_string());
        labels.insert(
            "matching.io/cluster".to_string(),
            self.workload().to_string(),
        );
        labels.insert("matching.io/cell".to_string(), self.shard.spec.cell.clone());
        labels.insert(
            "matching.io/cluster-id".to_string(),
            self.cell.spec.cluster_id.clone(),
        );
        labels.insert(
            "matching.io/environment".to_string(),
            self.shard.spec.environment.clone(),
        );
        labels
    }

    fn selector_labels(&self) -> BTreeMap<String, String> {
        let mut labels = BTreeMap::new();
        labels.insert(
            "app.kubernetes.io/name".to_string(),
            "match-engine".to_string(),
        );
        labels.insert(
            "matching.io/cluster".to_string(),
            self.workload().to_string(),
        );
        labels
    }

    fn image(&self, deployment: &SymbolDeployment) -> String {
        deployment
            .spec
            .image
            .clone()
            .unwrap_or_else(|| self.shard.spec.image.clone())
    }

    fn resources(&self, deployment: &SymbolDeployment) -> Resources {
        deployment
            .spec
            .resources
            .clone()
            .unwrap_or_else(|| self.shard.spec.default_process_resources.clone())
    }
}

fn labels_value(labels: &BTreeMap<String, String>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in labels {
        map.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

fn metadata(ctx: &Ctx<'_>, name: &str, labels: &BTreeMap<String, String>) -> Value {
    json!({
        "name": name,
        "namespace": ctx.namespace,
        "labels": labels_value(labels),
    })
}

/// Stable ClusterIP Service for one contract child in a supervisor shard.
///
/// A dedicated shard has a single leader Service. A supervisor shard can host
/// many contracts, each on its own child port, so every contract gets a stable
/// Service that selects all shard pods and exposes that child's HTTP and Raft
/// ports. Clients can start at any pod; the engine's `leader-addr` metadata
/// moves writes to the contract leader.
fn slot_service_name(shard_name: &str, slot: u16) -> String {
    format!("{shard_name}-slot-{slot}")
}

fn slot_service_addr(shard_name: &str, slot: u16, namespace: &str, http_port: u16) -> String {
    format!(
        "{}.{}.svc.cluster.local:{http_port}",
        slot_service_name(shard_name, slot),
        namespace
    )
}

/// Render every object for one shard. Returns 422 with the validation report when the catalog
/// cannot produce a safe manifest set.
pub fn render_shard(
    catalog: &Catalog,
    shard_name: &str,
    opts: &RenderOptions,
) -> Result<Vec<Value>, ApiError> {
    let shard = catalog.shards.get(shard_name).ok_or_else(|| {
        ApiError::not_found("shard_not_found", format!("unknown shard {shard_name}"))
    })?;
    let cell = catalog.cells.get(&shard.spec.cell).ok_or_else(|| {
        ApiError::unprocessable(crate::validate::Report {
            errors: vec![crate::validate::Issue {
                severity: crate::validate::Severity::Error,
                code: "cell_missing".to_string(),
                object: shard.name.clone(),
                message: format!("cell {} is not registered", shard.spec.cell),
                field: Some("spec.cell".to_string()),
            }],
            warnings: Vec::new(),
        })
    })?;

    let deployments: Vec<&SymbolDeployment> = catalog
        .shard_deployments(&shard.name)
        .into_iter()
        .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        .collect();
    let empty = deployments.is_empty();
    let supervisor = shard.spec.packing.mode == PackingMode::Supervisor;
    let mut symbols = Vec::new();
    let mut bound_deployments = Vec::new();
    let mut routes = Vec::new();
    for deployment in &deployments {
        let symbol = catalog
            .symbols
            .get(&deployment.spec.symbol_ref)
            .ok_or_else(|| {
                ApiError::unprocessable(crate::validate::Report {
                    errors: vec![crate::validate::Issue {
                        severity: crate::validate::Severity::Error,
                        code: "symbol_missing".to_string(),
                        object: deployment.name.clone(),
                        message: format!("unknown symbol {}", deployment.spec.symbol_ref),
                        field: Some("spec.symbolRef".to_string()),
                    }],
                    warnings: Vec::new(),
                })
            })?;
        if let Some(route) = catalog.route_for_symbol(&symbol.name)
            && deployments
                .iter()
                .any(|deployment| deployment.name == route.spec.active_deployment_ref)
        {
            routes.push(route.clone());
        }
        symbols.push(symbol.clone());
        bound_deployments.push((*deployment).clone());
    }
    let bundle = ShardBundle {
        cell: cell.clone(),
        shard: shard.clone(),
        symbols,
        deployments: bound_deployments,
        routes,
    };
    let report = validate_bundle(&bundle);
    if !report.is_ok() {
        return Err(ApiError::unprocessable(report));
    }

    // Engine-side egress uses the shared feed derivation
    // (`crate::feed::symbol_feed`): a declared feed group wins over a
    // shard-pinned prefix, and a discovery-only service then gives each symbol
    // its own subject prefix. The same derivation builds the
    // `MarketDataRegistration` and the `LiveContract.feed` block.
    let mut market_data: BTreeMap<String, MarketDataEgress> = BTreeMap::new();
    for deployment in &bundle.deployments {
        let symbol = &deployment.spec.symbol_ref;
        let Some(found) = feed::symbol_feed(catalog, shard, symbol, deployment.spec.placement.slot)
        else {
            continue;
        };
        market_data.insert(
            symbol.clone(),
            MarketDataEgress {
                mode: found.mode,
                channel: found.channel,
                nats_url: found.nats_url,
                nats_subject_prefix: found.subject_prefix,
                stream_base: found.stream_base,
            },
        );
    }
    // The supervisor prunes retired engine data directories after the shortest
    // retention requested by any option cell placed on this shard (#56/D3).
    let data_retention_days = catalog
        .option_ledger_services
        .values()
        .filter_map(|service| {
            service
                .spec
                .listing
                .as_ref()
                .filter(|listing| {
                    // Ownership is determined by the listing policy, not by
                    // `listing.enabled`: enabling or disabling the planner (or
                    // dry-run) must not add/remove `--data-retention-days` and
                    // roll the long-lived engine shard.
                    listing.placement.shard == shard.name
                        || listing.placement.template_shard_name() == shard.name
                        || catalog
                            .shard_deployments(&shard.name)
                            .iter()
                            .any(|deployment| {
                                catalog
                                    .option_series
                                    .get(&deployment.spec.symbol_ref)
                                    .is_some_and(|series| {
                                        series.spec.underlying == listing.underlying
                                    })
                            })
                })
                .map(|listing| listing.retention.keep_data_days)
        })
        .min()
        .unwrap_or(0);
    let ctx = Ctx {
        shard,
        cell,
        deployments: bundle
            .deployments
            .iter()
            .filter_map(|deployment| {
                bundle
                    .symbols
                    .iter()
                    .find(|s| s.name == deployment.spec.symbol_ref)
                    .map(|symbol| (deployment, symbol))
            })
            .collect(),
        market_data,
        data_retention_days,
        opts,
        namespace: opts
            .namespace
            .clone()
            .unwrap_or_else(|| shard.namespace.clone()),
    };

    let mut objects = vec![config_map(&ctx)];
    if !empty {
        objects.push(headless_service(&ctx));
        objects.push(metrics_service(&ctx));
        if shard.spec.class == ShardClass::Dedicated && ctx.deployments.len() == 1 {
            objects.push(leader_service(&ctx));
        }
        if supervisor {
            for (deployment, _) in &ctx.deployments {
                objects.push(slot_service(&ctx, deployment));
            }
        }
    }
    objects.push(pod_disruption_budget(&ctx));
    objects.push(network_policy(&ctx));
    // A reserved shard (containers or supervisor) has no StatefulSet/pods/PVCs
    // until its first active deployment. Supervisor mode still keeps its pod
    // template stable once materialized.
    if !empty {
        objects.push(stateful_set(&ctx));
    }
    objects.extend(market_data_registrations(catalog, &ctx));
    Ok(objects)
}

/// One `MarketDataRegistration` per active spot/perp engine on the shard.
///
/// The engine publisher args, the `LiveContract.feed` projection and this CR
/// all use [`crate::feed::symbol_feed`], so the market-data service subscribes
/// to exactly the subject/stream range the engine publishes. Options are
/// registered by the options-ledger renderer instead (per contract, not per
/// shard deployment).
fn market_data_registrations(catalog: &Catalog, ctx: &Ctx<'_>) -> Vec<Value> {
    let mut objects = Vec::new();
    for (deployment, symbol) in &ctx.deployments {
        if crate::billboard::active_deployment(catalog, &symbol.name)
            .is_none_or(|active| active.name != deployment.name)
        {
            continue;
        }
        let product = feed::product_for_symbol(catalog, &symbol.name);
        if product == LiveProduct::Option {
            continue;
        }
        let Some(found) = feed::symbol_feed(
            catalog,
            ctx.shard,
            &symbol.name,
            deployment.spec.placement.slot,
        ) else {
            continue;
        };
        let name = feed::registration_name(product, &symbol.name);
        let mut labels = ctx.labels();
        labels.insert(
            "matching.io/product".to_string(),
            product.as_str().to_string(),
        );
        let mut feed_spec = json!({
            "transport": found.transport_label(),
            "stream_base": found.stream_base,
            "wire_version": ctx.shard.spec.release.wire_version.min(u16::from(u8::MAX)) as u8,
            "snapshot_every_ms": 5000,
        });
        if let Some(prefix) = &found.subject_prefix {
            feed_spec["subject_prefix"] = json!(prefix);
        }
        if let Some(channel) = &found.channel {
            feed_spec["channel"] = json!(channel);
        }
        let http_addr = if ctx.supervisor() {
            format!(
                "{}-slot-{}.{}.svc.cluster.local:{}",
                ctx.workload(),
                deployment.spec.placement.slot,
                ctx.namespace,
                deployment.spec.placement.http_port
            )
        } else {
            format!(
                "{}-leader.{}.svc.cluster.local:{}",
                ctx.workload(),
                ctx.namespace,
                deployment.spec.placement.http_port
            )
        };
        let release = ctx.image(deployment);
        objects.push(json!({
            "apiVersion": "matching.io/v1",
            "kind": "MarketDataRegistration",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels_value(&labels),
            },
            "spec": {
                "schema": 1,
                "kind": "register",
                "registration_id": name,
                "generation": symbol.spec.generation.max(1),
                "cell": ctx.shard.spec.cell,
                "family": symbol.name,
                "product": product.as_str(),
                "symbol": symbol.name,
                "symbol_id": symbol.spec.symbol_id,
                // Canonical feed/API identity metadata (#63g).
                "target_id": symbol.name,
                "market_data_symbol": symbol.name,
                "api_symbol": symbol.name.to_ascii_uppercase(),
                "base_asset": symbol.spec.base.code,
                "quote_asset": symbol.spec.quote.code,
                "price_decimals": symbol.spec.price_decimals,
                "price_tick": symbol.spec.price_tick,
                "quantity_decimals": crate::validate::decimal_places(&symbol.spec.base_lot).unwrap_or(0),
                "quantity_step": symbol.spec.base_lot,
                "quote_decimals": symbol.spec.quote.decimals,
                "feed": feed_spec,
                "engine": {
                    "engine_id": deployment.name,
                    "http_addr": http_addr,
                    "release": release,
                },
                "heartbeat_ms": 1000,
                "started_at_ms": 0,
            },
        }));
    }
    objects
}

/// Wrap rendered objects in a `v1/List` so `kubectl apply -f` works on one file.
pub fn as_list(items: Vec<Value>) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": items,
    })
}

fn config_map(ctx: &Ctx<'_>) -> Value {
    let slots: Vec<Value> = ctx
        .deployments
        .iter()
        .map(|(deployment, symbol)| {
            json!({
                "name": symbol.name,
                "deploymentRef": deployment.name,
                "slot": deployment.spec.placement.slot,
                "httpPort": deployment.spec.placement.http_port,
                "raftPort": deployment.spec.placement.raft_port(),
            })
        })
        .collect();
    let body = serde_json::to_string_pretty(&json!({
        "shard": ctx.workload(),
        "cell": ctx.shard.spec.cell,
        "processes": slots,
    }))
    .unwrap_or_default();
    let supervisor_processes: Vec<Value> = ctx
        .deployments
        .iter()
        .map(|(deployment, symbol)| {
            let mut process = json!({
                "name": symbol.name,
                "slot": deployment.spec.placement.slot,
                "httpPort": deployment.spec.placement.http_port,
                "raftPort": deployment.spec.placement.raft_port(),
                "raftIdOffset": deployment.spec.raft_id_offset,
            });
            if let Some(egress) = ctx.market_data.get(&symbol.name) {
                let mut market_data = json!({
                    "streamBase": egress.stream_base,
                    "heartbeatMs": 1000,
                    "statusEvery": 10,
                });
                if let Some(channel) = &egress.channel {
                    market_data["channel"] = json!(channel);
                    market_data["dir"] =
                        json!(format!("/dev/shm/aeron-{}", dns_label(&symbol.name)));
                    market_data["embedded"] = json!(true);
                }
                if let Some(url) = &egress.nats_url {
                    market_data["natsUrl"] = json!(url);
                }
                if let Some(prefix) = &egress.nats_subject_prefix {
                    market_data["natsSubjectPrefix"] = json!(prefix);
                }
                process["marketData"] = market_data;
            }
            process
        })
        .collect();
    let supervisor_body = serde_json::to_string_pretty(&json!({
        "processes": supervisor_processes,
    }))
    .unwrap_or_default();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": metadata(ctx, &format!("{}-shard", ctx.workload()), &ctx.labels()),
        "data": {
            "slots.json": body,
            "processes.json": supervisor_body,
        },
    })
}

fn service_slots(ctx: &Ctx<'_>) -> Vec<u16> {
    if ctx.supervisor() {
        (0..ctx.shard.spec.packing.max_processes_per_pod).collect()
    } else {
        ctx.deployments
            .iter()
            .map(|(deployment, _)| deployment.spec.placement.slot)
            .collect()
    }
}

fn headless_service(ctx: &Ctx<'_>) -> Value {
    let base = ctx.shard.spec.network.http_base_port;
    let ports: Vec<Value> = service_slots(ctx)
        .into_iter()
        .flat_map(|slot| {
            let http = base.saturating_add(slot);
            let raft = http.saturating_add(RAFT_PORT_OFFSET);
            [
                json!({
                    "name": port_name("http", slot),
                    "port": http,
                    "targetPort": port_name("http", slot),
                    "protocol": "TCP",
                }),
                json!({
                    "name": port_name("raft", slot),
                    "port": raft,
                    "targetPort": port_name("raft", slot),
                    "protocol": "TCP",
                }),
            ]
        })
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": metadata(
            ctx,
            &format!("{}-headless", ctx.workload()),
            &ctx.labels(),
        ),
        "spec": {
            "clusterIP": "None",
            "publishNotReadyAddresses": true,
            "selector": labels_value(&ctx.selector_labels()),
            "ports": ports,
        },
    })
}

fn metrics_service(ctx: &Ctx<'_>) -> Value {
    let base = ctx.shard.spec.network.http_base_port;
    let ports: Vec<Value> = service_slots(ctx)
        .into_iter()
        .map(|slot| {
            json!({
                "name": port_name("metrics", slot),
                "port": base.saturating_add(slot),
                "targetPort": port_name("http", slot),
                "protocol": "TCP",
                "appProtocol": "http",
            })
        })
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": metadata(
            ctx,
            &format!("{}-metrics", ctx.workload()),
            &ctx.labels(),
        ),
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&ctx.selector_labels()),
            "ports": ports,
        },
    })
}

fn slot_service(ctx: &Ctx<'_>, deployment: &SymbolDeployment) -> Value {
    let slot = deployment.spec.placement.slot;
    let http_port = deployment.spec.placement.http_port;
    let raft_port = http_port.saturating_add(RAFT_PORT_OFFSET);
    let mut labels = ctx.labels();
    labels.insert("matching.io/slot".to_string(), slot.to_string());
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": metadata(
            ctx,
            &slot_service_name(ctx.workload(), slot),
            &labels,
        ),
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&ctx.selector_labels()),
            "ports": [
                {
                    "name": port_name("http", slot),
                    "port": http_port,
                    "targetPort": port_name("http", slot),
                    "protocol": "TCP",
                    "appProtocol": "http",
                },
                {
                    "name": port_name("raft", slot),
                    "port": raft_port,
                    "targetPort": port_name("raft", slot),
                    "protocol": "TCP",
                },
            ],
        },
    })
}

fn leader_service(ctx: &Ctx<'_>) -> Value {
    let Some((deployment, _)) = ctx.deployments.first() else {
        return Value::Null;
    };
    let mut selector = ctx.selector_labels();
    selector.insert("matching.io/role".to_string(), "leader".to_string());
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": metadata(
            ctx,
            &format!("{}-leader", ctx.workload()),
            &ctx.labels(),
        ),
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&selector),
            "ports": [
                {
                    "name": port_name("http", deployment.spec.placement.slot),
                    "port": deployment.spec.placement.http_port,
                    "targetPort": port_name("http", deployment.spec.placement.slot),
                    "protocol": "TCP",
                },
                {
                    "name": port_name("raft", deployment.spec.placement.slot),
                    "port": deployment.spec.placement.raft_port(),
                    "targetPort": port_name("raft", deployment.spec.placement.slot),
                    "protocol": "TCP",
                },
            ],
        },
    })
}

fn pod_disruption_budget(ctx: &Ctx<'_>) -> Value {
    let min_available = ctx.replicas().saturating_sub(1).max(1);
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": metadata(ctx, ctx.workload(), &ctx.labels()),
        "spec": {
            "minAvailable": min_available,
            "selector": { "matchLabels": labels_value(&ctx.selector_labels()) },
        },
    })
}

/// Pod labels used by `deploy/nats.yaml`. Both the engine and the
/// market-data tier use this selector so Profile N egress stays inside the
/// cell instead of opening 4222 to `0.0.0.0/0`.
fn nats_selector() -> serde_json::Map<String, Value> {
    let mut labels = serde_json::Map::new();
    labels.insert("app.kubernetes.io/name".to_string(), json!("nats"));
    labels.insert(
        "app.kubernetes.io/part-of".to_string(),
        json!("matchengine"),
    );
    labels
}

fn network_policy(ctx: &Ctx<'_>) -> Value {
    let (http_first, http_last) = ctx.http_range();
    let (raft_first, raft_last) = ctx.raft_range();
    // The console's cluster view probes each peer's /console/api/node over HTTP, so shard
    // peers need HTTP ingress/egress in addition to Raft. This stays inside the shard's
    // own trust boundary; external HTTP remains limited to the control-plane namespaces.
    let mut policy = json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": metadata(ctx, ctx.workload(), &ctx.labels()),
        "spec": {
            "podSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
            "policyTypes": ["Ingress", "Egress"],
            "ingress": [
                {
                    "from": [{ "podSelector": { "matchLabels": { "matching.io/cluster": ctx.workload() } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    "from": [
                        { "namespaceSelector": { "matchLabels": { "matching.io/role": "gateway" } } },
                        { "namespaceSelector": { "matchLabels": { "matching.io/role": "observability" } } },
                        { "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } },
                    ],
                    "ports": [{ "protocol": "TCP", "port": http_first, "endPort": http_last }],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "matching.io/cluster": ctx.workload() } } }],
                    "ports": [{ "protocol": "TCP", "port": http_first, "endPort": http_last }],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-engine",
                        "matching.io/cluster-id": ctx.cell.spec.cluster_id
                    } } }],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-order-system",
                        "matching.io/cell": ctx.cell.name
                    } } }],
                    "ports": [
                        { "protocol": "TCP", "port": http_first, "endPort": http_last },
                        // The BFF talks to MatchEngineApi/EventService over the
                        // same gRPC listener as Raft (HTTP port + 1000).
                        { "protocol": "TCP", "port": raft_first, "endPort": raft_last },
                    ],
                },
                {
                    // The ledger ingestor streams engine events and the
                    // dispatcher submits recovered orders over gRPC.
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-ledger"
                    } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    // The perpetual dispatcher/ingestor use the same engine
                    // write/event APIs as the spot workers but run from the
                    // perp ledger image. Allow them to reach the gRPC listener
                    // (HTTP port + 1000) without opening the HTTP edge.
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-perp-ledger"
                    } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    // The options dispatcher/ingestor and the expiry/risk
                    // workers use the same MatchEngineApi/EventService gRPC
                    // listener without opening the public HTTP edge.
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-options-ledger"
                    } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    // Delivery contracts can be placed on any engine shard.
                    // Their dispatcher/ingestor and expiry/liquidator/risk
                    // workers use the same engine gRPC listener.
                    "from": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-delivery-ledger"
                    } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    // The control-plane operator reads supervisor `/processes`
                    // on packed shards while draining retired symbols.
                    "from": [{ "namespaceSelector": { "matchLabels": {
                        "matching.io/role": "control-plane"
                    } } }],
                    "ports": [{ "protocol": "TCP", "port": 9090 }],
                },
            ],
            "egress": [
                {
                    "to": [{ "podSelector": { "matchLabels": { "matching.io/cluster": ctx.workload() } } }],
                    "ports": [{ "protocol": "TCP", "port": raft_first, "endPort": raft_last }],
                },
                {
                    "to": [{ "ipBlock": { "cidr": "10.0.0.0/8" } }],
                    "ports": [{ "protocol": "TCP", "port": 443 }],
                },
                {
                    "to": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } } }],
                    "ports": [
                        { "protocol": "UDP", "port": 53 },
                        { "protocol": "TCP", "port": 53 },
                    ],
                },
                {
                    "to": [{ "podSelector": { "matchLabels": { "matching.io/cluster": ctx.workload() } } }],
                    "ports": [{ "protocol": "TCP", "port": http_first, "endPort": http_last }],
                },
                {
                    "to": [{ "podSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "match-engine",
                        "matching.io/cluster-id": ctx.cell.spec.cluster_id
                    } } }],
                },
            ],
        },
    });
    // Aeron market-data egress. NetworkPolicy is L3/L4; multicast group
    // destinations are covered by the UDP port rule. Omit the rule entirely
    // when the shard serves no market-data feed.
    let ports = market_data_udp_ports(ctx);
    if !ports.is_empty() {
        // Receivers send Aeron status/NAK control messages back to the
        // multicast control address (group + 1) on the same port. Without this
        // ingress rule the publisher never learns about subscribers and its
        // term buffer fills with backpressure.
        policy["spec"]["ingress"]
            .as_array_mut()
            .expect("ingress array")
            .push(json!({
                "from": [{ "podSelector": { "matchLabels": {
                    "app.kubernetes.io/name": "match-marketdata",
                    "matching.io/cell": ctx.cell.name
                } } }],
                "ports": ports,
            }));
        policy["spec"]["egress"]
            .as_array_mut()
            .expect("egress array")
            .push(json!({
                "to": [{ "ipBlock": { "cidr": "0.0.0.0/0" } }],
                "ports": ports,
            }));
    }
    // Profile N: the engine opens one TCP connection to NATS. Scope the rule
    // to the cell's NATS pods rather than the whole internet: a 0.0.0.0/0
    // egress rule for 4222 would let a compromised engine process reach any
    // NATS-shaped endpoint on the network.
    if ctx
        .market_data
        .values()
        .any(|egress| egress.mode == MarketDataTransportMode::Nats)
    {
        policy["spec"]["egress"]
            .as_array_mut()
            .expect("egress array")
            .push(json!({
                "to": [{ "podSelector": { "matchLabels": nats_selector() } }],
                "ports": [{ "protocol": "TCP", "port": 4222 }],
            }));
    }
    policy
}

fn market_data_udp_ports(ctx: &Ctx<'_>) -> Vec<Value> {
    let ports: std::collections::BTreeSet<u16> = ctx
        .market_data
        .values()
        .filter_map(|egress| {
            egress
                .channel
                .as_deref()
                .and_then(aeron_channel_endpoint)
                .map(|(_, port)| port)
        })
        .collect();
    ports
        .into_iter()
        .map(|port| json!({ "protocol": "UDP", "port": port }))
        .collect()
}

fn stateful_set(ctx: &Ctx<'_>) -> Value {
    if ctx.supervisor() {
        return supervisor_stateful_set(ctx);
    }
    let containers: Vec<Value> = ctx
        .deployments
        .iter()
        .map(|(deployment, symbol)| container(ctx, deployment, symbol))
        .collect();

    let pod_labels = ctx.labels();

    let mut volumes = vec![json!({ "name": "tmp", "emptyDir": {} })];
    if ctx.uses_aeron() {
        volumes.push(json!({
            "name": "aeron",
            "emptyDir": { "medium": "Memory", "sizeLimit": "256Mi" },
        }));
    }
    let mut pod_spec = json!({
        "automountServiceAccountToken": false,
        "terminationGracePeriodSeconds": 60,
        "securityContext": pod_security_context(ctx),
        "containers": containers,
        "volumes": volumes,
    });

    if ctx.local() {
        pod_spec["affinity"] = json!({
            "podAntiAffinity": {
                "preferredDuringSchedulingIgnoredDuringExecution": [{
                    "weight": 100,
                    "podAffinityTerm": {
                        "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
                        "topologyKey": "kubernetes.io/hostname",
                    },
                }],
            },
        });
    } else {
        pod_spec["affinity"] = json!({
            "podAntiAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution": [{
                    "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
                    "topologyKey": "kubernetes.io/hostname",
                }],
            },
        });
        pod_spec["topologySpreadConstraints"] = json!([{
            "maxSkew": 1,
            "topologyKey": "topology.kubernetes.io/zone",
            "whenUnsatisfiable": "ScheduleAnyway",
            "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
        }]);
    }

    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": metadata(ctx, ctx.workload(), &ctx.labels()),
        "spec": {
            "serviceName": format!("{}-headless", ctx.workload()),
            "replicas": ctx.replicas(),
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "selector": { "matchLabels": labels_value(&ctx.selector_labels()) },
            "template": {
                "metadata": {
                    "labels": labels_value(&pod_labels),
                    "annotations": {
                        "matching.io/config-render": "k8s_control_plane",
                        "matching.io/release-wire": ctx.shard.spec.release.wire_version.to_string(),
                        "matching.io/release-snapshot": ctx.shard.spec.release.snapshot_version.to_string(),
                        "matching.io/release-mixed-safe": ctx.shard.spec.release.mixed_version_safe.to_string(),
                    },
                },
                "spec": pod_spec,
            },
            "volumeClaimTemplates": [{
                "metadata": { "name": "data" },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.storage_class(),
                    "resources": { "requests": { "storage": ctx.shard.spec.storage.size } },
                },
            }],
        },
    })
}

fn resources_json(resources: &Resources) -> Value {
    let mut value = json!({});
    let mut requests = serde_json::Map::new();
    if !resources.requests.cpu.is_empty() {
        requests.insert("cpu".to_string(), json!(resources.requests.cpu));
    }
    if !resources.requests.memory.is_empty() {
        requests.insert("memory".to_string(), json!(resources.requests.memory));
    }
    if !requests.is_empty() {
        value["requests"] = Value::Object(requests);
    }
    let mut limits = serde_json::Map::new();
    if !resources.limits.cpu.is_empty() {
        limits.insert("cpu".to_string(), json!(resources.limits.cpu));
    }
    if !resources.limits.memory.is_empty() {
        limits.insert("memory".to_string(), json!(resources.limits.memory));
    }
    if !limits.is_empty() {
        value["limits"] = Value::Object(limits);
    }
    value
}

fn supervisor_stateful_set(ctx: &Ctx<'_>) -> Value {
    let base = ctx.shard.spec.network.http_base_port;
    let max_processes = ctx.shard.spec.packing.max_processes_per_pod;
    let mut ports = vec![json!({
        "name": "supervisor",
        "containerPort": 9090,
        "protocol": "TCP",
    })];
    for slot in 0..max_processes {
        let http = base.saturating_add(slot);
        let raft = http.saturating_add(RAFT_PORT_OFFSET);
        ports.push(json!({
            "name": port_name("http", slot),
            "containerPort": http,
            "protocol": "TCP",
        }));
        ports.push(json!({
            "name": port_name("raft", slot),
            "containerPort": raft,
            "protocol": "TCP",
        }));
    }

    let snapshot_ms = u64::from(ctx.shard.spec.raft.snapshot.every_minutes) * 60_000;
    let service = format!("{}-headless", ctx.workload());
    let mut env = vec![
        json!({ "name": "POD_NAME", "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } } }),
        json!({ "name": "POD_NAMESPACE", "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } } }),
        json!({
            "name": "POD_ORDINAL",
            "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } }
        }),
        json!({
            "name": "POD_FQDN",
            "value": format!("$(POD_NAME).{service}.$(POD_NAMESPACE).svc.cluster.local")
        }),
        json!({ "name": "RUST_LOG", "value": "info" }),
        json!({ "name": "POD_IP", "valueFrom": { "fieldRef": { "fieldPath": "status.podIP" } } }),
    ];
    if let Some(value) = ctx.shard.spec.raft.wal_fsync.env_value() {
        env.push(json!({ "name": "RAFT_WAL_FSYNC_MS", "value": value }));
    }
    if ctx.shard.spec.raft.async_wal {
        env.push(json!({ "name": "MATCHENGINE_ASYNC_WAL", "value": "1" }));
    }
    if ctx.shard.spec.raft.core_workers > 0 {
        env.push(json!({
            "name": "RAFT_CORE_WORKERS",
            "value": ctx.shard.spec.raft.core_workers.to_string()
        }));
    }
    if !ctx.shard.spec.http_writes {
        env.push(json!({ "name": "MATCHENGINE_HTTP_WRITES", "value": "0" }));
    }

    let mut supervisor_args = vec![
        json!("--config"),
        json!("/etc/match/processes.json"),
        json!("--id"),
        json!("$(POD_ORDINAL)"),
        json!("--pod-fqdn"),
        json!("$(POD_FQDN)"),
        json!("--data-dir"),
        json!("/data"),
        json!("--engine-bin"),
        json!("/usr/local/bin/matchengine-raft"),
        json!("--supervisor-addr"),
        json!("0.0.0.0:9090"),
        json!("--snapshot-interval-ms"),
        json!(snapshot_ms.to_string()),
        json!("--read-policy"),
        json!(ctx.shard.spec.raft.read_policy.as_str()),
        json!("--max-inflight-writes"),
        json!(
            ctx.shard
                .spec
                .quotas
                .per_process
                .max_inflight_writes
                .to_string()
        ),
        json!("--max-events"),
        json!(ctx.shard.spec.quotas.per_process.max_events.to_string()),
        json!("--max-processes"),
        json!(ctx.shard.spec.packing.max_processes_per_pod.to_string()),
    ];
    if ctx.data_retention_days > 0 {
        supervisor_args.extend([
            json!("--data-retention-days"),
            json!(ctx.data_retention_days.to_string()),
        ]);
    }
    if let Some(root) = &ctx.shard.spec.packing.cgroup_root {
        supervisor_args.extend([json!("--cgroup-root"), json!(root)]);
    }
    if let Some(max) = &ctx.shard.spec.packing.child_memory_max {
        supervisor_args.extend([json!("--child-memory-max"), json!(max)]);
    }
    if let Some(max) = &ctx.shard.spec.packing.child_cpu_max {
        supervisor_args.extend([json!("--child-cpu-max"), json!(max)]);
    }
    if let Some(dir) = &ctx.shard.spec.packing.log_dir {
        supervisor_args.extend([
            json!("--log-dir"),
            json!(dir),
            json!("--log-max-bytes"),
            json!(ctx.shard.spec.packing.log_max_bytes.to_string()),
            json!("--log-max-files"),
            json!(ctx.shard.spec.packing.log_max_files.to_string()),
        ]);
    }

    let supervisor = json!({
        "name": "supervisor",
        "image": ctx.shard.spec.image,
        "imagePullPolicy": ctx.image_pull_policy(),
        "command": ["/usr/local/bin/match_supervisor"],
        "args": supervisor_args,
        "env": env,
        "ports": ports,
        "resources": resources_json(&ctx.shard.spec.default_process_resources),
        "securityContext": {
            "allowPrivilegeEscalation": false,
            "capabilities": { "drop": ["ALL"] },
            "readOnlyRootFilesystem": true,
        },
        "startupProbe": {
            "httpGet": { "path": "/health", "port": "supervisor" },
            "failureThreshold": 60,
            "periodSeconds": 5,
        },
        "readinessProbe": {
            "httpGet": { "path": "/ready", "port": "supervisor" },
            "failureThreshold": 5,
            "periodSeconds": 2,
            "timeoutSeconds": 3,
        },
        "livenessProbe": {
            "httpGet": { "path": "/health", "port": "supervisor" },
            "failureThreshold": 6,
            "periodSeconds": 10,
            "timeoutSeconds": 3,
        },
        "volumeMounts": supervisor_volume_mounts(ctx),
    });

    let pod_labels = ctx.labels();
    let mut volumes = vec![
        json!({ "name": "tmp", "emptyDir": {} }),
        json!({
            "name": "config",
            "configMap": {
                "name": format!("{}-shard", ctx.workload()),
                "items": [{ "key": "processes.json", "path": "processes.json" }],
            },
        }),
    ];
    if ctx.uses_aeron() {
        volumes.push(json!({
            "name": "aeron",
            "emptyDir": { "medium": "Memory", "sizeLimit": "256Mi" },
        }));
    }
    let mut pod_spec = json!({
        "automountServiceAccountToken": false,
        "terminationGracePeriodSeconds": 60,
        "securityContext": pod_security_context(ctx),
        "containers": [supervisor],
        "volumes": volumes,
    });

    if ctx.local() {
        pod_spec["affinity"] = json!({
            "podAntiAffinity": {
                "preferredDuringSchedulingIgnoredDuringExecution": [{
                    "weight": 100,
                    "podAffinityTerm": {
                        "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
                        "topologyKey": "kubernetes.io/hostname",
                    },
                }],
            },
        });
    } else {
        pod_spec["affinity"] = json!({
            "podAntiAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution": [{
                    "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
                    "topologyKey": "kubernetes.io/hostname",
                }],
            },
        });
        pod_spec["topologySpreadConstraints"] = json!([{
            "maxSkew": 1,
            "topologyKey": "topology.kubernetes.io/zone",
            "whenUnsatisfiable": "ScheduleAnyway",
            "labelSelector": { "matchLabels": labels_value(&ctx.selector_labels()) },
        }]);
    }

    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": metadata(ctx, ctx.workload(), &ctx.labels()),
        "spec": {
            "serviceName": format!("{}-headless", ctx.workload()),
            "replicas": ctx.replicas(),
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "selector": { "matchLabels": labels_value(&ctx.selector_labels()) },
            "template": {
                "metadata": {
                    "labels": labels_value(&pod_labels),
                    "annotations": {
                        "matching.io/config-render": "k8s_control_plane",
                        "matching.io/release-wire": ctx.shard.spec.release.wire_version.to_string(),
                        "matching.io/release-snapshot": ctx.shard.spec.release.snapshot_version.to_string(),
                        "matching.io/release-mixed-safe": ctx.shard.spec.release.mixed_version_safe.to_string(),
                    },
                },
                "spec": pod_spec,
            },
            "volumeClaimTemplates": [{
                "metadata": { "name": "data" },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.storage_class(),
                    "resources": { "requests": { "storage": ctx.shard.spec.storage.size } },
                },
            }],
        },
    })
}

fn supervisor_volume_mounts(ctx: &Ctx<'_>) -> Vec<Value> {
    let mut mounts = vec![
        json!({ "name": "data", "mountPath": "/data" }),
        json!({ "name": "tmp", "mountPath": "/tmp" }),
        json!({ "name": "config", "mountPath": "/etc/match", "readOnly": true }),
    ];
    if ctx.uses_aeron() {
        mounts.push(json!({ "name": "aeron", "mountPath": "/dev/shm" }));
    }
    mounts
}

fn pod_security_context(ctx: &Ctx<'_>) -> Value {
    if ctx.non_root() {
        json!({
            "runAsNonRoot": true,
            "runAsUser": 10001,
            "runAsGroup": 10001,
            "fsGroup": 10001,
            "fsGroupChangePolicy": "OnRootMismatch",
            "seccompProfile": { "type": "RuntimeDefault" },
        })
    } else {
        json!({ "seccompProfile": { "type": "RuntimeDefault" } })
    }
}

fn container(ctx: &Ctx<'_>, deployment: &SymbolDeployment, symbol: &TradingSymbol) -> Value {
    let slot = deployment.spec.placement.slot;
    let http_port = deployment.spec.placement.http_port;
    let snapshot_ms = u64::from(ctx.shard.spec.raft.snapshot.every_minutes) * 60_000;
    let resources = ctx.resources(deployment);
    let service = format!("{}-headless", ctx.workload());
    let mut env = vec![
        json!({ "name": "POD_NAME", "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } } }),
        json!({ "name": "POD_NAMESPACE", "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } } }),
        json!({
            "name": "POD_ORDINAL",
            "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } }
        }),
        json!({
            "name": "POD_FQDN",
            "value": format!("$(POD_NAME).{service}.$(POD_NAMESPACE).svc.cluster.local")
        }),
        json!({ "name": "RUST_LOG", "value": "info" }),
        json!({ "name": "POD_IP", "valueFrom": { "fieldRef": { "fieldPath": "status.podIP" } } }),
    ];
    if let Some(value) = ctx.shard.spec.raft.wal_fsync.env_value() {
        env.push(json!({ "name": "RAFT_WAL_FSYNC_MS", "value": value }));
    }
    if ctx.shard.spec.raft.async_wal {
        env.push(json!({ "name": "MATCHENGINE_ASYNC_WAL", "value": "1" }));
    }
    if ctx.shard.spec.raft.core_workers > 0 {
        env.push(json!({
            "name": "RAFT_CORE_WORKERS",
            "value": ctx.shard.spec.raft.core_workers.to_string()
        }));
    }
    if !ctx.shard.spec.http_writes {
        env.push(json!({ "name": "MATCHENGINE_HTTP_WRITES", "value": "0" }));
    }

    let mut args = vec![
        json!("--id"),
        json!("$(POD_ORDINAL)"),
        json!("--id-offset"),
        json!(deployment.spec.raft_id_offset.to_string()),
        json!("--http-addr"),
        json!(format!("$(POD_FQDN):{http_port}")),
        json!("--data-dir"),
        json!("/data"),
        json!("--instance-prefix"),
        json!(dns_label(&symbol.name)),
        json!("--snapshot-interval-ms"),
        json!(snapshot_ms.to_string()),
        json!("--read-policy"),
        json!(ctx.shard.spec.raft.read_policy.as_str()),
        json!("--max-inflight-writes"),
        json!(
            ctx.shard
                .spec
                .quotas
                .per_process
                .max_inflight_writes
                .to_string()
        ),
        json!("--max-events"),
        json!(ctx.shard.spec.quotas.per_process.max_events.to_string()),
    ];
    if let Some(egress) = ctx.market_data.get(&symbol.name) {
        if let Some(url) = &egress.nats_url {
            args.extend([
                json!("--market-data-nats-url"),
                json!(url),
                json!("--market-data-nats-subject-prefix"),
                json!(egress.nats_subject_prefix.clone().unwrap_or_default()),
                json!("--market-data-nats-stream-base"),
                json!(egress.stream_base.to_string()),
                json!("--market-data-aeron-heartbeat-ms"),
                json!("1000"),
                json!("--market-data-status-every"),
                json!("10"),
            ]);
        } else if let Some(channel) = &egress.channel {
            args.extend([
                json!("--market-data-aeron-channel"),
                json!(channel.replace("{pod_ip}", "$(POD_IP)")),
                json!("--market-data-aeron-embedded-driver"),
                json!("--market-data-aeron-dir"),
                json!(format!("/dev/shm/aeron-{}", dns_label(&symbol.name))),
                json!("--market-data-aeron-stream-base"),
                json!(egress.stream_base.to_string()),
                json!("--market-data-aeron-heartbeat-ms"),
                json!("1000"),
                json!("--market-data-status-every"),
                json!("10"),
            ]);
        }
    }
    let mut volume_mounts = vec![
        json!({ "name": "data", "mountPath": "/data" }),
        json!({ "name": "tmp", "mountPath": "/tmp" }),
    ];
    if ctx
        .market_data
        .get(&symbol.name)
        .is_some_and(|egress| egress.mode == MarketDataTransportMode::Multicast)
    {
        volume_mounts.push(json!({ "name": "aeron", "mountPath": "/dev/shm" }));
    }

    json!({
        "name": dns_label(&symbol.name),
        "image": ctx.image(deployment),
        "imagePullPolicy": ctx.image_pull_policy(),
        "command": ["/usr/local/bin/matchengine-raft"],
        "args": args,
        "env": env,
        "ports": [
            { "name": port_name("http", slot), "containerPort": http_port, "protocol": "TCP" },
            { "name": port_name("raft", slot), "containerPort": deployment.spec.placement.raft_port(), "protocol": "TCP" },
        ],
        "resources": {
            "requests": { "cpu": resources.requests.cpu, "memory": resources.requests.memory },
            "limits": { "cpu": resources.limits.cpu, "memory": resources.limits.memory },
        },
        "startupProbe": {
            "httpGet": { "path": "/health", "port": port_name("http", slot) },
            "periodSeconds": 5,
            "failureThreshold": 60,
        },
        "readinessProbe": {
            "httpGet": { "path": "/ready", "port": port_name("http", slot) },
            "periodSeconds": 2,
            "failureThreshold": 5,
        },
        "livenessProbe": {
            "httpGet": { "path": "/health", "port": port_name("http", slot) },
            "periodSeconds": 10,
            "failureThreshold": 6,
        },
        "securityContext": {
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": { "drop": ["ALL"] },
        },
        "volumeMounts": volume_mounts,
    })
}

// ---------------------------------------------------------------------------
// Market-data service
// ---------------------------------------------------------------------------

/// Label that ties every rendered object to one `MarketDataService`.
pub const MARKET_DATA_LABEL: &str = "matching.io/market-data";

struct MarketDataCtx<'a> {
    service: &'a MarketDataService,
    cell: &'a Cell,
    namespace: String,
    /// Resolved symbols with the channel and stream base each one uses.
    symbols: Vec<MarketDataSymbol<'a>>,
    /// Explicit `spec.markSources` plus operator-derived delivery mark
    /// sources from `DeliveryLedgerService` cells in the same cell.
    mark_sources: Vec<crate::model::MarketDataMarkSource>,
    /// Delivery-derived subset, used for its own NetworkPolicy egress rule.
    delivery_mark_sources: Vec<crate::model::MarketDataMarkSource>,
    /// False when every declared symbol is stopped; the Deployment then scales to zero.
    has_active_symbols: bool,
}

struct MarketDataSymbol<'a> {
    symbol: &'a TradingSymbol,
    stream_base: u16,
    channel: Option<String>,
    nats_subject_prefix: Option<String>,
}

fn market_data_labels(ctx: &MarketDataCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/name".to_string(),
        "match-marketdata".to_string(),
    );
    labels.insert(
        "app.kubernetes.io/instance".to_string(),
        ctx.service.name.clone(),
    );
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels.insert(MARKET_DATA_LABEL.to_string(), ctx.service.name.clone());
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    if ctx.service.spec.history.is_some() {
        // Matches the TDengine HA ingress selector. Only history-enabled
        // market-data pods are admitted to the database.
        labels.insert("matching.io/role".to_string(), "market-data".to_string());
    }
    labels
}

fn market_data_selector(ctx: &MarketDataCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/name".to_string(),
        "match-marketdata".to_string(),
    );
    labels.insert(MARKET_DATA_LABEL.to_string(), ctx.service.name.clone());
    labels
}

fn market_data_error(code: &str, object: &str, message: impl Into<String>) -> ApiError {
    ApiError::unprocessable(crate::validate::Report {
        errors: vec![crate::validate::Issue {
            severity: crate::validate::Severity::Error,
            code: code.to_string(),
            object: object.to_string(),
            message: message.into(),
            field: None,
        }],
        warnings: Vec::new(),
    })
}

/// Market-data subscribers bind the wildcard address.
///
/// The engine publisher keeps `interface={pod_ip}` so multicast leaves its pod
/// network namespace. A subscriber pinned to a pod IP creates an
/// interface-specific IGMP membership; when a second subscriber on the same
/// node joins the same group, one of them can miss the flow. Binding the
/// wildcard address lets every subscriber receive a copy and is the multipod
/// behaviour single-node labs and multi-tenant hosts need.
fn aeron_receiver_channel(channel: &str) -> String {
    channel
        .split('|')
        .filter(|part| !part.trim_start().starts_with("interface="))
        .collect::<Vec<_>>()
        .join("|")
}

fn market_data_config(ctx: &MarketDataCtx<'_>) -> Value {
    let groups: Vec<Value> = ctx
        .service
        .spec
        .effective_feed_groups()
        .iter()
        .map(|group| {
            let symbols: Vec<Value> = group
                .symbols
                .iter()
                .filter_map(|name| {
                    ctx.symbols
                        .iter()
                        .find(|entry| &entry.symbol.name == name)
                        .map(|entry| {
                            json!({
                                "name": entry.symbol.name,
                                "symbolId": entry.symbol.spec.symbol_id,
                                "base": entry.symbol.spec.base,
                                "quote": entry.symbol.spec.quote,
                                "streamBase": entry.stream_base,
                                "channel": entry.channel.as_deref().map(aeron_receiver_channel),
                                "natsSubjectPrefix": entry.nats_subject_prefix,
                            })
                        })
                })
                .collect();
            json!({
                "name": group.name,
                "streamBase": group.stream_base,
                "channel": group
                    .channel
                    .clone()
                    .or_else(|| ctx.service.spec.transport.channel.clone())
                    .map(|channel| aeron_receiver_channel(&channel)),
                "symbols": symbols,
            })
        })
        .collect();
    json!({
        "service": ctx.service.name,
        "cell": ctx.cell.name,
        "release": ctx.service.spec.release,
        "feedGroups": groups,
        "transport": ctx.service.spec.transport,
        "websocket": ctx.service.spec.websocket,
        "markSources": ctx.mark_sources,
        "optionsMark": ctx.service.spec.options_mark,
        "paused": ctx.service.spec.paused,
    })
}

fn market_data_config_map(ctx: &MarketDataCtx<'_>, config: &Value) -> Value {
    let body = serde_json::to_string_pretty(config).unwrap_or_default();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-config", ctx.service.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "data": { "marketdata.json": body },
    })
}

fn market_data_resources(ctx: &MarketDataCtx<'_>) -> Resources {
    ctx.service
        .spec
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("100m", "128Mi", "1000m", "512Mi"))
}

fn market_data_history_writer(ctx: &MarketDataCtx<'_>) -> bool {
    ctx.service
        .spec
        .history
        .as_ref()
        .is_some_and(|history| !history.read_only)
}

fn market_data_history_spool_name(ctx: &MarketDataCtx<'_>) -> String {
    ctx.service
        .spec
        .history
        .as_ref()
        .and_then(|history| history.spool_claim_name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}-history-spool", ctx.service.name))
}

fn market_data_history_spool_pvc(ctx: &MarketDataCtx<'_>) -> Value {
    let labels = market_data_labels(ctx);
    json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": market_data_history_spool_name(ctx),
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
        },
        "spec": {
            // The writer is pinned to one replica with Recreate, so the spool
            // needs only ReadWriteOnce. That is the common default (for example
            // local-path); a replacement pod mounts it after the old pod is
            // gone. Do not weaken the single-writer gate to share this volume.
            "accessModes": ["ReadWriteOnce"],
            "resources": { "requests": { "storage": "1Gi" } },
        },
    })
}

fn market_data_container(ctx: &MarketDataCtx<'_>) -> Value {
    let ws = &ctx.service.spec.websocket;
    let discovery = ctx.service.spec.discovery.k8s;
    let mut args = vec![json!("--addr"), json!(format!("0.0.0.0:{}", ws.port))];
    // With registration discovery, the `MarketDataRegistration` is the symbol
    // source. Keeping the static `--symbol` entries as well would make every
    // registration a duplicate and force a Deployment roll whenever the static
    // list changes, so the discovery path is authoritative.
    if !discovery {
        for entry in &ctx.symbols {
            args.push(json!("--symbol"));
            args.push(json!(format!(
                "{}:{}:{}:{}",
                entry.symbol.name,
                entry.symbol.spec.symbol_id,
                entry.symbol.spec.base.code,
                entry.symbol.spec.quote.code
            )));
        }
    }
    for mark in &ctx.mark_sources {
        if let Some(subject) = mark
            .nats_subject
            .as_deref()
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
        {
            args.push(json!("--mark-nats"));
            args.push(json!(format!(
                "{}:{}:{}",
                mark.symbol, mark.instrument, subject
            )));
        }
        if !mark.url.trim().is_empty() {
            args.push(json!("--mark-url"));
            args.push(json!(format!(
                "{}:{}:{}",
                mark.symbol, mark.instrument, mark.url
            )));
        }
    }
    if let Some(mark) = ctx.mark_sources.first() {
        args.push(json!("--mark-poll-ms"));
        args.push(json!(mark.poll_ms.to_string()));
    }
    if let Some(options) = &ctx.service.spec.options_mark {
        args.push(json!("--options-mark-underlying"));
        args.push(json!(options.underlying));
        args.push(json!("--options-mark-underlying-id"));
        args.push(json!(options.underlying_id.to_string()));
        args.push(json!("--options-mark-poll-ms"));
        args.push(json!(options.poll_ms.to_string()));
        if !options.pricer_url.trim().is_empty() {
            args.push(json!("--options-mark-url"));
            args.push(json!(options.pricer_url.trim_end_matches('/')));
        }
        if let Some(subject) = options
            .nats_subject
            .as_deref()
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
        {
            args.push(json!("--options-mark-nats-subject"));
            args.push(json!(subject));
        }
        if !options.oi_url.trim().is_empty() {
            args.push(json!("--options-mark-oi-url"));
            args.push(json!(options.oi_url.trim()));
        }
    }
    match ctx.service.spec.transport.mode {
        MarketDataTransportMode::Multicast => {
            if !discovery {
                for entry in &ctx.symbols {
                    args.push(json!("--aeron-channel"));
                    args.push(json!(aeron_receiver_channel(
                        &entry
                            .channel
                            .as_deref()
                            .unwrap_or_default()
                            .replace("{pod_ip}", "$(POD_IP)")
                    )));
                }
                for entry in &ctx.symbols {
                    args.push(json!("--aeron-stream-base"));
                    args.push(json!(entry.stream_base.to_string()));
                }
            }
            args.extend([
                json!("--aeron-embedded-driver"),
                json!("--aeron-dir"),
                json!("/dev/shm/aeron"),
            ]);
        }
        MarketDataTransportMode::Nats => {
            args.push(json!("--nats-url"));
            args.push(json!(
                ctx.service
                    .spec
                    .transport
                    .nats_url
                    .clone()
                    .unwrap_or_default()
            ));
            if !discovery {
                for entry in &ctx.symbols {
                    args.push(json!("--nats-subject-prefix"));
                    args.push(json!(entry.nats_subject_prefix.clone().unwrap_or_default()));
                    args.push(json!("--nats-stream-base"));
                    args.push(json!(entry.stream_base.to_string()));
                }
            }
        }
        MarketDataTransportMode::Bridge => {}
    }
    args.extend([
        json!("--max-connections"),
        json!(ws.max_connections.to_string()),
        json!("--max-streams"),
        json!(ws.max_streams_per_connection.to_string()),
        json!("--queue"),
        json!(ws.queue.to_string()),
        json!("--fast-max-streams"),
        json!(ws.fast_max_streams.to_string()),
        json!("--terminal-conflation-ms"),
        json!(ws.terminal_conflation_ms.to_string()),
        json!("--heartbeat-timeout-secs"),
        json!(ws.heartbeat_timeout_secs.to_string()),
    ]);
    if ws.fast_only {
        args.push(json!("--fast-only"));
    }
    if ws.extensions {
        args.push(json!("--extensions"));
    }
    if let Some(history) = &ctx.service.spec.history {
        args.push(json!("--history"));
        if history.read_only {
            args.push(json!("--history-read-only"));
        }
        args.extend([
            json!("--tdengine-url"),
            json!(history.url),
            json!("--tdengine-database"),
            json!(history.database),
            json!("--tdengine-vgroups"),
            json!(history.vgroups.to_string()),
            json!("--tdengine-replica"),
            json!(history.replica.to_string()),
            json!("--tdengine-keep-days"),
            json!(history.keep_days.to_string()),
            json!("--tdengine-auto-create"),
            json!(history.auto_create.to_string()),
            json!("--history-seal-lag-ms"),
            json!(history.seal_lag_ms.to_string()),
        ]);
        // A Lease is per symbol: each fast service acquires only the symbols
        // in its feed group, and a multi-symbol service pauses writes per
        // symbol instead of freezing its whole writer.
        if !history.read_only
            && let Some(prefix) = &history.lease_prefix
        {
            args.push(json!("--history-lease-prefix"));
            args.push(json!(prefix));
        }
    }
    if ctx.service.spec.discovery.k8s {
        let namespace = if ctx.service.spec.discovery.namespace.trim().is_empty() {
            ctx.namespace.clone()
        } else {
            ctx.service.spec.discovery.namespace.clone()
        };
        args.extend([
            json!("--discovery-k8s"),
            json!("--discovery-cell"),
            json!(ctx.cell.name),
            json!("--discovery-k8s-namespace"),
            json!(namespace),
        ]);
    }
    let resources = market_data_resources(ctx);
    let mut volume_mounts = vec![
        json!({ "name": "aeron", "mountPath": "/dev/shm" }),
        json!({ "name": "config", "mountPath": "/etc/marketdata", "readOnly": true }),
    ];
    if market_data_history_writer(ctx) {
        // HistoryConfig's default spool is /tmp/market-data-spool. Mount the
        // bounded shared PVC over /tmp so the read-only root filesystem stays
        // unchanged and every writer replica can retain its own spool files.
        volume_mounts.push(json!({
            "name": "history-spool",
            "mountPath": "/tmp",
        }));
    } else {
        volume_mounts.push(json!({ "name": "tmp", "mountPath": "/tmp" }));
    }
    json!({
        "name": "market-data",
        "image": ctx.service.spec.image,
        "imagePullPolicy": "IfNotPresent",
        "command": ["/usr/local/bin/matchengine-marketdata"],
        "args": args,
        "env": [
            { "name": "RUST_LOG", "value": "info" },
            { "name": "POD_NAME", "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } } },
            { "name": "POD_NAMESPACE", "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } } },
            { "name": "POD_IP", "valueFrom": { "fieldRef": { "fieldPath": "status.podIP" } } },
        ],
        "ports": [{ "name": "ws", "containerPort": ws.port, "protocol": "TCP" }],
        "resources": resources_json(&resources),
        "startupProbe": {
            "httpGet": { "path": "/health", "port": "ws" },
            "periodSeconds": 3,
            "failureThreshold": 40,
        },
        // Keep the pod Ready even when an upstream symbol feed is stale: the
        // WebSocket endpoint still accepts clients and reports per-symbol
        // readiness in /ready. Feed readiness is a MarketDataService status
        // condition, not a pod-availability gate.
        "readinessProbe": {
            "httpGet": { "path": "/health", "port": "ws" },
            "periodSeconds": 5,
            "failureThreshold": 3,
        },
        "livenessProbe": {
            "httpGet": { "path": "/health", "port": "ws" },
            "periodSeconds": 10,
            "failureThreshold": 6,
        },
        "lifecycle": {
            "preStop": {
                "exec": { "command": ["/bin/sh", "-c", "sleep 10"] }
            }
        },
        "securityContext": {
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": { "drop": ["ALL"] },
        },
        "volumeMounts": volume_mounts,
    })
}

fn market_data_deployment(ctx: &MarketDataCtx<'_>, config: &Value) -> Value {
    let labels = market_data_labels(ctx);
    let selector = market_data_selector(ctx);
    let config_hash = fingerprint(config);
    let release = &ctx.service.spec.release;
    let mut volumes = vec![
        json!({
            "name": "aeron",
            "emptyDir": { "medium": "Memory", "sizeLimit": "256Mi" },
        }),
        json!({
            "name": "config",
            "configMap": { "name": format!("{}-config", ctx.service.name) },
        }),
    ];
    if market_data_history_writer(ctx) {
        volumes.push(json!({
            "name": "history-spool",
            "persistentVolumeClaim": {
                "claimName": market_data_history_spool_name(ctx),
            },
        }));
    } else {
        volumes.push(json!({ "name": "tmp", "emptyDir": {} }));
    }
    let mut deployment = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": ctx.service.name,
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
            "annotations": { "matching.io/config-hash": &config_hash },
        },
        "spec": {
            "revisionHistoryLimit": 3,
            "minReadySeconds": 5,
            "progressDeadlineSeconds": 600,
            "strategy": {
                "type": "RollingUpdate",
                "rollingUpdate": { "maxUnavailable": 0, "maxSurge": 1 }
            },
            "selector": { "matchLabels": labels_value(&selector) },
            "template": {
                "metadata": {
                    "labels": labels_value(&labels),
                    "annotations": {
                        "matching.io/config-render": "k8s_control_plane",
                        "matching.io/config-hash": &config_hash,
                        "matching.io/release-wire": release.wire_version.to_string(),
                        "matching.io/release-snapshot": release.snapshot_version.to_string(),
                        "matching.io/release-mixed-safe": release.mixed_version_safe.to_string(),
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 45,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "fsGroupChangePolicy": "OnRootMismatch",
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "affinity": {
                        "podAntiAffinity": {
                            "preferredDuringSchedulingIgnoredDuringExecution": [{
                                "weight": 100,
                                "podAffinityTerm": {
                                    "labelSelector": { "matchLabels": labels_value(&selector) },
                                    "topologyKey": "kubernetes.io/hostname",
                                },
                            }],
                        },
                    },
                    // Spread replicas across nodes and zones. With the
                    // wildcard receiver bind, several replicas may share one
                    // node safely; spreading is for availability, not a
                    // one-subscriber-per-group-per-node restriction.
                    "topologySpreadConstraints": [
                        {
                            "maxSkew": 1,
                            "topologyKey": "kubernetes.io/hostname",
                            "whenUnsatisfiable": "ScheduleAnyway",
                            "labelSelector": { "matchLabels": labels_value(&selector) },
                        },
                        {
                            "maxSkew": 1,
                            "topologyKey": "topology.kubernetes.io/zone",
                            "whenUnsatisfiable": "ScheduleAnyway",
                            "labelSelector": { "matchLabels": labels_value(&selector) },
                        },
                    ],
                    "containers": [market_data_container(ctx)],
                    "volumes": volumes,
                },
            },
        },
    });
    // A Lease-guarded writer needs a service-account token; other market-data
    // pods deliberately do not mount one.
    if ctx.service.spec.history.as_ref().is_some_and(|history| {
        !history.read_only
            && history
                .lease_prefix
                .as_deref()
                .is_some_and(|p| !p.is_empty())
    }) {
        deployment["spec"]["template"]["spec"]["automountServiceAccountToken"] = json!(true);
        deployment["spec"]["template"]["spec"]["serviceAccountName"] = json!("match-marketdata");
    }
    if ctx.service.spec.discovery.k8s {
        // Registration CRs are read through the API server; the pod needs its
        // service-account token and the read-only RBAC rendered below.
        deployment["spec"]["template"]["spec"]["automountServiceAccountToken"] = json!(true);
        deployment["spec"]["template"]["spec"]["serviceAccountName"] = json!("match-marketdata");
    }
    // A writable history service is the single TDengine writer for its
    // symbols. Until storage-level compare-and-set exists, enforce one replica
    // and Recreate so a rolling update cannot overlap two writers. The Lease
    // remains the failover signal; the writer fence rejects a stale takeover.
    if market_data_history_writer(ctx) {
        deployment["spec"]["replicas"] = json!(1);
        deployment["spec"]["strategy"] = json!({ "type": "Recreate" });
    }
    // The HPA owns the replica count; pin it when the service is paused or when
    // every symbol it serves has been stopped.
    if ctx.service.spec.paused || (!ctx.has_active_symbols && !ctx.service.spec.discovery.k8s) {
        deployment["spec"]["replicas"] = json!(0);
    }
    deployment
}

fn market_data_service(ctx: &MarketDataCtx<'_>) -> Value {
    let ws = &ctx.service.spec.websocket;
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {
            "name": ctx.service.name,
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&market_data_selector(ctx)),
            "ports": [{
                "name": "ws",
                "port": ws.port,
                "targetPort": "ws",
                "protocol": "TCP",
                "appProtocol": "http",
            }],
        },
    })
}

fn market_data_ingress(ctx: &MarketDataCtx<'_>) -> Value {
    let ws = &ctx.service.spec.websocket;
    let host = ws.ingress.trim();
    let mut spec = json!({
        "rules": [{
            "host": host,
            "http": {
                "paths": [{
                    "path": "/",
                    "pathType": "Prefix",
                    "backend": {
                        "service": {
                            "name": ctx.service.name,
                            "port": { "name": "ws" },
                        },
                    },
                }],
            },
        }],
    });
    if !ws.tls_secret.trim().is_empty() {
        spec["tls"] = json!([{
            "hosts": [host],
            "secretName": ws.tls_secret,
        }]);
    }
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "Ingress",
        "metadata": {
            "name": ctx.service.name,
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "spec": spec,
    })
}

fn market_data_pdb(ctx: &MarketDataCtx<'_>) -> Value {
    let min_available = ctx.service.spec.min_replicas().saturating_sub(1);
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": format!("{}-marketdata", ctx.service.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "spec": {
            "minAvailable": min_available,
            "selector": { "matchLabels": labels_value(&market_data_selector(ctx)) },
        },
    })
}

fn market_data_hpa(ctx: &MarketDataCtx<'_>) -> Value {
    let spec = &ctx.service.spec;
    // A writable history service must stay at one replica until the storage
    // fence is a true compare-and-set. Keep the HPA object but cap it at one.
    let (min_replicas, max_replicas) = if market_data_history_writer(ctx) {
        (1, 1)
    } else {
        (spec.min_replicas(), spec.max_replicas())
    };
    json!({
        "apiVersion": "autoscaling/v2",
        "kind": "HorizontalPodAutoscaler",
        "metadata": {
            "name": ctx.service.name,
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "spec": {
            "scaleTargetRef": {
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": ctx.service.name,
            },
            "minReplicas": min_replicas,
            "maxReplicas": max_replicas,
            "metrics": [{
                "type": "Resource",
                "resource": {
                    "name": "cpu",
                    "target": {
                        "type": "Utilization",
                        "averageUtilization": spec.autoscaling.target_cpu_utilization,
                    },
                },
            }],
            "behavior": {
                "scaleUp": {
                    "stabilizationWindowSeconds": 30,
                    "policies": [{ "type": "Percent", "value": 100, "periodSeconds": 30 }],
                },
                "scaleDown": {
                    "stabilizationWindowSeconds": 300,
                    "policies": [{ "type": "Percent", "value": 50, "periodSeconds": 60 }],
                },
            },
        },
    })
}

pub(crate) fn validate_mark_nats_subject(subject: &str) -> Result<(), String> {
    if subject.len() > 512 {
        return Err("subject is too long".to_string());
    }
    for token in subject.split('.') {
        if token.is_empty() {
            return Err("subject must not contain empty tokens".to_string());
        }
        if !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(
                "subject tokens may contain only ASCII letters, digits, '_' or '-'".to_string(),
            );
        }
    }
    Ok(())
}

/// Ports used by configured mark sources, defaulting to HTTP(S) ports. A
/// NATS-only source contributes no HTTP port.
fn mark_source_ports(sources: &[crate::model::MarketDataMarkSource]) -> Vec<u16> {
    let mut ports = std::collections::BTreeSet::new();
    for source in sources {
        if source.url.trim().is_empty() {
            continue;
        }
        let after_scheme = source
            .url
            .split_once("://")
            .map_or(source.url.as_str(), |(_, rest)| rest);
        let authority = after_scheme.split('/').next().unwrap_or("");
        let port = authority
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap_or(if source.url.starts_with("https://") {
                443
            } else {
                80
            });
        ports.insert(port);
    }
    ports.into_iter().collect()
}

fn market_data_network_policy(ctx: &MarketDataCtx<'_>) -> Value {
    let ws = &ctx.service.spec.websocket;
    let transport = &ctx.service.spec.transport;
    let mut egress = vec![json!({
        "to": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } } }],
        "ports": [
            { "protocol": "UDP", "port": 53 },
            { "protocol": "TCP", "port": 53 },
        ],
    })];
    let mut ingress = vec![json!({
        "from": [
            { "namespaceSelector": { "matchLabels": { "matching.io/role": "gateway" } } },
            { "namespaceSelector": { "matchLabels": { "matching.io/role": "observability" } } },
            { "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } },
            { "podSelector": { "matchLabels": labels_value(&market_data_selector(ctx)) } },
            { "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-terminal" } } },
        ],
        "ports": [{ "protocol": "TCP", "port": ws.port }],
    })];

    match transport.mode {
        MarketDataTransportMode::Multicast => {
            let mut aeron_ports = Vec::new();
            for group in ctx.service.spec.effective_feed_groups() {
                let channel = group.channel.as_deref().or(transport.channel.as_deref());
                if let Some((_, port)) = channel.and_then(aeron_channel_endpoint)
                    && !aeron_ports.contains(&port)
                {
                    aeron_ports.push(port);
                }
            }
            if aeron_ports.is_empty() {
                aeron_ports.push(24001);
            }
            let aeron_port_rules: Vec<Value> = aeron_ports
                .iter()
                .map(|port| json!({ "protocol": "UDP", "port": port }))
                .collect();
            egress.push(json!({
                "to": [{ "ipBlock": { "cidr": "0.0.0.0/0" } }],
                "ports": aeron_port_rules.clone(),
            }));
            // Stream-2010 snapshot requests go directly to an engine pod's HTTP port.
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": {
                    "app.kubernetes.io/name": "match-engine",
                    "matching.io/cluster-id": ctx.cell.spec.cluster_id
                } } }],
            }));
            ingress.push(json!({
                "from": [{ "podSelector": { "matchLabels": {
                    "app.kubernetes.io/name": "match-engine",
                    "matching.io/cluster-id": ctx.cell.spec.cluster_id
                } } }],
                "ports": aeron_port_rules,
            }));
        }
        MarketDataTransportMode::Nats => {
            // One TCP connection to the shared NATS service. Scope egress to
            // the cell's NATS pods; Core NATS fans out to every replica, so no
            // direct engine connection is needed.
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": nats_selector() } }],
                "ports": [{ "protocol": "TCP", "port": 4222 }],
            }));
        }
        MarketDataTransportMode::Bridge => {}
    }
    if let Some(options) = &ctx.service.spec.options_mark
        && !options.pricer_url.trim().is_empty()
    {
        let ports = mark_source_ports(&[crate::model::MarketDataMarkSource {
            symbol: options.underlying.clone(),
            instrument: options.underlying_id,
            url: options.pricer_url.clone(),
            nats_subject: None,
            poll_ms: options.poll_ms,
        }]);
        let ports: Vec<Value> = ports
            .into_iter()
            .map(|port| json!({ "protocol": "TCP", "port": port }))
            .collect();
        if !ports.is_empty() {
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-options-pricer" } } }],
                "ports": ports,
            }));
        }
    }
    if let Some(options) = &ctx.service.spec.options_mark
        && !options.oi_url.trim().is_empty()
    {
        let ports = mark_source_ports(&[crate::model::MarketDataMarkSource {
            symbol: options.underlying.clone(),
            instrument: options.underlying_id,
            url: options.oi_url.clone(),
            nats_subject: None,
            poll_ms: options.poll_ms,
        }]);
        let ports: Vec<Value> = ports
            .into_iter()
            .map(|port| json!({ "protocol": "TCP", "port": port }))
            .collect();
        if !ports.is_empty() {
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                "ports": ports,
            }));
        }
    }
    if !ctx.service.spec.mark_sources.is_empty() {
        // The mark service is internal; scope egress to its pod label and the
        // ports parsed from the configured URLs instead of opening a
        // namespace-wide rule. NATS-only mark sources add no HTTP egress.
        let ports: Vec<Value> = mark_source_ports(&ctx.service.spec.mark_sources)
            .into_iter()
            .map(|port| json!({ "protocol": "TCP", "port": port }))
            .collect();
        if !ports.is_empty() {
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-perp-mark" } } }],
                "ports": ports,
            }));
        }
    }
    if !ctx.delivery_mark_sources.is_empty() {
        // Delivery mark workers run under the delivery-ledger pod labels.
        let ports: Vec<Value> = mark_source_ports(&ctx.delivery_mark_sources)
            .into_iter()
            .map(|port| json!({ "protocol": "TCP", "port": port }))
            .collect();
        if !ports.is_empty() {
            egress.push(json!({
                "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-delivery-ledger" } } }],
                "ports": ports,
            }));
        }
    }
    if ctx.service.spec.history.is_some() {
        // taosAdapter is internal only: admit the market-data pods to 6041
        // and nothing else. The DSN is a ClusterIP, never a public endpoint.
        // `app: tdengine` is the lab Deployment; `matching.io/role:
        // market-data-history` is the HA StatefulSet contract.
        egress.push(json!({
            "to": [
                { "podSelector": { "matchLabels": { "app": "tdengine" } } },
                { "podSelector": { "matchLabels": { "matching.io/role": "market-data-history" } } },
            ],
            "ports": [{ "protocol": "TCP", "port": 6041 }],
        }));
    }
    if let Some(history) = &ctx.service.spec.history
        && !history.read_only
        && history
            .lease_prefix
            .as_deref()
            .is_some_and(|p| !p.is_empty())
    {
        // The Lease API is a Service ClusterIP. In this lab CNI the policy is
        // evaluated after service DNAT, so neither the ClusterIP nor :443
        // matches; the destination stays configurable. Ports are limited to
        // the Kubernetes API conventions, and a production CNI should set
        // `leaseApiCidr` to the API server endpoint CIDR.
        let cidr = history
            .lease_api_cidr
            .as_deref()
            .filter(|cidr| !cidr.trim().is_empty())
            .unwrap_or("0.0.0.0/0");
        let mut rule = json!({
            "to": [{ "ipBlock": { "cidr": cidr } }],
        });
        if let Some(ports) = &history.lease_api_ports {
            rule["ports"] = json!(
                ports
                    .iter()
                    .map(|port| json!({ "protocol": "TCP", "port": port }))
                    .collect::<Vec<_>>()
            );
        }
        egress.push(rule);
    }
    if ctx.service.spec.discovery.k8s {
        // Registration CRs are read through the Kubernetes API server. On this
        // lab CNI a service ClusterIP is DNATed before policy evaluation, so
        // the default CIDR is broad; production sets the API endpoint CIDR.
        let discovery = &ctx.service.spec.discovery;
        let cidr = discovery
            .api_cidr
            .as_deref()
            .filter(|cidr| !cidr.trim().is_empty())
            .unwrap_or("0.0.0.0/0");
        let ports = discovery.api_ports.clone().unwrap_or_else(|| vec![443]);
        egress.push(json!({
            "to": [{ "ipBlock": { "cidr": cidr } }],
            "ports": ports
                .iter()
                .map(|port| json!({ "protocol": "TCP", "port": port }))
                .collect::<Vec<_>>(),
        }));
    }

    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": format!("{}-marketdata", ctx.service.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&market_data_labels(ctx)),
        },
        "spec": {
            "podSelector": { "matchLabels": labels_value(&market_data_selector(ctx)) },
            "policyTypes": ["Ingress", "Egress"],
            "ingress": ingress,
            "egress": egress,
        },
    })
}

/// Read-only RBAC for registration-CR discovery.
fn market_data_discovery_rbac(ctx: &MarketDataCtx<'_>) -> Vec<Value> {
    if !ctx.service.spec.discovery.k8s {
        return Vec::new();
    }
    let labels = market_data_labels(ctx);
    let namespace = if ctx.service.spec.discovery.namespace.trim().is_empty() {
        ctx.namespace.clone()
    } else {
        ctx.service.spec.discovery.namespace.clone()
    };
    let role = "match-marketdata-registrations";
    vec![
        json!({
            "apiVersion": "v1",
            "kind": "ServiceAccount",
            "metadata": {
                "name": "match-marketdata",
                "namespace": namespace,
                "labels": labels_value(&labels),
            },
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "Role",
            "metadata": {
                "name": role,
                "namespace": namespace,
                "labels": labels_value(&labels),
            },
            "rules": [{
                "apiGroups": ["matching.io"],
                "resources": ["marketdataregistrations"],
                "verbs": ["get", "list", "watch"],
            }],
        }),
        json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "RoleBinding",
            "metadata": {
                "name": role,
                "namespace": namespace,
                "labels": labels_value(&labels),
            },
            "roleRef": {
                "apiGroup": "rbac.authorization.k8s.io",
                "kind": "Role",
                "name": role,
            },
            "subjects": [{
                "kind": "ServiceAccount",
                "name": "match-marketdata",
                "namespace": namespace,
            }],
        }),
    ]
}

/// Render one `MarketDataService` into the fan-out Deployment/Service/PDB/NetworkPolicy/ConfigMap.
///
/// Profile A (direct Aeron multicast) and Profile N (direct NATS) are rendered. The per-pod
/// bridge remains a documented fallback and is rejected until an implementation exists.
///
/// Fails with 422 when a symbol is missing, its shard release differs from the service release,
/// the NATS URL is missing, or the Aeron channel is malformed/unsafe.
/// Derive mark-source poll specs for delivery contracts in enabled delivery
/// ledger cells of the same cell. This removes the need to enumerate every
/// quarterly contract in `MarketDataService.spec.markSources`; the mark worker
/// serves `/v1/mark/<contract>` on the rendered `<cell>-mark` Service.
fn delivery_mark_sources(
    catalog: &Catalog,
    service: &MarketDataService,
    namespace: &str,
    poll_ms: u64,
) -> Vec<crate::model::MarketDataMarkSource> {
    let mut derived = Vec::new();
    for ledger in catalog.delivery_ledger_services.values() {
        if ledger.spec.cell != service.spec.cell || ledger.spec.paused || !ledger.spec.workers.mark
        {
            continue;
        }
        let ledger_namespace = if ledger.namespace.trim().is_empty() {
            namespace
        } else {
            ledger.namespace.trim()
        };
        let url = format!(
            "http://{}-mark.{}.svc.cluster.local:{}",
            dns_label(&ledger.name),
            ledger_namespace,
            DELIVERY_MARK_PORT
        );
        for contract in &ledger.spec.contracts {
            if service
                .spec
                .mark_sources
                .iter()
                .any(|mark| mark.symbol == contract.symbol)
                || derived
                    .iter()
                    .any(|mark: &crate::model::MarketDataMarkSource| mark.symbol == contract.symbol)
            {
                continue;
            }
            derived.push(crate::model::MarketDataMarkSource {
                symbol: contract.symbol.clone(),
                instrument: contract.contract,
                url: url.clone(),
                nats_subject: None,
                poll_ms,
            });
        }
    }
    derived
}

pub fn render_market_data_service(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    let service = catalog.market_data_services.get(name).ok_or_else(|| {
        ApiError::not_found("market_data_not_found", format!("unknown service {name}"))
    })?;
    let cell = catalog.cells.get(&service.spec.cell).ok_or_else(|| {
        market_data_error(
            "cell_missing",
            name,
            format!("cell {} is not registered", service.spec.cell),
        )
    })?;
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or_else(|| {
            if service.namespace.is_empty() {
                cell.namespace.clone()
            } else {
                service.namespace.clone()
            }
        });
    let poll_ms = service
        .spec
        .mark_sources
        .first()
        .map_or(1_000, |mark| mark.poll_ms);
    let delivery_mark_sources = delivery_mark_sources(catalog, service, &namespace, poll_ms);
    let mut mark_sources = service.spec.mark_sources.clone();
    mark_sources.extend(delivery_mark_sources.iter().cloned());
    match service.spec.transport.mode {
        MarketDataTransportMode::Multicast => {
            let groups = service.spec.effective_feed_groups();
            let mut channels = Vec::new();
            for group in &groups {
                let channel = group
                    .channel
                    .as_deref()
                    .or(service.spec.transport.channel.as_deref())
                    .ok_or_else(|| {
                        market_data_error(
                            "market_data_channel",
                            name,
                            format!(
                                "feed group {} needs its own channel or spec.transport.channel",
                                group.name
                            ),
                        )
                    })?;
                if !channels.contains(&channel) {
                    channels.push(channel);
                }
            }
            if channels.is_empty() {
                return Err(market_data_error(
                    "market_data_channel",
                    name,
                    "multicast transport requires spec.transport.channel or per-group channels",
                ));
            }
            for channel in channels {
                let Some((host, _)) = aeron_channel_endpoint(channel) else {
                    return Err(market_data_error(
                        "market_data_channel",
                        name,
                        format!("cannot parse endpoint from Aeron channel {channel}"),
                    ));
                };
                if let Ok(address) = host.parse::<std::net::Ipv4Addr>()
                    && is_multicast_ipv4(&host)
                    && address.octets()[3] % 2 == 0
                {
                    return Err(market_data_error(
                        "market_data_channel_even",
                        name,
                        format!(
                            "Aeron requires an odd multicast data address; {host} has an even last octet"
                        ),
                    ));
                }
            }
        }
        MarketDataTransportMode::Nats => {
            if service
                .spec
                .transport
                .nats_url
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                return Err(market_data_error(
                    "market_data_nats_url",
                    name,
                    "NATS transport requires spec.transport.natsUrl",
                ));
            }
        }
        MarketDataTransportMode::Bridge => {
            return Err(market_data_error(
                "market_data_transport",
                name,
                "the per-pod Aeron bridge is not implemented; use multicast or NATS",
            ));
        }
    }

    let declared = service.spec.symbol_names();
    if declared.is_empty() && !service.spec.discovery.k8s {
        return Err(market_data_error(
            "market_data_symbols",
            name,
            "declare at least one symbol or feed group",
        ));
    }
    // A disabled engine deployment (stopped symbol) leaves the feed. Resolve every
    // declared symbol so a stale name is still rejected, but only render the
    // active ones into the container and the ConfigMap.
    let active: std::collections::BTreeSet<String> =
        catalog.market_data_symbols(service).into_iter().collect();
    let mut symbols = Vec::new();
    for symbol_name in declared {
        let symbol = catalog.symbols.get(&symbol_name).ok_or_else(|| {
            market_data_error(
                "symbol_missing",
                name,
                format!("unknown symbol {symbol_name}"),
            )
        })?;
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == symbol_name)
            .ok_or_else(|| {
                market_data_error(
                    "deployment_missing",
                    name,
                    format!("symbol {symbol_name} has no engine deployment"),
                )
            })?;
        let shard = catalog
            .shards
            .get(&deployment.spec.shard_ref)
            .ok_or_else(|| {
                market_data_error(
                    "shard_missing",
                    name,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                )
            })?;
        if shard.spec.release.wire_version != service.spec.release.wire_version {
            return Err(market_data_error(
                "market_data_release",
                name,
                format!(
                    "market-data wire version {} does not match shard {} wire version {}",
                    service.spec.release.wire_version, shard.name, shard.spec.release.wire_version
                ),
            ));
        }
        if !active.contains(&symbol_name) {
            continue;
        }
        let (channel, nats_prefix, stream_base) = match service.spec.transport.mode {
            MarketDataTransportMode::Multicast => {
                let channel = service.spec.channel_for(&symbol_name).ok_or_else(|| {
                    market_data_error(
                        "market_data_channel",
                        name,
                        format!("symbol {symbol_name} has no feed-group or transport channel"),
                    )
                })?;
                (
                    Some(channel),
                    None,
                    service.spec.stream_base_for(&symbol_name),
                )
            }
            MarketDataTransportMode::Nats => {
                let feed =
                    feed::nats_feed(catalog, &cell.name, &symbol_name).unwrap_or_else(|| {
                        feed::NatsFeed {
                            prefix: format!("md.{}.{}", cell.name, symbol_name),
                            stream_base: service.spec.stream_base_for(&symbol_name),
                        }
                    });
                (None, Some(feed.prefix), feed.stream_base)
            }
            MarketDataTransportMode::Bridge => {
                (None, None, service.spec.stream_base_for(&symbol_name))
            }
        };
        symbols.push(MarketDataSymbol {
            symbol,
            stream_base,
            channel,
            nats_subject_prefix: nats_prefix,
        });
    }
    let mut mark_symbols = std::collections::BTreeSet::new();
    let mut mark_poll_ms = None;
    for mark in &mark_sources {
        let declared_active = symbols.iter().any(|entry| entry.symbol.name == mark.symbol);
        // Discovery-only registrations may create the symbol after startup;
        // its mark source waits for that runtime (same rule as main.rs).
        let discovered = service.spec.discovery.k8s && catalog.symbols.contains_key(&mark.symbol);
        if !declared_active && !discovered {
            return Err(market_data_error(
                "market_data_mark_symbol",
                name,
                format!(
                    "mark source {} is not an active symbol of this service",
                    mark.symbol
                ),
            ));
        }
        if !mark_symbols.insert(mark.symbol.clone()) {
            return Err(market_data_error(
                "market_data_mark_symbol",
                name,
                format!("duplicate mark source for {}", mark.symbol),
            ));
        }
        if mark.instrument == 0 {
            return Err(market_data_error(
                "market_data_mark",
                name,
                format!("mark source {} needs a positive instrument", mark.symbol),
            ));
        }
        let url = mark.url.trim();
        if !url.is_empty() && !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(market_data_error(
                "market_data_mark",
                name,
                format!("mark source {} needs an http(s) URL", mark.symbol),
            ));
        }
        let subject = mark
            .nats_subject
            .as_deref()
            .map(str::trim)
            .filter(|subject| !subject.is_empty());
        if url.is_empty() && subject.is_none() {
            return Err(market_data_error(
                "market_data_mark",
                name,
                format!(
                    "mark source {} needs an http(s) URL or a natsSubject",
                    mark.symbol
                ),
            ));
        }
        if let Some(subject) = subject {
            validate_mark_nats_subject(subject).map_err(|message| {
                market_data_error(
                    "market_data_mark",
                    name,
                    format!("mark source {} natsSubject: {message}", mark.symbol),
                )
            })?;
            if service.spec.transport.mode != MarketDataTransportMode::Nats {
                return Err(market_data_error(
                    "market_data_mark",
                    name,
                    format!(
                        "mark source {} uses natsSubject, so transport.mode must be nats",
                        mark.symbol
                    ),
                ));
            }
        }
        if !(100..=60_000).contains(&mark.poll_ms) {
            return Err(market_data_error(
                "market_data_mark",
                name,
                format!("mark source {} pollMs must be 100..=60000", mark.symbol),
            ));
        }
        if let Some(previous) = mark_poll_ms
            && previous != mark.poll_ms
        {
            return Err(market_data_error(
                "market_data_mark",
                name,
                "all mark sources must use the same pollMs (one --mark-poll-ms arg)",
            ));
        }
        mark_poll_ms = Some(mark.poll_ms);
    }
    let has_active_symbols = !symbols.is_empty();
    let ctx = MarketDataCtx {
        service,
        cell,
        namespace,
        symbols,
        mark_sources,
        delivery_mark_sources,
        has_active_symbols,
    };
    let config = market_data_config(&ctx);
    let mut objects = vec![
        market_data_config_map(&ctx, &config),
        market_data_deployment(&ctx, &config),
        market_data_service(&ctx),
        market_data_pdb(&ctx),
        market_data_network_policy(&ctx),
    ];
    objects.extend(market_data_discovery_rbac(&ctx));
    if market_data_history_writer(&ctx) {
        objects.push(market_data_history_spool_pvc(&ctx));
    }
    if !service.spec.websocket.ingress.trim().is_empty() {
        objects.push(market_data_ingress(&ctx));
    }
    // An HPA would scale a zero-symbol service back up, so omit it until a
    // symbol is started again.
    if !service.spec.paused && (ctx.has_active_symbols || service.spec.discovery.k8s) {
        objects.push(market_data_hpa(&ctx));
    }
    Ok(objects)
}

/// Label that ties every rendered object to one `OrderSystem`.
pub const ORDER_SYSTEM_LABEL: &str = "matching.io/order-system";

struct OrderSystemTargetResolved {
    id: String,
    label: String,
    engine: String,
    engine_id: u64,
    product: OrderSystemProduct,
    /// All Raft members (node id + HTTP addr) for leader discovery/failover.
    engine_members: Vec<(u64, String)>,
    ledger_addr: Option<String>,
    ledger_target: Option<u64>,
    ledger_shards: Vec<crate::model::OrderSystemLedgerShard>,
    perp_ledger_addr: Option<String>,
    perp_ledger_shards: Vec<crate::model::OrderSystemLedgerShard>,
    perp_instrument: Option<u32>,
    perp_target: Option<u64>,
    perp_mark_addr: Option<String>,
    options_ledger_addr: Option<String>,
    options_contract: Option<u32>,
    options_target: Option<u64>,
    options_pricer_addr: Option<String>,
    market_data_addr: Option<String>,
    market_data_symbol: Option<String>,
    options_underlying: Option<String>,
    delivery_ledger_addr: Option<String>,
    delivery_ledger_shards: Vec<crate::model::OrderSystemLedgerShard>,
    delivery_contract: Option<u32>,
    delivery_target: Option<u64>,
    delivery_mark_addr: Option<String>,
    delivery_expiry_ts: Option<u64>,
    delivery_last_trade_ts: Option<u64>,
    delivery_settlement_ts: Option<u64>,
    delivery_contract_type: Option<String>,
    delivery_display_alias: Option<String>,
    delivery_multiplier: Option<String>,
    /// Option series terms so the BFF can map an API symbol to a target
    /// without probing every backend's contract.
    options_expiry_ts: Option<u64>,
    options_strike: Option<String>,
    options_right: Option<String>,
    options_multiplier: Option<String>,
    options_last_trade_ts: Option<u64>,
    options_settlement_ts: Option<u64>,
    options_cutoff_time: Option<u64>,
    /// Symbol-level accuracy configuration from the LiveContract billboard
    /// (falling back to the source TradingSymbol/OptionSeries spec).
    price_decimals: Option<u8>,
    price_tick: Option<String>,
    quantity_decimals: Option<u8>,
    quantity_step: Option<String>,
    quote_decimals: Option<u8>,
    /// Optional exchange calendar/regular-session hours from the symbol.
    market_hours: Option<crate::model::MarketHoursSpec>,
    /// LiveContract phase/revision projection (empty/0 when not yet available).
    phase: String,
    chain_revision: u64,
    /// LiveContract family group (`QQQ-261225`); empty before projection.
    group: String,
}

struct OrderSystemCtx<'a> {
    system: &'a OrderSystem,
    cell: &'a Cell,
    namespace: String,
    targets: Vec<OrderSystemTargetResolved>,
    /// Monotonic revision for the reloadable options target ConfigMap. Uses
    /// the OptionLedgerService chain revision because per-family revisions can
    /// decrease when a chain is removed, while the BFF reloader rejects an
    /// older root revision.
    options_catalog_revision: u64,
}

fn order_system_labels(ctx: &OrderSystemCtx<'_>, shard: Option<&str>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/name".to_string(),
        "match-order-system".to_string(),
    );
    labels.insert(
        "app.kubernetes.io/instance".to_string(),
        ctx.system.name.clone(),
    );
    labels.insert(ORDER_SYSTEM_LABEL.to_string(), ctx.system.name.clone());
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    if let Some(shard) = shard {
        labels.insert("matching.io/order-shard".to_string(), shard.to_string());
    }
    labels
}

/// Metadata labels include the pruner's managed-by marker; the selector labels
/// deliberately do not, because `spec.selector` is immutable and adding a
/// label to an existing Deployment would be rejected by the API server.
fn order_system_meta_labels(
    ctx: &OrderSystemCtx<'_>,
    shard: Option<&str>,
) -> BTreeMap<String, String> {
    let mut labels = order_system_labels(ctx, shard);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn order_system_shard_value(shard: &crate::model::OrderSystemLedgerShard) -> Value {
    let mut entry = json!({
        "addr": shard.addr,
        "fromUser": shard.from_user,
    });
    if !shard.projection_stream.trim().is_empty() {
        entry["projectionStream"] = json!(shard.projection_stream.trim());
    }
    if let Some(to) = shard.to_user {
        entry["toUser"] = json!(to);
    }
    entry
}

fn order_system_target_value(target: &OrderSystemTargetResolved) -> Value {
    let mut entry = json!({
        "id": target.id,
        "label": target.label,
        "engine": target.engine,
        "engineId": target.engine_id,
        "product": target.product,
        "engineMembers": target
            .engine_members
            .iter()
            .map(|(node_id, addr)| json!({ "nodeId": node_id, "addr": addr }))
            .collect::<Vec<_>>(),
    });
    if let Some(addr) = &target.ledger_addr {
        entry["ledgerAddr"] = json!(addr);
    }
    if let Some(id) = target.ledger_target {
        entry["ledgerTarget"] = json!(id);
    }
    if !target.ledger_shards.is_empty() {
        entry["ledgerShards"] = Value::Array(
            target
                .ledger_shards
                .iter()
                .map(order_system_shard_value)
                .collect(),
        );
    }
    if let Some(addr) = &target.perp_ledger_addr {
        entry["perpLedgerAddr"] = json!(addr);
    }
    if !target.perp_ledger_shards.is_empty() {
        entry["perpLedgerShards"] = Value::Array(
            target
                .perp_ledger_shards
                .iter()
                .map(order_system_shard_value)
                .collect(),
        );
    }
    if let Some(id) = target.perp_instrument {
        entry["perpInstrument"] = json!(id);
    }
    if let Some(id) = target.perp_target {
        entry["perpTarget"] = json!(id);
    }
    if let Some(addr) = &target.perp_mark_addr {
        entry["perpMarkAddr"] = json!(addr);
    }
    if let Some(addr) = &target.options_ledger_addr {
        entry["optionsLedgerAddr"] = json!(addr);
    }
    if let Some(contract) = target.options_contract {
        entry["optionsContract"] = json!(contract);
    }
    if let Some(target_id) = target.options_target {
        entry["optionsTarget"] = json!(target_id);
    }
    if let Some(addr) = &target.options_pricer_addr {
        entry["optionsPricerAddr"] = json!(addr);
    }
    if let Some(addr) = &target.market_data_addr {
        entry["marketDataAddr"] = json!(addr);
    }
    if let Some(symbol) = &target.market_data_symbol {
        entry["marketDataSymbol"] = json!(symbol);
    }
    if let Some(underlying) = &target.options_underlying {
        entry["optionsUnderlying"] = json!(underlying);
    }
    if let Some(expiry_ts) = target.options_expiry_ts {
        entry["optionsExpiryTs"] = json!(expiry_ts);
    }
    if let Some(strike) = &target.options_strike {
        entry["optionsStrike"] = json!(strike);
    }
    if let Some(right) = &target.options_right {
        entry["optionsRight"] = json!(right);
    }
    if let Some(multiplier) = &target.options_multiplier {
        entry["optionsMultiplier"] = json!(multiplier);
    }
    if let Some(ts) = target.options_last_trade_ts {
        entry["optionsLastTradeTs"] = json!(ts);
    }
    if let Some(ts) = target.options_settlement_ts {
        entry["optionsSettlementTs"] = json!(ts);
    }
    if let Some(ts) = target.options_cutoff_time {
        entry["optionsCutoffTime"] = json!(ts);
    }
    if let Some(addr) = &target.delivery_ledger_addr {
        entry["deliveryLedgerAddr"] = json!(addr);
    }
    if !target.delivery_ledger_shards.is_empty() {
        entry["deliveryLedgerShards"] = Value::Array(
            target
                .delivery_ledger_shards
                .iter()
                .map(order_system_shard_value)
                .collect(),
        );
    }
    if let Some(contract) = target.delivery_contract {
        entry["deliveryContract"] = json!(contract);
    }
    if let Some(target_id) = target.delivery_target {
        entry["deliveryTarget"] = json!(target_id);
    }
    if let Some(addr) = &target.delivery_mark_addr {
        entry["deliveryMarkAddr"] = json!(addr);
    }
    if let Some(ts) = target.delivery_expiry_ts {
        entry["deliveryExpiryTs"] = json!(ts);
    }
    if let Some(ts) = target.delivery_last_trade_ts {
        entry["deliveryLastTradeTs"] = json!(ts);
    }
    if let Some(ts) = target.delivery_settlement_ts {
        entry["deliverySettlementTs"] = json!(ts);
    }
    if let Some(value) = &target.delivery_contract_type {
        entry["deliveryContractType"] = json!(value);
    }
    if let Some(value) = &target.delivery_display_alias {
        entry["deliveryDisplayAlias"] = json!(value);
    }
    if let Some(value) = &target.delivery_multiplier {
        entry["deliveryMultiplier"] = json!(value);
    }
    if let Some(decimals) = target.price_decimals {
        entry["priceDecimals"] = json!(decimals);
    }
    if let Some(tick) = &target.price_tick {
        entry["priceTick"] = json!(tick);
    }
    if let Some(decimals) = target.quantity_decimals {
        entry["quantityDecimals"] = json!(decimals);
    }
    if let Some(step) = &target.quantity_step {
        entry["quantityStep"] = json!(step);
    }
    if let Some(decimals) = target.quote_decimals {
        entry["quoteDecimals"] = json!(decimals);
    }
    if let Some(market_hours) = &target.market_hours {
        entry["marketHours"] = json!(market_hours);
    }
    if !target.phase.is_empty() {
        entry["phase"] = json!(target.phase);
    }
    if target.chain_revision > 0 {
        entry["chainRevision"] = json!(target.chain_revision);
    }
    if !target.group.is_empty() {
        entry["group"] = json!(target.group);
    }
    entry
}

fn order_system_config(ctx: &OrderSystemCtx<'_>) -> Value {
    let targets: Vec<Value> = ctx.targets.iter().map(order_system_target_value).collect();
    json!({ "targets": targets })
}

/// Whether an explicit options-discovery target is retired from the BFF
/// catalog. The ledger-aware LiveContract phase is authoritative: a calendar
/// Delisted date whose contract is still `ExpiryHalt`/`Settling`/`Settled` in
/// the ledger must remain visible so positions, orders and settlements can
/// resolve their historical metadata until the ledger reports `Delisted`.
fn option_target_retired(calendar: Phase, live_phase: Option<&str>) -> bool {
    match live_phase.map(|phase| phase.trim().to_ascii_lowercase()) {
        Some(phase) if phase == "delisted" => true,
        Some(_) => false,
        None => calendar == Phase::Delisted,
    }
}

/// One-shot `(ledger service, contract, target)` index over the operator's
/// LiveContract projection. Only options contracts participate; the service
/// name is part of the key because contract/target ids are cell-scoped, not
/// globally unique.
fn live_option_targets(
    live_contracts: &BTreeMap<String, LiveContract>,
) -> std::collections::HashMap<(&str, u32, u64), &LiveContract> {
    live_contracts
        .values()
        .filter(|live| live.spec.product == LiveProduct::Option)
        .filter_map(|live| {
            live.spec.ledger.as_ref().map(|ledger| {
                (
                    (ledger.service.as_str(), ledger.contract, ledger.target),
                    live,
                )
            })
        })
        .collect()
}

/// Resolves `OrderSystem.spec.optionsDiscovery` from the referenced cells'
/// active bindings. The output uses the same `TargetSpec` shape as the static
/// file; the BFF merges both by target id. Retired (`Delisted`) dates are
/// omitted so a new date only updates this file (#56/D1b/D2).
fn order_system_options_targets(
    catalog: &Catalog,
    system: &OrderSystem,
    namespace: &str,
    live_contracts: &BTreeMap<String, LiveContract>,
) -> Result<Vec<OrderSystemTargetResolved>, ApiError> {
    let live_by_target = live_option_targets(live_contracts);
    let mut targets = Vec::new();
    for discovery in &system.spec.options_discovery {
        let service_name = discovery.ledger_service.trim();
        if service_name.is_empty() {
            return Err(market_data_error(
                "order_system_options_discovery",
                &system.name,
                "optionsDiscovery.ledgerService is required",
            ));
        }
        let service = catalog
            .option_ledger_services
            .get(service_name)
            .ok_or_else(|| {
                market_data_error(
                    "order_system_options_discovery",
                    &system.name,
                    format!("unknown OptionLedgerService {service_name}"),
                )
            })?;
        let ledger_namespace = if service.namespace.is_empty() {
            namespace
        } else {
            service.namespace.as_str()
        };
        let ledger_addr = format!(
            "{}.{}.svc.cluster.local:{}",
            dns_label(&service.name),
            ledger_namespace,
            service.spec.api_port
        );
        for binding in &service.spec.contracts {
            let series = catalog.option_series.get(&binding.series).ok_or_else(|| {
                market_data_error(
                    "order_system_options_discovery",
                    &system.name,
                    format!("unknown option series {}", binding.series),
                )
            })?;
            let expiry = catalog.option_expiry(&series.spec.expiry).ok_or_else(|| {
                market_data_error(
                    "order_system_options_discovery",
                    &system.name,
                    format!("unknown option expiry {}", series.spec.expiry),
                )
            })?;
            let (phase, _) = option_expiry_phase(&expiry.spec, crate::store::now_epoch() * 1_000);
            let live = live_by_target
                .get(&(service.name.as_str(), binding.contract, binding.target))
                .copied();
            if option_target_retired(phase, live.map(|live| live.status.phase.as_str())) {
                continue;
            }
            let underlying = catalog
                .option_underlying(&series.spec.underlying)
                .ok_or_else(|| {
                    market_data_error(
                        "order_system_options_discovery",
                        &system.name,
                        format!("unknown option underlying {}", series.spec.underlying),
                    )
                })?;
            let symbol = catalog.symbols.get(&series.spec.symbol).ok_or_else(|| {
                market_data_error(
                    "order_system_options_discovery",
                    &system.name,
                    format!("unknown trading symbol {}", series.spec.symbol),
                )
            })?;
            let deployment = catalog
                .deployments
                .values()
                .filter(|deployment| {
                    deployment.spec.symbol_ref == series.spec.symbol
                        && deployment.spec.desired_state != DeploymentState::Disabled
                })
                .min_by_key(|deployment| deployment.name.as_str())
                .ok_or_else(|| {
                    market_data_error(
                        "order_system_options_discovery",
                        &system.name,
                        format!(
                            "symbol {} has no active engine deployment",
                            series.spec.symbol
                        ),
                    )
                })?;
            let shard = catalog
                .shards
                .get(&deployment.spec.shard_ref)
                .ok_or_else(|| {
                    market_data_error(
                        "order_system_options_discovery",
                        &system.name,
                        format!(
                            "deployment {} references unknown shard {}",
                            deployment.name, deployment.spec.shard_ref
                        ),
                    )
                })?;
            let shard_namespace = if shard.namespace.is_empty() {
                ledger_namespace
            } else {
                shard.namespace.as_str()
            };
            let supervisor = shard.spec.class == ShardClass::Packed
                && shard.spec.packing.mode == PackingMode::Supervisor;
            let engine = if supervisor {
                slot_service_addr(
                    shard.workload_name(),
                    deployment.spec.placement.slot,
                    shard_namespace,
                    deployment.spec.placement.http_port,
                )
            } else {
                format!(
                    "{}-leader.{}.svc.cluster.local:{}",
                    dns_label(shard.workload_name()),
                    shard_namespace,
                    deployment.spec.placement.http_port
                )
            };
            let engine_members = (0..shard.spec.replicas)
                .map(|ordinal| {
                    (
                        deployment.spec.raft_id_offset + u64::from(ordinal),
                        format!(
                            "{}-{}.{}-headless.{}.svc.cluster.local:{}",
                            shard.workload_name(),
                            ordinal,
                            shard.workload_name(),
                            shard_namespace,
                            deployment.spec.placement.http_port
                        ),
                    )
                })
                .collect();
            targets.push(OrderSystemTargetResolved {
                id: symbol.name.clone(),
                label: format!(
                    "{} {} {} {}",
                    underlying.spec.code,
                    series.spec.expiry,
                    series.spec.strike,
                    if series.spec.right.eq_ignore_ascii_case("put") {
                        "P"
                    } else {
                        "C"
                    }
                ),
                engine,
                engine_id: binding.engine_id,
                phase: live.map_or_else(String::new, |live| live.status.phase.as_str().to_string()),
                chain_revision: live.map_or(0, |live| {
                    live.status
                        .group
                        .as_ref()
                        .map(|group| group.chain_revision)
                        .filter(|revision| *revision > 0)
                        .unwrap_or(live.status.chain_revision)
                }),
                group: live.map_or_else(String::new, |live| live.spec.family.clone()),
                product: OrderSystemProduct::Options,
                engine_members,
                ledger_addr: None,
                ledger_target: None,
                ledger_shards: Vec::new(),
                perp_ledger_addr: None,
                perp_ledger_shards: Vec::new(),
                perp_instrument: None,
                perp_target: None,
                perp_mark_addr: None,
                options_ledger_addr: Some(ledger_addr.clone()),
                options_contract: Some(binding.contract),
                options_target: Some(binding.target),
                options_pricer_addr: (!discovery.pricer_addr.trim().is_empty())
                    .then(|| discovery.pricer_addr.trim().to_string()),
                market_data_addr: (!discovery.market_data_addr.trim().is_empty())
                    .then(|| discovery.market_data_addr.trim().to_string()),
                market_data_symbol: Some(series.spec.symbol.clone()),
                options_underlying: Some(underlying.spec.code.clone()),
                options_expiry_ts: Some(expiry.spec.expiry_ts),
                options_strike: Some(series.spec.strike.clone()),
                options_right: Some(series.spec.right.clone()),
                options_multiplier: Some(series.spec.multiplier.clone()),
                options_last_trade_ts: Some(expiry.spec.last_trade_ts),
                options_settlement_ts: Some(expiry.spec.settlement_ts),
                options_cutoff_time: Some(
                    expiry
                        .spec
                        .last_trade_ts
                        .saturating_sub(expiry.spec.cutoff_ms),
                ),
                delivery_ledger_addr: None,
                delivery_ledger_shards: Vec::new(),
                delivery_contract: None,
                delivery_target: None,
                delivery_mark_addr: None,
                delivery_expiry_ts: None,
                delivery_last_trade_ts: None,
                delivery_settlement_ts: None,
                delivery_contract_type: None,
                delivery_display_alias: None,
                delivery_multiplier: None,
                price_decimals: live
                    .and_then(|live| live.spec.terms.price_decimals)
                    .or_else(|| crate::validate::decimal_places(&series.spec.price_tick)),
                price_tick: live
                    .map(|live| live.spec.terms.tick.clone())
                    .filter(|tick| !tick.is_empty())
                    .or_else(|| Some(series.spec.price_tick.clone())),
                quantity_decimals: live
                    .and_then(|live| live.spec.terms.quantity_decimals)
                    .or_else(|| crate::validate::decimal_places(&series.spec.qty_step)),
                quantity_step: live
                    .map(|live| live.spec.terms.lot.clone())
                    .filter(|lot| !lot.is_empty())
                    .or_else(|| Some(series.spec.qty_step.clone())),
                quote_decimals: Some(2),
                market_hours: None,
            });
        }
    }
    Ok(targets)
}

/// Resolve `OrderSystem.spec.deliveryDiscovery` from the referenced cells'
/// active `DeliveryLedgerService.spec.contracts`. The output uses the same
/// `TargetSpec` shape as the static file; the BFF merges both by target id.
/// A retiring contract stays visible while it is still bound (including its
/// administrative-close drain); the operator removes the binding after the
/// ledger reports `Delisted`, at which point the next reload drops the target.
fn order_system_delivery_targets(
    catalog: &Catalog,
    system: &OrderSystem,
    namespace: &str,
    live_contracts: &BTreeMap<String, LiveContract>,
) -> Result<Vec<OrderSystemTargetResolved>, ApiError> {
    let mut targets = Vec::new();
    for discovery in &system.spec.delivery_discovery {
        let service_name = discovery.ledger_service.trim();
        if service_name.is_empty() {
            return Err(market_data_error(
                "order_system_delivery_discovery",
                &system.name,
                "deliveryDiscovery.ledgerService is required",
            ));
        }
        let service = catalog
            .delivery_ledger_services
            .get(service_name)
            .ok_or_else(|| {
                market_data_error(
                    "order_system_delivery_discovery",
                    &system.name,
                    format!("unknown DeliveryLedgerService {service_name}"),
                )
            })?;
        let ledger_namespace = if service.namespace.is_empty() {
            namespace
        } else {
            service.namespace.as_str()
        };
        let ledger_addr = format!(
            "{}.{}.svc.cluster.local:{}",
            dns_label(&service.name),
            ledger_namespace,
            service.spec.api_port
        );
        let mark_addr = if discovery.mark_addr.trim().is_empty() {
            format!(
                "http://{}-mark.{}.svc.cluster.local:{}",
                dns_label(&service.name),
                ledger_namespace,
                DELIVERY_MARK_PORT
            )
        } else {
            discovery.mark_addr.trim().to_string()
        };
        for contract in &service.spec.contracts {
            let symbol = catalog.symbols.get(&contract.symbol).ok_or_else(|| {
                market_data_error(
                    "order_system_delivery_discovery",
                    &system.name,
                    format!("unknown trading symbol {}", contract.symbol),
                )
            })?;
            let deployment = catalog
                .deployments
                .values()
                .filter(|deployment| {
                    deployment.spec.symbol_ref == symbol.name
                        && deployment.spec.desired_state != DeploymentState::Disabled
                })
                .min_by_key(|deployment| deployment.name.as_str())
                .ok_or_else(|| {
                    market_data_error(
                        "order_system_delivery_discovery",
                        &system.name,
                        format!("symbol {} has no active engine deployment", contract.symbol),
                    )
                })?;
            let shard = catalog
                .shards
                .get(&deployment.spec.shard_ref)
                .ok_or_else(|| {
                    market_data_error(
                        "order_system_delivery_discovery",
                        &system.name,
                        format!(
                            "deployment {} references unknown shard {}",
                            deployment.name, deployment.spec.shard_ref
                        ),
                    )
                })?;
            let shard_namespace = if shard.namespace.is_empty() {
                ledger_namespace
            } else {
                shard.namespace.as_str()
            };
            let supervisor = shard.spec.class == ShardClass::Packed
                && shard.spec.packing.mode == PackingMode::Supervisor;
            let engine = if supervisor {
                slot_service_addr(
                    shard.workload_name(),
                    deployment.spec.placement.slot,
                    shard_namespace,
                    deployment.spec.placement.http_port,
                )
            } else {
                format!(
                    "{}-leader.{}.svc.cluster.local:{}",
                    dns_label(shard.workload_name()),
                    shard_namespace,
                    deployment.spec.placement.http_port
                )
            };
            let engine_members = (0..shard.spec.replicas)
                .map(|ordinal| {
                    (
                        deployment.spec.raft_id_offset + u64::from(ordinal),
                        format!(
                            "{}-{}.{}-headless.{}.svc.cluster.local:{}",
                            shard.workload_name(),
                            ordinal,
                            shard.workload_name(),
                            shard_namespace,
                            deployment.spec.placement.http_port
                        ),
                    )
                })
                .collect();
            let live = live_contracts.values().find(|live| {
                live.spec.product == LiveProduct::Delivery
                    && live.spec.symbol == symbol.name
                    && live.spec.ledger.as_ref().is_some_and(|ledger| {
                        ledger.service == service.name && ledger.contract == contract.contract
                    })
            });
            let phase =
                live.map_or_else(String::new, |live| live.status.phase.as_str().to_string());
            let chain_revision = live.map_or(0, |live| live.status.chain_revision);
            let group = crate::model::delivery_display_symbol(
                &symbol.spec.base.code,
                &symbol.spec.quote.code,
                contract.expiry_ts,
            );
            let label = format!(
                "{}/{} {}",
                symbol.spec.base.code,
                symbol.spec.quote.code,
                if contract.contract_type == crate::model::DeliveryContractType::CurrentQuarter {
                    "Current Quarter"
                } else {
                    "Next Quarter"
                }
            );
            targets.push(OrderSystemTargetResolved {
                id: symbol.name.clone(),
                label,
                engine,
                engine_id: contract.engine_id(),
                phase,
                chain_revision,
                group,
                product: OrderSystemProduct::Delivery,
                engine_members,
                ledger_addr: None,
                ledger_target: None,
                ledger_shards: Vec::new(),
                perp_ledger_addr: None,
                perp_ledger_shards: Vec::new(),
                perp_instrument: None,
                perp_target: None,
                perp_mark_addr: None,
                options_ledger_addr: None,
                options_contract: None,
                options_target: None,
                options_pricer_addr: None,
                market_data_addr: None,
                market_data_symbol: None,
                options_underlying: None,
                delivery_ledger_addr: Some(ledger_addr.clone()),
                delivery_ledger_shards: Vec::new(),
                delivery_contract: Some(contract.contract),
                delivery_target: Some(contract.target),
                delivery_mark_addr: Some(mark_addr.clone()),
                delivery_expiry_ts: Some(contract.expiry_ts),
                delivery_last_trade_ts: Some(contract.effective_last_trade_ts()),
                delivery_settlement_ts: Some(contract.effective_settlement_ts()),
                delivery_contract_type: Some(contract.contract_type.as_str().to_string()),
                delivery_display_alias: contract.display_alias.clone(),
                delivery_multiplier: Some(contract.multiplier.clone()),
                price_decimals: crate::validate::decimal_places(&contract.price_tick),
                price_tick: Some(contract.price_tick.clone()),
                quantity_decimals: crate::validate::decimal_places(&contract.qty_step),
                quantity_step: Some(contract.qty_step.clone()),
                quote_decimals: Some(symbol.spec.quote.decimals),
                market_hours: None,
                options_expiry_ts: None,
                options_strike: None,
                options_right: None,
                options_multiplier: None,
                options_last_trade_ts: None,
                options_settlement_ts: None,
                options_cutoff_time: None,
            });
        }
    }
    Ok(targets)
}

/// Compact resolution of `OrderSystem.spec.deliveryDiscovery` for the
/// manager API/GUI. Counts active contracts the BFF will load from each
/// referenced `DeliveryLedgerService`.
pub fn order_system_delivery_discovery_summary(
    catalog: &Catalog,
    system: &OrderSystem,
) -> Result<Vec<Value>, ApiError> {
    if system.spec.delivery_discovery.is_empty() {
        return Ok(Vec::new());
    }
    let cell = catalog.cells.get(&system.spec.cell).ok_or_else(|| {
        market_data_error(
            "order_system_cell",
            &system.name,
            format!("cell {} is not registered", system.spec.cell),
        )
    })?;
    let namespace = if system.namespace.is_empty() {
        cell.namespace.clone()
    } else {
        system.namespace.clone()
    };
    let targets = order_system_delivery_targets(catalog, system, &namespace, &BTreeMap::new())?;
    let mut entries = Vec::with_capacity(system.spec.delivery_discovery.len());
    for discovery in &system.spec.delivery_discovery {
        let service_name = discovery.ledger_service.trim();
        let service = catalog.delivery_ledger_services.get(service_name);
        let ledger_namespace = service.map_or_else(
            || namespace.clone(),
            |service| {
                if service.namespace.is_empty() {
                    namespace.clone()
                } else {
                    service.namespace.clone()
                }
            },
        );
        let ledger_addr = service.map_or_else(String::new, |service| {
            format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&service.name),
                ledger_namespace,
                service.spec.api_port
            )
        });
        let matching: Vec<&OrderSystemTargetResolved> = targets
            .iter()
            .filter(|target| target.delivery_ledger_addr.as_deref() == Some(ledger_addr.as_str()))
            .collect();
        let mark_addr = if discovery.mark_addr.trim().is_empty() {
            service.map_or_else(String::new, |service| {
                format!(
                    "http://{}-mark.{}.svc.cluster.local:{}",
                    dns_label(&service.name),
                    ledger_namespace,
                    DELIVERY_MARK_PORT
                )
            })
        } else {
            discovery.mark_addr.trim().to_string()
        };
        entries.push(json!({
            "ledgerService": service_name,
            "ledgerNamespace": ledger_namespace,
            "ledgerAddr": ledger_addr,
            "markAddr": mark_addr,
            "contractCount": matching.len(),
        }));
    }
    Ok(entries)
}

fn order_system_delivery_config_map(
    ctx: &OrderSystemCtx<'_>,
    delivery: &[OrderSystemTargetResolved],
) -> Value {
    let targets: Vec<Value> = delivery.iter().map(order_system_target_value).collect();
    let catalog_revision = delivery
        .iter()
        .map(|target| target.chain_revision)
        .max()
        .unwrap_or(0);
    let body = serde_json::to_string_pretty(&json!({
        "catalogRevision": catalog_revision,
        "targets": targets,
    }))
    .unwrap_or_default();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-delivery-targets", ctx.system.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&order_system_labels(ctx, None)),
        },
        "data": { "delivery-targets.json": body },
    })
}

/// Compact resolution of `OrderSystem.spec.optionsDiscovery` for the manager
/// API/GUI. Counts the contracts the BFF will load from each referenced
/// `OptionLedgerService` without needing the operator's LiveContract cache.
pub fn order_system_options_discovery_summary(
    catalog: &Catalog,
    system: &OrderSystem,
) -> Result<Vec<Value>, ApiError> {
    if system.spec.options_discovery.is_empty() {
        return Ok(Vec::new());
    }
    let cell = catalog.cells.get(&system.spec.cell).ok_or_else(|| {
        market_data_error(
            "order_system_cell",
            &system.name,
            format!("cell {} is not registered", system.spec.cell),
        )
    })?;
    let namespace = if system.namespace.is_empty() {
        cell.namespace.clone()
    } else {
        system.namespace.clone()
    };
    let targets = order_system_options_targets(catalog, system, &namespace, &BTreeMap::new())?;
    let mut entries = Vec::with_capacity(system.spec.options_discovery.len());
    for discovery in &system.spec.options_discovery {
        let service_name = discovery.ledger_service.trim();
        let service = catalog.option_ledger_services.get(service_name);
        let ledger_namespace = service.map_or_else(
            || namespace.clone(),
            |service| {
                if service.namespace.is_empty() {
                    namespace.clone()
                } else {
                    service.namespace.clone()
                }
            },
        );
        let ledger_addr = service.map_or_else(String::new, |service| {
            format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&service.name),
                ledger_namespace,
                service.spec.api_port
            )
        });
        let matching: Vec<&OrderSystemTargetResolved> = targets
            .iter()
            .filter(|target| target.options_ledger_addr.as_deref() == Some(ledger_addr.as_str()))
            .collect();
        let mut grouped: BTreeMap<(String, u64), usize> = BTreeMap::new();
        for target in &matching {
            let underlying = target.options_underlying.clone().unwrap_or_default();
            let expiry_ts = target.options_expiry_ts.unwrap_or(0);
            *grouped.entry((underlying, expiry_ts)).or_default() += 1;
        }
        let groups: Vec<Value> = grouped
            .into_iter()
            .map(|((underlying, expiry_ts), count)| {
                json!({
                    "underlying": underlying,
                    "expiryTs": expiry_ts,
                    "count": count,
                })
            })
            .collect();
        entries.push(json!({
            "ledgerService": service_name,
            "ledgerNamespace": ledger_namespace,
            "ledgerAddr": ledger_addr,
            "pricerAddr": discovery.pricer_addr.trim(),
            "marketDataAddr": discovery.market_data_addr.trim(),
            "contractCount": matching.len(),
            "groups": groups,
        }));
    }
    Ok(entries)
}

fn order_system_options_config_map(
    ctx: &OrderSystemCtx<'_>,
    options: &[OrderSystemTargetResolved],
) -> Value {
    let targets: Vec<Value> = options.iter().map(order_system_target_value).collect();
    let catalog_revision = ctx.options_catalog_revision.max(
        options
            .iter()
            .map(|target| target.chain_revision)
            .max()
            .unwrap_or(0),
    );
    let body = serde_json::to_string_pretty(&json!({
        "catalogRevision": catalog_revision,
        "groups": order_system_option_groups(options),
        "targets": targets,
    }))
    .unwrap_or_default();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-options-targets", ctx.system.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&order_system_labels(ctx, None)),
        },
        "data": { "options-targets.json": body },
    })
}

/// Compact per-family projection for the reloadable BFF target file (#53c).
/// A family entry carries the highest chain revision and the most restrictive
/// phase, so a worker can decide whether the group changed without reading
/// every target.
fn order_system_option_groups(options: &[OrderSystemTargetResolved]) -> Vec<Value> {
    let mut groups: std::collections::BTreeMap<&str, (u64, u64, &str, &str)> =
        std::collections::BTreeMap::new();
    for target in options {
        if target.group.is_empty() {
            continue;
        }
        let entry =
            groups
                .entry(target.group.as_str())
                .or_insert((target.chain_revision, 0, "", ""));
        entry.0 = entry.0.max(target.chain_revision);
        entry.1 += 1;
        if entry.2.is_empty() || phase_rank(&target.phase) > phase_rank(entry.2) {
            entry.2 = target.phase.as_str();
        }
        if entry.3.is_empty() {
            entry.3 = target.options_underlying.as_deref().unwrap_or("");
        }
    }
    groups
        .into_iter()
        .map(|(group, (revision, contracts, phase, underlying))| {
            json!({
                "family": group,
                "underlying": underlying,
                "chainRevision": revision,
                "phase": phase,
                "contracts": contracts,
            })
        })
        .collect()
}

fn phase_rank(phase: &str) -> u8 {
    match phase.trim().to_ascii_lowercase().as_str() {
        "announced" => 0,
        "initializing" => 1,
        "feed_pending" => 2,
        "ready" => 3,
        "trading" => 4,
        "close_only" => 5,
        "expired" => 6,
        "settling" => 7,
        "settled" => 8,
        "delisted" => 9,
        "failed" => 10,
        _ => 0,
    }
}

fn order_system_config_map(ctx: &OrderSystemCtx<'_>, config: &Value) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-config", ctx.system.name),
            "namespace": ctx.namespace,
            "labels": labels_value(&order_system_labels(ctx, None)),
        },
        "data": {
            "targets.json": serde_json::to_string_pretty(config).unwrap_or_default(),
        },
    })
}

fn order_system_resources(ctx: &OrderSystemCtx<'_>) -> Resources {
    ctx.system
        .spec
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("100m", "128Mi", "1000m", "512Mi"))
}

/// Actix worker count for the order BFF. A CPU-limited pod reports a small
/// `available_parallelism` (often 1); a second worker keeps request handling
/// from sharing a single event loop with the push hubs and target reloader
/// while staying within the container CPU budget.
fn order_system_workers(resources: &Resources) -> usize {
    let cpu = if !resources.limits.cpu.trim().is_empty() {
        resources.limits.cpu.as_str()
    } else {
        resources.requests.cpu.as_str()
    };
    let millis = crate::validate::parse_cpu_millis(cpu).unwrap_or(500);
    ((millis.saturating_add(499) / 500).clamp(2, 8)) as usize
}

fn order_system_deployment(
    ctx: &OrderSystemCtx<'_>,
    config: &Value,
    options_targets: bool,
    delivery_targets: bool,
) -> Value {
    let spec = &ctx.system.spec;
    let name = dns_label(&ctx.system.name);
    let labels = order_system_labels(ctx, None);
    let meta_labels = order_system_meta_labels(ctx, None);
    let resources = order_system_resources(ctx);
    let health_port = spec.port.saturating_add(1);
    let workers = order_system_workers(&resources);
    let mut args = vec![
        json!("--addr"),
        json!(format!("0.0.0.0:{}", spec.port)),
        json!("--health-addr"),
        json!(format!("0.0.0.0:{health_port}")),
        json!("--workers"),
        json!(workers.to_string()),
        json!("--targets"),
        json!("/etc/order-system/targets.json"),
    ];
    if !spec.nats_url.trim().is_empty() {
        args.push(json!("--nats-url"));
        args.push(json!(spec.nats_url.trim()));
    }
    if !spec.options_listen_key_bucket.trim().is_empty() {
        args.push(json!("--options-listen-key-bucket"));
        args.push(json!(spec.options_listen_key_bucket.trim()));
    }
    if spec.max_replicas() > 1 {
        args.push(json!("--require-shared-listen-keys"));
    }
    let mut deployment = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": 0, "maxSurge": 1 } },
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": {
                    "labels": labels_value(&labels),
                    "annotations": {
                        "matching.io/config-hash": fingerprint(config),
                        "prometheus.io/scrape": "true",
                        "prometheus.io/port": spec.port.to_string(),
                        "prometheus.io/path": "/metrics",
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 30,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "order-system",
                        "image": spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/usr/local/bin/matchengine-order-system"],
                        "args": args,
                        "env": [
                            { "name": "RUST_LOG", "value": "info,actix_web=warn" },
                            { "name": "POD_NAME", "valueFrom": { "fieldRef": { "fieldPath": "metadata.name" } } },
                            { "name": "POD_NAMESPACE", "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } } },
                        ],
                        "ports": [
                            { "name": "http", "containerPort": spec.port, "protocol": "TCP" },
                            { "name": "health", "containerPort": health_port, "protocol": "TCP" },
                        ],
                        "resources": resources_json(&resources),
                        "startupProbe": {
                            "httpGet": { "path": "/health", "port": "health" },
                            "periodSeconds": 2,
                            "timeoutSeconds": 2,
                            "failureThreshold": 30,
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "health" },
                            "periodSeconds": 3,
                            "timeoutSeconds": 2,
                            "failureThreshold": 3,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "health" },
                            "periodSeconds": 10,
                            "timeoutSeconds": 3,
                            "failureThreshold": 6,
                        },
                        "lifecycle": {
                            "preStop": {
                                "exec": { "command": ["/bin/sh", "-c", "sleep 5"] }
                            }
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "config", "mountPath": "/etc/order-system", "readOnly": true },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [
                        { "name": "config", "configMap": { "name": format!("{}-config", ctx.system.name) } },
                        { "name": "tmp", "emptyDir": {} },
                    ],
                },
            },
        },
    });
    if options_targets
        && let Some(args) =
            deployment["spec"]["template"]["spec"]["containers"][0]["args"].as_array_mut()
    {
        args.push(json!("--options-targets"));
        args.push(json!("/etc/order-system-options/options-targets.json"));
        if let Some(mounts) =
            deployment["spec"]["template"]["spec"]["containers"][0]["volumeMounts"].as_array_mut()
        {
            mounts.push(json!({
                "name": "options-targets",
                "mountPath": "/etc/order-system-options",
                "readOnly": true,
            }));
        }
        if let Some(volumes) = deployment["spec"]["template"]["spec"]["volumes"].as_array_mut() {
            volumes.push(json!({
                "name": "options-targets",
                "configMap": { "name": format!("{}-options-targets", ctx.system.name) },
            }));
        }
    }
    if delivery_targets
        && let Some(args) =
            deployment["spec"]["template"]["spec"]["containers"][0]["args"].as_array_mut()
    {
        args.push(json!("--delivery-targets"));
        args.push(json!("/etc/order-system-delivery/delivery-targets.json"));
        if let Some(mounts) =
            deployment["spec"]["template"]["spec"]["containers"][0]["volumeMounts"].as_array_mut()
        {
            mounts.push(json!({
                "name": "delivery-targets",
                "mountPath": "/etc/order-system-delivery",
                "readOnly": true,
            }));
        }
        if let Some(volumes) = deployment["spec"]["template"]["spec"]["volumes"].as_array_mut() {
            volumes.push(json!({
                "name": "delivery-targets",
                "configMap": { "name": format!("{}-delivery-targets", ctx.system.name) },
            }));
        }
    }
    if !spec.projection_database_secret.trim().is_empty()
        && let Some(env) =
            deployment["spec"]["template"]["spec"]["containers"][0]["env"].as_array_mut()
    {
        env.push(json!({
            "name": "PROJECTION_DATABASE_URL",
            "valueFrom": {
                "secretKeyRef": {
                    "name": spec.projection_database_secret.trim(),
                    "key": "url",
                }
            }
        }));
    }
    // The HPA owns the replica count; only pin it when the system is paused.
    if spec.paused {
        deployment["spec"]["replicas"] = json!(0);
    }
    deployment
}

fn order_system_service(ctx: &OrderSystemCtx<'_>) -> Value {
    let name = dns_label(&ctx.system.name);
    let labels = order_system_labels(ctx, None);
    let meta_labels = order_system_meta_labels(ctx, None);
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&labels),
            "ports": [
                {
                    "name": "http",
                    "port": ctx.system.spec.port,
                    "targetPort": "http",
                    "protocol": "TCP",
                    "appProtocol": "http",
                },
                {
                    "name": "health",
                    "port": ctx.system.spec.port.saturating_add(1),
                    "targetPort": "health",
                    "protocol": "TCP",
                },
            ],
        },
    })
}

fn order_system_pdb(ctx: &OrderSystemCtx<'_>) -> Value {
    let name = dns_label(&ctx.system.name);
    let labels = order_system_labels(ctx, None);
    let meta_labels = order_system_meta_labels(ctx, None);
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "maxUnavailable": 1,
            // An unhealthy or terminating BFF pod must not block node drains
            // while a healthy replica is still protected by maxUnavailable.
            "unhealthyPodEvictionPolicy": "AlwaysAllow",
            "selector": { "matchLabels": labels_value(&labels) },
        },
    })
}

fn order_system_hpa(ctx: &OrderSystemCtx<'_>) -> Value {
    let spec = &ctx.system.spec;
    let name = dns_label(&ctx.system.name);
    let meta_labels = order_system_meta_labels(ctx, None);
    json!({
        "apiVersion": "autoscaling/v2",
        "kind": "HorizontalPodAutoscaler",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "scaleTargetRef": {
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": name,
            },
            "minReplicas": spec.min_replicas(),
            "maxReplicas": spec.max_replicas(),
            "metrics": [{
                "type": "Resource",
                "resource": {
                    "name": "cpu",
                    "target": {
                        "type": "Utilization",
                        "averageUtilization": spec.autoscaling.target_cpu_utilization,
                    },
                },
            }],
            "behavior": {
                "scaleUp": {
                    "stabilizationWindowSeconds": 30,
                    "policies": [{ "type": "Percent", "value": 100, "periodSeconds": 30 }],
                },
                "scaleDown": {
                    "stabilizationWindowSeconds": 300,
                    "policies": [{ "type": "Percent", "value": 50, "periodSeconds": 60 }],
                },
            },
        },
    })
}

/// One Ingress on the base host and one alias Ingress per declared shard.
/// All of them target the single stateless order-system Service, so the
/// Ingress controller simply load-balances across identical pods and no
/// user-ID routing is needed. Per-shard aliases keep existing client URLs
/// working during migration; they can be retired once clients use the base host.
fn order_system_ingresses(ctx: &OrderSystemCtx<'_>) -> Vec<Value> {
    let base = ctx.system.spec.ingress.trim().trim_end_matches('.');
    if base.is_empty() {
        return Vec::new();
    }
    let service = dns_label(&ctx.system.name);
    let meta_labels = order_system_meta_labels(ctx, None);
    let primary = dns_label(&ctx.system.name);
    let mut hosts = vec![(primary, base.to_string())];
    for shard in &ctx.system.spec.shards {
        let host = format!("{}.{}", shard.name, base);
        let alias_name = dns_label(&format!("{}-alias", host));
        if !hosts.iter().any(|(_, existing)| existing == &host)
            && !hosts.iter().any(|(existing, _)| existing == &alias_name)
        {
            hosts.push((alias_name, host));
        }
    }
    hosts
        .into_iter()
        .map(|(name, host)| {
            let mut spec = json!({
                "rules": [{
                    "host": host,
                    "http": { "paths": [{
                        "path": "/",
                        "pathType": "Prefix",
                        "backend": { "service": { "name": service, "port": { "name": "http" } } },
                    }] },
                }],
            });
            if !ctx.system.spec.tls_secret.trim().is_empty() {
                spec["tls"] =
                    json!([{ "hosts": [host], "secretName": ctx.system.spec.tls_secret }]);
            }
            json!({
                "apiVersion": "networking.k8s.io/v1",
                "kind": "Ingress",
                "metadata": {
                    "name": name,
                    "namespace": ctx.namespace,
                    "labels": labels_value(&meta_labels),
                },
                "spec": spec,
            })
        })
        .collect()
}

/// Render one `OrderSystem` into one ConfigMap and one stateless
/// Deployment/Service/PDB/HPA set, plus a base-host Ingress and alias Ingresses
/// for the declared user-ID shards. Every instance serves every user and
/// receives the same target list.
pub fn render_order_system(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    render_order_system_with_live(catalog, name, namespace, &BTreeMap::new())
}

/// Render an order system with the operator's current LiveContract projection.
pub fn render_order_system_with_live(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
    live_contracts: &BTreeMap<String, LiveContract>,
) -> Result<Vec<Value>, ApiError> {
    let system = catalog.order_systems.get(name).ok_or_else(|| {
        ApiError::not_found(
            "order_system_not_found",
            format!("unknown order system {name}"),
        )
    })?;
    let cell = catalog.cells.get(&system.spec.cell).ok_or_else(|| {
        market_data_error(
            "order_system_cell",
            name,
            format!("cell {} is not registered", system.spec.cell),
        )
    })?;
    if system.spec.image.trim().is_empty() {
        return Err(market_data_error(
            "order_system_image",
            name,
            "spec.image is required",
        ));
    }
    if system.spec.port == 0 {
        return Err(market_data_error(
            "order_system_port",
            name,
            "spec.port must be greater than zero",
        ));
    }
    if system.spec.shards.is_empty() {
        return Err(market_data_error(
            "order_system_shards",
            name,
            "declare at least one user-ID shard",
        ));
    }
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| {
            if system.namespace.is_empty() {
                Some(cell.namespace.clone())
            } else {
                Some(system.namespace.clone())
            }
        })
        .unwrap_or_default();
    let mut targets = Vec::new();
    let mut ledger_keys = BTreeSet::new();
    for target in &system.spec.targets {
        match (&target.ledger_addr, target.ledger_target) {
            (Some(addr), Some(id)) => {
                if addr.trim().is_empty() {
                    return Err(market_data_error(
                        "order_system_ledger",
                        name,
                        format!("target {} has an empty ledgerAddr", target.symbol),
                    ));
                }
                if !ledger_keys.insert((addr.trim().to_string(), id)) {
                    return Err(market_data_error(
                        "order_system_ledger",
                        name,
                        format!(
                            "target {} reuses ledgerTarget {id} for the same ledger",
                            target.symbol
                        ),
                    ));
                }
            }
            (Some(_), None) => {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!(
                        "target {} sets ledgerAddr without ledgerTarget",
                        target.symbol
                    ),
                ));
            }
            (None, Some(_)) => {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!(
                        "target {} sets ledgerTarget without ledgerAddr",
                        target.symbol
                    ),
                ));
            }
            (None, None) => {}
        }
        if target.ledger_addr.is_some() && target.product != OrderSystemProduct::Spot {
            return Err(market_data_error(
                "order_system_ledger",
                name,
                format!(
                    "target {} uses spot ledgerAddr with a non-spot product",
                    target.symbol
                ),
            ));
        }
        if !target.ledger_shards.is_empty() && target.product != OrderSystemProduct::Spot {
            return Err(market_data_error(
                "order_system_ledger",
                name,
                format!(
                    "target {} uses spot ledgerShards with a non-spot product",
                    target.symbol
                ),
            ));
        }
        for shard in &target.ledger_shards {
            if shard.addr.trim().is_empty() {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!("target {} has an empty ledgerShards addr", target.symbol),
                ));
            }
            if shard.to_user.is_some_and(|to| to <= shard.from_user) {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!("target {} has an empty ledgerShards range", target.symbol),
                ));
            }
        }
        if target.perp_ledger_addr.is_some() && target.product != OrderSystemProduct::Perpetual {
            return Err(market_data_error(
                "order_system_ledger",
                name,
                format!(
                    "target {} uses perpLedgerAddr with a non-perpetual product",
                    target.symbol
                ),
            ));
        }
        if !target.perp_ledger_shards.is_empty() && target.product != OrderSystemProduct::Perpetual
        {
            return Err(market_data_error(
                "order_system_ledger",
                name,
                format!(
                    "target {} uses perpLedgerShards with a non-perpetual product",
                    target.symbol
                ),
            ));
        }
        for shard in &target.perp_ledger_shards {
            if shard.addr.trim().is_empty() {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!(
                        "target {} has an empty perpLedgerShards addr",
                        target.symbol
                    ),
                ));
            }
            if shard.to_user.is_some_and(|to| to <= shard.from_user) {
                return Err(market_data_error(
                    "order_system_ledger",
                    name,
                    format!(
                        "target {} has an empty perpLedgerShards range",
                        target.symbol
                    ),
                ));
            }
        }
        let perp_ledger_addr = target
            .perp_ledger_addr
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty())
            .map(str::to_string);
        if target.perp_ledger_addr.is_some() && perp_ledger_addr.is_none() {
            return Err(market_data_error(
                "order_system_ledger",
                name,
                format!("target {} has an empty perpLedgerAddr", target.symbol),
            ));
        }
        let perp_instrument = target
            .perp_instrument
            .or(perp_ledger_addr.as_ref().map(|_| 1));
        let perp_target = target.perp_target.or(perp_ledger_addr.as_ref().map(|_| 1));
        if target.perp_mark_addr.is_some() && target.product != OrderSystemProduct::Perpetual {
            return Err(market_data_error(
                "order_system_mark",
                name,
                format!(
                    "target {} uses perpMarkAddr with a non-perpetual product",
                    target.symbol
                ),
            ));
        }
        let perp_mark_addr = target
            .perp_mark_addr
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty())
            .map(str::to_string);
        if target.perp_mark_addr.is_some() && perp_mark_addr.is_none() {
            return Err(market_data_error(
                "order_system_mark",
                name,
                format!("target {} has an empty perpMarkAddr", target.symbol),
            ));
        }
        let options_ledger_addr = target
            .options_ledger_addr
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty())
            .map(str::to_string);
        if target.options_ledger_addr.is_some() && options_ledger_addr.is_none() {
            return Err(market_data_error(
                "order_system_options",
                name,
                format!("target {} has an empty optionsLedgerAddr", target.symbol),
            ));
        }
        if options_ledger_addr.is_some() && target.product != OrderSystemProduct::Options {
            return Err(market_data_error(
                "order_system_options",
                name,
                format!(
                    "target {} uses optionsLedgerAddr with a non-options product",
                    target.symbol
                ),
            ));
        }
        if target.product == OrderSystemProduct::Options
            && (options_ledger_addr.is_none() || target.options_contract.is_none())
        {
            return Err(market_data_error(
                "order_system_options",
                name,
                format!(
                    "target {} is an options product and needs optionsLedgerAddr and optionsContract",
                    target.symbol
                ),
            ));
        }
        for (field, present) in [
            ("optionsPricerAddr", target.options_pricer_addr.is_some()),
            ("marketDataAddr", target.market_data_addr.is_some()),
            ("marketDataSymbol", target.market_data_symbol.is_some()),
            ("optionsUnderlying", target.options_underlying.is_some()),
        ] {
            if present && target.product != OrderSystemProduct::Options {
                return Err(market_data_error(
                    "order_system_options",
                    name,
                    format!(
                        "target {} sets {field} with a non-options product",
                        target.symbol
                    ),
                ));
            }
        }
        let delivery_ledger_addr = target
            .delivery_ledger_addr
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty())
            .map(str::to_string);
        if target.delivery_ledger_addr.is_some() && delivery_ledger_addr.is_none() {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!("target {} has an empty deliveryLedgerAddr", target.symbol),
            ));
        }
        if delivery_ledger_addr.is_some() && target.product != OrderSystemProduct::Delivery {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!(
                    "target {} uses deliveryLedgerAddr with a non-delivery product",
                    target.symbol
                ),
            ));
        }
        if !target.delivery_ledger_shards.is_empty()
            && target.product != OrderSystemProduct::Delivery
        {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!(
                    "target {} uses deliveryLedgerShards with a non-delivery product",
                    target.symbol
                ),
            ));
        }
        for shard in &target.delivery_ledger_shards {
            if shard.addr.trim().is_empty() {
                return Err(market_data_error(
                    "order_system_delivery",
                    name,
                    format!(
                        "target {} has an empty deliveryLedgerShards addr",
                        target.symbol
                    ),
                ));
            }
            if shard.to_user.is_some_and(|to| to <= shard.from_user) {
                return Err(market_data_error(
                    "order_system_delivery",
                    name,
                    format!(
                        "target {} has an empty deliveryLedgerShards range",
                        target.symbol
                    ),
                ));
            }
        }
        if target.product == OrderSystemProduct::Delivery
            && (delivery_ledger_addr.is_none() || target.delivery_contract.unwrap_or(0) == 0)
        {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!(
                    "target {} is a delivery product and needs deliveryLedgerAddr and a positive deliveryContract",
                    target.symbol
                ),
            ));
        }
        let delivery_mark_addr = target
            .delivery_mark_addr
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty())
            .map(str::to_string);
        if target.delivery_mark_addr.is_some() && delivery_mark_addr.is_none() {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!("target {} has an empty deliveryMarkAddr", target.symbol),
            ));
        }
        if target.delivery_mark_addr.is_some() && target.product != OrderSystemProduct::Delivery {
            return Err(market_data_error(
                "order_system_delivery",
                name,
                format!(
                    "target {} uses deliveryMarkAddr with a non-delivery product",
                    target.symbol
                ),
            ));
        }
        let symbol = catalog.symbols.get(&target.symbol).ok_or_else(|| {
            market_data_error(
                "order_system_symbol",
                name,
                format!("unknown symbol {}", target.symbol),
            )
        })?;
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == target.symbol)
            .ok_or_else(|| {
                market_data_error(
                    "order_system_deployment",
                    name,
                    format!("symbol {} has no engine deployment", target.symbol),
                )
            })?;
        if deployment.spec.desired_state == DeploymentState::Disabled {
            return Err(market_data_error(
                "order_system_deployment_disabled",
                name,
                format!(
                    "target {} references disabled deployment {}; enable the symbol or remove the target",
                    target.symbol, deployment.name
                ),
            ));
        }
        let shard = catalog
            .shards
            .get(&deployment.spec.shard_ref)
            .ok_or_else(|| {
                market_data_error(
                    "order_system_shard",
                    name,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                )
            })?;
        let ns = if deployment.namespace.is_empty() {
            system.namespace.clone()
        } else {
            deployment.namespace.clone()
        };
        let supervisor = shard.spec.class == ShardClass::Packed
            && shard.spec.packing.mode == PackingMode::Supervisor;
        let engine = if supervisor {
            format!(
                "http://{}",
                slot_service_addr(
                    shard.workload_name(),
                    deployment.spec.placement.slot,
                    &ns,
                    deployment.spec.placement.http_port
                )
            )
        } else {
            format!(
                "http://{}-0.{}-headless.{}.svc.cluster.local:{}",
                shard.workload_name(),
                shard.workload_name(),
                ns,
                deployment.spec.placement.http_port
            )
        };
        // Enumerate every Raft member so the order-system client can discover
        // the current leader from `GET /metrics` if its target pod is down.
        // Pod ordinal maps to raft id `raft_id_offset + ordinal` (the engine is
        // started with `--id $(POD_ORDINAL) --id-offset <raft_id_offset>`).
        let engine_members = (0..shard.spec.replicas)
            .map(|ordinal| {
                (
                    deployment.spec.raft_id_offset + ordinal as u64,
                    format!(
                        "{}-{}.{}-headless.{}.svc.cluster.local:{}",
                        shard.workload_name(),
                        ordinal,
                        shard.workload_name(),
                        ns,
                        deployment.spec.placement.http_port
                    ),
                )
            })
            .collect();
        let live_terms = live_contracts
            .values()
            .find(|live| live.spec.symbol == symbol.name)
            .map(|live| &live.spec.terms);
        targets.push(OrderSystemTargetResolved {
            id: symbol.name.clone(),
            label: if target.label.trim().is_empty() {
                symbol.name.clone()
            } else {
                target.label.clone()
            },
            price_decimals: live_terms
                .and_then(|terms| terms.price_decimals)
                .or(Some(symbol.spec.price_decimals)),
            price_tick: live_terms
                .map(|terms| terms.tick.clone())
                .filter(|tick| !tick.is_empty())
                .or_else(|| Some(symbol.spec.price_tick.clone())),
            quantity_decimals: live_terms
                .and_then(|terms| terms.quantity_decimals)
                .or_else(|| crate::validate::decimal_places(&symbol.spec.base_lot)),
            quantity_step: live_terms
                .map(|terms| terms.lot.clone())
                .filter(|lot| !lot.is_empty())
                .or_else(|| Some(symbol.spec.base_lot.clone())),
            quote_decimals: Some(symbol.spec.quote.decimals),
            market_hours: symbol.spec.market_hours.clone(),
            phase: "trading".to_string(),
            chain_revision: 0,
            group: String::new(),
            engine,
            engine_id: deployment.spec.raft_id_offset,
            product: target.product,
            engine_members,
            ledger_addr: target.ledger_addr.clone(),
            ledger_target: target.ledger_target,
            ledger_shards: target.ledger_shards.clone(),
            perp_ledger_addr,
            perp_ledger_shards: target.perp_ledger_shards.clone(),
            perp_instrument,
            perp_target,
            perp_mark_addr,
            options_ledger_addr: options_ledger_addr.clone(),
            options_contract: target.options_contract,
            options_target: target
                .options_target
                .or(options_ledger_addr.as_ref().map(|_| 1)),
            options_pricer_addr: target.options_pricer_addr.clone(),
            market_data_addr: target.market_data_addr.clone(),
            market_data_symbol: target.market_data_symbol.clone(),
            options_underlying: target.options_underlying.clone(),
            options_expiry_ts: None,
            options_strike: None,
            options_right: None,
            options_multiplier: None,
            options_last_trade_ts: None,
            options_settlement_ts: None,
            options_cutoff_time: None,
            delivery_ledger_addr: delivery_ledger_addr.clone(),
            delivery_ledger_shards: target.delivery_ledger_shards.clone(),
            delivery_contract: target.delivery_contract,
            delivery_target: target
                .delivery_target
                .or(delivery_ledger_addr.as_ref().map(|_| 1)),
            delivery_mark_addr: delivery_mark_addr.clone(),
            delivery_expiry_ts: target.delivery_expiry_ts,
            delivery_last_trade_ts: target.delivery_last_trade_ts,
            delivery_settlement_ts: target.delivery_settlement_ts,
            delivery_contract_type: target.delivery_contract_type.clone(),
            delivery_display_alias: target.delivery_display_alias.clone(),
            delivery_multiplier: target.delivery_multiplier.clone(),
        });
    }
    if system.spec.require_ledger
        && system
            .spec
            .targets
            .iter()
            .any(|target| match target.product {
                OrderSystemProduct::Spot => {
                    target.ledger_addr.is_none() || target.ledger_target.is_none()
                }
                OrderSystemProduct::Perpetual => target.perp_ledger_addr.is_none(),
                OrderSystemProduct::Options => target.options_ledger_addr.is_none(),
                OrderSystemProduct::Delivery => target.delivery_ledger_addr.is_none(),
            })
    {
        return Err(market_data_error(
            "order_system_ledger_required",
            name,
            "spec.requireLedger is true; spot targets need ledgerAddr/ledgerTarget, perpetual targets need perpLedgerAddr and options targets need optionsLedgerAddr",
        ));
    }
    let options_targets =
        order_system_options_targets(catalog, system, &namespace, live_contracts)?;
    let delivery_targets =
        order_system_delivery_targets(catalog, system, &namespace, live_contracts)?;
    if targets.is_empty() && options_targets.is_empty() && delivery_targets.is_empty() {
        return Err(market_data_error(
            "order_system_targets",
            name,
            "declare at least one engine/symbol target, optionsDiscovery or deliveryDiscovery entry",
        ));
    }
    let mut discovered_ids = BTreeSet::new();
    for target in &options_targets {
        if targets
            .iter()
            .any(|static_target| static_target.id == target.id)
            || !discovered_ids.insert(target.id.clone())
        {
            return Err(market_data_error(
                "order_system_options_discovery",
                name,
                format!(
                    "discovered options target {} duplicates another target",
                    target.id
                ),
            ));
        }
    }
    for target in &delivery_targets {
        if targets
            .iter()
            .any(|static_target| static_target.id == target.id)
            || !discovered_ids.insert(target.id.clone())
        {
            return Err(market_data_error(
                "order_system_delivery_discovery",
                name,
                format!(
                    "discovered delivery target {} duplicates another target",
                    target.id
                ),
            ));
        }
    }
    let options_catalog_revision = system
        .spec
        .options_discovery
        .iter()
        .filter_map(|discovery| {
            catalog
                .option_ledger_services
                .get(discovery.ledger_service.trim())
        })
        .filter_map(|service| service.status.chain.as_ref())
        .map(|chain| chain.revision)
        .max()
        .unwrap_or(0)
        .max(
            options_targets
                .iter()
                .map(|target| target.chain_revision)
                .max()
                .unwrap_or(0),
        );
    let ctx = OrderSystemCtx {
        system,
        cell,
        namespace,
        targets,
        options_catalog_revision,
    };
    let config = order_system_config(&ctx);
    let mut objects = vec![order_system_config_map(&ctx, &config)];
    let has_options_targets = !options_targets.is_empty();
    let has_delivery_targets = !delivery_targets.is_empty();
    if has_options_targets {
        objects.push(order_system_options_config_map(&ctx, &options_targets));
    }
    if has_delivery_targets {
        objects.push(order_system_delivery_config_map(&ctx, &delivery_targets));
    }
    objects.push(order_system_deployment(
        &ctx,
        &config,
        has_options_targets,
        has_delivery_targets,
    ));
    objects.push(order_system_service(&ctx));
    objects.push(order_system_pdb(&ctx));
    if !system.spec.paused {
        objects.push(order_system_hpa(&ctx));
    }
    objects.extend(order_system_ingresses(&ctx));
    Ok(objects)
}

// ---------------------------------------------------------------------------
// Ledger service
// ---------------------------------------------------------------------------

/// Label that ties worker Deployments to one `LedgerService`.
pub const LEDGER_SERVICE_LABEL: &str = "matching.io/ledger-service";
/// Label that ties perp voters and workers to one `PerpLedgerService`.
pub const PERP_LEDGER_SERVICE_LABEL: &str = "matching.io/perp-ledger-service";

struct LedgerCtx<'a> {
    service: &'a LedgerService,
    cell: &'a Cell,
    namespace: String,
}

/// A spot-ledger shard resolved from `spec.spotRoutes` for a risk-ledger
/// bridge worker.
#[derive(Debug, Clone)]
struct ResolvedSpotRoute {
    from_user: u64,
    to_user: Option<u64>,
    addr: String,
}

impl ResolvedSpotRoute {
    fn spec(&self) -> String {
        format!(
            "{}:{}={}",
            self.from_user,
            self.to_user.map(|to| to.to_string()).unwrap_or_default(),
            self.addr
        )
    }
}

fn resolve_spot_routes(
    catalog: &Catalog,
    namespace: &str,
    routes: &[crate::model::SpotLedgerRoute],
    code: &str,
    name: &str,
) -> Result<Vec<ResolvedSpotRoute>, ApiError> {
    let mut resolved = Vec::with_capacity(routes.len());
    for route in routes {
        let ledger_name = route.ledger_service.trim();
        if ledger_name.is_empty() {
            return Err(market_data_error(
                code,
                name,
                "spotRoutes entries need ledgerService",
            ));
        }
        if route.to_user.is_some_and(|to| to <= route.from_user) {
            return Err(market_data_error(
                code,
                name,
                format!("spotRoutes range for {ledger_name} is empty or reversed"),
            ));
        }
        let ledger = catalog.ledger_services.get(ledger_name).ok_or_else(|| {
            market_data_error(
                code,
                name,
                format!("spot ledger {ledger_name} is not in the catalog"),
            )
        })?;
        let ledger_namespace = if ledger.namespace.is_empty() {
            namespace.to_string()
        } else {
            ledger.namespace.clone()
        };
        if ledger_namespace != namespace {
            return Err(market_data_error(
                code,
                name,
                format!(
                    "spot ledger {ledger_name} is in namespace {ledger_namespace}; the bridge requires {namespace}"
                ),
            ));
        }
        resolved.push(ResolvedSpotRoute {
            from_user: route.from_user,
            to_user: route.to_user,
            addr: format!(
                "{}.{}.svc.cluster.local:{}",
                dns_label(&ledger.name),
                ledger_namespace,
                ledger.spec.api_port
            ),
        });
    }
    Ok(resolved)
}

impl LedgerCtx<'_> {
    fn name(&self) -> String {
        dns_label(&self.service.name)
    }

    fn api_port(&self) -> u16 {
        self.service.spec.api_port
    }

    fn raft_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(1)
    }

    fn status_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(2)
    }

    fn ingestor_status_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(3)
    }

    fn headless(&self) -> String {
        format!("{}-headless", self.name())
    }
}

/// Selector labels deliberately match the pre-CRD `ledger-ha` manifest so an
/// existing StatefulSet can be adopted without an immutable-selector change.
fn ledger_selector(ctx: &LedgerCtx<'_>) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            "match-ledger".to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            ctx.service.name.clone(),
        ),
    ])
}

fn ledger_labels(ctx: &LedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = ledger_selector(ctx);
    labels.insert("matching.io/ledger".to_string(), ctx.service.name.clone());
    labels.insert(LEDGER_SERVICE_LABEL.to_string(), ctx.service.name.clone());
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels
}

fn ledger_meta_labels(ctx: &LedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = ledger_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

/// Minimum voter memory configuration applied to every ledger voter pod.
/// An explicit low CR value (for example the old 96Mi/384Mi lab profile) must
/// not turn into a pod that OOM-kills under normal replay/connection load.
pub(crate) const MIN_LEDGER_VOTER_MEMORY_REQUEST_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MIN_LEDGER_VOTER_MEMORY_LIMIT_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const MAX_LEDGER_VOTER_MEMORY_LIMIT_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Normalizes ledger voter resources: keeps the CR's CPU settings and any
/// larger memory values, while enforcing the safe memory request/limit floor.
pub(crate) fn normalize_ledger_voter_resources(resources: Option<&Resources>) -> Resources {
    let mut normalized = resources
        .cloned()
        .unwrap_or_else(|| Resources::new("200m", "1Gi", "2", "4Gi"));
    let limit = crate::validate::parse_memory_bytes(&normalized.limits.memory)
        .unwrap_or(0)
        .max(MIN_LEDGER_VOTER_MEMORY_LIMIT_BYTES);
    let request = crate::validate::parse_memory_bytes(&normalized.requests.memory)
        .unwrap_or(0)
        .max(MIN_LEDGER_VOTER_MEMORY_REQUEST_BYTES)
        .min(limit);
    normalized.limits.memory = crate::api::format_bytes(limit);
    normalized.requests.memory = crate::api::format_bytes(request);
    normalized
}

/// Computes the next memory configuration after a voter container is
/// OOM-killed. Returns `None` when the template was already raised above the
/// failed pod's limit (the normal rollout will replace it) or the configured
/// ceiling is reached.
pub(crate) fn escalate_ledger_voter_memory(
    resources: &Resources,
    observed_limit_bytes: u64,
) -> Option<Resources> {
    let current = crate::validate::parse_memory_bytes(&resources.limits.memory)
        .unwrap_or(0)
        .max(MIN_LEDGER_VOTER_MEMORY_LIMIT_BYTES);
    if observed_limit_bytes > 0 && current > observed_limit_bytes {
        return None;
    }
    let base = current.max(observed_limit_bytes);
    if base >= MAX_LEDGER_VOTER_MEMORY_LIMIT_BYTES {
        return None;
    }
    let next_limit = base.saturating_mul(2).clamp(
        MIN_LEDGER_VOTER_MEMORY_LIMIT_BYTES,
        MAX_LEDGER_VOTER_MEMORY_LIMIT_BYTES,
    );
    if next_limit <= base {
        return None;
    }
    let current_request =
        crate::validate::parse_memory_bytes(&resources.requests.memory).unwrap_or(0);
    let next_request = current_request.max(next_limit / 4).min(next_limit);
    let mut next = resources.clone();
    next.limits.memory = crate::api::format_bytes(next_limit);
    next.requests.memory = crate::api::format_bytes(next_request);
    Some(next)
}

fn ledger_resources(ctx: &LedgerCtx<'_>) -> Resources {
    normalize_ledger_voter_resources(ctx.service.spec.resources.as_ref())
}

fn ledger_worker_resources(ctx: &LedgerCtx<'_>) -> Resources {
    ctx.service
        .spec
        .workers
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("50m", "64Mi", "500m", "256Mi"))
}

fn ledger_service_objects(ctx: &LedgerCtx<'_>) -> Vec<Value> {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&ledger_selector(ctx));
    let labels = labels_value(&ledger_meta_labels(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    vec![
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": headless,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "clusterIP": "None",
                "publishNotReadyAddresses": true,
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                    { "name": "raft", "port": raft, "targetPort": "raft" },
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": format!("{name}-console"),
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                // Pin the browser UI (and its peer queries) to one voter so
                // consecutive API calls describe the same node. Leader-only
                // actions are forwarded by the console itself.
                "selector": { "statefulset.kubernetes.io/pod-name": format!("{name}-0") },
                "ports": [
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "policy/v1",
            "kind": "PodDisruptionBudget",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "minAvailable": ctx.service.spec.replicas.saturating_sub(1).max(1),
                "selector": { "matchLabels": selector },
            },
        }),
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "podSelector": { "matchLabels": selector },
                "policyTypes": ["Ingress"],
                "ingress": [
                    {
                        "from": [{ "podSelector": { "matchLabels": selector } }],
                        "ports": [
                            { "port": api, "protocol": "TCP" },
                            { "port": raft, "protocol": "TCP" },
                            { "port": status, "protocol": "TCP" },
                        ],
                    },
                    {
                        "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-ledger" } } }],
                        "ports": [{ "port": api, "protocol": "TCP" }],
                    },
                    {
                        "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                        "ports": [{ "port": api, "protocol": "TCP" }],
                    },
                    {
                        // The collateral bridge moves USDT between the spot
                        // escrow account and the perp ledger. It runs in the
                        // same namespace as this ledger and carries a fixed
                        // role label so the policy does not depend on the
                        // perp-cell name.
                        "from": [{ "podSelector": { "matchLabels": { "matching.io/perp-bridge": "true" } } }],
                        "ports": [{ "port": api, "protocol": "TCP" }],
                    },
                    {
                        // The options collateral bridge (a child of the
                        // combined options worker supervisor) uses the same
                        // spot escrow account and shares the options-ledger
                        // pod labels.
                        "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-options-ledger" } } }],
                        "ports": [{ "port": api, "protocol": "TCP" }],
                    },
                    {
                        // The manager's ledger-console proxy reaches the status
                        // port from the control-plane namespace.
                        "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                        "ports": [{ "port": status, "protocol": "TCP" }],
                    },
                    {
                        "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "match-observability" } } }],
                        "ports": [
                            { "port": status, "protocol": "TCP" },
                            // The per-target ingestor Deployment's optional
                            // `/metrics` listener for retry/grace/lag counters.
                            { "port": ctx.ingestor_status_port(), "protocol": "TCP" },
                        ],
                    },
                    {
                        "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "ingress-nginx" } } }],
                        "ports": [{ "port": status, "protocol": "TCP" }],
                    },
                ],
            },
        }),
    ]
}

fn ledger_stateful_set(ctx: &LedgerCtx<'_>) -> Value {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&ledger_selector(ctx));
    let labels = labels_value(&ledger_meta_labels(ctx));
    let template_labels = labels_value(&ledger_labels(ctx));
    let resources = ledger_resources(ctx);
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    let replicas = if ctx.service.spec.paused {
        0
    } else {
        ctx.service.spec.replicas
    };
    let members = (0..ctx.service.spec.replicas)
        .map(|ordinal| {
            format!(
                "{ordinal}={name}-{ordinal}.{headless}.${{POD_NAMESPACE}}.svc.cluster.local:{raft}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "set -eu\nmembers=\"{members}\"\nset -- --id \"${{POD_ORDINAL}}\" \\\n  --api-addr 0.0.0.0:{api} \\\n  --raft-addr 0.0.0.0:{raft} \\\n  --status-addr 0.0.0.0:{status} \\\n  --data-dir /data \\\n  --instance-prefix {prefix} \\\n  --members \"${{members}}\"{wal_fsync}{user_ranges}\nif [ \"${{POD_ORDINAL}}\" = \"0\" ]; then\n  set -- \"$@\" --init\nfi\nexec /usr/local/bin/ledger \"$@\"",
        prefix = ctx.service.spec.instance_prefix,
        wal_fsync = ctx
            .service
            .spec
            .wal_fsync_ms
            .map(|ms| format!(" \\\n  --wal-fsync-ms {ms}"))
            .unwrap_or_default(),
        user_ranges = ctx
            .service
            .spec
            .user_ranges
            .iter()
            .map(|range| format!(" \\\n  --user-range {}", range.arg()))
            .collect::<String>(),
    );
    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels,
        },
        "spec": {
            "serviceName": headless,
            "replicas": replicas,
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "persistentVolumeClaimRetentionPolicy": {
                "whenDeleted": "Retain",
                "whenScaled": "Retain",
            },
            "selector": { "matchLabels": selector },
            "template": {
                "metadata": {
                    "labels": template_labels,
                    "annotations": {
                        "prometheus.io/scrape": "true",
                        "prometheus.io/port": status.to_string(),
                        "prometheus.io/path": "/metrics",
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 30,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "affinity": {
                        "podAntiAffinity": {
                            "preferredDuringSchedulingIgnoredDuringExecution": [{
                                "weight": 100,
                                "podAffinityTerm": {
                                    "topologyKey": "kubernetes.io/hostname",
                                    "labelSelector": { "matchLabels": selector },
                                },
                            }],
                        },
                    },
                    "topologySpreadConstraints": [{
                        "maxSkew": 1,
                        "topologyKey": "kubernetes.io/hostname",
                        "whenUnsatisfiable": "ScheduleAnyway",
                        "labelSelector": { "matchLabels": selector },
                    }],
                    "containers": [{
                        "name": "ledger",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/bin/sh", "-c"],
                        "args": [script],
                        "env": [
                            {
                                "name": "POD_ORDINAL",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } },
                            },
                            {
                                "name": "POD_NAMESPACE",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } },
                            },
                        ],
                        "ports": [
                            { "name": "api", "containerPort": api },
                            { "name": "raft", "containerPort": raft },
                            { "name": "status", "containerPort": status },
                        ],
                        "startupProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 5,
                            "timeoutSeconds": 3,
                            "failureThreshold": 120
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 2,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 5,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "resources": {
                            "requests": {
                                "cpu": resources.requests.cpu,
                                "memory": resources.requests.memory,
                            },
                            "limits": {
                                "cpu": resources.limits.cpu,
                                "memory": resources.limits.memory,
                            },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "data", "mountPath": "/data" },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [{ "name": "tmp", "emptyDir": {} }],
                },
            },
            "volumeClaimTemplates": [{
                "metadata": { "name": "data" },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.service.spec.storage.class_name,
                    "resources": { "requests": { "storage": ctx.service.spec.storage.size } },
                },
            }],
        },
    })
}

fn ledger_worker_labels(
    ctx: &LedgerCtx<'_>,
    role: &str,
    target: Option<u64>,
) -> BTreeMap<String, String> {
    let mut labels = ledger_labels(ctx);
    labels.insert("matching.io/ledger-role".to_string(), role.to_string());
    if let Some(target) = target {
        labels.insert("matching.io/ledger-target".to_string(), target.to_string());
    }
    labels
}

fn ledger_worker_deployment(
    ctx: &LedgerCtx<'_>,
    name: &str,
    role: &str,
    target: Option<u64>,
    binary: &str,
    args: Vec<Value>,
) -> Value {
    let labels = ledger_worker_labels(ctx, role, target);
    let mut meta = labels.clone();
    meta.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    let resources = ledger_worker_resources(ctx);
    let mut deployment = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": role,
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": [format!("/usr/local/bin/{binary}")],
                        "args": args,
                        "resources": {
                            "requests": {
                                "cpu": resources.requests.cpu,
                                "memory": resources.requests.memory,
                            },
                            "limits": {
                                "cpu": resources.limits.cpu,
                                "memory": resources.limits.memory,
                            },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "tmp", "mountPath": "/tmp" }],
                    }],
                    "volumes": [{ "name": "tmp", "emptyDir": {} }],
                },
            },
        },
    });
    if role == "ingestor" {
        // The HPA owns the scale subresource; the operator must not reset
        // `replicas` to 1 on every reconcile. The Kubernetes Lease elects one
        // active worker and leaves the extra replicas as hot standbys.
        if let Some(spec) = deployment["spec"].as_object_mut() {
            spec.remove("replicas");
        }
        let status = ctx.ingestor_status_port();
        if let Some(pod_meta) = deployment["spec"]["template"]["metadata"].as_object_mut() {
            pod_meta.insert(
                "annotations".to_string(),
                json!({
                    "prometheus.io/scrape": "true",
                    "prometheus.io/port": status.to_string(),
                    "prometheus.io/path": "/metrics",
                }),
            );
        }
        if let Some(pod_spec) = deployment["spec"]["template"]["spec"].as_object_mut() {
            pod_spec.insert("automountServiceAccountToken".to_string(), json!(true));
            pod_spec.insert(
                "serviceAccountName".to_string(),
                json!(format!("{}-ingestor", ctx.name())),
            );
        }
        if let Some(container) =
            deployment["spec"]["template"]["spec"]["containers"][0].as_object_mut()
        {
            container.insert(
                "ports".to_string(),
                json!([{ "name": "ingestor-status", "containerPort": status, "protocol": "TCP" }]),
            );
            container.insert(
                "livenessProbe".to_string(),
                json!({
                    "httpGet": { "path": "/health", "port": "ingestor-status" },
                    "initialDelaySeconds": 2,
                    "periodSeconds": 10,
                    "timeoutSeconds": 2,
                    "failureThreshold": 3,
                }),
            );
            container.insert(
                "readinessProbe".to_string(),
                json!({
                    "httpGet": { "path": "/ready", "port": "ingestor-status" },
                    "initialDelaySeconds": 2,
                    "periodSeconds": 5,
                    "timeoutSeconds": 2,
                    "failureThreshold": 3,
                }),
            );
        }
    }
    deployment
}

fn ledger_ingestor_service_account(ctx: &LedgerCtx<'_>) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "ServiceAccount",
        "metadata": {
            "name": format!("{}-ingestor", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&ledger_meta_labels(ctx)),
        },
        "automountServiceAccountToken": true,
    })
}

fn ledger_ingestor_role(ctx: &LedgerCtx<'_>) -> Value {
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1",
        "kind": "Role",
        "metadata": {
            "name": format!("{}-ingestor-lease", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&ledger_meta_labels(ctx)),
        },
        "rules": [{
            "apiGroups": ["coordination.k8s.io"],
            "resources": ["leases"],
            "verbs": ["get", "create", "update", "patch"],
        }],
    })
}

fn ledger_ingestor_role_binding(ctx: &LedgerCtx<'_>) -> Value {
    let role = format!("{}-ingestor-lease", ctx.name());
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1",
        "kind": "RoleBinding",
        "metadata": {
            "name": role,
            "namespace": ctx.namespace,
            "labels": labels_value(&ledger_meta_labels(ctx)),
        },
        "roleRef": {
            "apiGroup": "rbac.authorization.k8s.io",
            "kind": "Role",
            "name": role,
        },
        "subjects": [{
            "kind": "ServiceAccount",
            "name": format!("{}-ingestor", ctx.name()),
            "namespace": ctx.namespace,
        }],
    })
}

fn ledger_ingestor_hpa(ctx: &LedgerCtx<'_>, deployment: &str, target: u64) -> Value {
    let mut meta = ledger_worker_labels(ctx, "ingestor", Some(target));
    meta.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    json!({
        "apiVersion": "autoscaling/v2",
        "kind": "HorizontalPodAutoscaler",
        "metadata": {
            "name": format!("{deployment}-hpa"),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "scaleTargetRef": {
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": deployment,
            },
            "minReplicas": 1,
            "maxReplicas": ctx.service.spec.workers.ingestor_max_replicas.max(1),
            "metrics": [{
                "type": "Resource",
                "resource": {
                    "name": "cpu",
                    "target": {
                        "type": "Utilization",
                        "averageUtilization": ctx.service.spec.workers.ingestor_cpu_percent.clamp(1, 100),
                    },
                },
            }],
        },
    })
}

fn ledger_worker_objects(ctx: &LedgerCtx<'_>) -> Vec<Value> {
    let spec = &ctx.service.spec;
    if spec.paused || spec.targets.is_empty() {
        return Vec::new();
    }
    let ledger_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        ctx.name(),
        ctx.namespace,
        ctx.api_port()
    );
    let mut objects = Vec::new();
    if spec.workers.ingestor {
        objects.push(ledger_ingestor_service_account(ctx));
        objects.push(ledger_ingestor_role(ctx));
        objects.push(ledger_ingestor_role_binding(ctx));
        for target in &spec.targets {
            let name = format!("{}-ingestor-{}", ctx.name(), target.target);
            let mut args = vec![
                json!("--ledger-addr"),
                json!(ledger_addr),
                json!("--engine-addr"),
                json!(target.engine_addr),
                json!("--engine-id"),
                json!(target.engine_id.to_string()),
                json!("--target"),
                json!(target.target.to_string()),
                json!("--lease-name"),
                json!(format!("{}-ingestor", ctx.name())),
            ];
            if target.start_at_tail {
                args.push(json!("--start-at-tail"));
            }
            args.push(json!("--status-addr"));
            args.push(json!(format!("0.0.0.0:{}", ctx.ingestor_status_port())));
            objects.push(ledger_worker_deployment(
                ctx,
                &name,
                "ingestor",
                Some(target.target),
                "ingestor",
                args,
            ));
            objects.push(ledger_ingestor_hpa(ctx, &name, target.target));
        }
    }
    if spec.workers.dispatcher {
        let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
        for target in &spec.targets {
            args.push(json!("--engine"));
            args.push(json!(format!(
                "{}={}={}",
                target.target, target.engine_addr, target.engine_id
            )));
        }
        args.push(json!("--batch-max"));
        args.push(json!(spec.workers.dispatcher_batch_max.to_string()));
        objects.push(ledger_worker_deployment(
            ctx,
            &format!("{}-dispatcher", ctx.name()),
            "dispatcher",
            None,
            "dispatcher",
            args,
        ));
    }
    objects
}

/// Render one ledger cell: voters, API/headless Services, PDB, NetworkPolicy
/// and optional ingestor/dispatcher workers.
pub fn render_ledger_service(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    let service = catalog.ledger_services.get(name).ok_or_else(|| {
        ApiError::not_found(
            "ledger_service_not_found",
            format!("unknown ledger service {name}"),
        )
    })?;
    let cell = catalog.cells.get(&service.spec.cell).ok_or_else(|| {
        market_data_error(
            "ledger_service_cell",
            name,
            format!("cell {} is not registered", service.spec.cell),
        )
    })?;
    if service.spec.image.trim().is_empty() {
        return Err(market_data_error(
            "ledger_service_image",
            name,
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        // A per-pod digest join (three references separated by newlines) is
        // not a container image; reject it here instead of letting the
        // kubelet fail every voter with InvalidImageName.
        return Err(market_data_error(
            "ledger_service_image",
            name,
            "spec.image must be one image reference without whitespace",
        ));
    }
    if service.spec.replicas == 0 || service.spec.replicas % 2 == 0 {
        return Err(market_data_error(
            "ledger_service_replicas",
            name,
            "spec.replicas must be an odd number (1, 3 or 5)",
        ));
    }
    if service.spec.replicas > 9 {
        return Err(market_data_error(
            "ledger_service_replicas",
            name,
            "spec.replicas must be at most 9",
        ));
    }
    if !(1..=128).contains(&service.spec.workers.dispatcher_batch_max) {
        return Err(market_data_error(
            "ledger_service_workers",
            name,
            "spec.workers.dispatcherBatchMax must be 1..=128",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 2 > u32::from(u16::MAX) {
        return Err(market_data_error(
            "ledger_service_ports",
            name,
            "spec.apiPort must leave room for the derived raft and status ports",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(market_data_error(
            "ledger_service_storage",
            name,
            "spec.storage.size is required",
        ));
    }
    let mut targets = BTreeSet::new();
    for target in &service.spec.targets {
        if target.engine_addr.trim().is_empty() {
            return Err(market_data_error(
                "ledger_service_target",
                name,
                format!("target {} has an empty engineAddr", target.target),
            ));
        }
        if !targets.insert(target.target) {
            return Err(market_data_error(
                "ledger_service_target",
                name,
                format!("target {} is declared more than once", target.target),
            ));
        }
    }
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| {
            if service.namespace.is_empty() {
                Some(cell.namespace.clone())
            } else {
                Some(service.namespace.clone())
            }
        })
        .unwrap_or_default();
    let ctx = LedgerCtx {
        service,
        cell,
        namespace,
    };
    if !service.spec.console_host.trim().is_empty()
        && (service.spec.console_host.contains("://") || service.spec.console_host.contains('/'))
    {
        return Err(market_data_error(
            "ledger_service_console_host",
            name,
            "spec.consoleHost must be a host name without a scheme or path",
        ));
    }
    let mut objects = ledger_service_objects(&ctx);
    if !service.spec.console_host.trim().is_empty() {
        objects.push(json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "Ingress",
            "metadata": {
                "name": format!("{}-console", ctx.name()),
                "namespace": ctx.namespace,
                "labels": labels_value(&ledger_meta_labels(&ctx)),
            },
            "spec": {
                "rules": [{
                    "host": service.spec.console_host.trim(),
                    "http": {
                        "paths": [{
                            "path": "/",
                            "pathType": "Prefix",
                            "backend": {
                                "service": {
                                    "name": format!("{}-console", ctx.name()),
                                    "port": { "name": "status" },
                                },
                            },
                        }],
                    },
                }],
            },
        }));
    }
    objects.push(ledger_stateful_set(&ctx));
    objects.extend(ledger_worker_objects(&ctx));
    Ok(objects)
}

// ---------------------------------------------------------------------------
// Perpetual ledger service
// ---------------------------------------------------------------------------

/// Pin the browser UI (and its peer queries) to one voter so consecutive API
/// calls describe the same node. Leader-only actions are forwarded by the
/// console itself. Shared by the perp and options ledger consoles.
fn ledger_console_service(name: &str, namespace: &str, status: u16, labels: Value) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {
            "name": format!("{name}-console"),
            "namespace": namespace,
            "labels": labels,
        },
        "spec": {
            "selector": { "statefulset.kubernetes.io/pod-name": format!("{name}-0") },
            "ports": [
                { "name": "status", "port": status, "targetPort": "status" },
            ],
        },
    })
}

fn ledger_console_ingress(name: &str, namespace: &str, host: &str, labels: Value) -> Value {
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "Ingress",
        "metadata": {
            "name": format!("{name}-console"),
            "namespace": namespace,
            "labels": labels,
        },
        "spec": {
            "rules": [{
                "host": host,
                "http": {
                    "paths": [{
                        "path": "/",
                        "pathType": "Prefix",
                        "backend": {
                            "service": {
                                "name": format!("{name}-console"),
                                "port": { "name": "status" },
                            },
                        },
                    }],
                },
            }],
        },
    })
}

struct PerpLedgerCtx<'a> {
    service: &'a PerpLedgerService,
    cell: &'a Cell,
    namespace: String,
    spot_addr: String,
    spot_routes: Vec<ResolvedSpotRoute>,
    mark_nats_url: Option<String>,
    markets: Vec<ResolvedPerpMarket>,
}

struct ResolvedPerpMarket {
    market: crate::model::PerpMarket,
    engine_addr: String,
    engine_id: u64,
    symbol_id: u32,
    base: String,
    quote: String,
    price_tick: String,
    qty_step: String,
}

impl PerpLedgerCtx<'_> {
    fn name(&self) -> String {
        dns_label(&self.service.name)
    }

    fn api_port(&self) -> u16 {
        self.service.spec.api_port
    }

    fn raft_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(1)
    }

    fn status_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(2)
    }

    fn headless(&self) -> String {
        format!("{}-headless", self.name())
    }
}

fn perp_ledger_selector(ctx: &PerpLedgerCtx<'_>) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            "match-perp-ledger".to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            ctx.service.name.clone(),
        ),
    ])
}

fn perp_ledger_labels(ctx: &PerpLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = perp_ledger_selector(ctx);
    labels.insert(
        PERP_LEDGER_SERVICE_LABEL.to_string(),
        ctx.service.name.clone(),
    );
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels
}

fn perp_ledger_meta_labels(ctx: &PerpLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = perp_ledger_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn perp_ledger_resources(ctx: &PerpLedgerCtx<'_>) -> Resources {
    normalize_ledger_voter_resources(ctx.service.spec.resources.as_ref())
}

fn perp_ledger_worker_resources(ctx: &PerpLedgerCtx<'_>) -> Resources {
    ctx.service
        .spec
        .workers
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("50m", "64Mi", "500m", "256Mi"))
}

fn perp_ledger_services(ctx: &PerpLedgerCtx<'_>) -> Vec<Value> {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&perp_ledger_selector(ctx));
    let labels = labels_value(&perp_ledger_meta_labels(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    vec![
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": headless,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "clusterIP": "None",
                "publishNotReadyAddresses": true,
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                    { "name": "raft", "port": raft, "targetPort": "raft" },
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                ],
            },
        }),
    ]
}

fn perp_ledger_pdb(ctx: &PerpLedgerCtx<'_>) -> Value {
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&perp_ledger_meta_labels(ctx)),
        },
        "spec": {
            "minAvailable": ctx.service.spec.replicas.saturating_sub(1).max(1),
            "selector": { "matchLabels": labels_value(&perp_ledger_selector(ctx)) },
        },
    })
}

fn perp_ledger_network_policy(ctx: &PerpLedgerCtx<'_>) -> Value {
    let selector = labels_value(&perp_ledger_selector(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&perp_ledger_meta_labels(ctx)),
        },
        "spec": {
            "podSelector": { "matchLabels": selector },
            "policyTypes": ["Ingress"],
            "ingress": [
                {
                    "from": [{ "podSelector": { "matchLabels": selector } }],
                    "ports": [
                        { "port": api, "protocol": "TCP" },
                        { "port": raft, "protocol": "TCP" },
                        { "port": status, "protocol": "TCP" },
                    ],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    // The mark service and the funding/liquidation workers
                    // read/write only replicated risk records: checkpoints,
                    // funding sweeps and liquidation decisions.
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-perp-mark" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-perp-risk" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    // Shared sharded router: consumes each engine stream once
                    // and posts to every perp shard.
                    "from": [{ "podSelector": { "matchLabels": { "matching.io/perp-role": "router" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    // History projectors tail ProjectionFeed over the API port.
                    "from": [{ "podSelector": { "matchLabels": { "matching.io/projector": "true" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    // The manager's ledger-console proxy reaches the status
                    // port from the control-plane namespace.
                    "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
                {
                    // The operator reads the worker supervisors' `/processes`
                    // for the daily-chain readiness gate. Worker pods share the
                    // service selector, so this port needs an explicit rule.
                    "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                    "ports": [{ "port": 9090, "protocol": "TCP" }],
                },
                {
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "match-observability" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
                {
                    // The ledger console Ingress reaches the pod-0 console
                    // Service, which targets this status port.
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "ingress-nginx" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
            ],
        },
    })
}

fn perp_ledger_bootstrap_config(ctx: &PerpLedgerCtx<'_>) -> Value {
    let instruments: Vec<Value> = ctx
        .markets
        .iter()
        .map(|resolved| {
            let market = &resolved.market;
            json!({
                "instrument": market.instrument,
                "target": market.target,
                "symbolId": resolved.symbol_id,
                "base": resolved.base,
                "quote": resolved.quote,
                "priceTick": resolved.price_tick,
                "qtyStep": resolved.qty_step,
                "maxLeverage": market.max_leverage,
                "makerFee": market.maker_fee,
                "takerFee": market.taker_fee,
                "maxPosition": market.max_position,
                "maxOrder": market.max_order,
                "maintenanceMargin": market.maintenance_margin,
                "priceBandBps": market.price_band_bps,
                "insurancePool": market.insurance_pool,
                "fundingIntervalMs": market.funding_interval_ms,
                "fundingRateCap": market.funding_rate_cap,
                "interestRate": market.interest_rate,
                "liquidationFeeRate": market.liquidation_fee_rate,
                "maxMarkAgeMs": market.max_mark_age_ms,
                "maxMarkDeviationBps": market.max_mark_deviation_bps,
            })
        })
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-bootstrap", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&perp_ledger_meta_labels(ctx)),
        },
        "data": {
            "instruments.json": serde_json::to_string_pretty(&instruments).unwrap_or_default(),
        },
    })
}

fn perp_ledger_stateful_set(ctx: &PerpLedgerCtx<'_>) -> Value {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&perp_ledger_selector(ctx));
    let labels = labels_value(&perp_ledger_meta_labels(ctx));
    let template_labels = labels_value(&perp_ledger_labels(ctx));
    let resources = perp_ledger_resources(ctx);
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    let replicas = if ctx.service.spec.paused {
        0
    } else {
        ctx.service.spec.replicas
    };
    let members = (0..ctx.service.spec.replicas)
        .map(|ordinal| {
            format!(
                "{ordinal}={name}-{ordinal}.{headless}.${{POD_NAMESPACE}}.svc.cluster.local:{raft}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let wal_sync = if ctx.service.spec.wal_sync {
        String::new()
    } else {
        " \\\n  --wal-sync false".to_string()
    };
    let read_budget = &ctx.service.spec.read_budget;
    let user_ranges = ctx
        .service
        .spec
        .user_ranges
        .iter()
        .map(|range| format!(" \\\n  --user-range {}", range.arg()))
        .collect::<String>();
    let script = format!(
        "set -eu\nmembers=\"{members}\"\nset -- --id \"${{POD_ORDINAL}}\" \\\n  --api-addr 0.0.0.0:{api} \\\n  --raft-addr 0.0.0.0:{raft} \\\n  --status-addr 0.0.0.0:{status} \\\n  --data-dir /data \\\n  --instance-prefix {prefix} \\\n  --bootstrap-instruments /etc/perp/instruments.json \\\n  --snapshot-logs {snapshot_logs} \\\n  --snapshot-interval-ms {snapshot_interval_ms} \\\n  --max-snapshot-bytes {max_snapshot_bytes} \\\n  --max-inflight-reads {max_inflight_reads} \\\n  --max-inflight-read-units {max_inflight_read_units} \\\n  --read-units-per-sec {read_units_per_sec} \\\n  --members \"${{members}}\"{wal_sync}{user_ranges}\nif [ \"${{POD_ORDINAL}}\" = \"0\" ]; then\n  set -- \"$@\" --init\nfi\nexec /usr/local/bin/perp-ledger \"$@\"",
        prefix = ctx.service.spec.instance_prefix,
        snapshot_logs = ctx.service.spec.snapshot_logs,
        snapshot_interval_ms = ctx.service.spec.snapshot_interval_ms,
        max_snapshot_bytes = ctx.service.spec.max_snapshot_bytes,
        max_inflight_reads = read_budget.max_inflight_reads,
        max_inflight_read_units = read_budget.max_inflight_read_units,
        read_units_per_sec = read_budget.read_units_per_sec,
    );
    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels,
        },
        "spec": {
            "serviceName": headless,
            "replicas": replicas,
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "persistentVolumeClaimRetentionPolicy": {
                "whenDeleted": "Retain",
                "whenScaled": "Retain",
            },
            "selector": { "matchLabels": selector },
            "template": {
                "metadata": {
                    "labels": template_labels,
                    "annotations": {
                        "prometheus.io/scrape": "true",
                        "prometheus.io/port": status.to_string(),
                        "prometheus.io/path": "/metrics",
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 30,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "affinity": {
                        "podAntiAffinity": {
                            "preferredDuringSchedulingIgnoredDuringExecution": [{
                                "weight": 100,
                                "podAffinityTerm": {
                                    "topologyKey": "kubernetes.io/hostname",
                                    "labelSelector": { "matchLabels": selector },
                                },
                            }],
                        },
                    },
                    "topologySpreadConstraints": [{
                        "maxSkew": 1,
                        "topologyKey": "kubernetes.io/hostname",
                        "whenUnsatisfiable": "ScheduleAnyway",
                        "labelSelector": { "matchLabels": selector },
                    }],
                    "containers": [{
                        "name": "perp-ledger",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/bin/sh", "-c"],
                        "args": [script],
                        "env": [
                            {
                                "name": "POD_ORDINAL",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } },
                            },
                            {
                                "name": "POD_NAMESPACE",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } },
                            },
                        ],
                        "ports": [
                            { "name": "api", "containerPort": api },
                            { "name": "raft", "containerPort": raft },
                            { "name": "status", "containerPort": status },
                        ],
                        "startupProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 5,
                            "timeoutSeconds": 3,
                            "failureThreshold": 120
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 2,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 5,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "resources": {
                            "requests": {
                                "cpu": resources.requests.cpu,
                                "memory": resources.requests.memory,
                            },
                            "limits": {
                                "cpu": resources.limits.cpu,
                                "memory": resources.limits.memory,
                            },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "data", "mountPath": "/data" },
                            { "name": "bootstrap", "mountPath": "/etc/perp", "readOnly": true },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [
                        { "name": "tmp", "emptyDir": {} },
                        {
                            "name": "bootstrap",
                            "configMap": { "name": format!("{}-bootstrap", ctx.name()) },
                        },
                    ],
                },
            },
            "volumeClaimTemplates": [{
                "metadata": { "name": "data" },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.service.spec.storage.class_name,
                    "resources": { "requests": { "storage": ctx.service.spec.storage.size } },
                },
            }],
        },
    })
}

fn perp_ledger_worker_labels(
    ctx: &PerpLedgerCtx<'_>,
    role: &str,
    bridge: bool,
) -> BTreeMap<String, String> {
    let mut labels = perp_ledger_labels(ctx);
    labels.insert("matching.io/perp-role".to_string(), role.to_string());
    if bridge {
        labels.insert("matching.io/perp-bridge".to_string(), "true".to_string());
    }
    labels
}

fn perp_ledger_worker_deployment(
    ctx: &PerpLedgerCtx<'_>,
    name: &str,
    role: &str,
    binary: &str,
    args: Vec<Value>,
    bridge: bool,
    status_port: Option<u16>,
) -> Value {
    let labels = perp_ledger_worker_labels(ctx, role, bridge);
    let mut meta = labels.clone();
    meta.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    let resources = perp_ledger_worker_resources(ctx);
    let mut deployment = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": role,
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": [format!("/usr/local/bin/{binary}")],
                        "args": args,
                        "resources": {
                            "requests": {
                                "cpu": resources.requests.cpu,
                                "memory": resources.requests.memory,
                            },
                            "limits": {
                                "cpu": resources.limits.cpu,
                                "memory": resources.limits.memory,
                            },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "tmp", "mountPath": "/tmp" }],
                    }],
                    "volumes": [{ "name": "tmp", "emptyDir": {} }],
                },
            },
        },
    });
    if let Some(status) = status_port {
        if let Some(pod_meta) = deployment["spec"]["template"]["metadata"].as_object_mut() {
            pod_meta.insert(
                "annotations".to_string(),
                json!({
                    "prometheus.io/scrape": "true",
                    "prometheus.io/port": status.to_string(),
                    "prometheus.io/path": "/metrics",
                }),
            );
        }
        if let Some(container) =
            deployment["spec"]["template"]["spec"]["containers"][0].as_object_mut()
        {
            container.insert(
                "ports".to_string(),
                json!([{
                    "name": "status",
                    "containerPort": status,
                    "protocol": "TCP",
                }]),
            );
            container.insert(
                "readinessProbe".to_string(),
                json!({
                    "httpGet": { "path": "/ready", "port": "status" },
                    "initialDelaySeconds": 2,
                    "periodSeconds": 5,
                    "timeoutSeconds": 2,
                    "failureThreshold": 3,
                }),
            );
            container.insert(
                "livenessProbe".to_string(),
                json!({
                    "httpGet": { "path": "/health", "port": "status" },
                    "initialDelaySeconds": 2,
                    "periodSeconds": 10,
                    "timeoutSeconds": 2,
                    "failureThreshold": 3,
                }),
            );
        }
    }
    deployment
}

fn perp_risk_selector(app_name: &str, worker_name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("app.kubernetes.io/name".to_string(), app_name.to_string()),
        (
            "app.kubernetes.io/instance".to_string(),
            worker_name.to_string(),
        ),
    ])
}

fn perp_risk_labels(
    ctx: &PerpLedgerCtx<'_>,
    app_name: &str,
    worker_name: &str,
    role: &str,
    instrument: u32,
    target: u64,
) -> BTreeMap<String, String> {
    let mut labels = perp_risk_selector(app_name, worker_name);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels.insert(
        PERP_LEDGER_SERVICE_LABEL.to_string(),
        ctx.service.name.clone(),
    );
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels.insert("matching.io/perp-role".to_string(), role.to_string());
    labels.insert("matching.io/instrument".to_string(), instrument.to_string());
    labels.insert("matching.io/target".to_string(), target.to_string());
    labels
}

struct PerpRiskWorker<'a> {
    app_name: &'a str,
    worker_name: &'a str,
    role: &'a str,
    container_name: &'a str,
    binary: &'a str,
    instrument: u32,
    target: u64,
    args: Vec<Value>,
    http_port: Option<u16>,
}

fn perp_risk_deployment(ctx: &PerpLedgerCtx<'_>, worker: PerpRiskWorker<'_>) -> Value {
    let PerpRiskWorker {
        app_name,
        worker_name,
        role,
        container_name,
        binary,
        instrument,
        target,
        args,
        http_port,
    } = worker;
    let labels = perp_risk_labels(ctx, app_name, worker_name, role, instrument, target);
    let selector = perp_risk_selector(app_name, worker_name);
    let resources = perp_ledger_worker_resources(ctx);
    let mut container = json!({
        "name": container_name,
        "image": ctx.service.spec.image,
        "imagePullPolicy": "IfNotPresent",
        "command": [format!("/usr/local/bin/{binary}")],
        "args": args,
        "env": [{ "name": "RUST_LOG", "value": "warn" }],
        "resources": {
            "requests": {
                "cpu": resources.requests.cpu,
                "memory": resources.requests.memory,
            },
            "limits": {
                "cpu": resources.limits.cpu,
                "memory": resources.limits.memory,
            },
        },
        "securityContext": {
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": { "drop": ["ALL"] },
        },
    });
    if let Some(port) = http_port {
        container["ports"] = json!([{ "name": "http", "containerPort": port }]);
        container["readinessProbe"] = json!({
            "httpGet": { "path": "/ready", "port": "http" },
            "initialDelaySeconds": 3,
            "periodSeconds": 5,
        });
        container["livenessProbe"] = json!({
            "httpGet": { "path": "/health", "port": "http" },
            "initialDelaySeconds": 5,
            "periodSeconds": 15,
        });
    }
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": worker_name,
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": labels_value(&selector) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [container],
                },
            },
        },
    })
}

/// Per-market mark/index, funding and liquidation workers derived from the
/// declared `PerpLedgerService.spec.markets` list.
///
/// The manager only declares markets; the operator owns every runtime
/// workload a market needs, including the live mark Service that both
/// `MarketDataService.markSources` and the risk workers address.
fn perp_ledger_risk_objects(ctx: &PerpLedgerCtx<'_>) -> Vec<Value> {
    let spec = &ctx.service.spec;
    if spec.paused || spec.markets.is_empty() {
        return Vec::new();
    }
    let ledger_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        ctx.name(),
        ctx.namespace,
        ctx.api_port()
    );
    let nats_prefix = spec.mark_nats_prefix(&ctx.cell.name, &ctx.service.name);
    let mut objects = Vec::new();
    for resolved in &ctx.markets {
        let market = &resolved.market;
        let mark = &market.mark;
        let mark_name = perp_mark_service_name(&ctx.service.name, market.target);
        let mark_url = perp_mark_service_url(&ctx.service.name, &ctx.namespace, market.target);
        if spec.workers.mark {
            let base = resolved.base.to_ascii_uppercase();
            let quote = resolved.quote.to_ascii_uppercase();
            let venues = if mark.venues.is_empty() {
                vec![
                    "binance".to_string(),
                    "bybit".to_string(),
                    "gate".to_string(),
                ]
            } else {
                mark.venues.clone()
            };
            let binance_symbol = if mark.binance_symbol.trim().is_empty() {
                format!("{base}{quote}")
            } else {
                mark.binance_symbol.trim().to_string()
            };
            let bybit_symbol = if mark.bybit_symbol.trim().is_empty() {
                format!("{base}{quote}")
            } else {
                mark.bybit_symbol.trim().to_string()
            };
            let gate_contract = if mark.gate_contract.trim().is_empty() {
                format!("{base}_{quote}")
            } else {
                mark.gate_contract.trim().to_string()
            };
            let mut args = vec![
                json!("--ledger-addr"),
                json!(ledger_addr),
                json!("--instrument"),
                json!(market.instrument.to_string()),
                json!("--listen"),
                json!(format!("0.0.0.0:{PERP_MARK_PORT}")),
                json!("--live"),
                json!("--venues"),
                json!(venues.join(",")),
                json!("--binance-symbol"),
                json!(binance_symbol),
                json!("--bybit-symbol"),
                json!(bybit_symbol),
                json!("--gate-contract"),
                json!(gate_contract),
                json!("--min-sources"),
                json!(mark.min_sources.unwrap_or(2).to_string()),
                json!("--checkpoint-ms"),
                json!("2000"),
                json!("--risk-ms"),
                json!("2000"),
                json!("--trigger"),
            ];
            if let Some(url) = &ctx.mark_nats_url {
                args.push(json!("--nats-url"));
                args.push(json!(url));
                args.push(json!("--nats-subject-prefix"));
                args.push(json!(nats_prefix));
            }
            if !mark.proxy.trim().is_empty() {
                args.push(json!("--proxy"));
                args.push(json!(mark.proxy.trim()));
            }
            objects.push(perp_risk_deployment(
                ctx,
                PerpRiskWorker {
                    app_name: "match-perp-mark",
                    worker_name: &mark_name,
                    role: "mark",
                    container_name: "mark",
                    binary: "perp-mark",
                    instrument: market.instrument,
                    target: market.target,
                    args,
                    http_port: Some(PERP_MARK_PORT),
                },
            ));
            let labels = perp_risk_labels(
                ctx,
                "match-perp-mark",
                &mark_name,
                "mark",
                market.instrument,
                market.target,
            );
            let selector = perp_risk_selector("match-perp-mark", &mark_name);
            objects.push(json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {
                    "name": mark_name,
                    "namespace": ctx.namespace,
                    "labels": labels_value(&labels),
                },
                "spec": {
                    "selector": labels_value(&selector),
                    "ports": [{
                        "name": "http",
                        "port": PERP_MARK_PORT,
                        "targetPort": "http",
                    }],
                },
            }));
        }
        if spec.workers.funding {
            let funding_name = perp_worker_name(&ctx.service.name, "funding", market.target);
            let args = vec![
                json!("--ledger-addr"),
                json!(ledger_addr),
                json!("--mark-addr"),
                json!(mark_url),
                json!("--instrument"),
                json!(market.instrument.to_string()),
                json!("--tick-ms"),
                json!("1000"),
                json!("--chunk"),
                json!("1000"),
                json!("--rate"),
                json!("0.0001"),
                json!("--settle-on-start"),
            ];
            objects.push(perp_risk_deployment(
                ctx,
                PerpRiskWorker {
                    app_name: "match-perp-risk",
                    worker_name: &funding_name,
                    role: "funding",
                    container_name: "funding",
                    binary: "perp-funding",
                    instrument: market.instrument,
                    target: market.target,
                    args,
                    http_port: None,
                },
            ));
        }
        if spec.workers.liquidator {
            let liquidator_name = perp_worker_name(&ctx.service.name, "liquidator", market.target);
            let args = vec![
                json!("--ledger-addr"),
                json!(ledger_addr),
                json!("--mark-addr"),
                json!(mark_url),
                json!("--instrument"),
                json!(market.instrument.to_string()),
                json!("--interval-ms"),
                json!("1000"),
                json!("--limit"),
                json!("128"),
                json!("--budget"),
                json!("32"),
            ];
            objects.push(perp_risk_deployment(
                ctx,
                PerpRiskWorker {
                    app_name: "match-perp-risk",
                    worker_name: &liquidator_name,
                    role: "liquidator",
                    container_name: "liquidator",
                    binary: "perp-liquidator",
                    instrument: market.instrument,
                    target: market.target,
                    args,
                    http_port: None,
                },
            ));
        }
    }
    objects
}

fn perp_ledger_worker_objects(ctx: &PerpLedgerCtx<'_>) -> Vec<Value> {
    let spec = &ctx.service.spec;
    if spec.paused || spec.markets.is_empty() {
        return Vec::new();
    }
    let ledger_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        ctx.name(),
        ctx.namespace,
        ctx.api_port()
    );
    let mut objects = Vec::new();
    if spec.workers.dispatcher {
        let mut args = vec![
            json!("--ledger-addr"),
            json!(ledger_addr),
            json!("--page-limit"),
            json!(spec.workers.page_limit.to_string()),
            json!("--poll-ms"),
            json!(spec.workers.poll_ms.to_string()),
            json!("--cell"),
            json!(spec.shard_id.to_string()),
            json!("--status-addr"),
            json!(format!("0.0.0.0:{}", ctx.status_port())),
        ];
        for resolved in &ctx.markets {
            args.push(json!("--engine"));
            args.push(json!(format!(
                "{}={}={}",
                resolved.market.target, resolved.engine_addr, resolved.engine_id
            )));
        }
        objects.push(perp_ledger_worker_deployment(
            ctx,
            &format!("{}-dispatcher", ctx.name()),
            "dispatcher",
            "perp-dispatcher",
            args,
            false,
            Some(ctx.status_port()),
        ));
    }
    if spec.workers.ingestor {
        let mut args = vec![
            json!("--ledger-addr"),
            json!(ledger_addr),
            json!("--page-limit"),
            json!(spec.workers.page_limit.to_string()),
            json!("--poll-ms"),
            json!(spec.workers.poll_ms.to_string()),
        ];
        if spec.workers.start_at_oldest {
            args.push(json!("--start-at-oldest"));
        }
        for resolved in &ctx.markets {
            args.push(json!("--ingest"));
            args.push(json!(format!(
                "{}={}={}={}",
                resolved.market.target,
                resolved.engine_addr,
                resolved.engine_id,
                resolved.market.instrument
            )));
        }
        objects.push(perp_ledger_worker_deployment(
            ctx,
            &format!("{}-ingestor", ctx.name()),
            "ingestor",
            "perp-ingestor",
            args,
            false,
            None,
        ));
    }
    if spec.workers.bridge {
        let mut args = vec![
            json!("--perp-addr"),
            json!(ledger_addr),
            json!("--spot-addr"),
            json!(ctx.spot_addr),
            json!("--escrow-user"),
            json!(spec.escrow_user.to_string()),
            json!("--asset"),
            json!(spec.asset),
            json!("--poll-ms"),
            json!(spec.workers.poll_ms.to_string()),
        ];
        for route in &ctx.spot_routes {
            args.push(json!("--spot-route"));
            args.push(json!(route.spec()));
        }
        args.push(json!("run"));
        objects.push(perp_ledger_worker_deployment(
            ctx,
            &format!("{}-bridge", ctx.name()),
            "bridge",
            "perp-bridge",
            args,
            true,
            None,
        ));
    }
    objects.extend(perp_ledger_risk_objects(ctx));
    objects
}

/// Render one perpetual ledger cell: voters, API/headless Services, PDB,
/// NetworkPolicy, the instrument bootstrap ConfigMap and optional
/// dispatcher/ingestor/bridge workers.
pub fn render_perp_ledger_service(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    let service = catalog.perp_ledger_services.get(name).ok_or_else(|| {
        ApiError::not_found(
            "perp_ledger_service_not_found",
            format!("unknown perp ledger service {name}"),
        )
    })?;
    let cell = catalog.cells.get(&service.spec.cell).ok_or_else(|| {
        market_data_error(
            "perp_ledger_service_cell",
            name,
            format!("cell {} is not registered", service.spec.cell),
        )
    })?;
    if service.spec.image.trim().is_empty() {
        return Err(market_data_error(
            "perp_ledger_service_image",
            name,
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(market_data_error(
            "perp_ledger_service_image",
            name,
            "spec.image must be one image reference without whitespace",
        ));
    }
    if !service.spec.console_host.trim().is_empty()
        && (service.spec.console_host.contains("://") || service.spec.console_host.contains('/'))
    {
        return Err(market_data_error(
            "perp_ledger_service_console_host",
            name,
            "spec.consoleHost must be a host name without a scheme or path",
        ));
    }
    if service.spec.replicas == 0 || service.spec.replicas % 2 == 0 {
        return Err(market_data_error(
            "perp_ledger_service_replicas",
            name,
            "spec.replicas must be an odd number (1, 3 or 5)",
        ));
    }
    if service.spec.replicas > 9 {
        return Err(market_data_error(
            "perp_ledger_service_replicas",
            name,
            "spec.replicas must be at most 9",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 1 > u32::from(u16::MAX) {
        return Err(market_data_error(
            "perp_ledger_service_ports",
            name,
            "spec.apiPort must leave room for the derived raft port",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(market_data_error(
            "perp_ledger_service_instance_prefix",
            name,
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(market_data_error(
            "perp_ledger_service_storage",
            name,
            "spec.storage.size is required",
        ));
    }
    if service.spec.markets.is_empty() {
        return Err(market_data_error(
            "perp_ledger_service_markets",
            name,
            "declare at least one market",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(market_data_error(
            "perp_ledger_service_spot_ledger",
            name,
            "spec.spotLedger is required",
        ));
    }
    if !(1..=128).contains(&service.spec.workers.page_limit) {
        return Err(market_data_error(
            "perp_ledger_service_workers",
            name,
            "spec.workers.pageLimit must be 1..=128",
        ));
    }
    if service.spec.workers.poll_ms > 60_000 {
        return Err(market_data_error(
            "perp_ledger_service_workers",
            name,
            "spec.workers.pollMs must be at most 60000",
        ));
    }
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| {
            if service.namespace.is_empty() {
                Some(cell.namespace.clone())
            } else {
                Some(service.namespace.clone())
            }
        })
        .unwrap_or_default();
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .ok_or_else(|| {
            market_data_error(
                "perp_ledger_service_spot_ledger",
                name,
                format!(
                    "spot ledger {} is not in the catalog",
                    service.spec.spot_ledger
                ),
            )
        })?;
    let spot_namespace = if spot.namespace.is_empty() {
        cell.namespace.clone()
    } else {
        spot.namespace.clone()
    };
    if spot_namespace != namespace {
        return Err(market_data_error(
            "perp_ledger_service_spot_ledger",
            name,
            format!(
                "spot ledger {} is in namespace {spot_namespace}; the bridge requires the same namespace as the perp ledger ({namespace})",
                spot.name
            ),
        ));
    }
    let spot_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&spot.name),
        spot_namespace,
        spot.spec.api_port
    );
    let spot_routes = resolve_spot_routes(
        catalog,
        &namespace,
        &service.spec.spot_routes,
        "perp_ledger_service_spot_ledger",
        name,
    )?;
    let mut targets = BTreeSet::new();
    let mut instruments = BTreeSet::new();
    let mut markets = Vec::new();
    for market in &service.spec.markets {
        if market.target == 0 {
            return Err(market_data_error(
                "perp_ledger_service_market",
                name,
                "market target must be non-zero",
            ));
        }
        if market.instrument == 0 {
            return Err(market_data_error(
                "perp_ledger_service_market",
                name,
                format!("market {} instrument must be non-zero", market.symbol),
            ));
        }
        if !targets.insert(market.target) {
            return Err(market_data_error(
                "perp_ledger_service_market",
                name,
                format!("target {} is declared more than once", market.target),
            ));
        }
        if !instruments.insert(market.instrument) {
            return Err(market_data_error(
                "perp_ledger_service_market",
                name,
                format!(
                    "instrument {} is declared more than once",
                    market.instrument
                ),
            ));
        }
        let symbol = catalog.symbols.get(&market.symbol).ok_or_else(|| {
            market_data_error(
                "perp_ledger_service_symbol",
                name,
                format!("unknown symbol {}", market.symbol),
            )
        })?;
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| {
                deployment.spec.symbol_ref == market.symbol
                    && deployment.spec.desired_state != DeploymentState::Disabled
            })
            .ok_or_else(|| {
                market_data_error(
                    "perp_ledger_service_symbol",
                    name,
                    format!("symbol {} has no active engine deployment", market.symbol),
                )
            })?;
        let shard = catalog
            .shards
            .get(&deployment.spec.shard_ref)
            .ok_or_else(|| {
                market_data_error(
                    "perp_ledger_service_shard",
                    name,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                )
            })?;
        let shard_namespace = if shard.namespace.is_empty() {
            cell.namespace.clone()
        } else {
            shard.namespace.clone()
        };
        if shard_namespace != namespace {
            return Err(market_data_error(
                "perp_ledger_service_shard",
                name,
                format!(
                    "symbol {} engine shard {} is in namespace {shard_namespace}; the perp ledger must share that namespace",
                    market.symbol, shard.name
                ),
            ));
        }
        let dedicated = shard.spec.class == ShardClass::Dedicated
            && catalog.shard_deployments(&shard.name).len() == 1;
        let supervisor = shard.spec.class == ShardClass::Packed
            && shard.spec.packing.mode == PackingMode::Supervisor;
        if !(dedicated || supervisor) {
            return Err(market_data_error(
                "perp_ledger_service_shard",
                name,
                format!(
                    "symbol {} must run in a dedicated single-symbol shard or a packed supervisor shard so its engine Service is stable",
                    market.symbol
                ),
            ));
        }
        let engine_addr = if supervisor {
            slot_service_addr(
                shard.workload_name(),
                deployment.spec.placement.slot,
                &shard_namespace,
                deployment.spec.placement.http_port,
            )
        } else {
            format!(
                "{}-leader.{}.svc.cluster.local:{}",
                dns_label(shard.workload_name()),
                shard_namespace,
                deployment.spec.placement.http_port
            )
        };
        markets.push(ResolvedPerpMarket {
            market: market.clone(),
            engine_addr,
            engine_id: market.engine_id(),
            symbol_id: symbol.spec.symbol_id,
            base: symbol.spec.base.code.clone(),
            quote: symbol.spec.quote.code.clone(),
            price_tick: symbol.spec.price_tick.clone(),
            qty_step: symbol.spec.base_lot.clone(),
        });
    }
    let mark_nats_url = catalog
        .market_data_services
        .values()
        .filter(|md| md.spec.cell == service.spec.cell && !md.spec.paused)
        .filter_map(|md| md.spec.transport.nats_url.as_deref())
        .map(str::trim)
        .find(|url| !url.is_empty())
        .map(str::to_string);
    let ctx = PerpLedgerCtx {
        service,
        cell,
        namespace,
        spot_addr,
        spot_routes,
        mark_nats_url,
        markets,
    };
    let mut objects = perp_ledger_services(&ctx);
    objects.push(perp_ledger_pdb(&ctx));
    objects.push(perp_ledger_network_policy(&ctx));
    objects.push(perp_ledger_bootstrap_config(&ctx));
    objects.push(perp_ledger_stateful_set(&ctx));
    objects.push(ledger_console_service(
        &ctx.name(),
        &ctx.namespace,
        ctx.status_port(),
        labels_value(&perp_ledger_meta_labels(&ctx)),
    ));
    if !service.spec.console_host.trim().is_empty() {
        objects.push(ledger_console_ingress(
            &ctx.name(),
            &ctx.namespace,
            service.spec.console_host.trim(),
            labels_value(&perp_ledger_meta_labels(&ctx)),
        ));
    }
    objects.extend(perp_ledger_worker_objects(&ctx));
    Ok(objects)
}

// ---------------------------------------------------------------------------
// Delivery ledger service
// ---------------------------------------------------------------------------

/// Label that ties delivery voters and worker supervisors to one
/// `DeliveryLedgerService`.
pub const DELIVERY_LEDGER_SERVICE_LABEL: &str = "matching.io/delivery-ledger-service";

struct DeliveryLedgerCtx<'a> {
    service: &'a DeliveryLedgerService,
    cell: &'a Cell,
    namespace: String,
    spot_addr: String,
    spot_routes: Vec<ResolvedSpotRoute>,
    contracts: Vec<ResolvedDeliveryContract>,
    worker_id: u64,
    live_by_target: BTreeMap<(u32, u64), &'a LiveContract>,
}

struct ResolvedDeliveryContract {
    spec: DeliveryContractSpec,
    symbol_id: u32,
    base: String,
    quote: String,
    quote_decimals: u8,
    engine_addr: String,
    engine_id: u64,
    engine_release: String,
    engine_wire_version: u16,
    generation: u32,
    feed: Option<feed::SymbolFeed>,
}

impl DeliveryLedgerCtx<'_> {
    fn name(&self) -> String {
        dns_label(&self.service.name)
    }

    fn api_port(&self) -> u16 {
        self.service.spec.api_port
    }

    fn raft_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(1)
    }

    fn status_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(2)
    }

    fn headless(&self) -> String {
        format!("{}-headless", self.name())
    }

    fn ledger_addr(&self) -> String {
        format!(
            "{}.{}.svc.cluster.local:{}",
            self.name(),
            self.namespace,
            self.api_port()
        )
    }
}

fn delivery_ledger_selector(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            "match-delivery-ledger".to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            ctx.service.name.clone(),
        ),
    ])
}

fn delivery_ledger_labels(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = delivery_ledger_selector(ctx);
    labels.insert(
        DELIVERY_LEDGER_SERVICE_LABEL.to_string(),
        ctx.service.name.clone(),
    );
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels
}

fn delivery_ledger_meta_labels(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = delivery_ledger_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn delivery_worker_labels(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = delivery_ledger_labels(ctx);
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "worker-supervisor".to_string(),
    );
    labels
}

fn delivery_worker_selector(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut selector = delivery_ledger_selector(ctx);
    selector.insert(
        "app.kubernetes.io/component".to_string(),
        "worker-supervisor".to_string(),
    );
    selector
}

fn delivery_worker_meta_labels(ctx: &DeliveryLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = delivery_worker_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn delivery_ledger_resources(ctx: &DeliveryLedgerCtx<'_>) -> Resources {
    normalize_ledger_voter_resources(ctx.service.spec.resources.as_ref())
}

fn delivery_supervisor_resources(ctx: &DeliveryLedgerCtx<'_>) -> Resources {
    ctx.service
        .spec
        .workers
        .supervisor_resources
        .clone()
        .or_else(|| ctx.service.spec.workers.resources.clone())
        .unwrap_or_else(|| Resources::new("50m", "128Mi", "750m", "768Mi"))
}

fn delivery_ledger_services(ctx: &DeliveryLedgerCtx<'_>) -> Vec<Value> {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&delivery_ledger_selector(ctx));
    let labels = labels_value(&delivery_ledger_meta_labels(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    let mut objects = vec![
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": headless,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "clusterIP": "None",
                "publishNotReadyAddresses": true,
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                    { "name": "raft", "port": raft, "targetPort": "raft" },
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                ],
            },
        }),
    ];
    if ctx.service.spec.workers.mark {
        let mark_selector = labels_value(&delivery_worker_selector(ctx));
        let mut mark_labels = delivery_worker_meta_labels(ctx);
        mark_labels.insert("matching.io/delivery-role".to_string(), "mark".to_string());
        objects.push(json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": format!("{name}-mark"),
                "namespace": ctx.namespace,
                "labels": labels_value(&mark_labels),
            },
            "spec": {
                "selector": mark_selector,
                "ports": [{
                    "name": "mark",
                    "port": DELIVERY_MARK_PORT,
                    "targetPort": "mark",
                }],
            },
        }));
    }
    objects
}

fn delivery_ledger_pdb(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&delivery_ledger_meta_labels(ctx)),
        },
        "spec": {
            "minAvailable": ctx.service.spec.replicas.saturating_sub(1).max(1),
            "selector": { "matchLabels": labels_value(&delivery_ledger_selector(ctx)) },
        },
    })
}

fn delivery_ledger_network_policy(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    let selector = labels_value(&delivery_ledger_selector(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&delivery_ledger_meta_labels(ctx)),
        },
        "spec": {
            "podSelector": { "matchLabels": selector },
            "policyTypes": ["Ingress"],
            "ingress": [
                {
                    "from": [{ "podSelector": { "matchLabels": selector } }],
                    "ports": [
                        { "port": api, "protocol": "TCP" },
                        { "port": raft, "protocol": "TCP" },
                        { "port": status, "protocol": "TCP" },
                        { "port": DELIVERY_MARK_PORT, "protocol": "TCP" },
                        { "port": 9090, "protocol": "TCP" },
                    ],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                    "ports": [
                        { "port": api, "protocol": "TCP" },
                        { "port": DELIVERY_MARK_PORT, "protocol": "TCP" },
                    ],
                },
                {
                    // Dispatcher/ingestor/bridge/mark/expiry/liquidator children.
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-delivery-ledger" } } }],
                    "ports": [
                        { "port": api, "protocol": "TCP" },
                        { "port": DELIVERY_MARK_PORT, "protocol": "TCP" },
                    ],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-marketdata" } } }],
                    "ports": [{ "port": DELIVERY_MARK_PORT, "protocol": "TCP" }],
                },
                {
                    "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                    "ports": [
                        { "port": status, "protocol": "TCP" },
                        { "port": 9090, "protocol": "TCP" },
                    ],
                },
                {
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "match-observability" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
                {
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "ingress-nginx" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
            ],
        },
    })
}

fn delivery_ledger_bootstrap_config(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    let contracts: Vec<Value> = ctx
        .contracts
        .iter()
        .map(|resolved| {
            let contract = &resolved.spec;
            let tiers: Vec<Value> = contract
                .effective_margin_tiers()
                .into_iter()
                .map(|tier| {
                    json!({
                        "maxNotionalBase": tier.max_notional_base,
                        "maxLeverage": tier.max_leverage,
                        "maintenanceMarginRate": tier.maintenance_margin_rate,
                        "maintenanceAmountBase": tier.maintenance_amount_base,
                    })
                })
                .collect();
            let mut entry = json!({
                "contract": contract.contract,
                "target": contract.target,
                "symbolId": resolved.symbol_id,
                "base": resolved.base,
                "quote": resolved.quote,
                "multiplier": contract.multiplier,
                "priceTick": contract.price_tick,
                "qtyStep": contract.qty_step,
                "minOrder": contract.min_order,
                "maxOrder": contract.max_order,
                "maxPosition": contract.max_position,
                "maxLeverage": contract.max_leverage,
                "makerFee": contract.maker_fee,
                "takerFee": contract.taker_fee,
                "settlementFee": contract.effective_settlement_fee(),
                "liquidationFee": contract.liquidation_fee,
                "maintenanceMargin": contract.maintenance_margin,
                "maintenanceAmount": contract.maintenance_amount,
                "priceBandBps": contract.price_band_bps,
                "insurancePool": contract.insurance_pool,
                "expiryTs": contract.expiry_ts,
                "lastTradeTs": contract.effective_last_trade_ts(),
                "settlementTs": contract.effective_settlement_ts(),
                "cutoffBeforeExpiryMs": contract.cutoff_before_expiry_ms,
                "settlementWindowMs": contract.settlement_window_ms,
                "minSettlementSamples": contract.min_settlement_samples,
                "settlementSources": contract.settlement_sources,
                "delistAfterMs": contract.delist_after_ms,
                "status": contract.status.as_str(),
                "contractType": contract.contract_type,
                "displayAlias": contract.display_alias.as_deref().unwrap_or_default(),
                "maxMarkAgeMs": contract.max_mark_age_ms,
                "maxMarkDeviationBps": contract.max_mark_deviation_bps,
                "adminClose": contract.admin_close,
                "adminClosePrice": contract.admin_close_price,
                "marginTiers": tiers,
            });
            if let Some(mock_index) = contract
                .mark
                .mock_index
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                entry["mockIndex"] = json!(mock_index);
            }
            entry
        })
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-contracts", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&delivery_ledger_meta_labels(ctx)),
        },
        "data": {
            "contracts.json": serde_json::to_string_pretty(&contracts).unwrap_or_default(),
        },
    })
}

fn delivery_ledger_stateful_set(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&delivery_ledger_selector(ctx));
    let labels = labels_value(&delivery_ledger_meta_labels(ctx));
    let template_labels = labels_value(&delivery_ledger_labels(ctx));
    let resources = delivery_ledger_resources(ctx);
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    let replicas = if ctx.service.spec.paused {
        0
    } else {
        ctx.service.spec.replicas
    };
    let members = (0..ctx.service.spec.replicas)
        .map(|ordinal| {
            format!(
                "{ordinal}={name}-{ordinal}.{headless}.${{POD_NAMESPACE}}.svc.cluster.local:{raft}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let wal_sync = if ctx.service.spec.wal_sync {
        String::new()
    } else {
        " \\\n  --wal-sync false".to_string()
    };
    let read_budget = &ctx.service.spec.read_budget;
    let user_ranges = ctx
        .service
        .spec
        .user_ranges
        .iter()
        .map(|range| format!(" \\\n  --user-range {}", range.arg()))
        .collect::<String>();
    let script = format!(
        "set -eu\nmembers=\"{members}\"\nset -- --id \"${{POD_ORDINAL}}\" \\\n  --api-addr 0.0.0.0:{api} \\\n  --raft-addr 0.0.0.0:{raft} \\\n  --status-addr 0.0.0.0:{status} \\\n  --data-dir /data \\\n  --instance-prefix {prefix} \\\n  --bootstrap-contracts /etc/delivery/contracts.json \\\n  --snapshot-logs {snapshot_logs} \\\n  --snapshot-interval-ms {snapshot_interval_ms} \\\n  --max-snapshot-bytes {max_snapshot_bytes} \\\n  --max-inflight-reads {max_inflight_reads} \\\n  --max-inflight-read-units {max_inflight_read_units} \\\n  --read-units-per-sec {read_units_per_sec} \\\n  --members \"${{members}}\"{wal_sync}{user_ranges}\nif [ \"${{POD_ORDINAL}}\" = \"0\" ]; then\n  set -- \"$@\" --init\nfi\nexec /usr/local/bin/delivery-ledger \"$@\"",
        prefix = ctx.service.spec.instance_prefix,
        snapshot_logs = ctx.service.spec.snapshot_logs,
        snapshot_interval_ms = ctx.service.spec.snapshot_interval_ms,
        max_snapshot_bytes = ctx.service.spec.max_snapshot_bytes,
        max_inflight_reads = read_budget.max_inflight_reads,
        max_inflight_read_units = read_budget.max_inflight_read_units,
        read_units_per_sec = read_budget.read_units_per_sec,
    );
    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels,
        },
        "spec": {
            "serviceName": headless,
            "replicas": replicas,
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "persistentVolumeClaimRetentionPolicy": {
                "whenDeleted": "Retain",
                "whenScaled": "Retain",
            },
            "selector": { "matchLabels": selector },
            "template": {
                "metadata": {
                    "labels": template_labels,
                    "annotations": {
                        "prometheus.io/scrape": "true",
                        "prometheus.io/port": status.to_string(),
                        "prometheus.io/path": "/metrics",
                        "matching.io/release-wire": ctx.service.spec.release.wire_version.to_string(),
                        "matching.io/release-snapshot": ctx.service.spec.release.snapshot_version.to_string(),
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "terminationGracePeriodSeconds": 30,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "affinity": {
                        "podAntiAffinity": {
                            "preferredDuringSchedulingIgnoredDuringExecution": [{
                                "weight": 100,
                                "podAffinityTerm": {
                                    "topologyKey": "kubernetes.io/hostname",
                                    "labelSelector": { "matchLabels": selector },
                                },
                            }],
                        },
                    },
                    "topologySpreadConstraints": [{
                        "maxSkew": 1,
                        "topologyKey": "kubernetes.io/hostname",
                        "whenUnsatisfiable": "ScheduleAnyway",
                        "labelSelector": { "matchLabels": selector },
                    }],
                    "containers": [{
                        "name": "delivery-ledger",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/bin/sh", "-c"],
                        "args": [script],
                        "env": [
                            {
                                "name": "POD_ORDINAL",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } },
                            },
                            {
                                "name": "POD_NAMESPACE",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } },
                            },
                        ],
                        "ports": [
                            { "name": "api", "containerPort": api },
                            { "name": "raft", "containerPort": raft },
                            { "name": "status", "containerPort": status },
                        ],
                        "startupProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 5,
                            "timeoutSeconds": 3,
                            "failureThreshold": 120
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 2,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 5,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "resources": {
                            "requests": {
                                "cpu": resources.requests.cpu,
                                "memory": resources.requests.memory,
                            },
                            "limits": {
                                "cpu": resources.limits.cpu,
                                "memory": resources.limits.memory,
                            },
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "data", "mountPath": "/data" },
                            { "name": "tmp", "mountPath": "/tmp" },
                            {
                                "name": "contracts",
                                "mountPath": "/etc/delivery",
                                "readOnly": true,
                            },
                        ],
                    }],
                    "volumes": [
                        { "name": "tmp", "emptyDir": {} },
                        {
                            "name": "contracts",
                            "configMap": { "name": format!("{}-contracts", ctx.name()) },
                        },
                    ],
                },
            },
            "volumeClaimTemplates": [{
                "metadata": { "name": "data" },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.service.spec.storage.class_name,
                    "resources": { "requests": { "storage": ctx.service.spec.storage.size } },
                },
            }],
        },
    })
}

fn delivery_worker_specs(ctx: &DeliveryLedgerCtx<'_>) -> Vec<Value> {
    let workers = &ctx.service.spec.workers;
    let ledger_addr = ctx.ledger_addr();
    let mark_addr = format!("http://127.0.0.1:{DELIVERY_MARK_PORT}");
    let mut specs = Vec::new();
    if workers.dispatcher {
        let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
        for contract in &ctx.contracts {
            args.push(json!("--engine"));
            args.push(json!(format!(
                "{}={}={}",
                contract.spec.target, contract.engine_addr, contract.engine_id
            )));
        }
        args.extend([
            json!("--page-limit"),
            json!(workers.page_limit.to_string()),
            json!("--poll-ms"),
            json!(workers.poll_ms.to_string()),
            json!("--cell"),
            json!("0"),
        ]);
        specs.push(json!({
            "name": "dispatcher",
            "binary": "/usr/local/bin/delivery-dispatcher",
            "args": args,
        }));
    }
    if workers.ingestor {
        let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
        for contract in &ctx.contracts {
            args.push(json!("--ingest"));
            args.push(json!(format!(
                "{}={}={}={}",
                contract.spec.target,
                contract.engine_addr,
                contract.engine_id,
                contract.spec.contract
            )));
        }
        args.extend([
            json!("--page-limit"),
            json!(workers.page_limit.to_string()),
            json!("--poll-ms"),
            json!(workers.poll_ms.to_string()),
        ]);
        if workers.start_at_oldest {
            args.push(json!("--start-at-oldest"));
        }
        specs.push(json!({
            "name": "ingestor",
            "binary": "/usr/local/bin/delivery-ingestor",
            "args": args,
        }));
    }
    if workers.bridge {
        let mut args = vec![
            json!("--delivery-addr"),
            json!(ledger_addr),
            json!("--spot-addr"),
            json!(ctx.spot_addr),
            json!("--escrow-user"),
            json!(ctx.service.spec.escrow_user.to_string()),
            json!("--asset"),
            json!(ctx.service.spec.asset),
            json!("--poll-ms"),
            json!("250"),
            json!("--reconcile-ms"),
            json!(workers.reconcile_ms.to_string()),
        ];
        if ctx.spot_routes.is_empty() {
            args.push(json!("--spot-route"));
            args.push(json!(format!("0:max={}", ctx.spot_addr)));
        } else {
            for route in &ctx.spot_routes {
                args.push(json!("--spot-route"));
                args.push(json!(route.spec()));
            }
        }
        args.push(json!("run"));
        specs.push(json!({
            "name": "bridge",
            "binary": "/usr/local/bin/delivery-bridge",
            "args": args,
        }));
    }
    if workers.mark {
        let mut args = vec![
            json!("--ledger-addr"),
            json!(ledger_addr),
            json!("--contracts-file"),
            json!("/etc/delivery/contracts.json"),
            json!("--listen"),
            json!(format!("0.0.0.0:{DELIVERY_MARK_PORT}")),
            json!("--interval-ms"),
            json!(workers.mark_interval_ms.to_string()),
            json!("--checkpoint-ms"),
            json!(workers.mark_checkpoint_ms.to_string()),
        ];
        if ctx.contracts.iter().any(|contract| contract.spec.mark.live) {
            args.push(json!("--live"));
        }
        specs.push(json!({
            "name": "mark",
            "binary": "/usr/local/bin/delivery-mark",
            "args": args,
        }));
    }
    if workers.expiry {
        let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
        for contract in &ctx.contracts {
            args.push(json!("--contract"));
            args.push(json!(contract.spec.contract.to_string()));
            if contract.spec.admin_close {
                args.push(json!("--admin-close"));
                args.push(json!(contract.spec.contract.to_string()));
                let price = contract.spec.admin_close_price.trim();
                if !price.is_empty() {
                    args.push(json!("--admin-close-price"));
                    args.push(json!(format!("{}={price}", contract.spec.contract)));
                }
            }
        }
        let first = ctx.contracts.first().map(|contract| &contract.spec);
        args.extend([
            json!("--mark-addr"),
            json!(mark_addr),
            json!("--interval-ms"),
            json!(workers.expiry_interval_ms.to_string()),
            json!("--max-positions"),
            json!(workers.expiry_max_positions.to_string()),
            json!("--page-limit"),
            json!(workers.page_limit.to_string()),
            json!("--settlement-window-ms"),
            json!(
                first
                    .map(|spec| spec.settlement_window_ms)
                    .unwrap_or(1_800_000)
                    .to_string()
            ),
            json!("--settlement-samples"),
            json!(
                first
                    .map(|spec| spec.min_settlement_samples)
                    .unwrap_or(1_800)
                    .to_string()
            ),
        ]);
        specs.push(json!({
            "name": "expiry",
            "binary": "/usr/local/bin/delivery-expiry",
            "args": args,
        }));
    }
    if workers.liquidator {
        let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
        for contract in &ctx.contracts {
            args.push(json!("--contract"));
            args.push(json!(contract.spec.contract.to_string()));
        }
        args.extend([
            json!("--mark-addr"),
            json!(mark_addr),
            json!("--interval-ms"),
            json!(workers.liquidator_interval_ms.to_string()),
            json!("--page-limit"),
            json!(workers.page_limit.to_string()),
            json!("--max-decisions"),
            json!(workers.max_decisions.to_string()),
            json!("--worker-id"),
            json!(ctx.worker_id.to_string()),
        ]);
        specs.push(json!({
            "name": "liquidator",
            "binary": "/usr/local/bin/delivery-liquidator",
            "args": args,
        }));
    }
    specs
}

fn delivery_worker_config(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    let body = serde_json::to_string_pretty(&json!({
        "workers": delivery_worker_specs(ctx),
    }))
    .unwrap_or_default();
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-workers", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&delivery_worker_meta_labels(ctx)),
        },
        "data": {
            "workers.json": body,
        },
    })
}

fn delivery_worker_deployment(ctx: &DeliveryLedgerCtx<'_>) -> Value {
    let labels = delivery_worker_labels(ctx);
    let selector = delivery_worker_selector(ctx);
    let meta = delivery_worker_meta_labels(ctx);
    let resources = delivery_supervisor_resources(ctx);
    let replicas = if ctx.service.spec.paused { 0 } else { 1 };
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": format!("{}-workers", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "replicas": replicas,
            "selector": { "matchLabels": labels_value(&selector) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "terminationGracePeriodSeconds": 60,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "worker-supervisor",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/usr/local/bin/delivery-worker-supervisor"],
                        "args": [
                            "--config",
                            "/etc/delivery-supervisor/workers.json",
                            "--supervisor-addr",
                            "0.0.0.0:9090",
                            "--max-processes",
                            "64",
                            "--ready-grace-ms",
                            "2000"
                        ],
                        "ports": [
                            { "name": "supervisor", "containerPort": 9090, "protocol": "TCP" },
                            { "name": "mark", "containerPort": DELIVERY_MARK_PORT, "protocol": "TCP" },
                        ],
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "supervisor" },
                            "initialDelaySeconds": 3,
                            "periodSeconds": 2,
                            "failureThreshold": 5,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "supervisor" },
                            "initialDelaySeconds": 5,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "resources": resources_json(&resources),
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            {
                                "name": "workers",
                                "mountPath": "/etc/delivery-supervisor",
                                "readOnly": true,
                            },
                            {
                                "name": "contracts",
                                "mountPath": "/etc/delivery",
                                "readOnly": true,
                            },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [
                        {
                            "name": "workers",
                            "configMap": { "name": format!("{}-workers", ctx.name()) },
                        },
                        {
                            "name": "contracts",
                            "configMap": { "name": format!("{}-contracts", ctx.name()) },
                        },
                        { "name": "tmp", "emptyDir": {} },
                    ],
                },
            },
        },
    })
}

fn delivery_positive_decimal(value: &str) -> bool {
    crate::validate::decimal_places(value).is_some() && crate::validate::is_positive_decimal(value)
}

fn delivery_nonnegative_decimal(value: &str) -> bool {
    crate::validate::decimal_places(value).is_some()
}

fn delivery_rate_below_one(value: &str) -> bool {
    if crate::validate::decimal_places(value).is_none() {
        return false;
    }
    let trimmed = value.trim();
    trimmed == "0" || trimmed.starts_with("0.")
}

fn delivery_worker_id(catalog: &Catalog, name: &str) -> u64 {
    catalog
        .delivery_ledger_services
        .keys()
        .position(|candidate| candidate == name)
        .map(|index| index as u64 + 1)
        .unwrap_or(1)
}

/// Render one delivery ledger cell: voters, API/headless/mark Services, PDB,
/// NetworkPolicy, the contract bootstrap ConfigMap and one per-cell worker
/// supervisor Deployment/ConfigMap hosting the dispatcher/ingestor/bridge/
/// mark/expiry/liquidator children.
pub fn render_delivery_ledger_service(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    render_delivery_ledger_service_with_live(catalog, name, namespace, &BTreeMap::new())
}

/// Render a delivery cell with the operator's current LiveContract projection.
/// Per-contract registrations take their lifecycle phase from the projection,
/// so discovery cannot keep advertising an expired or delisted contract as
/// trading while the desired spec still carries its initial status.
pub fn render_delivery_ledger_service_with_live(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
    live_contracts: &BTreeMap<String, LiveContract>,
) -> Result<Vec<Value>, ApiError> {
    let service = catalog.delivery_ledger_services.get(name).ok_or_else(|| {
        ApiError::not_found(
            "delivery_ledger_service_not_found",
            format!("unknown delivery ledger service {name}"),
        )
    })?;
    let cell = catalog.cells.get(&service.spec.cell).ok_or_else(|| {
        market_data_error(
            "delivery_ledger_service_cell",
            name,
            format!("cell {} is not registered", service.spec.cell),
        )
    })?;
    if service.spec.image.trim().is_empty() {
        return Err(market_data_error(
            "delivery_ledger_service_image",
            name,
            "spec.image is required",
        ));
    }
    if service.spec.image.chars().any(char::is_whitespace) {
        return Err(market_data_error(
            "delivery_ledger_service_image",
            name,
            "spec.image must be one image reference without whitespace",
        ));
    }
    if !service.spec.console_host.trim().is_empty()
        && (service.spec.console_host.contains("://") || service.spec.console_host.contains('/'))
    {
        return Err(market_data_error(
            "delivery_ledger_service_console_host",
            name,
            "spec.consoleHost must be a host name without a scheme or path",
        ));
    }
    if (
        service.spec.release.wire_version,
        service.spec.release.snapshot_version,
    ) != (1, 1)
    {
        return Err(market_data_error(
            "delivery_ledger_service_release",
            name,
            "delivery ledger release must be wireVersion 1 / snapshotVersion 1",
        ));
    }
    if service.spec.replicas == 0 || service.spec.replicas % 2 == 0 || service.spec.replicas > 9 {
        return Err(market_data_error(
            "delivery_ledger_service_replicas",
            name,
            "spec.replicas must be an odd number from 1 to 9",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 2 > u32::from(u16::MAX) {
        return Err(market_data_error(
            "delivery_ledger_service_ports",
            name,
            "spec.apiPort must leave room for the derived raft and status ports",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(market_data_error(
            "delivery_ledger_service_instance_prefix",
            name,
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(market_data_error(
            "delivery_ledger_service_storage",
            name,
            "spec.storage.size is required",
        ));
    }
    if service.spec.max_snapshot_bytes == 0 {
        return Err(market_data_error(
            "delivery_ledger_service_snapshot_cap",
            name,
            "spec.maxSnapshotBytes must be positive",
        ));
    }
    let workers = &service.spec.workers;
    if !(1..=128).contains(&workers.page_limit)
        || workers.poll_ms > 60_000
        || workers.mark_interval_ms == 0
        || workers.expiry_interval_ms == 0
        || workers.liquidator_interval_ms == 0
        || workers.expiry_max_positions == 0
        || workers.max_decisions == 0
    {
        return Err(market_data_error(
            "delivery_ledger_service_workers",
            name,
            "worker intervals/limits are invalid",
        ));
    }
    let asset = service.spec.asset.trim();
    if asset.is_empty() {
        return Err(market_data_error(
            "delivery_ledger_service_asset",
            name,
            "spec.asset is required",
        ));
    }
    let listing_enabled = service
        .spec
        .listing
        .as_ref()
        .is_some_and(|listing| listing.enabled);
    if service.spec.contracts.is_empty() && !listing_enabled {
        return Err(market_data_error(
            "delivery_ledger_service_contracts",
            name,
            "declare at least one contract or enable spec.listing",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(market_data_error(
            "delivery_ledger_service_spot_ledger",
            name,
            "spec.spotLedger is required",
        ));
    }
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| {
            if service.namespace.is_empty() {
                Some(cell.namespace.clone())
            } else {
                Some(service.namespace.clone())
            }
        })
        .unwrap_or_default();
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .ok_or_else(|| {
            market_data_error(
                "delivery_ledger_service_spot_ledger",
                name,
                format!(
                    "spot ledger {} is not in the catalog",
                    service.spec.spot_ledger
                ),
            )
        })?;
    let spot_namespace = if spot.namespace.is_empty() {
        cell.namespace.clone()
    } else {
        spot.namespace.clone()
    };
    if spot_namespace != namespace {
        return Err(market_data_error(
            "delivery_ledger_service_spot_ledger",
            name,
            format!(
                "spot ledger {} is in namespace {spot_namespace}; the bridge requires the same namespace as the delivery ledger ({namespace})",
                spot.name
            ),
        ));
    }
    let spot_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&spot.name),
        spot_namespace,
        spot.spec.api_port
    );
    let spot_routes = resolve_spot_routes(
        catalog,
        &namespace,
        &service.spec.spot_routes,
        "delivery_ledger_service_spot_ledger",
        name,
    )?;
    let mut targets = BTreeSet::new();
    let mut contracts_seen = BTreeSet::new();
    let mut symbols_seen = BTreeSet::new();
    let mut contracts = Vec::with_capacity(service.spec.contracts.len());
    for contract in &service.spec.contracts {
        if contract.target == 0 {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("contract {} requires a non-zero target", contract.contract),
            ));
        }
        if contract.contract == 0 {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("symbol {} requires a non-zero contract id", contract.symbol),
            ));
        }
        if !targets.insert(contract.target) {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("target {} is declared more than once", contract.target),
            ));
        }
        if !contracts_seen.insert(contract.contract) {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("contract {} is declared more than once", contract.contract),
            ));
        }
        if !symbols_seen.insert(contract.symbol.clone()) {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("symbol {} is declared more than once", contract.symbol),
            ));
        }
        if contract.expiry_ts == 0 {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} requires a non-zero expiryTs",
                    contract.contract
                ),
            ));
        }
        if contract.last_trade_ts > 0 && contract.last_trade_ts > contract.expiry_ts {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} lastTradeTs must not be after expiryTs",
                    contract.contract
                ),
            ));
        }
        if contract.settlement_ts > 0 && contract.settlement_ts < contract.expiry_ts {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} settlementTs must not be before expiryTs",
                    contract.contract
                ),
            ));
        }
        if contract.cutoff_before_expiry_ms >= contract.expiry_ts {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} cutoffBeforeExpiryMs must be below expiryTs",
                    contract.contract
                ),
            ));
        }
        if contract.settlement_window_ms == 0
            || contract.min_settlement_samples == 0
            || u64::from(contract.min_settlement_samples) > contract.settlement_window_ms / 1_000
        {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} minSettlementSamples must be 1..=settlementWindowMs/1000",
                    contract.contract
                ),
            ));
        }
        for (field, value) in [
            ("multiplier", contract.multiplier.as_str()),
            ("priceTick", contract.price_tick.as_str()),
            ("qtyStep", contract.qty_step.as_str()),
            ("minOrder", contract.min_order.as_str()),
            ("maxOrder", contract.max_order.as_str()),
            ("maxPosition", contract.max_position.as_str()),
        ] {
            if !delivery_positive_decimal(value) {
                return Err(market_data_error(
                    "delivery_ledger_service_contract",
                    name,
                    format!(
                        "contract {} {field} must be a positive decimal",
                        contract.contract
                    ),
                ));
            }
        }
        for (field, value) in [
            ("makerFee", contract.maker_fee.as_str()),
            ("takerFee", contract.taker_fee.as_str()),
            ("liquidationFee", contract.liquidation_fee.as_str()),
            ("maintenanceMargin", contract.maintenance_margin.as_str()),
        ] {
            if !delivery_nonnegative_decimal(value) || !delivery_rate_below_one(value) {
                return Err(market_data_error(
                    "delivery_ledger_service_contract",
                    name,
                    format!(
                        "contract {} {field} must be a decimal in [0, 1)",
                        contract.contract
                    ),
                ));
            }
        }
        if !delivery_nonnegative_decimal(&contract.maintenance_amount) {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} maintenanceAmount must be a non-negative decimal",
                    contract.contract
                ),
            ));
        }
        if let Some(value) = contract
            .settlement_fee
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            && (!delivery_nonnegative_decimal(value) || !delivery_rate_below_one(value))
        {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} settlementFee must be a decimal in [0, 1)",
                    contract.contract
                ),
            ));
        }
        if contract.max_leverage == 0
            || contract.price_band_bps == 0
            || contract.insurance_pool == 0
            || contract.max_mark_age_ms == 0
            || contract.max_mark_deviation_bps == 0
        {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!("contract {} bounds must be positive", contract.contract),
            ));
        }
        if let Some(mock_index) = contract
            .mark
            .mock_index
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            && !delivery_positive_decimal(mock_index)
        {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} mark.mockIndex must be a positive decimal",
                    contract.contract
                ),
            ));
        }
        let close_price = contract.admin_close_price.trim();
        if !close_price.is_empty() && !delivery_positive_decimal(close_price) {
            return Err(market_data_error(
                "delivery_ledger_service_contract",
                name,
                format!(
                    "contract {} adminClosePrice must be a positive decimal",
                    contract.contract
                ),
            ));
        }
        for tier in &contract.margin_tiers {
            if !delivery_positive_decimal(&tier.max_notional_base)
                || tier.max_leverage == 0
                || !delivery_nonnegative_decimal(&tier.maintenance_margin_rate)
                || !delivery_rate_below_one(&tier.maintenance_margin_rate)
                || !delivery_nonnegative_decimal(&tier.maintenance_amount_base)
            {
                return Err(market_data_error(
                    "delivery_ledger_service_contract",
                    name,
                    format!("contract {} marginTiers are invalid", contract.contract),
                ));
            }
        }
        let symbol = catalog.symbols.get(&contract.symbol).ok_or_else(|| {
            market_data_error(
                "delivery_ledger_service_symbol",
                name,
                format!("unknown symbol {}", contract.symbol),
            )
        })?;
        if symbol.spec.symbol_id == 0 {
            return Err(market_data_error(
                "delivery_ledger_service_symbol",
                name,
                format!("symbol {} has symbolId 0", contract.symbol),
            ));
        }
        if !symbol.spec.base.code.trim().eq_ignore_ascii_case(asset) {
            return Err(market_data_error(
                "delivery_ledger_service_asset",
                name,
                format!(
                    "symbol {} base {} does not match spec.asset {asset}",
                    contract.symbol, symbol.spec.base.code
                ),
            ));
        }
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| {
                deployment.spec.symbol_ref == contract.symbol
                    && deployment.spec.desired_state != DeploymentState::Disabled
            })
            .ok_or_else(|| {
                market_data_error(
                    "delivery_ledger_service_symbol",
                    name,
                    format!("symbol {} has no active engine deployment", contract.symbol),
                )
            })?;
        let shard = catalog
            .shards
            .get(&deployment.spec.shard_ref)
            .ok_or_else(|| {
                market_data_error(
                    "delivery_ledger_service_shard",
                    name,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                )
            })?;
        let shard_namespace = if shard.namespace.is_empty() {
            cell.namespace.clone()
        } else {
            shard.namespace.clone()
        };
        if shard_namespace != namespace {
            return Err(market_data_error(
                "delivery_ledger_service_shard",
                name,
                format!(
                    "symbol {} engine shard {} is in namespace {shard_namespace}; the delivery ledger must share that namespace",
                    contract.symbol, shard.name
                ),
            ));
        }
        let dedicated = shard.spec.class == ShardClass::Dedicated
            && catalog.shard_deployments(&shard.name).len() == 1;
        let supervisor = shard.spec.class == ShardClass::Packed
            && shard.spec.packing.mode == PackingMode::Supervisor;
        if !(dedicated || supervisor) {
            return Err(market_data_error(
                "delivery_ledger_service_shard",
                name,
                format!(
                    "symbol {} must run in a dedicated single-symbol shard or a packed supervisor shard so its engine Service is stable",
                    contract.symbol
                ),
            ));
        }
        let engine_addr = if supervisor {
            slot_service_addr(
                shard.workload_name(),
                deployment.spec.placement.slot,
                &shard_namespace,
                deployment.spec.placement.http_port,
            )
        } else {
            format!(
                "{}-leader.{}.svc.cluster.local:{}",
                dns_label(shard.workload_name()),
                shard_namespace,
                deployment.spec.placement.http_port
            )
        };
        let engine_release = deployment
            .spec
            .image
            .clone()
            .unwrap_or_else(|| shard.spec.image.clone());
        let feed = feed::symbol_feed(
            catalog,
            shard,
            &contract.symbol,
            deployment.spec.placement.slot,
        );
        contracts.push(ResolvedDeliveryContract {
            spec: contract.clone(),
            symbol_id: symbol.spec.symbol_id,
            base: symbol.spec.base.code.clone(),
            quote: symbol.spec.quote.code.clone(),
            quote_decimals: symbol.spec.quote.decimals,
            engine_addr,
            engine_id: contract.engine_id(),
            engine_release,
            engine_wire_version: shard.spec.release.wire_version,
            generation: symbol.spec.generation,
            feed,
        });
    }
    let live_by_target = live_contracts
        .values()
        .filter(|live| live.spec.product == LiveProduct::Delivery)
        .filter_map(|live| {
            let ledger = live.spec.ledger.as_ref()?;
            (ledger.service == service.name).then_some(((ledger.contract, ledger.target), live))
        })
        .collect();
    let ctx = DeliveryLedgerCtx {
        service,
        cell,
        namespace,
        spot_addr,
        spot_routes,
        contracts,
        worker_id: delivery_worker_id(catalog, &service.name),
        live_by_target,
    };
    let mut objects = delivery_ledger_services(&ctx);
    objects.push(delivery_ledger_pdb(&ctx));
    objects.push(delivery_ledger_network_policy(&ctx));
    objects.push(delivery_ledger_bootstrap_config(&ctx));
    objects.push(delivery_ledger_stateful_set(&ctx));
    objects.push(ledger_console_service(
        &ctx.name(),
        &ctx.namespace,
        ctx.status_port(),
        labels_value(&delivery_ledger_meta_labels(&ctx)),
    ));
    if !service.spec.console_host.trim().is_empty() {
        objects.push(ledger_console_ingress(
            &ctx.name(),
            &ctx.namespace,
            service.spec.console_host.trim(),
            labels_value(&delivery_ledger_meta_labels(&ctx)),
        ));
    }
    objects.push(delivery_worker_config(&ctx));
    objects.push(delivery_worker_deployment(&ctx));
    objects.extend(delivery_registrations(&ctx));
    Ok(objects)
}

fn delivery_contract_phase(status: DeliveryContractStatus) -> &'static str {
    match status {
        DeliveryContractStatus::Listed => "listed",
        DeliveryContractStatus::Trading => "trading",
        DeliveryContractStatus::CloseOnly => "close_only",
        DeliveryContractStatus::ExpiryHalt => "expired",
        DeliveryContractStatus::Settling => "settling",
        DeliveryContractStatus::Settled => "settled",
        DeliveryContractStatus::Delisted => "delisted",
    }
}

/// Delivery registration phase. An observed LiveContract lifecycle is
/// authoritative; the desired CR spec status is only used before the first
/// projection or when the operator has no live record for the binding.
fn delivery_registration_phase(
    contract: &DeliveryContractSpec,
    live: Option<crate::model::LiveContractPhase>,
) -> &'static str {
    live.map_or_else(
        || delivery_contract_phase(contract.status),
        registration_phase,
    )
}

/// One `MarketDataRegistration` per delivery contract. The feed coordinates
/// use the same shared derivation as the engine publisher; discovery-only
/// market-data services no longer need explicit delivery feed groups.
fn delivery_registrations(ctx: &DeliveryLedgerCtx<'_>) -> Vec<Value> {
    ctx.contracts
        .iter()
        .filter_map(|resolved| {
            let feed = resolved.feed.as_ref()?;
            let contract = &resolved.spec;
            let phase = delivery_registration_phase(
                contract,
                ctx.live_by_target
                    .get(&(contract.contract, contract.target))
                    .map(|live| live.status.phase),
            );
            let display_symbol =
                crate::model::delivery_display_symbol(&resolved.base, &resolved.quote, contract.expiry_ts);
            let registration_id = feed::registration_name(
                crate::model::LiveProduct::Delivery,
                &contract.symbol,
            );
            let mut labels = delivery_ledger_meta_labels(ctx);
            labels.insert(
                "matching.io/product".to_string(),
                "delivery".to_string(),
            );
            labels.insert(
                "matching.io/delivery-contract".to_string(),
                contract.contract.to_string(),
            );
            let mut feed_spec = json!({
                "transport": feed.transport_label(),
                "stream_base": feed.stream_base,
                "wire_version": resolved.engine_wire_version.min(u16::from(u8::MAX)) as u8,
                "snapshot_every_ms": 5000,
            });
            if let Some(prefix) = &feed.subject_prefix {
                feed_spec["subject_prefix"] = json!(prefix);
            }
            if let Some(channel) = &feed.channel {
                feed_spec["channel"] = json!(channel);
            }
            Some(json!({
                "apiVersion": "matching.io/v1",
                "kind": "MarketDataRegistration",
                "metadata": {
                    "name": registration_id,
                    "namespace": ctx.namespace,
                    "labels": labels_value(&labels),
                },
                "spec": {
                    "schema": 1,
                    "kind": "register",
                    "registration_id": registration_id,
                    "generation": resolved.generation.max(1),
                    "cell": ctx.cell.name,
                    "family": display_symbol,
                    "product": "delivery",
                    "symbol": contract.symbol,
                    "symbol_id": resolved.symbol_id,
                    "target_id": contract.symbol,
                    "contract_id": contract.contract,
                    "market_data_symbol": contract.symbol,
                    "api_symbol": display_symbol,
                    "base_asset": resolved.base,
                    "quote_asset": resolved.quote,
                    "price_decimals": crate::validate::decimal_places(&contract.price_tick).unwrap_or(0),
                    "price_tick": contract.price_tick,
                    "quantity_decimals": crate::validate::decimal_places(&contract.qty_step).unwrap_or(0),
                    "quantity_step": contract.qty_step,
                    "quote_decimals": resolved.quote_decimals,
                    "feed": feed_spec,
                    "engine": {
                        "engine_id": resolved.engine_id.to_string(),
                        "http_addr": resolved.engine_addr,
                        "release": resolved.engine_release,
                    },
                    "contract": {
                        "underlying": resolved.base,
                        "phase": phase,
                        "expiry_ts": contract.expiry_ts,
                        "last_trade_ts": contract.effective_last_trade_ts(),
                        "settlement_ts": contract.effective_settlement_ts(),
                        "cutoff_before_expiry_ms": contract.cutoff_before_expiry_ms,
                        "settlement_window_ms": contract.settlement_window_ms,
                        "contract_type": contract.contract_type.as_str(),
                        "display_alias": contract.display_alias,
                        "display_symbol": display_symbol,
                        "multiplier": contract.multiplier,
                    },
                    "heartbeat_ms": 1000,
                    "started_at_ms": 0,
                },
            }))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Options ledger service
// ---------------------------------------------------------------------------

pub const OPTION_LEDGER_SERVICE_LABEL: &str = "matching.io/option-ledger-service";
pub const OPTION_CONTRACT_LABEL: &str = "matching.io/option-contract";

struct OptionLedgerCtx<'a> {
    service: &'a OptionLedgerService,
    cell: &'a Cell,
    namespace: String,
    spot_addr: String,
    spot_routes: Vec<ResolvedSpotRoute>,
    contracts: Vec<ResolvedOptionContract>,
    policy: Option<&'a OptionsRiskPolicy>,
    /// `(ledger service, contract, target)` index built once per render.
    live_by_target: std::collections::HashMap<(&'a str, u32, u64), &'a LiveContract>,
}

struct ResolvedOptionContract {
    binding: OptionContractBinding,
    series: OptionSeries,
    expiry: OptionExpiry,
    underlying: OptionUnderlying,
    engine_addr: String,
    engine_name: String,
    engine_release: String,
    engine_wire_version: u16,
    engine_id: u64,
    symbol_id: u32,
    feed: Option<OptionRegistrationFeed>,
    bootstrap: Value,
}

struct OptionRegistrationFeed {
    transport: &'static str,
    subject_prefix: Option<String>,
    channel: Option<String>,
    stream_base: u16,
}

/// Time-derived listing phase for one contract registration. The
/// authoritative transition lifecycle is the options ledger/worker; this
/// projection lets the public `!optionSymbol` stream emit a useful state
/// without adding a ledger client to market-data.
fn option_contract_phase(expiry: &OptionExpiry) -> &'static str {
    let (phase, _) = option_expiry_phase(&expiry.spec, crate::store::now_epoch() * 1_000);
    match phase {
        crate::model::Phase::Listed => "listed",
        crate::model::Phase::Trading => "trading",
        crate::model::Phase::CloseOnly => "close_only",
        crate::model::Phase::Expired => "expired",
        crate::model::Phase::Settling => "settling",
        crate::model::Phase::Settled => "settled",
        crate::model::Phase::Delisted => "delisted",
        _ => "trading",
    }
}

/// Feed coordinates for a contract registered with the market-data runtime.
///
/// The registration uses the same shared derivation as the engine publisher
/// (`crate::feed::symbol_feed`). A cell without a market-data service keeps
/// the static feed and simply has no registration object.
fn option_registration_feed(
    catalog: &Catalog,
    cell: &Cell,
    symbol: &str,
    shard: &SymbolShard,
    slot: u16,
) -> Option<OptionRegistrationFeed> {
    let service = catalog
        .market_data_services
        .values()
        .filter(|service| {
            !service.spec.paused
                && service.spec.cell == cell.name
                && (catalog
                    .market_data_symbols(service)
                    .iter()
                    .any(|name| name == symbol)
                    || service.spec.discovery.k8s)
        })
        .min_by_key(|service| {
            (
                catalog.market_data_symbols(service).len(),
                service.name.as_str(),
            )
        })?;
    let feed = feed::symbol_feed(catalog, shard, symbol, slot).or_else(|| {
        // Keep the historic canonical fallback for a service that covers the
        // cell but did not declare the symbol and is not discovery-only.
        (service.spec.transport.mode == MarketDataTransportMode::Nats).then(|| feed::SymbolFeed {
            mode: MarketDataTransportMode::Nats,
            nats_url: service.spec.transport.nats_url.clone(),
            subject_prefix: Some(format!("md.{}.{}", cell.name, dns_label(&service.name))),
            channel: None,
            stream_base: service.spec.stream_base_for(symbol),
        })
    })?;
    Some(OptionRegistrationFeed {
        transport: feed.transport_label(),
        subject_prefix: feed.subject_prefix,
        channel: feed.channel,
        stream_base: feed.stream_base,
    })
}

impl OptionLedgerCtx<'_> {
    fn name(&self) -> String {
        dns_label(&self.service.name)
    }

    fn api_port(&self) -> u16 {
        self.service.spec.api_port
    }

    fn raft_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(1)
    }

    fn status_port(&self) -> u16 {
        self.service.spec.api_port.saturating_add(2)
    }

    fn headless(&self) -> String {
        format!("{}-headless", self.name())
    }
}

fn option_ledger_selector(ctx: &OptionLedgerCtx<'_>) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            "match-options-ledger".to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            ctx.service.name.clone(),
        ),
    ])
}

/// Voter-only selector. Option workers share the service labels for ownership
/// and logs, so the API Service and PDB must also require this role label.
fn option_ledger_voter_selector(ctx: &OptionLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = option_ledger_selector(ctx);
    labels.insert(
        "matching.io/role".to_string(),
        "option-ledger-voter".to_string(),
    );
    labels
}

fn option_ledger_voter_labels(ctx: &OptionLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = option_ledger_meta_labels(ctx);
    labels.insert(
        "matching.io/role".to_string(),
        "option-ledger-voter".to_string(),
    );
    labels
}

fn option_ledger_labels(ctx: &OptionLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = option_ledger_selector(ctx);
    labels.insert(
        OPTION_LEDGER_SERVICE_LABEL.to_string(),
        ctx.service.name.clone(),
    );
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels
}

fn option_ledger_meta_labels(ctx: &OptionLedgerCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = option_ledger_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn option_ledger_resources(ctx: &OptionLedgerCtx<'_>) -> Resources {
    normalize_ledger_voter_resources(ctx.service.spec.resources.as_ref())
}

fn option_ledger_worker_resources(ctx: &OptionLedgerCtx<'_>) -> Resources {
    ctx.service
        .spec
        .workers
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("50m", "64Mi", "500m", "256Mi"))
}

fn option_ledger_services(ctx: &OptionLedgerCtx<'_>) -> Vec<Value> {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&option_ledger_voter_selector(ctx));
    let labels = labels_value(&option_ledger_meta_labels(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    vec![
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": headless,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "clusterIP": "None",
                "publishNotReadyAddresses": true,
                "selector": selector,
                "ports": [
                    { "name": "api", "port": api, "targetPort": "api" },
                    { "name": "raft", "port": raft, "targetPort": "raft" },
                    { "name": "status", "port": status, "targetPort": "status" },
                ],
            },
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {
                "name": name,
                "namespace": ctx.namespace,
                "labels": labels,
            },
            "spec": {
                "selector": selector,
                "ports": [{ "name": "api", "port": api, "targetPort": "api" }],
            },
        }),
    ]
}

fn option_ledger_pdb(ctx: &OptionLedgerCtx<'_>) -> Value {
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&option_ledger_meta_labels(ctx)),
        },
        "spec": {
            "minAvailable": ctx.service.spec.replicas.saturating_sub(1).max(1),
            "selector": { "matchLabels": labels_value(&option_ledger_voter_selector(ctx)) },
        },
    })
}

fn option_ledger_network_policy(ctx: &OptionLedgerCtx<'_>) -> Value {
    let selector = labels_value(&option_ledger_selector(ctx));
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&option_ledger_meta_labels(ctx)),
        },
        "spec": {
            "podSelector": { "matchLabels": selector },
            "policyTypes": ["Ingress"],
            "ingress": [
                {
                    "from": [{ "podSelector": { "matchLabels": selector } }],
                    "ports": [
                        { "port": api, "protocol": "TCP" },
                        { "port": raft, "protocol": "TCP" },
                        { "port": status, "protocol": "TCP" },
                    ],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    "from": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-options-pricer" } } }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    "from": [{
                        "podSelector": {
                            "matchExpressions": [{
                                "key": "matching.io/option-role",
                                "operator": "In",
                                "values": ["dispatcher", "ingestor", "bridge", "expiry", "risk", "workers"],
                            }]
                        }
                    }],
                    "ports": [{ "port": api, "protocol": "TCP" }],
                },
                {
                    // The manager's ledger-console proxy reaches the status
                    // port from the control-plane namespace.
                    "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
                {
                    // The operator reads the worker supervisors' `/processes`
                    // for the daily-chain readiness gate. Worker pods share the
                    // service selector, so this port needs an explicit rule.
                    "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "control-plane" } } }],
                    "ports": [{ "port": 9090, "protocol": "TCP" }],
                },
                {
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "match-observability" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
                {
                    // The ledger console Ingress reaches the pod-0 console
                    // Service, which targets this status port.
                    "from": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "ingress-nginx" } } }],
                    "ports": [{ "port": status, "protocol": "TCP" }],
                },
            ],
        },
    })
}

fn option_ledger_bootstrap_config(ctx: &OptionLedgerCtx<'_>) -> Value {
    let contracts: Vec<Value> = ctx
        .contracts
        .iter()
        .map(|contract| contract.bootstrap.clone())
        .collect();
    let mut data = serde_json::Map::new();
    data.insert(
        "contracts.json".to_string(),
        json!(serde_json::to_string_pretty(&contracts).unwrap_or_default()),
    );
    if let Some(policy) = ctx.policy {
        data.insert(
            "risk-policy.json".to_string(),
            json!(
                serde_json::to_string_pretty(&option_risk_policy_json(policy)).unwrap_or_default()
            ),
        );
    }
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-bootstrap", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&option_ledger_meta_labels(ctx)),
        },
        "data": data,
    })
}

/// Per-family chain/phase projection for the reloadable worker target file.
/// It is derived from the same LiveContract group block as each target's
/// `chainRevision`, so the two annotations cannot disagree while the
/// operator's projection catches up one reconcile behind the ledger status.
/// Public registration/`!optionSymbol` vocabulary for a projected phase.
/// Pre-trading readiness stays `listed` so the Binance-compatible event keeps
/// its existing values; close-only/settling and later are passed through.
fn registration_phase(phase: crate::model::LiveContractPhase) -> &'static str {
    use crate::model::LiveContractPhase;

    match phase {
        LiveContractPhase::Announced
        | LiveContractPhase::Initializing
        | LiveContractPhase::FeedPending
        | LiveContractPhase::Ready => "listed",
        LiveContractPhase::Trading => "trading",
        LiveContractPhase::CloseOnly => "close_only",
        LiveContractPhase::Expired => "expired",
        LiveContractPhase::Settling => "settling",
        LiveContractPhase::Settled => "settled",
        LiveContractPhase::Delisted => "delisted",
        LiveContractPhase::Failed => "failed",
    }
}

fn option_ledger_groups(ctx: &OptionLedgerCtx<'_>) -> Vec<Value> {
    use std::collections::BTreeMap;

    // family -> (chain revision, contracts, ready, phase, underlying, expiry)
    let mut groups: BTreeMap<&str, (u64, u64, u64, &str, &str, u64)> = BTreeMap::new();
    for contract in &ctx.contracts {
        let Some(group) = ctx
            .live_by_target
            .get(&(
                ctx.service.name.as_str(),
                contract.binding.contract,
                contract.binding.target,
            ))
            .and_then(|live| live.status.group.as_ref())
        else {
            continue;
        };
        if group.name.trim().is_empty() {
            continue;
        }
        let phase = group.phase.as_str();
        let entry = groups.entry(group.name.as_str()).or_insert((
            group.chain_revision,
            u64::from(group.contracts),
            u64::from(group.ready_contracts),
            phase,
            group.underlying.as_str(),
            group.expiry_ts.unwrap_or(0),
        ));
        entry.0 = entry.0.max(group.chain_revision);
        entry.1 = entry.1.max(u64::from(group.contracts));
        entry.2 = entry.2.max(u64::from(group.ready_contracts));
        entry.5 = entry.5.max(group.expiry_ts.unwrap_or(0));
        if phase_rank(phase) > phase_rank(entry.3) {
            entry.3 = phase;
        }
    }
    groups
        .into_iter()
        .map(
            |(family, (revision, contracts, ready, phase, underlying, expiry_ts))| {
                json!({
                    "family": family,
                    "underlying": underlying,
                    "expiryTs": expiry_ts,
                    "chainRevision": revision,
                    "phase": phase,
                    "contracts": contracts,
                    "readyContracts": ready,
                })
            },
        )
        .collect()
}

fn option_target_json(contract: &ResolvedOptionContract, live: Option<&LiveContract>) -> Value {
    let mut entry = json!({
        "target": contract.binding.target,
        "contract": contract.binding.contract,
        // The binding is the current catalog resolution; the LiveContract only
        // annotates phase/revision so a stale projection cannot move a lane.
        "engine": contract.engine_addr,
        // Keep the binding's engine id: generated bindings use it as the
        // dispatcher/ingestor cursor namespace, not the Raft member ordinal.
        "engineId": contract.engine_id,
    });
    if let Some(live) = live {
        entry["phase"] = json!(live.status.phase.as_str());
        entry["chainRevision"] = json!(
            live.status
                .group
                .as_ref()
                .map(|group| group.chain_revision)
                .filter(|revision| *revision > 0)
                .unwrap_or(live.status.chain_revision)
        );
        entry["liveRevision"] = json!(live.status.revision);
        if !live.spec.family.is_empty() {
            entry["group"] = json!(live.spec.family);
        }
    }
    entry
}

/// Reloadable dispatcher/ingestor target projection. The file is deliberately
/// not part of the worker pod-template hash, so a new date only updates this
/// ConfigMap and the running workers reconcile it (#56/D2).
fn option_ledger_targets_config(ctx: &OptionLedgerCtx<'_>) -> Value {
    let mut catalog_revision = ctx
        .service
        .status
        .chain
        .as_ref()
        .map_or(0, |chain| chain.revision);
    let targets: Vec<Value> = ctx
        .contracts
        .iter()
        .map(|contract| {
            let live = ctx
                .live_by_target
                .get(&(
                    ctx.service.name.as_str(),
                    contract.binding.contract,
                    contract.binding.target,
                ))
                .copied();
            if let Some(live) = live {
                catalog_revision = catalog_revision.max(live.status.chain_revision);
            }
            option_target_json(contract, live)
        })
        .collect();
    let body = serde_json::to_string_pretty(&json!({
        "catalogRevision": catalog_revision,
        "groups": option_ledger_groups(ctx),
        "targets": targets,
    }))
    .unwrap_or_default();
    let mut labels = option_ledger_meta_labels(ctx);
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "options-targets".to_string(),
    );
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-targets", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
        },
        "data": { "targets.json": body },
    })
}

/// Off-ledger pricer projection rendered from the same resolved contract set
/// as the ledger bootstrap, so a daily date cannot drift (#56/D1b/D2). The
/// pricer reloads this file on a content hash.
fn option_ledger_pricer_config(ctx: &OptionLedgerCtx<'_>) -> Value {
    let underlying = ctx
        .contracts
        .first()
        .map(|contract| option_underlying_id(&contract.underlying.spec.code))
        .unwrap_or(0);
    let contracts: Vec<Value> = ctx
        .contracts
        .iter()
        .map(|contract| {
            json!({
                "contract": contract.binding.contract,
                "symbol": contract.series.spec.symbol,
                "underlying": underlying,
                "strike": contract.series.spec.strike,
                "expiryTs": contract.expiry.spec.expiry_ts,
                "right": contract.series.spec.right.to_ascii_lowercase(),
                "multiplier": contract.series.spec.multiplier,
            })
        })
        .collect();
    let mut data = serde_json::Map::new();
    data.insert(
        "contracts.json".to_string(),
        json!(serde_json::to_string_pretty(&contracts).unwrap_or_default()),
    );
    if let Some(policy) = ctx.policy {
        data.insert(
            "risk-policy.json".to_string(),
            json!(
                serde_json::to_string_pretty(&option_pricer_policy_json(policy, underlying))
                    .unwrap_or_default()
            ),
        );
    }
    let mut labels = option_ledger_meta_labels(ctx);
    labels.insert(
        "app.kubernetes.io/component".to_string(),
        "options-pricer".to_string(),
    );
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-pricer", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
        },
        "data": data,
    })
}

/// `OptionRiskPolicy` JSON as the pricer expects it (snake_case, numeric
/// underlying id).
fn option_pricer_policy_json(policy: &OptionsRiskPolicy, underlying: u32) -> Value {
    json!({
        "underlying_id": underlying,
        "max_leverage_standard": policy.spec.max_leverage_standard,
        "max_leverage_market_maker": policy.spec.max_leverage_market_maker,
        "im_floor_rate": policy.spec.im_floor_rate,
        "mm_floor_rate": policy.spec.mm_floor_rate,
        "im_buffer": policy.spec.im_buffer,
        "mm_buffer": policy.spec.mm_buffer,
        "max_short_notional_per_account": policy.spec.max_short_notional_per_account,
        "max_short_contracts_per_contract": policy.spec.max_short_contracts_per_contract,
        "max_open_interest_per_contract": policy.spec.max_open_interest_per_contract,
        "close_only_health": policy.spec.close_only_health,
        "liquidation_health": policy.spec.liquidation_health,
        "liquidation_penalty": policy.spec.liquidation_penalty,
        "max_risk_age_ms": policy.spec.max_risk_age_ms,
    })
}

fn option_underlying_id(code: &str) -> u32 {
    let hash = blake3::hash(code.as_bytes());
    u32::from_le_bytes(hash.as_bytes()[..4].try_into().expect("4-byte hash")).max(1)
}

fn option_ledger_registrations(ctx: &OptionLedgerCtx<'_>) -> Vec<Value> {
    ctx.contracts
        .iter()
        .filter_map(|contract| {
            let feed = contract.feed.as_ref()?;
            let right = if contract.series.spec.right.eq_ignore_ascii_case("put") {
                "put"
            } else {
                "call"
            };
            let settlement_style = if contract.series.spec.settlement_style.trim().is_empty() {
                "cash"
            } else {
                contract.series.spec.settlement_style.as_str()
            };
            let name = dns_label(&format!("{}-{}", ctx.name(), contract.binding.contract));
            let mut labels = option_ledger_meta_labels(ctx);
            labels.insert(
                OPTION_CONTRACT_LABEL.to_string(),
                contract.binding.contract.to_string(),
            );
            let live = ctx.live_by_target.get(&(
                ctx.service.name.as_str(),
                contract.binding.contract,
                contract.binding.target,
            ));
            let phase = live.map_or_else(
                || option_contract_phase(&contract.expiry).to_string(),
                |live| registration_phase(live.status.phase).to_string(),
            );
            let chain_revision = live.map_or(0, |live| {
                live.status
                    .group
                    .as_ref()
                    .map(|group| group.chain_revision)
                    .filter(|revision| *revision > 0)
                    .unwrap_or(live.status.chain_revision)
            });
            let mut feed_spec = json!({
                "transport": feed.transport,
                "stream_base": feed.stream_base,
                "wire_version": contract.engine_wire_version.min(u16::from(u8::MAX)) as u8,
                "snapshot_every_ms": 5000,
            });
            if let Some(prefix) = &feed.subject_prefix {
                feed_spec["subject_prefix"] = json!(prefix);
            }
            if let Some(channel) = &feed.channel {
                feed_spec["channel"] = json!(channel);
            }
            Some(json!({
                "apiVersion": "matching.io/v1",
                "kind": "MarketDataRegistration",
                "metadata": {
                    "name": name,
                    "namespace": ctx.namespace,
                    "labels": labels_value(&labels),
                },
                "spec": {
                    "schema": 1,
                    "kind": "register",
                    "registration_id": format!(
                        "option-{}-{}",
                        dns_label(&ctx.service.name),
                        contract.binding.contract
                    ),
                    "generation": contract.series.spec.generation.max(1),
                    "cell": ctx.cell.name,
                    "family": crate::billboard::option_family(
                        &contract.underlying.spec.code,
                        &contract.expiry.name,
                    ),
                    "product": "option",
                    "symbol": contract.series.spec.symbol,
                    "symbol_id": contract.symbol_id,
                    // Canonical feed/API identity metadata (#63g): the BFF
                    // target id and contract id differ from the opaque
                    // `symbol_id`, and `api_symbol` matches exchangeInfo.
                    "target_id": contract.series.spec.symbol,
                    "contract_id": contract.binding.contract,
                    "market_data_symbol": contract.series.spec.symbol,
                    "api_symbol": crate::model::option_display_symbol(
                        &contract.underlying.spec.code,
                        contract.expiry.spec.expiry_ts,
                        &contract.series.spec.strike,
                        right,
                    ),
                    "base_asset": contract.underlying.spec.code,
                    "quote_asset": contract.underlying.spec.quote,
                    "price_decimals": crate::validate::decimal_places(&contract.series.spec.price_tick).unwrap_or(0),
                    "price_tick": contract.series.spec.price_tick,
                    "quantity_decimals": crate::validate::decimal_places(&contract.series.spec.qty_step).unwrap_or(0),
                    "quantity_step": contract.series.spec.qty_step,
                    "quote_decimals": 2,
                    "feed": feed_spec,
                    "engine": {
                        "engine_id": format!("{}-{}", contract.engine_name, contract.engine_id),
                        "http_addr": contract.engine_addr,
                        "release": contract.engine_release,
                    },
                    "contract": {
                        "underlying": contract.underlying.spec.code,
                        "phase": phase,
                        "chain_revision": chain_revision,
                        "expiry_ts": contract.expiry.spec.expiry_ts,
                        "strike": contract.series.spec.strike,
                        "right": right,
                        "multiplier": contract.series.spec.multiplier,
                        "settlement_style": settlement_style,
                    },
                    "heartbeat_ms": 1000,
                    "started_at_ms": 0,
                },
            }))
        })
        .collect()
}

fn option_ledger_stateful_set(ctx: &OptionLedgerCtx<'_>) -> Value {
    let name = ctx.name();
    let headless = ctx.headless();
    let selector = labels_value(&option_ledger_selector(ctx));
    let labels = labels_value(&option_ledger_meta_labels(ctx));
    let template_labels = labels_value(&option_ledger_voter_labels(ctx));
    let resources = option_ledger_resources(ctx);
    let api = ctx.api_port();
    let raft = ctx.raft_port();
    let status = ctx.status_port();
    let replicas = if ctx.service.spec.paused {
        0
    } else {
        ctx.service.spec.replicas
    };
    let members = (0..ctx.service.spec.replicas)
        .map(|ordinal| {
            format!(
                "{ordinal}={name}-{ordinal}.{headless}.${{POD_NAMESPACE}}.svc.cluster.local:{raft}"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let wal_sync = if ctx.service.spec.wal_sync {
        String::new()
    } else {
        " \\\n  --wal-sync false".to_string()
    };
    let policy = if ctx.policy.is_some() {
        " \\\n  --bootstrap-risk-policy /etc/options/risk-policy.json".to_string()
    } else {
        String::new()
    };
    let script = format!(
        "set -eu\nmembers=\"{members}\"\nset -- --id \"${{POD_ORDINAL}}\" \\\n  --api-addr 0.0.0.0:{api} \\\n  --raft-addr 0.0.0.0:{raft} \\\n  --status-addr 0.0.0.0:{status} \\\n  --data-dir /data \\\n  --instance-prefix {prefix} \\\n  --bootstrap-contracts /etc/options/contracts.json \\\n  --snapshot-logs {snapshot_logs} \\\n  --snapshot-interval-ms {snapshot_interval_ms} \\\n  --max-snapshot-bytes {max_snapshot_bytes} \\\n  --members \"${{members}}\"{wal_sync}{policy}\nif [ \"${{POD_ORDINAL}}\" = \"0\" ]; then\n  set -- \"$@\" --init\nfi\nexec /usr/local/bin/options-ledger \"$@\"",
        prefix = ctx.service.spec.instance_prefix,
        snapshot_logs = ctx.service.spec.snapshot_logs,
        snapshot_interval_ms = ctx.service.spec.snapshot_interval_ms,
        max_snapshot_bytes = ctx.service.spec.max_snapshot_bytes,
    );
    json!({
        "apiVersion": "apps/v1",
        "kind": "StatefulSet",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels,
        },
        "spec": {
            "serviceName": headless,
            "replicas": replicas,
            "podManagementPolicy": "Parallel",
            "updateStrategy": { "type": "OnDelete" },
            "persistentVolumeClaimRetentionPolicy": {
                "whenDeleted": "Retain",
                "whenScaled": "Retain",
            },
            "selector": { "matchLabels": selector },
            "template": {
                "metadata": {
                    "labels": template_labels,
                    "annotations": {
                        "prometheus.io/scrape": "true",
                        "prometheus.io/port": status.to_string(),
                        "prometheus.io/path": "/metrics",
                    },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 30,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "affinity": {
                        "podAntiAffinity": {
                            "preferredDuringSchedulingIgnoredDuringExecution": [{
                                "weight": 100,
                                "podAffinityTerm": {
                                    "topologyKey": "kubernetes.io/hostname",
                                    "labelSelector": { "matchLabels": selector },
                                },
                            }],
                        },
                    },
                    "topologySpreadConstraints": [{
                        "maxSkew": 1,
                        "topologyKey": "kubernetes.io/hostname",
                        "whenUnsatisfiable": "ScheduleAnyway",
                        "labelSelector": { "matchLabels": selector },
                    }],
                    "containers": [{
                        "name": "options-ledger",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/bin/sh", "-c"],
                        "args": [script],
                        "env": [
                            {
                                "name": "POD_ORDINAL",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.labels['apps.kubernetes.io/pod-index']" } },
                            },
                            {
                                "name": "POD_NAMESPACE",
                                "valueFrom": { "fieldRef": { "fieldPath": "metadata.namespace" } },
                            },
                        ],
                        "ports": [
                            { "name": "api", "containerPort": api },
                            { "name": "raft", "containerPort": raft },
                            { "name": "status", "containerPort": status },
                        ],
                        "startupProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 5,
                            "timeoutSeconds": 3,
                            "failureThreshold": 120
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "status" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 2,
                        },
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "status" },
                            "initialDelaySeconds": 5,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "resources": resources_json(&resources),
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "data", "mountPath": "/data" },
                            { "name": "bootstrap", "mountPath": "/etc/options", "readOnly": true },
                            { "name": "tmp", "mountPath": "/tmp" },
                        ],
                    }],
                    "volumes": [
                        { "name": "tmp", "emptyDir": {} },
                        {
                            "name": "bootstrap",
                            "configMap": { "name": format!("{}-bootstrap", ctx.name()) },
                        },
                    ],
                },
            },
            "volumeClaimTemplates": [{
                "metadata": {
                    "name": "data",
                    "labels": labels_value(&option_ledger_meta_labels(ctx)),
                },
                "spec": {
                    "accessModes": ["ReadWriteOnce"],
                    "storageClassName": ctx.service.spec.storage.class_name,
                    "resources": { "requests": { "storage": ctx.service.spec.storage.size } },
                },
            }],
        },
    })
}

fn option_ledger_worker_deployment(
    ctx: &OptionLedgerCtx<'_>,
    name: &str,
    role: &str,
    binary: &str,
    args: Vec<Value>,
    contract: Option<u32>,
) -> Value {
    let mut labels = option_ledger_labels(ctx);
    labels.insert("matching.io/option-role".to_string(), role.to_string());
    if let Some(contract) = contract {
        labels.insert(
            "matching.io/option-contract".to_string(),
            contract.to_string(),
        );
    }
    let mut meta = labels.clone();
    meta.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    let resources = option_ledger_worker_resources(ctx);
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": name,
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": role,
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": [format!("/usr/local/bin/{binary}")],
                        "args": args,
                        "resources": resources_json(&resources),
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [{ "name": "tmp", "mountPath": "/tmp" }],
                    }],
                    "volumes": [{ "name": "tmp", "emptyDir": {} }],
                },
            },
        },
    })
}

fn option_risk_worker_args(
    ledger_addr: &str,
    contracts: &[u32],
    workers: &crate::model::OptionLedgerWorkers,
) -> Vec<Value> {
    let mut args = vec![json!("--ledger-addr"), json!(ledger_addr)];
    for contract in contracts {
        args.push(json!("--contract"));
        args.push(json!(contract.to_string()));
    }
    args.extend([
        json!("--interval-ms"),
        json!(workers.risk_interval_ms.to_string()),
        json!("--max-decisions"),
        json!(workers.risk_max_decisions.to_string()),
        json!("--execution-bps"),
        json!(workers.risk_execution_bps.to_string()),
    ]);
    args
}

/// One batched expiry child reads its per-contract terms from the rendered
/// file; the process-level flags below then apply to every contract in it.
fn option_expiry_batch_args(
    ledger_addr: &str,
    file: &str,
    workers: &crate::model::OptionLedgerWorkers,
) -> Vec<Value> {
    vec![
        json!("--ledger-addr"),
        json!(ledger_addr),
        json!("--contracts-file"),
        json!(file),
        json!("--max-positions"),
        json!(workers.expiry_max_positions.to_string()),
        json!("--page-limit"),
        json!(workers.page_limit.to_string()),
        json!("--interval-ms"),
        json!(workers.poll_ms.to_string()),
    ]
}

/// Per-contract expiry terms for one batched child. Every entry carries its
/// resolved `OptionExpiry` window, so a child spanning several dates keeps each
/// date's open/cutoff/settlement window and source quorum.
fn option_expiry_config_json(ctx: &OptionLedgerCtx<'_>, contracts: &[u32]) -> String {
    let wanted: BTreeSet<u32> = contracts.iter().copied().collect();
    let rows: Vec<Value> = ctx
        .contracts
        .iter()
        .filter(|contract| wanted.contains(&contract.binding.contract))
        .map(|contract| {
            json!({
                "contract": contract.binding.contract,
                "openTs": contract.expiry.spec.open_ts,
                "cutoffMs": contract.expiry.spec.cutoff_ms,
                "settlementDelayMs": contract.expiry.spec.settlement_delay_ms,
                "delistAfterMs": contract.expiry.spec.delist_after_ms,
                "minSources": contract.expiry.spec.min_sources,
                "quorumBps": contract.expiry.spec.quorum_bps,
                "maxSourceAgeMs": contract.expiry.spec.max_source_age_ms,
                "settlementPrice": contract.expiry.spec.settlement_price,
                "settlementSources": contract.expiry.spec.settlement_sources,
                "adminClose": contract.expiry.spec.admin_close,
                "adminClosePrice": contract.expiry.spec.admin_close_price,
            })
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "contracts": rows })).unwrap_or_default()
}

/// Contracts driven by one worker child. `per_worker == 0` keeps one child per
/// worker type for the whole cell; a positive value shards a huge chain.
fn contract_chunks(ids: &[u32], per_worker: usize) -> Vec<Vec<u32>> {
    if per_worker == 0 {
        return vec![ids.to_vec()];
    }
    ids.chunks(per_worker).map(|chunk| chunk.to_vec()).collect()
}

fn option_expiry_worker_args(
    ledger_addr: &str,
    contract: &ResolvedOptionContract,
    workers: &crate::model::OptionLedgerWorkers,
) -> Vec<Value> {
    let mut args = vec![
        json!("--ledger-addr"),
        json!(ledger_addr),
        json!("--contract"),
        json!(contract.binding.contract.to_string()),
        json!("--open-ts"),
        json!(contract.expiry.spec.open_ts.to_string()),
        json!("--cutoff-ms"),
        json!(contract.expiry.spec.cutoff_ms.to_string()),
        json!("--settlement-delay-ms"),
        json!(contract.expiry.spec.settlement_delay_ms.to_string()),
        json!("--delist-after-ms"),
        json!(contract.expiry.spec.delist_after_ms.to_string()),
        json!("--max-positions"),
        json!(workers.expiry_max_positions.to_string()),
        json!("--min-sources"),
        json!(contract.expiry.spec.min_sources.to_string()),
        json!("--quorum-bps"),
        json!(contract.expiry.spec.quorum_bps.to_string()),
        json!("--max-source-age-ms"),
        json!(contract.expiry.spec.max_source_age_ms.to_string()),
        json!("--interval-ms"),
        json!(workers.poll_ms.to_string()),
    ];
    if !contract.expiry.spec.settlement_price.trim().is_empty() {
        args.push(json!("--settlement-price"));
        args.push(json!(contract.expiry.spec.settlement_price));
    }
    for source in &contract.expiry.spec.settlement_sources {
        args.push(json!("--settlement-url"));
        args.push(json!(source));
    }
    args
}

const OPTION_SUPERVISOR_MAX_PROCESSES: usize = 1024;

fn option_worker_supervisor_config(
    ctx: &OptionLedgerCtx<'_>,
    specs: &[(String, String, Vec<Value>)],
    files: &BTreeMap<String, String>,
) -> Value {
    let body = serde_json::to_string_pretty(&json!({
        "workers": specs
            .iter()
            .map(|(name, binary, args)| json!({
                "name": name,
                "binary": binary,
                "args": args,
            }))
            .collect::<Vec<_>>(),
    }))
    .unwrap_or_default();
    let mut data = serde_json::Map::new();
    data.insert("workers.json".to_string(), Value::String(body));
    for (name, content) in files {
        data.insert(name.clone(), Value::String(content.clone()));
    }
    let mut labels = option_ledger_meta_labels(ctx);
    labels.insert("matching.io/option-role".to_string(), "workers".to_string());
    labels.insert(
        "matching.io/option-worker-mode".to_string(),
        "supervisor".to_string(),
    );
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": format!("{}-workers", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&labels),
        },
        "data": data,
    })
}

/// One supervisor pod per options cell. It hosts every stateless worker
/// (dispatcher, ingestor, bridge) plus one expiry/risk child per contract, so a
/// new date or strike changes only the mounted ConfigMap. The pod template and
/// child cap stay fixed, which keeps daily rotation at zero rollouts.
fn option_worker_supervisor_deployment(
    ctx: &OptionLedgerCtx<'_>,
    workers: &crate::model::OptionLedgerWorkers,
) -> Value {
    let mut labels = option_ledger_labels(ctx);
    labels.insert("matching.io/option-role".to_string(), "workers".to_string());
    labels.insert(
        "matching.io/option-worker-mode".to_string(),
        "supervisor".to_string(),
    );
    let mut meta = labels.clone();
    meta.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    let resources = workers
        .supervisor_resources
        .clone()
        .unwrap_or_else(|| Resources::new("100m", "256Mi", "1", "1Gi"));
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": format!("{}-worker-supervisor", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta),
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "terminationGracePeriodSeconds": 60,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "workers",
                        "image": ctx.service.spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/usr/local/bin/options-worker-supervisor"],
                        "args": [
                            "--config",
                            "/etc/options/workers.json",
                            "--supervisor-addr",
                            "0.0.0.0:9090",
                            "--max-processes",
                            OPTION_SUPERVISOR_MAX_PROCESSES.to_string(),
                            "--max-starts-per-tick",
                            workers.rollout_batch.to_string(),
                            "--max-stops-per-tick",
                            workers.rollout_batch.to_string(),
                            "--ready-grace-ms",
                            "2000",
                        ],
                        "env": [
                            // Keep supervisor start/restart logs, suppress the
                            // per-tick "no replicated mark" risk warning while
                            // no pricer is publishing, and keep expiry warnings.
                            { "name": "RUST_LOG", "value": "warn,options_worker_supervisor=info,options_risk=error" },
                            { "name": "TOKIO_WORKER_THREADS", "value": "1" }
                        ],
                        "ports": [{ "name": "supervisor", "containerPort": 9090, "protocol": "TCP" }],
                        "resources": resources_json(&resources),
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "config", "mountPath": "/etc/options", "readOnly": true },
                            { "name": "tmp", "mountPath": "/tmp" }
                        ],
                        "livenessProbe": {
                            "httpGet": { "path": "/health", "port": "supervisor" },
                            "initialDelaySeconds": 3,
                            "periodSeconds": 10,
                            "failureThreshold": 6,
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "supervisor" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 3,
                            "failureThreshold": 5,
                        },
                    }],
                    "volumes": [
                        { "name": "config", "configMap": { "name": format!("{}-workers", ctx.name()) } },
                        { "name": "tmp", "emptyDir": {} }
                    ],
                },
            },
        },
    })
}

/// Adds a reloadable target ConfigMap to a worker Deployment. The mount is
/// part of the pod template (one-time change); the file content is not hashed,
/// so a new date does not roll the Deployment.
fn with_option_targets_mount(mut deployment: Value, config_map: &str, mount_path: &str) -> Value {
    if let Some(containers) = deployment["spec"]["template"]["spec"]["containers"].as_array_mut()
        && let Some(container) = containers.first_mut()
        && let Some(mounts) = container["volumeMounts"].as_array_mut()
    {
        mounts.push(json!({
            "name": "targets",
            "mountPath": mount_path,
            "readOnly": true,
        }));
    }
    if let Some(volumes) = deployment["spec"]["template"]["spec"]["volumes"].as_array_mut() {
        volumes.push(json!({
            "name": "targets",
            "configMap": { "name": config_map },
        }));
    }
    deployment
}

fn with_option_target_mount(deployment: Value, config_map: &str) -> Value {
    with_option_targets_mount(deployment, config_map, "/etc/options")
}

fn option_dispatcher_args(
    ledger_addr: &str,
    workers: &crate::model::OptionLedgerWorkers,
    targets: &str,
) -> Vec<Value> {
    vec![
        json!("--ledger-addr"),
        json!(ledger_addr),
        json!("--page-limit"),
        json!(workers.page_limit.to_string()),
        json!("--poll-ms"),
        json!(workers.poll_ms.to_string()),
        json!("--targets"),
        json!(targets),
    ]
}

fn option_ingestor_args(
    ledger_addr: &str,
    workers: &crate::model::OptionLedgerWorkers,
    targets: &str,
) -> Vec<Value> {
    vec![
        json!("--ledger-addr"),
        json!(ledger_addr),
        json!("--page-limit"),
        json!(workers.page_limit.to_string()),
        json!("--poll-ms"),
        json!(workers.poll_ms.to_string()),
        json!("--targets"),
        json!(targets),
    ]
}

fn option_bridge_args(
    ctx: &OptionLedgerCtx<'_>,
    ledger_addr: &str,
    workers: &crate::model::OptionLedgerWorkers,
) -> Vec<Value> {
    let mut args = vec![
        json!("--options-addr"),
        json!(ledger_addr),
        json!("--spot-addr"),
        json!(ctx.spot_addr),
        json!("--escrow-user"),
        json!(ctx.service.spec.escrow_user.to_string()),
        json!("--asset"),
        json!(ctx.service.spec.asset),
        json!("--poll-ms"),
        json!(workers.poll_ms.to_string()),
    ];
    for route in &ctx.spot_routes {
        args.push(json!("--spot-route"));
        args.push(json!(route.spec()));
    }
    args.push(json!("run"));
    args
}

fn option_ledger_worker_objects(ctx: &OptionLedgerCtx<'_>) -> Vec<Value> {
    let spec = &ctx.service.spec;
    if spec.paused || ctx.contracts.is_empty() {
        return Vec::new();
    }
    let workers = &spec.workers;
    let ledger_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        ctx.name(),
        ctx.namespace,
        ctx.api_port()
    );
    let targets_config = format!("{}-targets", ctx.name());
    let mut objects = Vec::new();

    if workers.mode == OptionWorkerMode::Supervisor {
        // One pod hosts every stateless worker, so the options ledger cell
        // needs one supervisor pod rather than one pod per component plus two
        // workers per contract. The ConfigMap changes on listing rotation; the
        // pod template and the child cap do not.
        let targets_path = "/etc/options-targets/targets.json";
        let mut specs: Vec<(String, String, Vec<Value>)> = Vec::new();
        if workers.dispatcher {
            specs.push((
                "dispatcher".to_string(),
                "/usr/local/bin/options-dispatcher".to_string(),
                option_dispatcher_args(&ledger_addr, workers, targets_path),
            ));
        }
        if workers.ingestor {
            specs.push((
                "ingestor".to_string(),
                "/usr/local/bin/options-ingestor".to_string(),
                option_ingestor_args(&ledger_addr, workers, targets_path),
            ));
        }
        if workers.bridge {
            specs.push((
                "bridge".to_string(),
                "/usr/local/bin/options-bridge".to_string(),
                option_bridge_args(ctx, &ledger_addr, workers),
            ));
        }
        let ids: Vec<u32> = ctx
            .contracts
            .iter()
            .map(|contract| contract.binding.contract)
            .collect();
        let chunks = contract_chunks(&ids, workers.contracts_per_worker);
        let mut files = BTreeMap::new();
        if workers.expiry {
            for (index, chunk) in chunks.iter().enumerate() {
                let file = format!("expiry-{index}.json");
                let content = option_expiry_config_json(ctx, chunk);
                // The child name carries the file fingerprint so a listing
                // rotation replaces the process (the supervisor only compares
                // names/args, not mounted file content). Replacement is
                // bounded by --max-starts-per-tick/--max-stops-per-tick.
                let revision = fingerprint(&content);
                files.insert(file.clone(), content);
                specs.push((
                    format!("expiry-{index}-{}", &revision[..8]),
                    "/usr/local/bin/options-expiry".to_string(),
                    option_expiry_batch_args(
                        &ledger_addr,
                        &format!("/etc/options/{file}"),
                        workers,
                    ),
                ));
            }
        }
        if workers.risk {
            for (index, chunk) in chunks.iter().enumerate() {
                specs.push((
                    format!("risk-{index}"),
                    "/usr/local/bin/options-risk".to_string(),
                    option_risk_worker_args(&ledger_addr, chunk, workers),
                ));
            }
        }
        objects.push(option_worker_supervisor_config(ctx, &specs, &files));
        objects.push(with_option_targets_mount(
            option_worker_supervisor_deployment(ctx, workers),
            &targets_config,
            "/etc/options-targets",
        ));
        return objects;
    }

    if workers.dispatcher {
        objects.push(with_option_target_mount(
            option_ledger_worker_deployment(
                ctx,
                &format!("{}-dispatcher", ctx.name()),
                "dispatcher",
                "options-dispatcher",
                option_dispatcher_args(&ledger_addr, workers, "/etc/options/targets.json"),
                None,
            ),
            &targets_config,
        ));
    }
    if workers.ingestor {
        objects.push(with_option_target_mount(
            option_ledger_worker_deployment(
                ctx,
                &format!("{}-ingestor", ctx.name()),
                "ingestor",
                "options-ingestor",
                option_ingestor_args(&ledger_addr, workers, "/etc/options/targets.json"),
                None,
            ),
            &targets_config,
        ));
    }
    if workers.bridge {
        objects.push(option_ledger_worker_deployment(
            ctx,
            &format!("{}-bridge", ctx.name()),
            "bridge",
            "options-bridge",
            option_bridge_args(ctx, &ledger_addr, workers),
            None,
        ));
    }
    for contract in &ctx.contracts {
        if workers.expiry {
            objects.push(option_ledger_worker_deployment(
                ctx,
                &format!("{}-expiry-{}", ctx.name(), contract.binding.contract),
                "expiry",
                "options-expiry",
                option_expiry_worker_args(&ledger_addr, contract, workers),
                Some(contract.binding.contract),
            ));
        }
        if workers.risk {
            objects.push(option_ledger_worker_deployment(
                ctx,
                &format!("{}-risk-{}", ctx.name(), contract.binding.contract),
                "risk",
                "options-risk",
                option_risk_worker_args(&ledger_addr, &[contract.binding.contract], workers),
                Some(contract.binding.contract),
            ));
        }
    }
    objects
}

fn option_risk_policy_json(policy: &OptionsRiskPolicy) -> Value {
    json!({
        "underlying": policy.spec.underlying,
        "maxLeverageStandard": policy.spec.max_leverage_standard,
        "maxLeverageMarketMaker": policy.spec.max_leverage_market_maker,
        "imFloorRate": policy.spec.im_floor_rate,
        "mmFloorRate": policy.spec.mm_floor_rate,
        "imBuffer": policy.spec.im_buffer,
        "mmBuffer": policy.spec.mm_buffer,
        "maxShortNotionalPerAccount": policy.spec.max_short_notional_per_account,
        "maxShortContractsPerContract": policy.spec.max_short_contracts_per_contract,
        "maxOpenInterestPerContract": policy.spec.max_open_interest_per_contract,
        "closeOnlyHealth": policy.spec.close_only_health,
        "liquidationHealth": policy.spec.liquidation_health,
        "liquidationPenalty": policy.spec.liquidation_penalty,
        "maxRiskAgeMs": policy.spec.max_risk_age_ms,
    })
}

fn option_bootstrap_contract(contract: &ResolvedOptionContract) -> Value {
    let series = &contract.series.spec;
    let expiry = &contract.expiry.spec;
    let right = match series.right.to_ascii_lowercase().as_str() {
        "call" | "c" => "Call",
        "put" | "p" => "Put",
        _ => "Call",
    };
    let exercise_style = match series.exercise_style.to_ascii_lowercase().as_str() {
        "" | "european" => "European",
        _ => "European",
    };
    let settlement_style = match series.settlement_style.to_ascii_lowercase().as_str() {
        "" | "cash" => "Cash",
        _ => "Cash",
    };
    json!({
        "contract": contract.binding.contract,
        "target": contract.binding.target,
        "symbolId": contract.symbol_id,
        "underlying": contract.underlying.spec.code,
        "quote": contract.underlying.spec.quote,
        "contractMultiplier": series.multiplier,
        "strike": series.strike,
        "right": right,
        "exerciseStyle": exercise_style,
        "settlementStyle": settlement_style,
        "expiryTs": expiry.expiry_ts,
        "openTs": expiry.open_ts,
        "lastTradeTs": expiry.last_trade_ts,
        "settlementTs": expiry.settlement_ts,
        "priceTick": series.price_tick,
        "qtyStep": series.qty_step,
        "minOrder": series.min_order,
        "maxOrder": series.max_order,
        "maxPosition": series.max_position,
        "maxExercise": series.max_exercise,
        "maxLeverage": series.max_leverage,
        "makerFee": series.maker_fee,
        "takerFee": series.taker_fee,
        "exerciseFee": series.exercise_fee,
        "settlementFee": series.settlement_fee,
        "priceBandBps": series.price_band_bps,
        "insurancePool": series.insurance_pool,
    })
}

/// Render one options ledger cell: voters, API/headless Services, PDB,
/// NetworkPolicy, the contract/risk bootstrap ConfigMap and optional
/// dispatcher/ingestor/bridge/expiry/risk workers.
pub fn render_option_ledger_service(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
) -> Result<Vec<Value>, ApiError> {
    render_option_ledger_service_with_live(catalog, name, namespace, &BTreeMap::new())
}

/// Render an options cell with the operator's current LiveContract projection.
/// The dynamic target files annotate each target with its phase/chain revision
/// and carry a catalog revision; the file remains reloadable without a rollout.
pub fn render_option_ledger_service_with_live(
    catalog: &Catalog,
    name: &str,
    namespace: Option<&str>,
    live_contracts: &BTreeMap<String, LiveContract>,
) -> Result<Vec<Value>, ApiError> {
    let service = catalog.option_ledger_services.get(name).ok_or_else(|| {
        ApiError::not_found(
            "option_ledger_service_not_found",
            format!("unknown option ledger service {name}"),
        )
    })?;
    let cell = catalog.cells.get(&service.spec.cell).ok_or_else(|| {
        market_data_error(
            "option_ledger_service_cell",
            name,
            format!("cell {} is not registered", service.spec.cell),
        )
    })?;
    if service.spec.image.trim().is_empty() || service.spec.image.chars().any(char::is_whitespace) {
        return Err(market_data_error(
            "option_ledger_service_image",
            name,
            "spec.image must be one image reference without whitespace",
        ));
    }
    if !service.spec.console_host.trim().is_empty()
        && (service.spec.console_host.contains("://") || service.spec.console_host.contains('/'))
    {
        return Err(market_data_error(
            "option_ledger_service_console_host",
            name,
            "spec.consoleHost must be a host name without a scheme or path",
        ));
    }
    if service.spec.replicas == 0 || service.spec.replicas % 2 == 0 || service.spec.replicas > 9 {
        return Err(market_data_error(
            "option_ledger_service_replicas",
            name,
            "spec.replicas must be an odd number (1, 3 or 5..9)",
        ));
    }
    if service.spec.api_port < 1024 || u32::from(service.spec.api_port) + 2 > u32::from(u16::MAX) {
        return Err(market_data_error(
            "option_ledger_service_ports",
            name,
            "spec.apiPort must leave room for the derived raft and status ports",
        ));
    }
    if service.spec.instance_prefix.trim().is_empty() {
        return Err(market_data_error(
            "option_ledger_service_instance_prefix",
            name,
            "spec.instancePrefix is required",
        ));
    }
    if service.spec.storage.size.trim().is_empty() {
        return Err(market_data_error(
            "option_ledger_service_storage",
            name,
            "spec.storage.size is required",
        ));
    }
    let listing_enabled = service
        .spec
        .listing
        .as_ref()
        .is_some_and(|listing| listing.enabled);
    if service.spec.contracts.is_empty() && !listing_enabled {
        return Err(market_data_error(
            "option_ledger_service_contracts",
            name,
            "declare at least one contract (or enable spec.listing)",
        ));
    }
    if service.spec.spot_ledger.trim().is_empty() {
        return Err(market_data_error(
            "option_ledger_service_spot_ledger",
            name,
            "spec.spotLedger is required",
        ));
    }
    if !(1..=128).contains(&service.spec.workers.page_limit)
        || service.spec.workers.poll_ms > 60_000
        || !(50..=60_000).contains(&service.spec.workers.risk_interval_ms)
        || service.spec.workers.risk_max_decisions == 0
        || service.spec.workers.contracts_per_worker > 4_096
        || !(1..=64).contains(&service.spec.workers.rollout_batch)
    {
        return Err(market_data_error(
            "option_ledger_service_workers",
            name,
            "worker bounds are invalid",
        ));
    }
    if service.spec.workers.mode == OptionWorkerMode::Supervisor {
        let workers = &service.spec.workers;
        let ids: Vec<u32> = service
            .spec
            .contracts
            .iter()
            .map(|binding| binding.contract)
            .collect();
        let chunks = if ids.is_empty() {
            0
        } else {
            contract_chunks(&ids, workers.contracts_per_worker).len()
        };
        let per_chunk = usize::from(workers.expiry) + usize::from(workers.risk);
        let singleton = usize::from(workers.dispatcher)
            + usize::from(workers.ingestor)
            + usize::from(workers.bridge);
        let children = chunks * per_chunk + singleton;
        if children > OPTION_SUPERVISOR_MAX_PROCESSES {
            return Err(market_data_error(
                "option_ledger_service_workers",
                name,
                format!(
                    "one combined worker-supervisor pod hosts at most {OPTION_SUPERVISOR_MAX_PROCESSES} children; {children} are configured, so raise spec.workers.contractsPerWorker, split the cell into multiple OptionLedgerServices, or use per_contract mode"
                ),
            ));
        }
    }
    let namespace = namespace
        .map(str::to_string)
        .filter(|namespace| !namespace.is_empty())
        .or_else(|| {
            if service.namespace.is_empty() {
                Some(cell.namespace.clone())
            } else {
                Some(service.namespace.clone())
            }
        })
        .unwrap_or_default();
    let spot = catalog
        .ledger_services
        .get(&service.spec.spot_ledger)
        .ok_or_else(|| {
            market_data_error(
                "option_ledger_service_spot_ledger",
                name,
                format!(
                    "spot ledger {} is not in the catalog",
                    service.spec.spot_ledger
                ),
            )
        })?;
    let spot_namespace = if spot.namespace.is_empty() {
        cell.namespace.clone()
    } else {
        spot.namespace.clone()
    };
    if spot_namespace != namespace {
        return Err(market_data_error(
            "option_ledger_service_spot_ledger",
            name,
            format!(
                "spot ledger {} is in namespace {spot_namespace}; the bridge requires {namespace}",
                spot.name
            ),
        ));
    }
    let spot_addr = format!(
        "{}.{}.svc.cluster.local:{}",
        dns_label(&spot.name),
        spot_namespace,
        spot.spec.api_port
    );
    let spot_routes = resolve_spot_routes(
        catalog,
        &namespace,
        &service.spec.spot_routes,
        "option_ledger_service_spot_ledger",
        name,
    )?;
    let mut contracts = Vec::with_capacity(service.spec.contracts.len());
    let mut contract_ids = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut series_names = BTreeSet::new();
    let mut underlying_code: Option<String> = None;
    for binding in &service.spec.contracts {
        if binding.contract == 0 || binding.target == 0 {
            return Err(market_data_error(
                "option_ledger_service_contract",
                name,
                "contract and target must be non-zero",
            ));
        }
        if !contract_ids.insert(binding.contract) {
            return Err(market_data_error(
                "option_ledger_service_contract",
                name,
                format!("contract {} is declared more than once", binding.contract),
            ));
        }
        if !targets.insert(binding.target) {
            return Err(market_data_error(
                "option_ledger_service_contract",
                name,
                format!("target {} is declared more than once", binding.target),
            ));
        }
        if !series_names.insert(binding.series.clone()) {
            return Err(market_data_error(
                "option_ledger_service_contract",
                name,
                format!("series {} is declared more than once", binding.series),
            ));
        }
        let series = catalog.option_series.get(&binding.series).ok_or_else(|| {
            market_data_error(
                "option_ledger_service_series",
                name,
                format!("unknown option series {}", binding.series),
            )
        })?;
        let expiry = catalog.option_expiry(&series.spec.expiry).ok_or_else(|| {
            market_data_error(
                "option_ledger_service_expiry",
                name,
                format!("unknown option expiry {}", series.spec.expiry),
            )
        })?;
        let underlying = catalog
            .option_underlying(&series.spec.underlying)
            .ok_or_else(|| {
                market_data_error(
                    "option_ledger_service_underlying",
                    name,
                    format!("unknown option underlying {}", series.spec.underlying),
                )
            })?;
        if !underlying.namespace.is_empty() && underlying.namespace != namespace {
            return Err(market_data_error(
                "option_ledger_service_underlying",
                name,
                format!("underlying {} is in another namespace", underlying.name),
            ));
        }
        if let Some(code) = &underlying_code {
            if code != &underlying.spec.code {
                return Err(market_data_error(
                    "option_ledger_service_underlying",
                    name,
                    "V1 options ledger cells serve one underlying",
                ));
            }
        } else {
            underlying_code = Some(underlying.spec.code.clone());
        }
        if service.spec.workers.expiry
            && !expiry.spec.admin_close
            && expiry.spec.settlement_sources.is_empty()
            && expiry.spec.settlement_price.trim().is_empty()
        {
            return Err(market_data_error(
                "option_ledger_service_expiry",
                name,
                format!(
                    "expiry {} needs settlementSources or settlementPrice for the expiry worker",
                    expiry.name
                ),
            ));
        }
        let available_settlement_sources = expiry.spec.settlement_sources.len()
            + usize::from(!expiry.spec.settlement_price.trim().is_empty());
        if service.spec.workers.expiry
            && !expiry.spec.admin_close
            && (expiry.spec.min_sources == 0
                || expiry.spec.min_sources > available_settlement_sources)
        {
            return Err(market_data_error(
                "option_ledger_service_expiry",
                name,
                format!(
                    "expiry {} requires {} settlement source(s) but only {} is/are configured",
                    expiry.name, expiry.spec.min_sources, available_settlement_sources
                ),
            ));
        }
        let symbol = catalog.symbols.get(&series.spec.symbol).ok_or_else(|| {
            market_data_error(
                "option_ledger_service_symbol",
                name,
                format!("unknown trading symbol {}", series.spec.symbol),
            )
        })?;
        let deployments: Vec<&SymbolDeployment> = catalog
            .deployments
            .values()
            .filter(|deployment| {
                deployment.spec.symbol_ref == series.spec.symbol
                    && deployment.spec.desired_state != DeploymentState::Disabled
            })
            .collect();
        if deployments.len() != 1 {
            return Err(market_data_error(
                "option_ledger_service_symbol",
                name,
                format!(
                    "symbol {} must have exactly one active engine deployment",
                    series.spec.symbol
                ),
            ));
        }
        let deployment = deployments[0];
        let shard = catalog
            .shards
            .get(&deployment.spec.shard_ref)
            .ok_or_else(|| {
                market_data_error(
                    "option_ledger_service_shard",
                    name,
                    format!(
                        "deployment {} references unknown shard {}",
                        deployment.name, deployment.spec.shard_ref
                    ),
                )
            })?;
        let shard_namespace = if shard.namespace.is_empty() {
            cell.namespace.clone()
        } else {
            shard.namespace.clone()
        };
        if shard_namespace != namespace {
            return Err(market_data_error(
                "option_ledger_service_shard",
                name,
                format!(
                    "symbol {} engine shard {} is in namespace {shard_namespace}",
                    series.spec.symbol, shard.name
                ),
            ));
        }
        let supervisor = shard.spec.class == ShardClass::Packed
            && shard.spec.packing.mode == PackingMode::Supervisor;
        if shard.spec.class == ShardClass::Dedicated {
            if catalog.shard_deployments(&shard.name).len() != 1 {
                return Err(market_data_error(
                    "option_ledger_service_shard",
                    name,
                    format!(
                        "symbol {} must be the only symbol in dedicated shard {}",
                        series.spec.symbol, shard.name
                    ),
                ));
            }
        } else if !supervisor {
            return Err(market_data_error(
                "option_ledger_service_shard",
                name,
                format!(
                    "symbol {} must run in a dedicated shard or a packed supervisor shard",
                    series.spec.symbol
                ),
            ));
        }
        let engine_addr = if supervisor {
            slot_service_addr(
                shard.workload_name(),
                deployment.spec.placement.slot,
                &shard_namespace,
                deployment.spec.placement.http_port,
            )
        } else {
            format!(
                "{}-leader.{}.svc.cluster.local:{}",
                dns_label(shard.workload_name()),
                shard_namespace,
                deployment.spec.placement.http_port
            )
        };
        let mut resolved = ResolvedOptionContract {
            binding: binding.clone(),
            series: series.clone(),
            expiry: expiry.clone(),
            underlying: underlying.clone(),
            engine_addr,
            engine_name: shard.workload_name().to_string(),
            engine_release: shard.spec.image.clone(),
            engine_wire_version: shard.spec.release.wire_version,
            engine_id: binding.engine_id,
            symbol_id: symbol.spec.symbol_id,
            feed: option_registration_feed(
                catalog,
                cell,
                &series.spec.symbol,
                shard,
                deployment.spec.placement.slot,
            ),
            bootstrap: Value::Null,
        };
        resolved.bootstrap = option_bootstrap_contract(&resolved);
        contracts.push(resolved);
    }
    let policy = if service.spec.risk_policy.trim().is_empty() {
        None
    } else {
        let policy = catalog
            .options_risk_policies
            .get(&service.spec.risk_policy)
            .ok_or_else(|| {
                market_data_error(
                    "option_ledger_service_risk_policy",
                    name,
                    format!("unknown OptionsRiskPolicy {}", service.spec.risk_policy),
                )
            })?;
        if let Some(code) = &underlying_code
            && policy.spec.underlying != *code
            && policy.spec.underlying != policy.name
        {
            return Err(market_data_error(
                "option_ledger_service_risk_policy",
                name,
                format!(
                    "risk policy {} targets {}, expected {code}",
                    policy.name, policy.spec.underlying
                ),
            ));
        }
        Some(policy)
    };
    let live_by_target = live_option_targets(live_contracts);
    let ctx = OptionLedgerCtx {
        service,
        cell,
        namespace,
        spot_addr,
        spot_routes,
        contracts,
        policy,
        live_by_target,
    };
    let mut objects = option_ledger_services(&ctx);
    objects.push(option_ledger_pdb(&ctx));
    objects.push(option_ledger_network_policy(&ctx));
    objects.push(option_ledger_bootstrap_config(&ctx));
    objects.push(option_ledger_targets_config(&ctx));
    objects.push(option_ledger_pricer_config(&ctx));
    objects.push(option_ledger_stateful_set(&ctx));
    objects.push(ledger_console_service(
        &ctx.name(),
        &ctx.namespace,
        ctx.status_port(),
        labels_value(&option_ledger_meta_labels(&ctx)),
    ));
    if !service.spec.console_host.trim().is_empty() {
        objects.push(ledger_console_ingress(
            &ctx.name(),
            &ctx.namespace,
            service.spec.console_host.trim(),
            labels_value(&option_ledger_meta_labels(&ctx)),
        ));
    }
    objects.extend(option_ledger_worker_objects(&ctx));
    objects.extend(option_ledger_registrations(&ctx));
    Ok(objects)
}

// ---------------------------------------------------------------------------
// Trading terminal
// ---------------------------------------------------------------------------

/// Label that ties every rendered object to one `TradingTerminal`.
pub const TRADING_TERMINAL_LABEL: &str = "matching.io/trading-terminal";

struct TradingTerminalCtx<'a> {
    terminal: &'a TradingTerminal,
    cell: &'a Cell,
    namespace: String,
}

impl TradingTerminalCtx<'_> {
    fn name(&self) -> String {
        dns_label(&self.terminal.name)
    }
}

fn trading_terminal_labels(ctx: &TradingTerminalCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/name".to_string(),
        "match-terminal".to_string(),
    );
    labels.insert(
        "app.kubernetes.io/instance".to_string(),
        ctx.terminal.name.clone(),
    );
    labels.insert(
        TRADING_TERMINAL_LABEL.to_string(),
        ctx.terminal.name.clone(),
    );
    labels.insert("matching.io/cell".to_string(), ctx.cell.name.clone());
    labels.insert(
        "matching.io/cluster-id".to_string(),
        ctx.cell.spec.cluster_id.clone(),
    );
    labels
}

/// Pod labels are also the immutable Deployment/Service selectors. The
/// managed-by marker belongs in metadata only: adding it to a selector would
/// be rejected by the API server on an existing Deployment.
fn trading_terminal_selector(ctx: &TradingTerminalCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/name".to_string(),
        "match-terminal".to_string(),
    );
    labels.insert(
        TRADING_TERMINAL_LABEL.to_string(),
        ctx.terminal.name.clone(),
    );
    labels
}

fn trading_terminal_meta_labels(ctx: &TradingTerminalCtx<'_>) -> BTreeMap<String, String> {
    let mut labels = trading_terminal_labels(ctx);
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGED_BY.to_string(),
    );
    labels
}

fn trading_terminal_resources(ctx: &TradingTerminalCtx<'_>) -> Resources {
    ctx.terminal
        .spec
        .resources
        .clone()
        .unwrap_or_else(|| Resources::new("10m", "32Mi", "200m", "128Mi"))
}

/// The nginx variable `proxy_pass` needs an IP literal, while the cluster DNS
/// ClusterIP differs between clusters. Resolve it from `/etc/resolv.conf` at
/// startup unless the CR pins `dnsUpstream`.
fn trading_terminal_resolver_script() -> &'static str {
    concat!(
        "set -eu\n",
        "if [ -z \"${DNS_UPSTREAM:-}\" ]; then\n",
        "  DNS_UPSTREAM=\"$(awk '/^nameserver /{print $2; exit}' /etc/resolv.conf)\"\n",
        "  export DNS_UPSTREAM\n",
        "fi\n",
        "exec /docker-entrypoint.sh nginx -g 'daemon off;'\n"
    )
}

fn trading_terminal_upstream_port(upstream: &str, default: u16) -> u16 {
    let authority = upstream
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(upstream)
        .split('/')
        .next()
        .unwrap_or_default();
    authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(default)
}

/// The market-data Service selected by a terminal's `mdUpstream`.
///
/// The rendered pod label is the `MarketDataService` name, which is the first
/// DNS label of the upstream host. IPs and bare custom endpoints fall back to
/// the historical global service name so the supplementary policy remains
/// valid for old manifests.
fn trading_terminal_md_service(upstream: &str) -> String {
    let authority = upstream
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(upstream)
        .split('/')
        .next()
        .unwrap_or_default();
    let host = authority
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(authority);
    let service = host.split('.').next().unwrap_or_default();
    if service.is_empty() || service.parse::<std::net::IpAddr>().is_ok() {
        "global-marketdata".to_string()
    } else {
        service.to_string()
    }
}

fn trading_terminal_deployment(ctx: &TradingTerminalCtx<'_>) -> Value {
    let spec = &ctx.terminal.spec;
    let labels = trading_terminal_selector(ctx);
    let meta_labels = trading_terminal_meta_labels(ctx);
    let resources = trading_terminal_resources(ctx);
    let mut deployment = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": 0, "maxSurge": 1 } },
            "selector": { "matchLabels": labels_value(&labels) },
            "template": {
                "metadata": { "labels": labels_value(&labels) },
                "spec": {
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 10001,
                        "runAsGroup": 10001,
                        "fsGroup": 10001,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "terminal",
                        "image": spec.image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": ["/bin/sh", "-c"],
                        "args": [trading_terminal_resolver_script()],
                        "env": [
                            { "name": "MD_UPSTREAM", "value": spec.md_upstream },
                            { "name": "DESK_UPSTREAM", "value": spec.desk_upstream },
                            { "name": "DNS_UPSTREAM", "value": spec.dns_upstream },
                        ],
                        "ports": [{ "name": "http", "containerPort": spec.port, "protocol": "TCP" }],
                        "resources": resources_json(&resources),
                        "livenessProbe": {
                            "httpGet": { "path": "/healthz", "port": "http" },
                            "initialDelaySeconds": 3,
                            "periodSeconds": 10,
                        },
                        "readinessProbe": {
                            "httpGet": { "path": "/healthz", "port": "http" },
                            "initialDelaySeconds": 2,
                            "periodSeconds": 5,
                        },
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "capabilities": { "drop": ["ALL"] },
                        },
                    }],
                },
            },
        },
    });
    // The HPA owns the replica count while the terminal is running.
    if spec.paused {
        deployment["spec"]["replicas"] = json!(0);
    }
    deployment
}

fn trading_terminal_service(ctx: &TradingTerminalCtx<'_>) -> Value {
    let labels = trading_terminal_selector(ctx);
    let meta_labels = trading_terminal_meta_labels(ctx);
    json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "type": "ClusterIP",
            "selector": labels_value(&labels),
            "ports": [{
                "name": "http",
                "port": 80,
                "targetPort": "http",
                "protocol": "TCP",
                "appProtocol": "http",
            }],
        },
    })
}

fn trading_terminal_pdb(ctx: &TradingTerminalCtx<'_>) -> Value {
    let labels = trading_terminal_selector(ctx);
    let meta_labels = trading_terminal_meta_labels(ctx);
    json!({
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "minAvailable": ctx.terminal.spec.min_replicas().saturating_sub(1),
            "selector": { "matchLabels": labels_value(&labels) },
        },
    })
}

fn trading_terminal_hpa(ctx: &TradingTerminalCtx<'_>) -> Value {
    let spec = &ctx.terminal.spec;
    json!({
        "apiVersion": "autoscaling/v2",
        "kind": "HorizontalPodAutoscaler",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&trading_terminal_meta_labels(ctx)),
        },
        "spec": {
            "scaleTargetRef": {
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "name": ctx.name(),
            },
            "minReplicas": spec.min_replicas(),
            "maxReplicas": spec.max_replicas(),
            "metrics": [{
                "type": "Resource",
                "resource": {
                    "name": "cpu",
                    "target": {
                        "type": "Utilization",
                        "averageUtilization": spec.autoscaling.target_cpu_utilization,
                    },
                },
            }],
            "behavior": {
                "scaleUp": {
                    "stabilizationWindowSeconds": 30,
                    "policies": [{ "type": "Percent", "value": 100, "periodSeconds": 30 }],
                },
                "scaleDown": {
                    "stabilizationWindowSeconds": 300,
                    "policies": [{ "type": "Percent", "value": 50, "periodSeconds": 60 }],
                },
            },
        },
    })
}

fn trading_terminal_ingress(ctx: &TradingTerminalCtx<'_>) -> Value {
    let host = {
        let configured = ctx.terminal.spec.ingress.trim().trim_end_matches('.');
        if configured.is_empty() {
            format!("terminal.{}", ctx.cell.name)
        } else {
            configured.to_string()
        }
    };
    let mut spec = json!({
        "rules": [{
            "host": host,
            "http": { "paths": [{
                "path": "/",
                "pathType": "Prefix",
                "backend": { "service": { "name": ctx.name(), "port": { "number": 80 } } },
            }] },
        }],
    });
    if !ctx.terminal.spec.tls_secret.trim().is_empty() {
        spec["tls"] = json!([{ "hosts": [host], "secretName": ctx.terminal.spec.tls_secret }]);
    }
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "Ingress",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&trading_terminal_meta_labels(ctx)),
        },
        "spec": spec,
    })
}

fn trading_terminal_network_policies(ctx: &TradingTerminalCtx<'_>) -> Vec<Value> {
    let labels = trading_terminal_selector(ctx);
    let meta_labels = trading_terminal_meta_labels(ctx);
    let md_port = trading_terminal_upstream_port(
        &ctx.terminal.spec.md_upstream,
        default_trading_terminal_md_port(),
    );
    let desk_port = trading_terminal_upstream_port(
        &ctx.terminal.spec.desk_upstream,
        default_trading_terminal_desk_port(),
    );
    let policy = json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": ctx.name(),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "podSelector": { "matchLabels": labels_value(&labels) },
            "policyTypes": ["Ingress", "Egress"],
            "ingress": [{
                "from": [{ "namespaceSelector": { "matchLabels": { "matching.io/role": "gateway" } } }],
                "ports": [{ "protocol": "TCP", "port": ctx.terminal.spec.port }],
            }],
            "egress": [
                {
                    "to": [{ "namespaceSelector": { "matchLabels": { "kubernetes.io/metadata.name": "kube-system" } } }],
                    "ports": [
                        { "protocol": "UDP", "port": 53 },
                        { "protocol": "TCP", "port": 53 },
                    ],
                },
                {
                    "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-marketdata" } } }],
                    "ports": [{ "protocol": "TCP", "port": md_port }],
                },
                {
                    "to": [{ "podSelector": { "matchLabels": { "app.kubernetes.io/name": "match-order-system" } } }],
                    "ports": [{ "protocol": "TCP", "port": desk_port }],
                },
            ],
        },
    });
    // The operator-rendered market-data policy admits only gateway,
    // observability, control-plane and peer market-data namespaces.
    // NetworkPolicies are additive, so this supplementary rule unions the
    // terminal as one more ingress source for the service its `mdUpstream`
    // actually names (global-marketdata for the legacy profile, or a dedicated
    // perp feed).
    let md_service = trading_terminal_md_service(&ctx.terminal.spec.md_upstream);
    let marketdata_ingress = json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": format!("{}-marketdata-ingress", ctx.name()),
            "namespace": ctx.namespace,
            "labels": labels_value(&meta_labels),
        },
        "spec": {
            "podSelector": { "matchLabels": {
                "app.kubernetes.io/name": "match-marketdata",
                MARKET_DATA_LABEL: md_service,
            } },
            "policyTypes": ["Ingress"],
            "ingress": [{
                "from": [{ "podSelector": { "matchLabels": labels_value(&labels) } }],
                "ports": [{ "protocol": "TCP", "port": md_port }],
            }],
        },
    });
    vec![policy, marketdata_ingress]
}

fn default_trading_terminal_md_port() -> u16 {
    trading_terminal_upstream_port(&crate::model::default_trading_terminal_md_upstream(), 24804)
}

fn default_trading_terminal_desk_port() -> u16 {
    trading_terminal_upstream_port(
        &crate::model::default_trading_terminal_desk_upstream(),
        24300,
    )
}

/// Render one `TradingTerminal` as a stateless nginx Deployment/Service/PDB/HPA
/// with an Ingress and the two additive NetworkPolicies. The terminal is only a
/// client of the market-data WebSocket service and the order-system BFF: no
/// engine write route or order ticket is ever rendered here.
pub fn render_trading_terminal(
    catalog: &Catalog,
    name: &str,
    namespace: &str,
) -> Result<Vec<Value>, ApiError> {
    let terminal = catalog.trading_terminals.get(name).ok_or_else(|| {
        ApiError::not_found(
            "trading_terminal_not_found",
            format!("unknown trading terminal {name}"),
        )
    })?;
    let cell = catalog.cells.get(&terminal.spec.cell).ok_or_else(|| {
        market_data_error(
            "trading_terminal_cell",
            name,
            format!("cell {} is not registered", terminal.spec.cell),
        )
    })?;
    if terminal.spec.image.trim().is_empty() {
        return Err(market_data_error(
            "trading_terminal_image",
            name,
            "spec.image is required",
        ));
    }
    if terminal.spec.port == 0 {
        return Err(market_data_error(
            "trading_terminal_port",
            name,
            "spec.port must be greater than zero",
        ));
    }
    let namespace = if namespace.trim().is_empty() {
        if terminal.namespace.trim().is_empty() {
            cell.namespace.clone()
        } else {
            terminal.namespace.clone()
        }
    } else {
        namespace.trim().to_string()
    };
    let ctx = TradingTerminalCtx {
        terminal,
        cell,
        namespace,
    };
    // There is no config file to mount: the three upstreams are plain env vars
    // and the resolver script is inline, matching deploy/terminal.yaml. Emit a
    // ConfigMap only if a future spec adds data that needs one.
    let mut objects = Vec::new();
    objects.push(trading_terminal_deployment(&ctx));
    objects.push(trading_terminal_service(&ctx));
    objects.push(trading_terminal_pdb(&ctx));
    if !terminal.spec.paused {
        objects.push(trading_terminal_hpa(&ctx));
    }
    objects.push(trading_terminal_ingress(&ctx));
    objects.extend(trading_terminal_network_policies(&ctx));
    Ok(objects)
}

/// Whether a shard is safe to roll one pod at a time for the target image.
///
/// Same-version restarts are always safe. A different wire/snapshot version is stop-the-world
/// unless the target release declares mixed-version support.
pub fn rolling_upgrade_safe(shard: &SymbolShard, target_release: &crate::model::Release) -> bool {
    shard.spec.release.can_roll_to(target_release)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::demo_catalog;

    fn object<'a>(objects: &'a [Value], kind: &str) -> &'a Value {
        objects
            .iter()
            .find(|o| o["kind"] == kind)
            .unwrap_or_else(|| panic!("missing {kind}"))
    }

    fn demo_terminal(catalog: &mut Catalog, name: &str) -> TradingTerminal {
        use crate::model::{TradingTerminalSpec, TradingTerminalStatus};
        let terminal = TradingTerminal {
            name: name.to_string(),
            namespace: "match-eu-1".to_string(),
            spec: TradingTerminalSpec {
                cell: "eu-1".to_string(),
                image: "matchengine-trading-terminal:arm64-v5".to_string(),
                replicas: 1,
                autoscaling: Default::default(),
                port: 8080,
                ingress: String::new(),
                tls_secret: String::new(),
                md_upstream: crate::model::default_trading_terminal_md_upstream(),
                desk_upstream: crate::model::default_trading_terminal_desk_upstream(),
                dns_upstream: String::new(),
                resources: None,
                paused: false,
                previous_image: None,
            },
            status: TradingTerminalStatus::default(),
        };
        catalog
            .trading_terminals
            .insert(terminal.name.clone(), terminal.clone());
        terminal
    }

    #[test]
    fn trading_terminal_marketdata_policy_tracks_the_upstream_service() {
        let mut catalog = demo_catalog();
        demo_terminal(&mut catalog, "perp-terminal");
        catalog
            .trading_terminals
            .get_mut("perp-terminal")
            .expect("terminal")
            .spec
            .md_upstream =
            "http://perp-btcusdt-marketdata.match-eu-1.svc.cluster.local:24810".to_string();
        let objects = render_trading_terminal(&catalog, "perp-terminal", "").unwrap();
        let ingress = objects
            .iter()
            .find(|object| {
                object["kind"] == "NetworkPolicy"
                    && object["metadata"]["name"] == "perp-terminal-marketdata-ingress"
            })
            .expect("supplementary market-data policy");
        assert_eq!(
            ingress["spec"]["podSelector"]["matchLabels"][MARKET_DATA_LABEL],
            "perp-btcusdt-marketdata"
        );
        assert_eq!(ingress["spec"]["ingress"][0]["ports"][0]["port"], 24810);
    }

    #[test]
    fn trading_terminal_renders_a_frontend_only_workload_set() {
        let mut catalog = demo_catalog();
        demo_terminal(&mut catalog, "match-terminal");
        let objects = render_trading_terminal(&catalog, "match-terminal", "").unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "Deployment",
                "Service",
                "PodDisruptionBudget",
                "HorizontalPodAutoscaler",
                "Ingress",
                "NetworkPolicy",
                "NetworkPolicy"
            ]
        );
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["metadata"]["name"], "match-terminal");
        assert_eq!(
            deployment["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"],
            0
        );
        assert_eq!(
            deployment["spec"]["strategy"]["rollingUpdate"]["maxSurge"],
            1
        );
        assert!(deployment["spec"].get("replicas").is_none());
        let selector = &deployment["spec"]["selector"]["matchLabels"];
        assert_eq!(selector[TRADING_TERMINAL_LABEL], "match-terminal");
        assert!(
            selector.get("app.kubernetes.io/managed-by").is_none(),
            "managed-by must stay in metadata only: {selector:?}"
        );
        assert_eq!(
            deployment["metadata"]["labels"]["app.kubernetes.io/managed-by"],
            MANAGED_BY
        );
        let container = &deployment["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(container["image"], "matchengine-trading-terminal:arm64-v5");
        assert_eq!(container["ports"][0]["containerPort"], 8080);
        let env = container["env"].as_array().unwrap();
        let value = |name: &str| {
            env.iter()
                .find(|entry| entry["name"] == name)
                .map(|entry| entry["value"].as_str().unwrap())
                .unwrap_or_else(|| panic!("missing env {name}"))
        };
        assert_eq!(
            value("MD_UPSTREAM"),
            "http://global-marketdata.match-eu-1.svc.cluster.local:24804"
        );
        assert_eq!(
            value("DESK_UPSTREAM"),
            "http://orders.match-eu-1.svc.cluster.local:24300"
        );
        assert_eq!(value("DNS_UPSTREAM"), "");
        assert_eq!(container["command"][0], "/bin/sh");
        assert_eq!(container["command"][1], "-c");
        let args = container["args"][0].as_str().unwrap();
        assert!(args.contains("awk '/^nameserver /{print $2; exit}' /etc/resolv.conf"));
        assert!(args.contains("exec /docker-entrypoint.sh nginx -g 'daemon off;'"));
        let ingress = object(&objects, "Ingress");
        assert_eq!(ingress["spec"]["rules"][0]["host"], "terminal.eu-1");
        assert!(ingress["spec"].get("tls").is_none());
        let service = object(&objects, "Service");
        assert_eq!(service["spec"]["ports"][0]["port"], 80);
        assert_eq!(service["spec"]["ports"][0]["targetPort"], "http");
        let policies: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "NetworkPolicy")
            .collect();
        assert_eq!(policies.len(), 2);
        assert_eq!(policies[0]["spec"]["egress"][1]["ports"][0]["port"], 24804);
        assert_eq!(policies[0]["spec"]["egress"][2]["ports"][0]["port"], 24300);
        assert_eq!(policies[1]["spec"]["ingress"][0]["ports"][0]["port"], 24804);
        let rendered = serde_json::to_string(&objects).unwrap();
        assert!(
            !rendered.contains("/write"),
            "no engine write route: {rendered}"
        );
        assert!(!rendered.contains("/write_batch"));
        assert!(
            !rendered.contains("matchengine-raft"),
            "the terminal never runs the engine binary: {rendered}"
        );
    }

    #[test]
    fn paused_trading_terminal_scales_to_zero_and_uses_pinned_upstreams() {
        let mut catalog = demo_catalog();
        let mut terminal = demo_terminal(&mut catalog, "match-terminal");
        terminal.spec.paused = true;
        terminal.spec.ingress = "terminal.example.com.".to_string();
        terminal.spec.tls_secret = "terminal-tls".to_string();
        terminal.spec.dns_upstream = "10.0.0.10".to_string();
        terminal.spec.md_upstream = "http://md.svc.example:24900".to_string();
        catalog
            .trading_terminals
            .insert(terminal.name.clone(), terminal);
        let objects = render_trading_terminal(&catalog, "match-terminal", "").unwrap();
        assert!(
            !objects
                .iter()
                .any(|object| object["kind"] == "HorizontalPodAutoscaler")
        );
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["spec"]["replicas"], 0);
        let env = deployment["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap();
        let dns = env
            .iter()
            .find(|entry| entry["name"] == "DNS_UPSTREAM")
            .unwrap();
        assert_eq!(dns["value"], "10.0.0.10");
        let ingress = object(&objects, "Ingress");
        assert_eq!(ingress["spec"]["rules"][0]["host"], "terminal.example.com");
        assert_eq!(ingress["spec"]["tls"][0]["secretName"], "terminal-tls");
        let policies: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "NetworkPolicy")
            .collect();
        assert_eq!(policies[0]["spec"]["egress"][1]["ports"][0]["port"], 24900);
    }

    #[test]
    fn statefulset_template_records_release_annotations() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let annotations =
            &object(&objects, "StatefulSet")["spec"]["template"]["metadata"]["annotations"];
        assert_eq!(annotations["matching.io/release-wire"], "7");
        assert_eq!(annotations["matching.io/release-snapshot"], "11");
        assert_eq!(annotations["matching.io/release-mixed-safe"], "false");
    }

    #[test]
    fn reserved_shard_renders_without_a_statefulset() {
        for mode in [PackingMode::Containers, PackingMode::Supervisor] {
            let mut catalog = demo_catalog();
            catalog
                .shards
                .get_mut("fx-eu-02")
                .expect("reserved shard")
                .spec
                .packing
                .mode = mode;
            let objects = render_shard(&catalog, "fx-eu-02", &RenderOptions::default()).unwrap();
            let kinds: Vec<&str> = objects
                .iter()
                .map(|object| object["kind"].as_str().unwrap())
                .collect();
            assert_eq!(
                kinds,
                vec!["ConfigMap", "PodDisruptionBudget", "NetworkPolicy"],
                "reserved {mode:?} shard must not materialize workloads or services"
            );
            let config = object(&objects, "ConfigMap");
            let slots: Value =
                serde_json::from_str(config["data"]["slots.json"].as_str().unwrap()).unwrap();
            assert!(slots["processes"].as_array().unwrap().is_empty());
            let processes: Value =
                serde_json::from_str(config["data"]["processes.json"].as_str().unwrap()).unwrap();
            assert!(processes["processes"].as_array().unwrap().is_empty());
        }
    }

    #[test]
    fn all_disabled_supervisor_shard_renders_without_a_workload() {
        let mut catalog = demo_catalog();
        {
            let shard = catalog.shards.get_mut("fx-eu-01").expect("fx-eu-01");
            shard.spec.packing.mode = PackingMode::Supervisor;
        }
        for deployment in catalog.deployments.values_mut() {
            if deployment.spec.shard_ref == "fx-eu-01" {
                deployment.spec.desired_state = DeploymentState::Disabled;
            }
        }
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            vec!["ConfigMap", "PodDisruptionBudget", "NetworkPolicy"],
            "a supervisor shard with no active children must not keep idle pods/PVCs"
        );
        let processes: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["processes.json"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert!(processes["processes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn supervisor_shard_keeps_the_pod_template_when_a_process_is_added() {
        let mut catalog = demo_catalog();
        {
            let shard = catalog.shards.get_mut("fx-eu-02").expect("reserved shard");
            shard.spec.packing.mode = PackingMode::Supervisor;
        }
        // Reserved supervisor shard: no StatefulSet until the first process.
        let reserved = render_shard(&catalog, "fx-eu-02", &RenderOptions::default()).unwrap();
        assert!(
            !reserved
                .iter()
                .any(|object| object["kind"] == "StatefulSet" || object["kind"] == "Service")
        );
        let reserved_config = object(&reserved, "ConfigMap");
        let reserved_processes: Value = serde_json::from_str(
            reserved_config["data"]["processes.json"]
                .as_str()
                .expect("supervisor process list"),
        )
        .unwrap();
        assert!(
            reserved_processes["processes"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        fn add_symbol(
            catalog: &mut Catalog,
            name: &str,
            symbol_id: u32,
            slot: u16,
            http_port: u16,
        ) {
            let mut symbol = catalog.symbols.get("eurusd").expect("demo symbol").clone();
            symbol.name = name.to_string();
            symbol.spec.symbol_id = symbol_id;
            catalog.symbols.insert(symbol.name.clone(), symbol);
            let mut deployment = catalog
                .deployments
                .get("eurusd-g1")
                .expect("demo deployment")
                .clone();
            deployment.name = format!("{name}-g1");
            deployment.spec.symbol_ref = name.to_string();
            deployment.spec.shard_ref = "fx-eu-02".to_string();
            deployment.spec.placement = crate::model::Placement { slot, http_port };
            catalog
                .deployments
                .insert(deployment.name.clone(), deployment);
            let mut route = catalog.routes.get("eurusd").expect("demo route").clone();
            route.name = name.to_string();
            route.spec.symbol_ref = name.to_string();
            route.spec.active_deployment_ref = format!("{name}-g1");
            catalog.routes.insert(route.name.clone(), route);
        }
        add_symbol(&mut catalog, "sup1", 9, 0, 21041);
        let first = render_shard(&catalog, "fx-eu-02", &RenderOptions::default()).unwrap();
        let first_sts = object(&first, "StatefulSet");
        let first_template = first_sts["spec"]["template"].clone();
        assert_eq!(
            first_sts["spec"]["template"]["spec"]["containers"][0]["name"],
            "supervisor"
        );
        let args = first_sts["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--max-processes" && pair[1] == "4")
        );
        assert_eq!(
            first_sts["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"]["cpu"],
            "250m"
        );
        let first_processes: Value = serde_json::from_str(
            object(&first, "ConfigMap")["data"]["processes.json"]
                .as_str()
                .expect("supervisor process list"),
        )
        .unwrap();
        assert_eq!(first_processes["processes"].as_array().unwrap().len(), 1);
        assert_eq!(first_processes["processes"][0]["name"], "sup1");

        add_symbol(&mut catalog, "sup2", 10, 1, 21042);
        let after = render_shard(&catalog, "fx-eu-02", &RenderOptions::default()).unwrap();
        let after_sts = object(&after, "StatefulSet");
        assert_eq!(
            first_template, after_sts["spec"]["template"],
            "adding a process must not change the supervisor pod template"
        );
        let after_processes: Value = serde_json::from_str(
            object(&after, "ConfigMap")["data"]["processes.json"]
                .as_str()
                .expect("supervisor process list"),
        )
        .unwrap();
        assert_eq!(after_processes["processes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn supervisor_render_passes_isolation_and_log_flags() {
        let mut catalog = demo_catalog();
        {
            let shard = catalog.shards.get_mut("fx-eu-01").expect("packed shard");
            shard.spec.packing.mode = PackingMode::Supervisor;
            shard.spec.packing.cgroup_root = Some("/sys/fs/cgroup/match".to_string());
            shard.spec.packing.child_memory_max = Some("268435456".to_string());
            shard.spec.packing.child_cpu_max = Some("25000 100000".to_string());
            shard.spec.packing.log_dir = Some("/data/logs".to_string());
            shard.spec.packing.log_max_bytes = 1024;
            shard.spec.packing.log_max_files = 3;
        }
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let args = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        for pair in [
            ["--cgroup-root", "/sys/fs/cgroup/match"],
            ["--child-memory-max", "268435456"],
            ["--child-cpu-max", "25000 100000"],
            ["--log-dir", "/data/logs"],
            ["--log-max-bytes", "1024"],
            ["--log-max-files", "3"],
        ] {
            assert!(
                args.windows(2)
                    .any(|window| window[0] == pair[0] && window[1] == pair[1]),
                "missing {pair:?} in {args:?}"
            );
        }
        assert!(
            stateful_set["spec"]["volumeClaimTemplates"][0]["metadata"]
                .get("labels")
                .is_none(),
            "PVC labels are applied by the operator, not the immutable StatefulSet template"
        );
    }

    #[test]
    fn listing_toggle_keeps_the_shard_retention_arg_stable() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-01")
            .unwrap()
            .spec
            .packing
            .mode = PackingMode::Supervisor;
        let service: crate::model::OptionLedgerService = serde_json::from_value(json!({
            "name": "options-test",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "replicas": 1,
                "spotLedger": "ledger-ha",
                "listing": {
                    "enabled": false,
                    "dryRun": false,
                    "underlying": "qqq",
                    "placement": { "shard": "fx-eu-01" },
                    "retention": { "keepDataDays": 7 }
                }
            }
        }))
        .unwrap();
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service.clone());

        let before = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let before_sts = object(&before, "StatefulSet").clone();
        let args = before_sts["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--data-retention-days" && pair[1] == "7"),
            "{args:?}"
        );

        let mut enabled = service;
        enabled.spec.listing.as_mut().unwrap().enabled = true;
        catalog
            .option_ledger_services
            .insert(enabled.name.clone(), enabled);
        let after = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let after_sts = object(&after, "StatefulSet");
        assert_eq!(
            before_sts["spec"]["template"], after_sts["spec"]["template"],
            "toggling the listing planner must not roll the shard"
        );
    }

    #[test]
    fn migration_shadow_renders_with_a_distinct_raft_id_range() {
        let mut catalog = demo_catalog();
        let mut shadow = catalog.deployments["eurusd-g1"].clone();
        shadow.name = "eurusd-shadow".to_string();
        shadow.spec.shard_ref = "fx-eu-02".to_string();
        shadow.spec.placement = crate::model::Placement {
            slot: 0,
            http_port: 21041,
        };
        shadow.spec.raft_id_offset = 4;
        shadow.spec.desired_state = DeploymentState::Shadow;
        catalog.deployments.insert(shadow.name.clone(), shadow);

        let objects = render_shard(&catalog, "fx-eu-02", &RenderOptions::default()).unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let args = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| { pair[0] == "--id-offset" && pair[1] == "4" })
        );
        let processes: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["processes.json"]
                .as_str()
                .expect("supervisor process list"),
        )
        .unwrap();
        assert_eq!(processes["processes"][0]["raftIdOffset"], 4);
    }

    #[test]
    fn supervisor_shard_renders_a_stable_service_per_contract() {
        let mut catalog = demo_catalog();
        {
            let shard = catalog.shards.get_mut("fx-eu-01").expect("fx-eu-01");
            shard.spec.packing.mode = PackingMode::Supervisor;
        }
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        assert!(
            !objects.iter().any(|object| object["metadata"]["name"]
                .as_str()
                .is_some_and(|name| name.ends_with("-leader"))),
            "supervisor shards do not expose a single leader Service"
        );
        for (slot, http_port) in [(0u16, 21001u16), (1, 21002)] {
            let name = format!("fx-eu-01-slot-{slot}");
            let service = objects
                .iter()
                .find(|object| object["kind"] == "Service" && object["metadata"]["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(
                service["spec"]["selector"]["matching.io/cluster"],
                "fx-eu-01"
            );
            let ports = service["spec"]["ports"].as_array().unwrap();
            assert!(ports.iter().any(|port| {
                port["port"] == http_port && port["targetPort"] == format!("http-{slot}")
            }));
            assert!(ports.iter().any(|port| {
                port["port"] == http_port + 1000 && port["targetPort"] == format!("raft-{slot}")
            }));
        }
    }

    #[test]
    fn packed_shard_renders_the_expected_objects() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|o| o["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            vec![
                "ConfigMap",
                "Service",
                "Service",
                "PodDisruptionBudget",
                "NetworkPolicy",
                "StatefulSet",
            ]
        );
        let sts = object(&objects, "StatefulSet");
        let containers = sts["spec"]["template"]["spec"]["containers"]
            .as_array()
            .unwrap();
        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0]["name"], "eurusd");
        assert_eq!(containers[1]["name"], "gbpusd");
        assert_eq!(
            containers[0]["args"][2], "--id-offset",
            "migration targets use a distinct Raft ID range"
        );
        assert_eq!(containers[0]["args"][3], "0");
        assert_eq!(
            containers[0]["args"][5], "$(POD_FQDN):21001",
            "http address uses the stable pod DNS name"
        );
        assert_eq!(containers[1]["args"][5], "$(POD_FQDN):21002");
        assert_eq!(
            sts["spec"]["template"]["spec"]["automountServiceAccountToken"],
            false
        );
        assert!(
            sts["spec"]["template"]["spec"]
                .get("serviceAccountName")
                .is_none()
        );
        assert_eq!(
            sts["spec"]["template"]["spec"]["securityContext"]["runAsNonRoot"],
            true
        );
        assert_eq!(
            sts["spec"]["template"]["spec"]["securityContext"]["runAsUser"],
            10001
        );
        assert_eq!(sts["spec"]["template"]["spec"]["volumes"][0]["name"], "tmp");
        assert_eq!(sts["spec"]["updateStrategy"]["type"], "OnDelete");
        assert_eq!(sts["spec"]["podManagementPolicy"], "Parallel");
        assert_eq!(
            sts["spec"]["template"]["spec"]["affinity"]["podAntiAffinity"]
                ["requiredDuringSchedulingIgnoredDuringExecution"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            sts["spec"]["template"]["spec"]["topologySpreadConstraints"][0]["whenUnsatisfiable"]
                == "ScheduleAnyway"
        );
        assert_eq!(containers[0]["ports"][0]["containerPort"], 21001);
        assert_eq!(containers[0]["ports"][1]["containerPort"], 22001);
        assert_eq!(
            containers[0]["env"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == "RAFT_WAL_FSYNC_MS")
                .unwrap()["value"],
            "0"
        );
    }

    #[test]
    fn async_wal_sets_the_engine_env() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("packed shard")
            .spec
            .raft
            .async_wal = true;
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let env = stateful_set["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .expect("container env");
        let async_wal = env
            .iter()
            .find(|entry| entry["name"] == "MATCHENGINE_ASYNC_WAL")
            .expect("async WAL env");
        assert_eq!(async_wal["value"], "1");
        assert!(
            env.iter().all(|entry| entry["name"] != "RAFT_CORE_WORKERS"),
            "core workers stay unset by default"
        );
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("packed shard")
            .spec
            .raft
            .core_workers = 2;
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let env = stateful_set["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .expect("container env");
        let core_workers = env
            .iter()
            .find(|entry| entry["name"] == "RAFT_CORE_WORKERS")
            .expect("core workers env");
        assert_eq!(core_workers["value"], "2");
    }

    #[test]
    fn http_writes_false_sets_the_engine_guard() {
        let mut catalog = demo_catalog();
        catalog
            .shards
            .get_mut("fx-eu-01")
            .expect("packed shard")
            .spec
            .http_writes = false;
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let env = stateful_set["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .expect("container env");
        let guard = env
            .iter()
            .find(|entry| entry["name"] == "MATCHENGINE_HTTP_WRITES")
            .expect("http write guard");
        assert_eq!(guard["value"], "0");
    }

    #[test]
    fn market_data_registrations_publish_canonical_identity_and_precision() {
        let mut catalog = demo_catalog();
        demo_nats_groups_service(
            &mut catalog,
            "fx-marketdata",
            &[("fx-a", "eurusd"), ("fx-b", "gbpusd")],
        );
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let registrations: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "MarketDataRegistration")
            .collect();
        assert!(!registrations.is_empty());
        for registration in registrations {
            let spec = &registration["spec"];
            let symbol = spec["symbol"].as_str().unwrap();
            assert_eq!(spec["target_id"], symbol);
            assert_eq!(spec["market_data_symbol"], symbol);
            assert_eq!(spec["api_symbol"], symbol.to_ascii_uppercase());
            let configured = catalog.symbols.get(symbol).expect("configured symbol");
            assert_eq!(spec["price_tick"], configured.spec.price_tick);
            assert_eq!(spec["quantity_step"], configured.spec.base_lot);
            assert_eq!(spec["quote_decimals"], configured.spec.quote.decimals);
        }
    }

    #[test]
    fn pinned_workload_name_keeps_existing_kubernetes_names() {
        let mut catalog = demo_catalog();
        let mut shard = catalog.shards.remove("me-btcusdt").expect("shard");
        shard.name = "me-btcusdt-261225".to_string();
        shard.spec.workload_name = "me-btcusdt".to_string();
        catalog.shards.insert(shard.name.clone(), shard);
        // Catalog references must follow the rename; the workload name stays.
        for deployment in catalog.deployments.values_mut() {
            if deployment.spec.shard_ref == "me-btcusdt" {
                deployment.spec.shard_ref = "me-btcusdt-261225".to_string();
            }
        }
        let objects =
            render_shard(&catalog, "me-btcusdt-261225", &RenderOptions::default()).unwrap();
        let sts = object(&objects, "StatefulSet");
        assert_eq!(sts["metadata"]["name"], "me-btcusdt");
        assert_eq!(sts["spec"]["serviceName"], "me-btcusdt-headless");
        assert_eq!(
            sts["spec"]["template"]["metadata"]["labels"]["matching.io/shard"],
            "me-btcusdt"
        );
        let names: Vec<&str> = objects
            .iter()
            .filter_map(|o| o["metadata"]["name"].as_str())
            .collect();
        assert!(names.contains(&"me-btcusdt-headless"));
        assert!(names.contains(&"me-btcusdt-leader"));
        assert!(!names.iter().any(|name| name.contains("261225")));
        // The supervisor's ConfigMap identifies the workload it runs, matching
        // the StatefulSet and pod names.
        let config = object(&objects, "ConfigMap");
        let slots: Value = serde_json::from_str(
            config["data"]["slots.json"]
                .as_str()
                .expect("slots.json body"),
        )
        .unwrap();
        assert_eq!(slots["shard"], "me-btcusdt");
    }

    #[test]
    fn dedicated_shard_gets_a_leader_service() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "me-btcusdt", &RenderOptions::default()).unwrap();
        let services: Vec<&Value> = objects.iter().filter(|o| o["kind"] == "Service").collect();
        assert_eq!(services.len(), 3);
        assert!(
            services
                .iter()
                .any(|s| s["metadata"]["name"] == "me-btcusdt-leader")
        );
        let sts = object(&objects, "StatefulSet");
        assert_eq!(sts["spec"]["replicas"], 4);
    }

    #[test]
    fn headless_service_publishes_peers_before_ready() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let headless = objects
            .iter()
            .find(|o| o["metadata"]["name"] == "fx-eu-01-headless")
            .unwrap();
        assert_eq!(headless["spec"]["clusterIP"], "None");
        assert_eq!(headless["spec"]["publishNotReadyAddresses"], true);
        assert_eq!(headless["spec"]["ports"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn service_ports_only_use_kubernetes_fields() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        for service in objects.iter().filter(|object| object["kind"] == "Service") {
            for port in service["spec"]["ports"].as_array().unwrap() {
                for key in port.as_object().unwrap().keys() {
                    assert!(
                        matches!(
                            key.as_str(),
                            "name"
                                | "port"
                                | "targetPort"
                                | "protocol"
                                | "appProtocol"
                                | "nodePort"
                        ),
                        "unexpected ServicePort field {key}"
                    );
                }
            }
        }
    }

    #[test]
    fn pdb_tolerates_one_voter() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        assert_eq!(
            object(&objects, "PodDisruptionBudget")["spec"]["minAvailable"],
            3
        );
    }

    #[test]
    fn network_policy_uses_the_documented_ranges() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let policy = object(&objects, "NetworkPolicy");
        assert_eq!(policy["spec"]["ingress"][0]["ports"][0]["port"], 22001);
        assert_eq!(policy["spec"]["ingress"][0]["ports"][0]["endPort"], 22020);
        assert_eq!(policy["spec"]["ingress"][1]["ports"][0]["port"], 21001);
        assert_eq!(policy["spec"]["egress"][1]["ports"][0]["port"], 443);
        assert_eq!(
            policy["spec"]["egress"][2]["to"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"],
            "kube-system"
        );
        // The engine console's cluster view probes peers over HTTP.
        assert_eq!(policy["spec"]["ingress"][2]["ports"][0]["port"], 21001);
        assert_eq!(policy["spec"]["ingress"][2]["ports"][0]["endPort"], 21020);
        assert_eq!(policy["spec"]["egress"][3]["ports"][0]["port"], 21001);
        assert_eq!(policy["spec"]["egress"][3]["ports"][0]["endPort"], 21020);
        // Migration peers in the same cell may reach each other across shards.
        let cluster_id = catalog.cells["eu-1"].spec.cluster_id.as_str();
        assert_eq!(
            policy["spec"]["ingress"][3]["from"][0]["podSelector"]["matchLabels"]
                ["matching.io/cluster-id"]
                .as_str(),
            Some(cluster_id)
        );
        assert!(policy["spec"]["ingress"][3].get("ports").is_none());
        assert!(policy["spec"]["egress"][4].get("ports").is_none());
        // The order BFF reaches MatchEngineApi over the gRPC listener, and the
        // ledger ingestor/dispatcher reach the same listener for events and
        // recovered order writes.
        assert_eq!(policy["spec"]["ingress"][4]["ports"][1]["port"], 22001);
        assert_eq!(policy["spec"]["ingress"][4]["ports"][1]["endPort"], 22020);
        assert_eq!(
            policy["spec"]["ingress"][5]["from"][0]["podSelector"]["matchLabels"]
                ["app.kubernetes.io/name"]
                .as_str(),
            Some("match-ledger")
        );
        assert_eq!(policy["spec"]["ingress"][5]["ports"][0]["port"], 22001);
        assert_eq!(
            policy["spec"]["ingress"][6]["from"][0]["podSelector"]["matchLabels"]
                ["app.kubernetes.io/name"]
                .as_str(),
            Some("match-perp-ledger")
        );
        assert_eq!(policy["spec"]["ingress"][6]["ports"][0]["port"], 22001);
        assert_eq!(
            policy["spec"]["ingress"][7]["from"][0]["podSelector"]["matchLabels"]
                ["app.kubernetes.io/name"]
                .as_str(),
            Some("match-options-ledger")
        );
        assert_eq!(policy["spec"]["ingress"][7]["ports"][0]["port"], 22001);
        assert_eq!(
            policy["spec"]["ingress"][8]["from"][0]["podSelector"]["matchLabels"]
                ["app.kubernetes.io/name"]
                .as_str(),
            Some("match-delivery-ledger")
        );
        assert_eq!(policy["spec"]["ingress"][8]["ports"][0]["port"], 22001);
        assert_eq!(policy["spec"]["ingress"][8]["ports"][0]["endPort"], 22020);
        assert_eq!(
            policy["spec"]["ingress"][9]["from"][0]["namespaceSelector"]["matchLabels"]
                ["matching.io/role"]
                .as_str(),
            Some("control-plane")
        );
        assert_eq!(policy["spec"]["ingress"][9]["ports"][0]["port"], 9090);
    }

    #[test]
    fn local_profile_relaxes_scheduling_and_storage() {
        let catalog = demo_catalog();
        let opts = RenderOptions {
            profile: Profile::Local,
            storage_class: Some("local-path".to_string()),
            ..Default::default()
        };
        let objects = render_shard(&catalog, "fx-eu-01", &opts).unwrap();
        let sts = object(&objects, "StatefulSet");
        let pod = &sts["spec"]["template"]["spec"];
        assert!(
            pod["affinity"]["podAntiAffinity"]
                .get("requiredDuringSchedulingIgnoredDuringExecution")
                .is_none()
        );
        assert!(pod.get("topologySpreadConstraints").is_none());
        assert_eq!(
            sts["spec"]["volumeClaimTemplates"][0]["spec"]["storageClassName"],
            "local-path"
        );
    }

    #[test]
    fn ledger_voter_resources_enforce_memory_floor_and_escalation() {
        let low = Resources::new("50m", "96Mi", "500m", "384Mi");
        let normalized = normalize_ledger_voter_resources(Some(&low));
        assert_eq!(normalized.requests.memory, "256Mi");
        assert_eq!(normalized.limits.memory, "1Gi");
        assert_eq!(normalized.requests.cpu, "50m");
        assert_eq!(normalized.limits.cpu, "500m");

        let healthy = Resources::new("50m", "512Mi", "500m", "2Gi");
        let normalized = normalize_ledger_voter_resources(Some(&healthy));
        assert_eq!(normalized.requests.memory, "512Mi");
        assert_eq!(normalized.limits.memory, "2Gi");

        let escalated = escalate_ledger_voter_memory(&normalized, 2 * 1024 * 1024 * 1024)
            .expect("OOM under 2Gi escalates");
        assert_eq!(escalated.requests.memory, "1Gi");
        assert_eq!(escalated.limits.memory, "4Gi");
        // The template already requested more than the old pod had: let the
        // normal rollout replace it instead of escalating twice.
        assert!(
            escalate_ledger_voter_memory(&normalized, 384 * 1024 * 1024).is_none(),
            "a pending resource rollout must not double-escalate"
        );
        let ceiling = Resources::new("50m", "2Gi", "500m", "8Gi");
        assert!(
            escalate_ledger_voter_memory(&ceiling, 8 * 1024 * 1024 * 1024).is_none(),
            "escalation stops at the ceiling"
        );
    }

    #[test]
    fn render_refuses_invalid_placement() {
        let mut catalog = demo_catalog();
        let deployment = catalog
            .deployments
            .get_mut("gbpusd-g1")
            .expect("demo deployment");
        deployment.spec.placement.http_port = 21009;
        let error = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            error.issues.iter().any(|i| i.code == "port_convention"),
            "{:?}",
            error.issues
        );
    }

    #[test]
    fn rolling_upgrade_safety_follows_wire_versions() {
        let catalog = demo_catalog();
        let shard = catalog.shards.get("fx-eu-01").unwrap();
        let same = crate::model::Release::default();
        assert!(rolling_upgrade_safe(shard, &same));
        let mut next = same.clone();
        next.wire_version += 1;
        assert!(!rolling_upgrade_safe(shard, &next));
        next.mixed_version_safe = true;
        assert!(rolling_upgrade_safe(shard, &next));
    }

    #[test]
    fn list_wrapper_is_kubectl_friendly() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let list = as_list(objects);
        assert_eq!(list["kind"], "List");
        assert_eq!(list["items"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn config_map_is_a_derived_cache() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let config = object(&objects, "ConfigMap");
        let slots: Value =
            serde_json::from_str(config["data"]["slots.json"].as_str().unwrap()).unwrap();
        assert_eq!(slots["processes"][0]["name"], "eurusd");
        assert_eq!(slots["processes"][0]["raftPort"], 22001);
        assert_eq!(slots["processes"][1]["deploymentRef"], "gbpusd-g1");
    }

    fn demo_market_data(catalog: &mut Catalog, name: &str) -> crate::model::MarketDataService {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataWebSocket,
        };
        let service = MarketDataService {
            name: name.to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "btc".to_string(),
                    symbols: vec!["btcusdt".to_string()],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport {
                    channel: Some(
                        "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1".to_string(),
                    ),
                    ..Default::default()
                },
                websocket: MarketDataWebSocket {
                    port: 24800,
                    max_connections: 4096,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(name.to_string(), service.clone());
        service
    }

    fn demo_nats_market_data(catalog: &mut Catalog, name: &str) -> crate::model::MarketDataService {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataWebSocket,
        };
        let service = MarketDataService {
            name: name.to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![MarketDataFeedGroup {
                    name: "btc".to_string(),
                    symbols: vec!["btcusdt".to_string()],
                    stream_base: 2001,
                    channel: None,
                }],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport {
                    mode: MarketDataTransportMode::Nats,
                    nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
                    ..Default::default()
                },
                websocket: MarketDataWebSocket {
                    port: 24800,
                    max_connections: 4096,
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(name.to_string(), service.clone());
        service
    }

    fn demo_nats_groups_service(
        catalog: &mut Catalog,
        name: &str,
        groups: &[(&str, &str)],
    ) -> crate::model::MarketDataService {
        use crate::model::MarketDataFeedGroup;
        let mut service = demo_nats_market_data(catalog, name);
        service.spec.feed_groups = groups
            .iter()
            .map(|(group, symbol)| MarketDataFeedGroup {
                name: (*group).to_string(),
                symbols: vec![(*symbol).to_string()],
                stream_base: 2001,
                channel: None,
            })
            .collect();
        catalog
            .market_data_services
            .insert(name.to_string(), service.clone());
        service
    }

    fn deployment_args(objects: &[Value]) -> Vec<String> {
        object(objects, "Deployment")["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn stopped_symbol_leaves_the_market_data_feed() {
        let mut catalog = demo_catalog();
        demo_nats_groups_service(
            &mut catalog,
            "fx-marketdata",
            &[("fx-a", "gbpusd"), ("eurusd", "eurusd")],
        );
        catalog
            .deployments
            .get_mut("eurusd-g1")
            .unwrap()
            .spec
            .desired_state = DeploymentState::Disabled;

        let objects = render_market_data_service(&catalog, "fx-marketdata", None).unwrap();
        let args = deployment_args(&objects);
        assert!(args.iter().any(|arg| arg == "gbpusd:2:GBP:USD"), "{args:?}");
        assert!(
            !args.iter().any(|arg| arg.starts_with("eurusd:")),
            "{args:?}"
        );
        assert!(args.iter().any(|arg| arg == "md.eu-1.fx-a"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "md.eu-1.eurusd"), "{args:?}");

        let config = object(&objects, "ConfigMap");
        let config: Value =
            serde_json::from_str(config["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        let eurusd = config["feedGroups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["name"] == "eurusd")
            .unwrap();
        assert!(
            eurusd["symbols"].as_array().unwrap().is_empty(),
            "{eurusd:?}"
        );
    }

    #[test]
    fn all_stopped_symbols_scale_market_data_to_zero() {
        let mut catalog = demo_catalog();
        demo_nats_groups_service(
            &mut catalog,
            "fx-marketdata",
            &[("fx-a", "gbpusd"), ("eurusd", "eurusd")],
        );
        for deployment in catalog.deployments.values_mut() {
            deployment.spec.desired_state = DeploymentState::Disabled;
        }

        let objects = render_market_data_service(&catalog, "fx-marketdata", None).unwrap();
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["spec"]["replicas"], 0);
        let args = deployment_args(&objects);
        assert!(!args.iter().any(|arg| arg == "--symbol"), "{args:?}");
        assert!(
            !objects
                .iter()
                .any(|object| object["kind"] == "HorizontalPodAutoscaler"),
            "an HPA would scale a zero-symbol service back up"
        );
    }

    #[test]
    fn nats_market_data_service_renders_a_nats_source() {
        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        let objects =
            render_market_data_service(&catalog, "btc-marketdata", Some("match-eu-1")).unwrap();
        let deployment = object(&objects, "Deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--nats-url"), "{args:?}");
        assert!(
            args.contains(&"nats://nats.match-eu-1.svc.cluster.local:4222"),
            "{args:?}"
        );
        assert!(args.contains(&"--nats-subject-prefix"), "{args:?}");
        assert!(args.contains(&"md.eu-1.btc"), "{args:?}");
        assert!(args.contains(&"--nats-stream-base"), "{args:?}");
        assert!(!args.contains(&"--aeron-channel"), "{args:?}");
        assert!(!args.contains(&"--aeron-embedded-driver"), "{args:?}");
        let policy = object(&objects, "NetworkPolicy");
        let nats_rule = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| {
                rule["ports"].as_array().is_some_and(|ports| {
                    ports
                        .iter()
                        .any(|port| port["protocol"] == "TCP" && port["port"] == 4222)
                })
            })
            .expect("NATS egress rule");
        assert_eq!(
            nats_rule["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
            "nats"
        );
        assert!(
            nats_rule["to"][0]["ipBlock"].is_null(),
            "NATS egress must not be open to 0.0.0.0/0: {nats_rule:?}"
        );
        assert!(
            !policy["spec"]["egress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| port["protocol"] == "UDP" && port["port"] == 24001))),
            "{policy:?}"
        );
    }

    #[test]
    fn operator_rbac_can_create_history_spool_pvcs() {
        use serde::Deserialize;
        let docs: Vec<serde_yaml::Value> =
            serde_yaml::Deserializer::from_str(include_str!("../deploy/rbac.yaml"))
                .map(|doc| serde_yaml::Value::deserialize(doc).unwrap())
                .collect();
        let role = docs
            .iter()
            .find(|object| {
                object["kind"] == "ClusterRole" && object["metadata"]["name"] == "match-operator"
            })
            .expect("match-operator ClusterRole");
        let rules = role["rules"].as_sequence().expect("rules");
        let pvc_rule = rules
            .iter()
            .find(|rule| {
                rule["resources"].as_sequence().is_some_and(|resources| {
                    resources
                        .iter()
                        .any(|resource| resource == "persistentvolumeclaims")
                })
            })
            .expect("PVC rule");
        let verbs: Vec<&str> = pvc_rule["verbs"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|verb| verb.as_str().unwrap())
            .collect();
        for verb in [
            "get", "list", "watch", "create", "update", "patch", "delete",
        ] {
            assert!(verbs.contains(&verb), "PVC verbs missing {verb}: {verbs:?}");
        }
        let crd_rule = rules
            .iter()
            .find(|rule| {
                rule["resources"].as_sequence().is_some_and(|resources| {
                    resources
                        .iter()
                        .any(|resource| resource == "tradingterminals")
                })
            })
            .expect("tradingterminals rule");
        let crd_verbs: Vec<&str> = crd_rule["verbs"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|verb| verb.as_str().unwrap())
            .collect();
        for verb in ["get", "list", "watch", "patch", "update"] {
            assert!(
                crd_verbs.contains(&verb),
                "tradingterminals verbs missing {verb}: {crd_verbs:?}"
            );
        }
    }

    #[test]
    fn history_service_renders_tdengine_args() {
        use crate::model::MarketDataHistory;
        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .history = Some(MarketDataHistory {
            url: "http://tdengine.match-eu-1.svc.cluster.local:6041".to_string(),
            read_only: false,
            database: "market_bars".to_string(),
            vgroups: 3,
            replica: 3,
            keep_days: 730,
            auto_create: false,
            seal_lag_ms: 1_500,
            lease_api_cidr: Some("10.0.0.0/8".to_string()),
            lease_api_ports: Some(vec![443, 6443]),
            lease_prefix: Some("historical-bars".to_string()),
            spool_claim_name: None,
        });
        let objects =
            render_market_data_service(&catalog, "btc-marketdata", Some("match-eu-1")).unwrap();
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["spec"]["replicas"], 1, "one TDengine writer");
        assert_eq!(
            deployment["spec"]["strategy"]["type"], "Recreate",
            "no rolling overlap between writers"
        );
        let hpa = object(&objects, "HorizontalPodAutoscaler");
        assert_eq!(hpa["spec"]["minReplicas"], 1);
        assert_eq!(hpa["spec"]["maxReplicas"], 1);
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--history"), "{args:?}");
        assert!(!args.contains(&"--history-read-only"), "{args:?}");
        assert!(
            args.contains(&"http://tdengine.match-eu-1.svc.cluster.local:6041"),
            "{args:?}"
        );
        assert!(args.contains(&"market_bars"), "{args:?}");
        assert!(args.contains(&"1500"), "{args:?}");
        for expected in [
            "--tdengine-vgroups",
            "3",
            "--tdengine-replica",
            "3",
            "--tdengine-keep-days",
            "730",
            "--tdengine-auto-create",
            "false",
        ] {
            assert!(args.contains(&expected), "missing {expected}: {args:?}");
        }
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["labels"]["matching.io/role"],
            "market-data"
        );
        let policy = object(&objects, "NetworkPolicy");
        let tdengine_rule = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule["ports"] == serde_json::json!([{"protocol": "TCP", "port": 6041}]))
            .expect("TDengine egress rule");
        assert!(
            tdengine_rule["to"]
                .as_array()
                .unwrap()
                .iter()
                .any(|peer| peer["podSelector"]["matchLabels"]["app"] == "tdengine"),
            "lab TDengine Deployment must match: {tdengine_rule}"
        );
        assert!(
            tdengine_rule["to"].as_array().unwrap().iter().any(
                |peer| peer["podSelector"]["matchLabels"]["matching.io/role"]
                    == "market-data-history"
            ),
            "HA TDengine StatefulSet must match: {tdengine_rule}"
        );
        let lease_rule = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| {
                rule["to"].as_array().is_some_and(|to| {
                    to.iter()
                        .any(|peer| peer["ipBlock"]["cidr"] == "10.0.0.0/8")
                })
            })
            .expect("Lease API egress rule");
        assert_eq!(
            lease_rule["ports"],
            serde_json::json!([
                {"protocol": "TCP", "port": 443},
                {"protocol": "TCP", "port": 6443}
            ])
        );
        let pod = &deployment["spec"]["template"]["spec"];
        let spool_mount = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mount| mount["mountPath"] == "/tmp")
            .expect("writer spool mount");
        assert_eq!(spool_mount["name"], "history-spool");
        assert!(spool_mount["emptyDir"].is_null());
        let spool_volume = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|volume| volume["name"] == "history-spool")
            .expect("writer spool volume");
        assert_eq!(
            spool_volume["persistentVolumeClaim"]["claimName"],
            "btc-marketdata-history-spool"
        );
        assert!(spool_volume["emptyDir"].is_null());
        let pvc = object(&objects, "PersistentVolumeClaim");
        assert_eq!(pvc["spec"]["resources"]["requests"]["storage"], "1Gi");
        assert_eq!(pvc["spec"]["accessModes"][0], "ReadWriteOnce");
        assert!(pvc["spec"]["storageClassName"].is_null());
        let policy = object(&objects, "NetworkPolicy");
        let allowed = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["ports"].as_array().is_some_and(|ports| {
                    ports
                        .iter()
                        .any(|port| port["port"] == 6041 && port["protocol"] == "TCP")
                })
            });
        assert!(allowed, "history needs an egress rule to taosAdapter:6041");
    }

    #[test]
    fn history_read_only_renders_the_flag() {
        use crate::model::MarketDataHistory;

        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .history = Some(MarketDataHistory {
            url: "http://tdengine.match-eu-1.svc.cluster.local:6041".to_string(),
            read_only: true,
            database: "market_bars".to_string(),
            seal_lag_ms: 1_500,
            lease_prefix: None,
            ..Default::default()
        });
        let objects =
            render_market_data_service(&catalog, "btc-marketdata", Some("match-eu-1")).unwrap();
        let deployment = object(&objects, "Deployment");
        assert_eq!(
            deployment["spec"]["strategy"]["type"], "RollingUpdate",
            "read-only history keeps the fan-out rollout"
        );
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--history"), "{args:?}");
        assert!(args.contains(&"--history-read-only"), "{args:?}");
        let pod = &deployment["spec"]["template"]["spec"];
        let spool_mount = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mount| mount["mountPath"] == "/tmp")
            .expect("reader tmp mount");
        assert_eq!(spool_mount["name"], "tmp");
        assert!(
            pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|volume| volume["name"] != "history-spool")
        );
        assert!(
            !objects
                .iter()
                .any(|object| object["kind"] == "PersistentVolumeClaim")
        );
    }

    #[test]
    fn history_lease_prefix_renders_a_per_writer_token() {
        use crate::model::MarketDataHistory;

        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .history = Some(MarketDataHistory {
            url: "http://tdengine.match-eu-1.svc.cluster.local:6041".to_string(),
            read_only: false,
            database: "market_bars".to_string(),
            seal_lag_ms: 1_500,
            lease_prefix: Some("historical-bars".to_string()),
            ..Default::default()
        });
        let objects =
            render_market_data_service(&catalog, "btc-marketdata", Some("match-eu-1")).unwrap();
        let deployment = object(&objects, "Deployment");
        let pod = &deployment["spec"]["template"]["spec"];
        assert_eq!(pod["automountServiceAccountToken"], json!(true));
        assert_eq!(pod["serviceAccountName"], json!("match-marketdata"));
        let args: Vec<&str> = pod["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--history-lease-prefix"), "{args:?}");
        assert!(args.contains(&"historical-bars"), "{args:?}");
        let policy = object(&objects, "NetworkPolicy");
        let api_egress = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["to"][0]["ipBlock"]["cidr"] == "0.0.0.0/0" && rule["ports"].is_null());
        assert!(
            api_egress,
            "Lease writers need the lab fallback when leaseApiPorts is unset"
        );
    }

    #[test]
    fn nats_services_subscribe_to_the_canonical_engine_subject() {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataWebSocket,
        };
        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        // A larger global service uses a different local group name. It must
        // still subscribe to the shard-local service's canonical subject.
        catalog.market_data_services.insert(
            "global-marketdata".to_string(),
            MarketDataService {
                name: "global-marketdata".to_string(),
                namespace: "match-eu-1".to_string(),
                spec: MarketDataServiceSpec {
                    history: None,
                    mark_sources: Vec::new(),
                    options_mark: None,
                    discovery: Default::default(),
                    cell: "eu-1".to_string(),
                    symbols: Vec::new(),
                    feed_groups: vec![MarketDataFeedGroup {
                        name: "global-btc".to_string(),
                        symbols: vec!["btcusdt".to_string()],
                        stream_base: 2001,
                        channel: None,
                    }],
                    image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                    release: Default::default(),
                    replicas: 1,
                    transport: MarketDataTransport {
                        mode: MarketDataTransportMode::Nats,
                        nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
                        ..Default::default()
                    },
                    websocket: MarketDataWebSocket {
                        port: 24801,
                        ..Default::default()
                    },
                    autoscaling: Default::default(),
                    resources: None,
                    paused: false,
                },
                status: Default::default(),
            },
        );
        let objects =
            render_market_data_service(&catalog, "global-marketdata", Some("match-eu-1")).unwrap();
        let args: Vec<&str> = objects
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .unwrap()["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"md.eu-1.btc"), "{args:?}");
        assert!(!args.contains(&"md.eu-1.global-btc"), "{args:?}");
    }

    #[test]
    fn engine_container_publishes_to_nats() {
        let mut catalog = demo_catalog();
        demo_nats_market_data(&mut catalog, "btc-marketdata");
        let objects = render_shard(
            &catalog,
            "me-btcusdt",
            &RenderOptions {
                namespace: Some("match-eu-1".to_string()),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let pod = &stateful_set["spec"]["template"]["spec"];
        let container = &pod["containers"][0];
        let args: Vec<&str> = container["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--market-data-nats-url"), "{args:?}");
        assert!(
            args.contains(&"nats://nats.match-eu-1.svc.cluster.local:4222"),
            "{args:?}"
        );
        assert!(
            args.contains(&"--market-data-nats-subject-prefix"),
            "{args:?}"
        );
        assert!(args.contains(&"md.eu-1.btc"), "{args:?}");
        assert!(args.contains(&"--market-data-nats-stream-base"), "{args:?}");
        assert!(!args.contains(&"--market-data-aeron-channel"), "{args:?}");
        assert!(
            !pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|volume| volume["name"] == "aeron"),
            "{pod:?}"
        );
        let policy = object(&objects, "NetworkPolicy");
        assert!(
            policy["spec"]["egress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| { port["protocol"] == "TCP" && port["port"] == 4222 }))),
            "{policy:?}"
        );
    }

    #[test]
    fn order_system_requires_ledger_on_every_target() {
        use crate::model::{OrderSystem, OrderSystemSpec, OrderSystemTarget};
        let mut catalog = demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:test".to_string(),
                replicas: 1,
                autoscaling: Default::default(),
                port: 24300,
                require_ledger: true,
                targets: vec![OrderSystemTarget {
                    symbol: "gbpusd".to_string(),
                    label: "GBP/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![crate::model::OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 9,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let error = render_order_system(&catalog, "orders", None).unwrap_err();
        assert!(
            error.code == "order_system_ledger_required"
                || error
                    .issues
                    .iter()
                    .any(|issue| issue.code == "order_system_ledger_required"),
            "{error:?}"
        );
    }

    #[test]
    fn order_system_renders_delivery_discovery_targets_and_drops_retired_binding() {
        use crate::model::OrderSystem;
        let mut catalog = delivery_catalog();
        let system: OrderSystem = serde_json::from_value(serde_json::json!({
            "name": "delivery-orders",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-order-system:test",
                "port": 24300,
                "shards": [{ "name": "users", "userIdMin": 0, "userIdMax": 999 }],
                "deliveryDiscovery": [{ "ledgerService": "delivery-btc" }]
            }
        }))
        .unwrap();
        catalog
            .order_systems
            .insert(system.name.clone(), system.clone());
        let objects = render_order_system(&catalog, "delivery-orders", None).unwrap();
        let targets = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == "delivery-orders-delivery-targets"
            })
            .and_then(|object| object["data"]["delivery-targets.json"].as_str())
            .expect("delivery targets ConfigMap");
        let targets: Value = serde_json::from_str(targets).unwrap();
        let rows = targets["targets"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| {
            row["product"] == "delivery"
                && row["deliveryContract"] == 1
                && row["deliveryLedgerAddr"] == "delivery-btc.match-eu-1.svc.cluster.local:7500"
                && row["deliveryMarkAddr"]
                    == "http://delivery-btc-mark.match-eu-1.svc.cluster.local:7505"
                && row["priceTick"] == "0.1"
        }));
        let deployment = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment" && object["metadata"]["name"] == "delivery-orders"
            })
            .unwrap();
        let args = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--delivery-targets"
                && pair[1] == "/etc/order-system-delivery/delivery-targets.json"
        }));
        let summary = order_system_delivery_discovery_summary(&catalog, &system).unwrap();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0]["ledgerService"], "delivery-btc");
        assert_eq!(summary[0]["contractCount"], 2);

        // Removing a contract binding removes its discovered target on the
        // next render while leaving the other contract intact.
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .contracts
            .retain(|contract| contract.contract != 1);
        let objects = render_order_system(&catalog, "delivery-orders", None).unwrap();
        let targets = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == "delivery-orders-delivery-targets"
            })
            .and_then(|object| object["data"]["delivery-targets.json"].as_str())
            .expect("delivery targets ConfigMap");
        let targets: Value = serde_json::from_str(targets).unwrap();
        let rows = targets["targets"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["deliveryContract"], 2);
    }

    #[test]
    fn order_system_renders_an_options_ledger_target() {
        let catalog = demo_catalog();
        let system: crate::model::OrderSystem = serde_json::from_value(json!({
            "name": "orders",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-order-system:test",
                "port": 24300,
                "requireLedger": true,
                "targets": [{
                    "symbol": "eurusd",
                    "label": "QQQ Options",
                    "product": "options",
                    "optionsLedgerAddr": "options-qqq.match-eu-1.svc.cluster.local:7400",
                    "optionsContract": 1,
                    "optionsTarget": 31,
                    "optionsUnderlying": "QQQ"
                }],
                "shards": [{"name": "users-0", "userIdMin": 0, "userIdMax": 9}]
            }
        }))
        .unwrap();
        let mut catalog = catalog;
        catalog
            .order_systems
            .insert(system.name.clone(), system.clone());
        let objects = render_order_system(&catalog, "orders", None).unwrap();
        let config = objects
            .iter()
            .find(|object| object["kind"] == "ConfigMap")
            .and_then(|object| object["data"]["targets.json"].as_str())
            .expect("targets.json");
        let value: Value = serde_json::from_str(config).unwrap();
        let target = &value["targets"][0];
        assert_eq!(target["product"], "options");
        assert_eq!(
            target["optionsLedgerAddr"],
            "options-qqq.match-eu-1.svc.cluster.local:7400"
        );
        assert_eq!(target["optionsContract"], 1);
        assert_eq!(target["optionsTarget"], 31);
        assert_eq!(target["optionsUnderlying"], "QQQ");
        assert!(target.get("ledgerAddr").is_none());
    }

    #[test]
    fn order_system_renders_a_perpetual_ledger_target() {
        use crate::model::{
            OrderSystem, OrderSystemProduct, OrderSystemShard, OrderSystemSpec, OrderSystemTarget,
        };
        let mut catalog = demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:test".to_string(),
                replicas: 1,
                autoscaling: Default::default(),
                port: 24300,
                require_ledger: true,
                targets: vec![OrderSystemTarget {
                    symbol: "btcusdt".to_string(),
                    label: "BTC/USDT Perp".to_string(),
                    product: OrderSystemProduct::Perpetual,
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: Some(
                        "perp-ledger.match-eu-1.svc.cluster.local:7200".to_string(),
                    ),
                    perp_instrument: Some(7),
                    perp_target: Some(3),
                    perp_mark_addr: Some(
                        "perp-btcusdt-mark.match-eu-1.svc.cluster.local:7300".to_string(),
                    ),
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 9,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let objects = render_order_system(&catalog, "orders", None).unwrap();
        let config = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["data"].get("targets.json").is_some()
            })
            .expect("targets ConfigMap");
        let targets: Value =
            serde_json::from_str(config["data"]["targets.json"].as_str().unwrap()).unwrap();
        let target = targets["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["id"] == "btcusdt")
            .expect("perp target");
        assert_eq!(target["product"], "perpetual");
        assert_eq!(
            target["perpLedgerAddr"],
            "perp-ledger.match-eu-1.svc.cluster.local:7200"
        );
        assert_eq!(target["perpInstrument"], 7);
        assert_eq!(target["perpTarget"], 3);
        assert_eq!(
            target["perpMarkAddr"],
            "perp-btcusdt-mark.match-eu-1.svc.cluster.local:7300"
        );
        assert!(target.get("ledgerAddr").is_none());
    }

    #[test]
    fn order_system_rejects_a_disabled_engine_target() {
        use crate::model::{DeploymentState, OrderSystem, OrderSystemSpec, OrderSystemTarget};
        let mut catalog = demo_catalog();
        catalog
            .deployments
            .get_mut("eurusd-g1")
            .expect("eurusd deployment")
            .spec
            .desired_state = DeploymentState::Disabled;
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:test".to_string(),
                replicas: 1,
                autoscaling: Default::default(),
                port: 24300,
                require_ledger: false,
                targets: vec![OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![crate::model::OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 9,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let error = render_order_system(&catalog, "orders", None).unwrap_err();
        assert!(
            error.code == "order_system_deployment_disabled"
                || error
                    .issues
                    .iter()
                    .any(|issue| issue.code == "order_system_deployment_disabled"),
            "{error:?}"
        );
    }

    #[test]
    fn order_system_rejects_a_mark_address_on_a_spot_target() {
        use crate::model::{OrderSystem, OrderSystemSpec, OrderSystemTarget};
        let mut catalog = demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:test".to_string(),
                replicas: 1,
                autoscaling: Default::default(),
                port: 24300,
                require_ledger: false,
                targets: vec![OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: Some("mark:7300".to_string()),
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![crate::model::OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 9,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let error = render_order_system(&catalog, "orders", None).unwrap_err();
        assert!(
            error.code == "order_system_mark"
                || error
                    .issues
                    .iter()
                    .any(|issue| issue.code == "order_system_mark"),
            "{error:?}"
        );
    }

    #[test]
    fn order_system_renders_hpa_and_rolling_shards() {
        use crate::model::{
            OrderSystem, OrderSystemAutoscaling, OrderSystemShard, OrderSystemSpec,
            OrderSystemTarget,
        };
        let mut catalog = demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: "nats://nats.match-eu-1.svc.cluster.local:4222".to_string(),
                options_listen_key_bucket: "orders-listenkeys".to_string(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:arm64-v2".to_string(),
                replicas: 1,
                autoscaling: OrderSystemAutoscaling {
                    min_replicas: 1,
                    max_replicas: 2,
                    target_cpu_utilization: 70,
                },
                port: 24300,
                require_ledger: false,
                targets: vec![
                    OrderSystemTarget {
                        symbol: "gbpusd".to_string(),
                        label: "GBP/USD".to_string(),
                        product: Default::default(),
                        ledger_addr: None,
                        ledger_target: None,
                        perp_ledger_addr: None,
                        perp_instrument: None,
                        perp_target: None,
                        perp_mark_addr: None,
                        options_ledger_addr: None,
                        options_contract: None,
                        options_target: None,
                        options_pricer_addr: None,
                        market_data_addr: None,
                        market_data_symbol: None,
                        options_underlying: None,
                        delivery_ledger_addr: None,
                        delivery_ledger_shards: Vec::new(),
                        delivery_contract: None,
                        delivery_target: None,
                        delivery_mark_addr: None,
                        delivery_expiry_ts: None,
                        delivery_last_trade_ts: None,
                        delivery_settlement_ts: None,
                        delivery_contract_type: None,
                        delivery_display_alias: None,
                        delivery_multiplier: None,

                        ledger_shards: Vec::new(),
                        perp_ledger_shards: Vec::new(),
                    },
                    OrderSystemTarget {
                        symbol: "btcusdt".to_string(),
                        label: "BTC/USDT".to_string(),
                        product: Default::default(),
                        ledger_addr: Some("ledger.match-eu-1.svc.cluster.local:7000".to_string()),
                        ledger_target: Some(11),
                        perp_ledger_addr: None,
                        perp_instrument: None,
                        perp_target: None,
                        perp_mark_addr: None,
                        options_ledger_addr: None,
                        options_contract: None,
                        options_target: None,
                        options_pricer_addr: None,
                        market_data_addr: None,
                        market_data_symbol: None,
                        options_underlying: None,
                        delivery_ledger_addr: None,
                        delivery_ledger_shards: Vec::new(),
                        delivery_contract: None,
                        delivery_target: None,
                        delivery_mark_addr: None,
                        delivery_expiry_ts: None,
                        delivery_last_trade_ts: None,
                        delivery_settlement_ts: None,
                        delivery_contract_type: None,
                        delivery_display_alias: None,
                        delivery_multiplier: None,

                        ledger_shards: Vec::new(),
                        perp_ledger_shards: Vec::new(),
                    },
                ],
                shards: vec![
                    OrderSystemShard {
                        name: "users-0".to_string(),
                        user_id_min: 0,
                        user_id_max: 499,
                    },
                    OrderSystemShard {
                        name: "users-1".to_string(),
                        user_id_min: 500,
                        user_id_max: 999,
                    },
                ],
                ingress: "orders.match-eu-1.example".to_string(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let objects = render_order_system(&catalog, "orders", None).unwrap();
        let hpas: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "HorizontalPodAutoscaler")
            .collect();
        assert_eq!(1, hpas.len());
        assert_eq!(1, hpas[0]["spec"]["minReplicas"]);
        assert_eq!(2, hpas[0]["spec"]["maxReplicas"]);
        assert_eq!(
            70,
            hpas[0]["spec"]["metrics"][0]["resource"]["target"]["averageUtilization"]
        );
        let deployments: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "Deployment")
            .collect();
        assert_eq!(1, deployments.len());
        assert_eq!("orders", deployments[0]["metadata"]["name"]);
        assert_eq!(
            MANAGED_BY,
            deployments[0]["metadata"]["labels"]["app.kubernetes.io/managed-by"]
        );
        // The selector must stay stable: managed-by is metadata-only because
        // spec.selector is immutable on an existing Deployment.
        assert!(
            deployments[0]["spec"]["selector"]["matchLabels"]
                .get("app.kubernetes.io/managed-by")
                .is_none()
        );
        // The HPA owns the replica count while the system is running.
        assert!(deployments[0]["spec"].get("replicas").is_none());
        assert_eq!(
            0,
            deployments[0]["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"]
        );
        assert_eq!(
            1,
            deployments[0]["spec"]["strategy"]["rollingUpdate"]["maxSurge"]
        );
        // One stateless deployment: no user-range flags; every user is served.
        let container = &deployments[0]["spec"]["template"]["spec"]["containers"][0];
        let args = container["args"].as_array().unwrap();
        assert!(args.iter().all(|arg| arg.as_str() != Some("--user-id-min")));
        assert!(args.iter().all(|arg| arg.as_str() != Some("--user-id-max")));
        // Probes run on a dedicated health listener; readiness is cheap and
        // never shares the API worker/event-hub path.
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--health-addr" && pair[1] == "0.0.0.0:24301"),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--workers" && pair[1] == "2"),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| arg.as_str() == Some("--require-shared-listen-keys")),
            "multi-replica systems require shared listen keys: {args:?}"
        );
        assert_eq!(
            30,
            deployments[0]["spec"]["template"]["spec"]["terminationGracePeriodSeconds"]
        );
        assert_eq!(
            "true",
            deployments[0]["spec"]["template"]["metadata"]["annotations"]["prometheus.io/scrape"]
        );
        assert_eq!(
            "24300",
            deployments[0]["spec"]["template"]["metadata"]["annotations"]["prometheus.io/port"]
        );
        assert_eq!(
            "/metrics",
            deployments[0]["spec"]["template"]["metadata"]["annotations"]["prometheus.io/path"]
        );
        assert_eq!(
            "sleep 5",
            deployments[0]["spec"]["template"]["spec"]["containers"][0]["lifecycle"]["preStop"]["exec"]
                ["command"][2]
        );
        let pdb = object(&objects, "PodDisruptionBudget");
        assert_eq!(1, pdb["spec"]["maxUnavailable"]);
        assert_eq!("AlwaysAllow", pdb["spec"]["unhealthyPodEvictionPolicy"]);
        assert!(pdb["spec"].get("minAvailable").is_none());
        assert_eq!(
            deployments[0]["spec"]["selector"]["matchLabels"],
            pdb["spec"]["selector"]["matchLabels"]
        );
        assert!(
            container["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|port| port["name"] == "health"
                    && port["containerPort"] == 24301
                    && port["protocol"] == "TCP"),
            "{container:?}"
        );
        assert_eq!("/ready", container["readinessProbe"]["httpGet"]["path"]);
        assert_eq!("health", container["readinessProbe"]["httpGet"]["port"]);
        assert_eq!(2, container["readinessProbe"]["timeoutSeconds"]);
        assert_eq!("/health", container["livenessProbe"]["httpGet"]["path"]);
        assert_eq!("health", container["livenessProbe"]["httpGet"]["port"]);
        assert_eq!(3, container["livenessProbe"]["timeoutSeconds"]);
        let service = object(&objects, "Service");
        assert!(
            service["spec"]["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|port| port["name"] == "health"
                    && port["port"] == 24301
                    && port["targetPort"] == "health"),
            "{service:?}"
        );

        let config = object(&objects, "ConfigMap");
        let targets: Value =
            serde_json::from_str(config["data"]["targets.json"].as_str().unwrap()).unwrap();
        let btc = targets["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["id"] == "btcusdt")
            .unwrap();
        assert_eq!(
            "ledger.match-eu-1.svc.cluster.local:7000",
            btc["ledgerAddr"]
        );
        assert_eq!(11, btc["ledgerTarget"]);

        // One base-host Ingress plus one alias per declared shard, all pointing
        // at the single Service.
        let ingresses: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "Ingress")
            .collect();
        assert_eq!(3, ingresses.len());
        let hosts: Vec<&str> = ingresses
            .iter()
            .map(|ingress| ingress["spec"]["rules"][0]["host"].as_str().unwrap())
            .collect();
        assert!(hosts.contains(&"orders.match-eu-1.example"));
        assert!(hosts.contains(&"users-0.orders.match-eu-1.example"));
        assert!(hosts.contains(&"users-1.orders.match-eu-1.example"));
        for ingress in &ingresses {
            assert_eq!(
                "orders",
                ingress["spec"]["rules"][0]["http"]["paths"][0]["backend"]["service"]["name"]
            );
        }

        // The target dials pod 0, whose node ID is the deployment's Raft ID
        // offset (the pod ordinal is added by `--id $(POD_ORDINAL)`).
        let config_map = objects
            .iter()
            .find(|object| object["kind"] == "ConfigMap")
            .expect("order-system ConfigMap");
        let targets: Value = serde_json::from_str(
            config_map["data"]["targets.json"]
                .as_str()
                .expect("targets.json"),
        )
        .expect("targets JSON");
        let targets = targets["targets"].as_array().expect("targets array");
        assert_eq!(2, targets.len());
        for target in targets {
            assert_eq!(0, target["engineId"]);
            assert!(
                target["engine"]
                    .as_str()
                    .is_some_and(|engine| engine.contains("-0.")),
                "target dials pod 0: {target}"
            );
            let members = target["engineMembers"]
                .as_array()
                .expect("engineMembers array");
            assert_eq!(4, members.len());
            assert_eq!(0, members[0]["nodeId"]);
            assert!(
                members[0]["addr"]
                    .as_str()
                    .is_some_and(|addr| addr.contains("-0."))
            );
            assert_eq!(3, members[3]["nodeId"]);
            assert!(
                members[3]["addr"]
                    .as_str()
                    .is_some_and(|addr| addr.contains("-3."))
            );
        }

        catalog.order_systems.get_mut("orders").unwrap().spec.paused = true;
        let paused = render_order_system(&catalog, "orders", None).unwrap();
        assert!(
            paused
                .iter()
                .all(|object| object["kind"] != "HorizontalPodAutoscaler")
        );
        let deployments: Vec<&Value> = paused
            .iter()
            .filter(|object| object["kind"] == "Deployment")
            .collect();
        assert_eq!(0, deployments[0]["spec"]["replicas"]);
    }

    #[test]
    fn order_system_single_replica_allows_local_listen_keys_and_one_disruption() {
        use crate::model::{
            OrderSystem, OrderSystemAutoscaling, OrderSystemShard, OrderSystemSpec,
            OrderSystemTarget,
        };
        let mut catalog = demo_catalog();
        let system = OrderSystem {
            name: "orders".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: OrderSystemSpec {
                nats_url: String::new(),
                options_listen_key_bucket: String::new(),
                projection_database_secret: String::new(),
                options_discovery: Vec::new(),
                delivery_discovery: Vec::new(),
                cell: "eu-1".to_string(),
                image: "matchengine-order-system:arm64-v2".to_string(),
                replicas: 1,
                autoscaling: OrderSystemAutoscaling {
                    min_replicas: 1,
                    max_replicas: 1,
                    target_cpu_utilization: 70,
                },
                port: 24300,
                require_ledger: false,
                targets: vec![OrderSystemTarget {
                    symbol: "eurusd".to_string(),
                    label: "EUR/USD".to_string(),
                    product: Default::default(),
                    ledger_addr: None,
                    ledger_target: None,
                    perp_ledger_addr: None,
                    perp_instrument: None,
                    perp_target: None,
                    perp_mark_addr: None,
                    options_ledger_addr: None,
                    options_contract: None,
                    options_target: None,
                    options_pricer_addr: None,
                    market_data_addr: None,
                    market_data_symbol: None,
                    options_underlying: None,
                    delivery_ledger_addr: None,
                    delivery_ledger_shards: Vec::new(),
                    delivery_contract: None,
                    delivery_target: None,
                    delivery_mark_addr: None,
                    delivery_expiry_ts: None,
                    delivery_last_trade_ts: None,
                    delivery_settlement_ts: None,
                    delivery_contract_type: None,
                    delivery_display_alias: None,
                    delivery_multiplier: None,

                    ledger_shards: Vec::new(),
                    perp_ledger_shards: Vec::new(),
                }],
                shards: vec![OrderSystemShard {
                    name: "users-0".to_string(),
                    user_id_min: 0,
                    user_id_max: 9,
                }],
                ingress: String::new(),
                tls_secret: String::new(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog.order_systems.insert(system.name.clone(), system);
        let objects = render_order_system(&catalog, "orders", None).unwrap();
        let deployment = object(&objects, "Deployment");
        let container = &deployment["spec"]["template"]["spec"]["containers"][0];
        let args = container["args"].as_array().unwrap();
        assert!(
            args.iter()
                .all(|arg| arg.as_str() != Some("--require-shared-listen-keys")),
            "single-replica dev may use local listen keys: {args:?}"
        );
        assert!(
            args.iter().all(|arg| arg.as_str() != Some("--nats-url")),
            "{args:?}"
        );
        assert_eq!(
            30,
            deployment["spec"]["template"]["spec"]["terminationGracePeriodSeconds"]
        );
        assert_eq!(
            "sleep 5",
            container["lifecycle"]["preStop"]["exec"]["command"][2]
        );
        let pdb = object(&objects, "PodDisruptionBudget");
        assert_eq!(1, pdb["spec"]["maxUnavailable"]);
        assert!(pdb["spec"].get("minAvailable").is_none());
        assert_eq!(
            deployment["spec"]["selector"]["matchLabels"],
            pdb["spec"]["selector"]["matchLabels"]
        );
    }

    #[test]
    fn global_market_data_service_uses_per_group_channels() {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataWebSocket,
        };
        let mut catalog = demo_catalog();
        let fx_channel = "aeron:udp?endpoint=239.1.2.65:24031|interface={pod_ip}|ttl=1";
        let btc_channel = "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1";
        let service = MarketDataService {
            name: "global-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![
                    MarketDataFeedGroup {
                        name: "fx-eu-01-eurusd".to_string(),
                        symbols: vec!["eurusd".to_string()],
                        stream_base: 2001,
                        channel: Some(fx_channel.to_string()),
                    },
                    MarketDataFeedGroup {
                        name: "fx-eu-01-gbpusd".to_string(),
                        symbols: vec!["gbpusd".to_string()],
                        stream_base: 2011,
                        channel: Some(fx_channel.to_string()),
                    },
                    MarketDataFeedGroup {
                        name: "me-btcusdt".to_string(),
                        symbols: vec!["btcusdt".to_string()],
                        stream_base: 2001,
                        channel: Some(btc_channel.to_string()),
                    },
                ],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport::default(),
                websocket: MarketDataWebSocket {
                    port: 24804,
                    ingress: "ws-fx-eu-02.match-eu-1.example".to_string(),
                    ..Default::default()
                },
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "global-marketdata", None).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"Ingress"), "{kinds:?}");
        let deployment = object(&objects, "Deployment");
        let container = &deployment["spec"]["template"]["spec"]["containers"][0];
        let args: Vec<&str> = container["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        let channels: Vec<&str> = args
            .iter()
            .enumerate()
            .filter(|(_, arg)| **arg == "--aeron-channel")
            .map(|(index, _)| args[index + 1])
            .collect();
        assert_eq!(
            vec![
                "aeron:udp?endpoint=239.1.2.65:24031|ttl=1",
                "aeron:udp?endpoint=239.1.2.65:24031|ttl=1",
                "aeron:udp?endpoint=239.1.2.51:24001|ttl=1"
            ],
            channels
        );
        assert!(!args.contains(&"--fast-only"));
        let config = object(&objects, "ConfigMap");
        let config: Value =
            serde_json::from_str(config["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        assert_eq!(
            config["feedGroups"][0]["channel"],
            "aeron:udp?endpoint=239.1.2.65:24031|ttl=1"
        );
        assert_eq!(
            config["feedGroups"][2]["channel"],
            "aeron:udp?endpoint=239.1.2.51:24001|ttl=1"
        );
        assert_eq!(
            config["feedGroups"][2]["symbols"][0]["channel"],
            "aeron:udp?endpoint=239.1.2.51:24001|ttl=1"
        );
        let policy = object(&objects, "NetworkPolicy");
        let ports: Vec<u64> = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|rule| rule["ports"].as_array())
            .flatten()
            .filter_map(|port| port["port"].as_u64())
            .collect();
        assert!(
            ports.contains(&24031) && ports.contains(&24001),
            "{ports:?}"
        );
        let ingress = object(&objects, "Ingress");
        assert_eq!(
            ingress["spec"]["rules"][0]["host"],
            "ws-fx-eu-02.match-eu-1.example"
        );
        assert_eq!(
            ingress["spec"]["rules"][0]["http"]["paths"][0]["backend"]["service"]["name"],
            "global-marketdata"
        );
    }

    #[test]
    fn market_data_service_renders_perp_mark_sources() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-mark");
        service.spec.mark_sources = vec![crate::model::MarketDataMarkSource {
            symbol: "btcusdt".to_string(),
            instrument: 1,
            url: "http://perp-mark.match-eu-1.svc.cluster.local:7300".to_string(),
            nats_subject: None,
            poll_ms: 1_000,
        }];
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "fx-mark", None).unwrap();
        let deployment = object(&objects, "Deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--mark-url"
                    && pair[1] == "btcusdt:1:http://perp-mark.match-eu-1.svc.cluster.local:7300"
            }),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--mark-poll-ms" && pair[1] == "1000"),
            "{args:?}"
        );
        let config: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["marketdata.json"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(config["markSources"][0]["symbol"], "btcusdt");
        let policy = object(&objects, "NetworkPolicy");
        let mark_port = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["ports"].as_array().is_some_and(|ports| {
                    ports.iter().any(|port| port["port"].as_u64() == Some(7300))
                })
            });
        assert!(mark_port, "{policy}");
    }

    #[test]
    fn market_data_service_renders_options_marks() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-options-mark");
        service.spec.options_mark = Some(crate::model::MarketDataOptionsMark {
            underlying: "QQQ".to_string(),
            underlying_id: 2782887729,
            pricer_url: "http://quick-options-pricer.match-eu-1.svc.cluster.local:24810"
                .to_string(),
            nats_subject: Some("options.quickstart.mark.2782887729".to_string()),
            oi_url: String::new(),
            poll_ms: 1_000,
        });
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "fx-options-mark", None).unwrap();
        let deployment = object(&objects, "Deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        for pair in [
            ["--options-mark-underlying", "QQQ"],
            ["--options-mark-underlying-id", "2782887729"],
            [
                "--options-mark-url",
                "http://quick-options-pricer.match-eu-1.svc.cluster.local:24810",
            ],
            [
                "--options-mark-nats-subject",
                "options.quickstart.mark.2782887729",
            ],
            ["--options-mark-poll-ms", "1000"],
        ] {
            assert!(
                args.windows(2)
                    .any(|window| window[0] == pair[0] && window[1] == pair[1]),
                "missing {pair:?} in {args:?}"
            );
        }
        let config: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["marketdata.json"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(config["optionsMark"]["underlying"], "QQQ");
        assert_eq!(
            config["optionsMark"]["underlyingId"],
            serde_json::json!(2782887729u32)
        );
        let policy = object(&objects, "NetworkPolicy");
        let options_egress = policy["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["ports"].as_array().is_some_and(|ports| {
                    ports
                        .iter()
                        .any(|port| port["port"].as_u64() == Some(24810))
                })
            });
        assert!(options_egress, "{policy}");
    }

    #[test]
    fn market_data_service_renders_nats_only_mark_sources() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-mark-nats");
        service.spec.transport = crate::model::MarketDataTransport {
            mode: crate::model::MarketDataTransportMode::Nats,
            nats_url: Some("nats://nats.match-eu-1.svc.cluster.local:4222".to_string()),
            ..Default::default()
        };
        service.spec.mark_sources = vec![crate::model::MarketDataMarkSource {
            symbol: "btcusdt".to_string(),
            instrument: 1,
            url: String::new(),
            nats_subject: Some("md.eu-1.perp.mark.1".to_string()),
            poll_ms: 1_000,
        }];
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "fx-mark-nats", None).unwrap();
        let deployment = object(&objects, "Deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--mark-nats" && pair[1] == "btcusdt:1:md.eu-1.perp.mark.1"
            }),
            "{args:?}"
        );
        assert!(
            !args.contains(&"--mark-url"),
            "NATS-only source rendered an HTTP fallback: {args:?}"
        );
        let config: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["marketdata.json"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["markSources"][0]["natsSubject"],
            "md.eu-1.perp.mark.1"
        );
        let policy = object(&objects, "NetworkPolicy");
        assert!(
            policy["spec"]["egress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| port["port"].as_u64() == Some(4222)))),
            "{policy}"
        );
        assert!(
            !policy["spec"]["egress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| port["port"].as_u64() == Some(7300)))),
            "NATS-only source opened the mark HTTP port: {policy}"
        );
    }

    #[test]
    fn market_data_service_rejects_nats_mark_sources_without_nats_transport() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-mark-multicast");
        service.spec.mark_sources = vec![crate::model::MarketDataMarkSource {
            symbol: "btcusdt".to_string(),
            instrument: 1,
            url: String::new(),
            nats_subject: Some("md.eu-1.perp.mark.1".to_string()),
            poll_ms: 1_000,
        }];
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let error = render_market_data_service(&catalog, "fx-mark-multicast", None).unwrap_err();
        assert!(
            error
                .issues
                .iter()
                .any(|issue| issue.code == "market_data_mark"
                    && issue.message.contains("transport.mode must be nats")),
            "{error:?}"
        );
    }

    #[test]
    fn market_data_service_rejects_a_mark_source_outside_the_service() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-mark");
        service.spec.mark_sources = vec![crate::model::MarketDataMarkSource {
            symbol: "btcusdt-perp".to_string(),
            instrument: 1,
            url: "http://perp-mark:7300".to_string(),
            nats_subject: None,
            poll_ms: 1_000,
        }];
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let error = render_market_data_service(&catalog, "fx-mark", None).unwrap_err();
        assert!(
            error.code == "market_data_mark_symbol"
                || error
                    .issues
                    .iter()
                    .any(|issue| issue.code == "market_data_mark_symbol"),
            "{error:?}"
        );
    }

    #[test]
    fn fast_only_market_data_service_passes_the_flag() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "fx-fast");
        service.spec.websocket.fast_only = true;
        service.spec.websocket.ingress = "fast-ws.example".to_string();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "fx-fast", None).unwrap();
        let deployment = object(&objects, "Deployment");
        let args: Vec<&str> = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--fast-only"), "{args:?}");
        let config = object(&objects, "ConfigMap");
        let config: Value =
            serde_json::from_str(config["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        assert_eq!(config["websocket"]["fastOnly"], true);
        assert_eq!(
            object(&objects, "Ingress")["spec"]["rules"][0]["host"],
            "fast-ws.example"
        );
    }

    #[test]
    fn market_data_service_renders_the_fanout_objects() {
        let mut catalog = demo_catalog();
        demo_market_data(&mut catalog, "btc-marketdata");
        let objects = render_market_data_service(&catalog, "btc-marketdata", None).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "ConfigMap",
                "Deployment",
                "Service",
                "PodDisruptionBudget",
                "NetworkPolicy",
                "HorizontalPodAutoscaler"
            ]
        );
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["metadata"]["name"], "btc-marketdata");
        // The HPA owns the replica count while the service is running.
        assert!(deployment["spec"].get("replicas").is_none());
        // Replicas spread across nodes and zones for availability. This is
        // not a one-subscriber-per-group-per-node restriction: subscriber
        // channels bind the wildcard address, so co-located pods both receive.
        let spread = deployment["spec"]["template"]["spec"]["topologySpreadConstraints"]
            .as_array()
            .expect("topology spread constraints");
        let keys: Vec<&str> = spread
            .iter()
            .map(|constraint| constraint["topologyKey"].as_str().unwrap())
            .collect();
        assert!(keys.contains(&"kubernetes.io/hostname"));
        assert!(keys.contains(&"topology.kubernetes.io/zone"));
        assert_eq!(
            deployment["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"],
            0
        );
        assert_eq!(
            deployment["spec"]["strategy"]["rollingUpdate"]["maxSurge"],
            1
        );
        let container = &deployment["spec"]["template"]["spec"]["containers"][0];
        let args: Vec<&str> = container["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--symbol"), "{args:?}");
        assert!(args.contains(&"btcusdt:3:BTC:USDT"), "{args:?}");
        assert!(args.contains(&"--aeron-stream-base"), "{args:?}");
        assert!(args.contains(&"2001"), "{args:?}");
        assert!(args.contains(&"--aeron-embedded-driver"), "{args:?}");
        assert!(args.contains(&"--aeron-dir"), "{args:?}");
        assert!(args.contains(&"--fast-max-streams"), "{args:?}");
        assert!(args.contains(&"--terminal-conflation-ms"), "{args:?}");
        assert_eq!(container["ports"][0]["containerPort"], 24800);
        assert_eq!(
            container["lifecycle"]["preStop"]["exec"]["command"][2],
            "sleep 10"
        );
        assert_eq!(container["resources"]["requests"]["cpu"], "100m");
        let service = object(&objects, "Service");
        assert_eq!(service["spec"]["ports"][0]["port"], 24800);
        let pdb = object(&objects, "PodDisruptionBudget");
        assert_eq!(pdb["spec"]["minAvailable"], 0);
        let hpa = object(&objects, "HorizontalPodAutoscaler");
        assert_eq!(hpa["spec"]["minReplicas"], 1);
        assert_eq!(hpa["spec"]["maxReplicas"], 2);
        assert_eq!(
            hpa["spec"]["metrics"][0]["resource"]["target"]["averageUtilization"],
            70
        );
        let policy = object(&objects, "NetworkPolicy");
        assert_eq!(
            policy["spec"]["egress"][1]["ports"][0]["port"], 24001,
            "the multicast egress port comes from the channel"
        );
        assert!(
            policy["spec"]["ingress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| port["protocol"] == "UDP" && port["port"] == 24001))),
            "engine multicast ingress is allowed: {policy:?}"
        );
        let config = object(&objects, "ConfigMap");
        let data: Value =
            serde_json::from_str(config["data"]["marketdata.json"].as_str().unwrap()).unwrap();
        assert_eq!(data["feedGroups"][0]["symbols"][0]["symbolId"], 3);
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["annotations"]["matching.io/config-hash"],
            deployment["metadata"]["annotations"]["matching.io/config-hash"]
        );
    }

    #[test]
    fn market_data_discovery_renders_cr_read_access() {
        let mut catalog = demo_catalog();
        demo_market_data(&mut catalog, "btc-marketdata");
        let cell = catalog
            .market_data_services
            .get("btc-marketdata")
            .unwrap()
            .spec
            .cell
            .clone();
        let discovery = &mut catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .discovery;
        discovery.k8s = true;
        discovery.namespace = "options-eu-1".to_string();
        discovery.api_cidr = Some("10.43.0.0/16".to_string());
        discovery.api_ports = Some(vec![443, 6443]);
        let objects = render_market_data_service(&catalog, "btc-marketdata", None).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        for kind in ["ServiceAccount", "Role", "RoleBinding"] {
            assert!(kinds.contains(&kind), "missing {kind}: {kinds:?}");
        }
        let deployment = object(&objects, "Deployment");
        let pod = &deployment["spec"]["template"]["spec"];
        assert_eq!(pod["automountServiceAccountToken"], true);
        assert_eq!(pod["serviceAccountName"], "match-marketdata");
        let args: Vec<&str> = pod["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--discovery-k8s"), "{args:?}");
        assert!(args.contains(&"--discovery-cell"), "{args:?}");
        assert!(args.contains(&cell.as_str()), "{args:?}");
        assert!(args.contains(&"--discovery-k8s-namespace"), "{args:?}");
        assert!(args.contains(&"options-eu-1"), "{args:?}");
        let role = object(&objects, "Role");
        assert_eq!(role["metadata"]["namespace"], "options-eu-1");
        assert_eq!(role["rules"][0]["resources"][0], "marketdataregistrations");
        assert_eq!(role["rules"][0]["verbs"], json!(["get", "list", "watch"]));
        let binding = object(&objects, "RoleBinding");
        assert_eq!(binding["metadata"]["namespace"], "options-eu-1");
        assert_eq!(binding["subjects"][0]["name"], "match-marketdata");
        assert_eq!(binding["subjects"][0]["namespace"], "options-eu-1");
        let sa = object(&objects, "ServiceAccount");
        assert_eq!(sa["metadata"]["namespace"], "options-eu-1");
        let policy = object(&objects, "NetworkPolicy");
        let egress = policy["spec"]["egress"].as_array().unwrap();
        let api_rule = egress
            .iter()
            .find(|rule| rule["to"][0]["ipBlock"]["cidr"] == "10.43.0.0/16")
            .expect("API CIDR egress");
        assert!(
            api_rule["ports"]
                .as_array()
                .is_some_and(|ports| ports.iter().any(|port| port["port"] == 6443)),
            "API server ports missing: {api_rule:?}"
        );
    }

    #[test]
    fn engine_container_publishes_to_a_market_data_service() {
        let mut catalog = demo_catalog();
        demo_market_data(&mut catalog, "btc-marketdata");
        let objects = render_shard(
            &catalog,
            "me-btcusdt",
            &RenderOptions {
                namespace: Some("match-eu-1".to_string()),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        let stateful_set = object(&objects, "StatefulSet");
        let pod = &stateful_set["spec"]["template"]["spec"];
        let container = &pod["containers"][0];
        let args: Vec<&str> = container["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--market-data-aeron-channel"), "{args:?}");
        assert!(
            args.contains(&"aeron:udp?endpoint=239.1.2.51:24001|interface=$(POD_IP)|ttl=1"),
            "{args:?}"
        );
        assert!(
            args.contains(&"--market-data-aeron-embedded-driver"),
            "{args:?}"
        );
        assert!(
            args.contains(&"--market-data-aeron-stream-base"),
            "{args:?}"
        );
        assert!(args.contains(&"2001"), "{args:?}");
        assert!(args.contains(&"--market-data-aeron-dir"), "{args:?}");
        assert!(args.contains(&"/dev/shm/aeron-btcusdt"), "{args:?}");
        assert!(
            pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|volume| volume["name"] == "aeron"),
            "{pod:?}"
        );
        assert!(
            container["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|mount| mount["name"] == "aeron" && mount["mountPath"] == "/dev/shm"),
            "{container:?}"
        );
        let policy = object(&objects, "NetworkPolicy");
        assert!(
            policy["spec"]["egress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["ports"].as_array().is_some_and(|ports| ports
                    .iter()
                    .any(|port| { port["protocol"] == "UDP" && port["port"] == 24001 }))),
            "{policy:?}"
        );
        assert!(
            policy["spec"]["ingress"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |rule| rule["from"]
                        .as_array()
                        .is_some_and(|from| from.iter().any(
                            |peer| peer["podSelector"]["matchLabels"]["app.kubernetes.io/name"]
                                == "match-marketdata"
                        ))
                        && rule["ports"].as_array().is_some_and(|ports| ports
                            .iter()
                            .any(|port| { port["protocol"] == "UDP" && port["port"] == 24001 }))
                ),
            "{policy:?}"
        );
    }

    #[test]
    fn supervisor_children_receive_market_data_config() {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataWebSocket,
        };
        let mut catalog = demo_catalog();
        let shard = catalog.shards.get_mut("fx-eu-01").expect("fx-eu-01");
        shard.spec.packing.mode = PackingMode::Supervisor;
        shard.spec.packing.max_processes_per_pod = 4;
        let service = MarketDataService {
            name: "fx-eu-01-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: Vec::new(),
                feed_groups: vec![
                    MarketDataFeedGroup {
                        name: "eurusd".to_string(),
                        symbols: vec!["eurusd".to_string()],
                        stream_base: 2001,
                        channel: None,
                    },
                    MarketDataFeedGroup {
                        name: "gbpusd".to_string(),
                        symbols: vec!["gbpusd".to_string()],
                        stream_base: 2011,
                        channel: None,
                    },
                ],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport {
                    channel: Some(
                        "aeron:udp?endpoint=239.1.2.65:24031|interface={pod_ip}|ttl=1".to_string(),
                    ),
                    ..Default::default()
                },
                websocket: MarketDataWebSocket::default(),
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let config = object(&objects, "ConfigMap");
        let processes: Value =
            serde_json::from_str(config["data"]["processes.json"].as_str().unwrap()).unwrap();
        let rows = processes["processes"].as_array().unwrap();
        let eurusd = rows.iter().find(|row| row["name"] == "eurusd").unwrap();
        assert_eq!(eurusd["marketData"]["streamBase"], 2001);
        assert_eq!(
            eurusd["marketData"]["channel"],
            "aeron:udp?endpoint=239.1.2.65:24031|interface={pod_ip}|ttl=1"
        );
        assert_eq!(eurusd["marketData"]["dir"], "/dev/shm/aeron-eurusd");
        let gbpusd = rows.iter().find(|row| row["name"] == "gbpusd").unwrap();
        assert_eq!(gbpusd["marketData"]["streamBase"], 2011);

        let stateful_set = object(&objects, "StatefulSet");
        let pod = &stateful_set["spec"]["template"]["spec"];
        assert!(
            pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|volume| volume["name"] == "aeron"),
            "{pod:?}"
        );
        let container = &pod["containers"][0];
        assert!(
            container["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|mount| mount["name"] == "aeron" && mount["mountPath"] == "/dev/shm"),
            "{container:?}"
        );
        assert!(
            container["env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|env| env["name"] == "POD_IP"),
            "{container:?}"
        );
    }

    #[test]
    fn paused_market_data_scales_to_zero() {
        let mut catalog = demo_catalog();
        let service = demo_market_data(&mut catalog, "btc-marketdata");
        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .paused = true;
        assert!(!service.spec.paused);
        let objects = render_market_data_service(&catalog, "btc-marketdata", None).unwrap();
        let deployment = object(&objects, "Deployment");
        assert_eq!(deployment["spec"]["replicas"], 0);
    }

    #[test]
    fn market_data_refuses_an_even_multicast_address() {
        let mut catalog = demo_catalog();
        demo_market_data(&mut catalog, "btc-marketdata");
        catalog
            .market_data_services
            .get_mut("btc-marketdata")
            .unwrap()
            .spec
            .transport
            .channel = Some("aeron:udp?endpoint=239.1.2.50:24001|interface={pod_ip}|ttl=1".into());
        let error = render_market_data_service(&catalog, "btc-marketdata", None).unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            error
                .issues
                .iter()
                .any(|issue| issue.code == "market_data_channel_even")
        );
    }

    #[test]
    fn market_data_refuses_a_wire_version_mismatch() {
        let mut catalog = demo_catalog();
        let mut service = demo_market_data(&mut catalog, "btc-marketdata");
        service.spec.release.wire_version = 6;
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let error = render_market_data_service(&catalog, "btc-marketdata", None).unwrap_err();
        assert!(
            error
                .issues
                .iter()
                .any(|issue| issue.code == "market_data_release")
        );
    }

    #[test]
    fn ledger_service_renders_voters_workers_and_safe_defaults() {
        use crate::model::{
            LedgerRelease, LedgerService, LedgerServiceSpec, LedgerTarget, LedgerWorkers,
            StorageSpec,
        };
        let mut catalog = demo_catalog();
        let service = LedgerService {
            name: "ledger-ha".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: LedgerServiceSpec {
                cell: "eu-1".to_string(),
                image: "matchengine-ledger:arm64-v20".to_string(),
                release: LedgerRelease::default(),
                replicas: 3,
                storage: StorageSpec {
                    class_name: "local-path".to_string(),
                    size: "1Gi".to_string(),
                },
                api_port: 7100,
                console_host: "ledger.match-eu-1.example".to_string(),
                instance_prefix: "ledger".to_string(),
                targets: vec![LedgerTarget {
                    target: 11,
                    engine_addr: "me-btcusdt-leader.match-eu-1.svc.cluster.local:21001".to_string(),
                    engine_id: 0,
                    start_at_tail: true,
                }],
                workers: LedgerWorkers::default(),
                wal_fsync_ms: Some(2),
                resources: None,
                paused: false,

                user_ranges: Vec::new(),
            },
            status: Default::default(),
        };
        catalog
            .ledger_services
            .insert(service.name.clone(), service);
        let objects = render_ledger_service(&catalog, "ledger-ha", None).unwrap();

        let stateful_set = object(&objects, "StatefulSet");
        assert_eq!(stateful_set["metadata"]["name"], "ledger-ha");
        assert_eq!(stateful_set["spec"]["replicas"], 3);
        assert_eq!(stateful_set["spec"]["updateStrategy"]["type"], "OnDelete");
        assert_eq!(
            stateful_set["spec"]["template"]["spec"]["containers"][0]["image"],
            "matchengine-ledger:arm64-v20"
        );
        assert_eq!(
            stateful_set["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"]["memory"],
            "1Gi"
        );
        let script = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"][0]
            .as_str()
            .expect("startup script");
        assert!(
            script.contains("--wal-fsync-ms 2"),
            "periodic fsync must reach the voter args: {script}"
        );
        assert_eq!(
            stateful_set["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"],
            "4Gi"
        );
        let script = stateful_set["spec"]["template"]["spec"]["containers"][0]["args"][0]
            .as_str()
            .unwrap();
        assert!(script.contains("--instance-prefix ledger"), "{script}");
        assert!(
            script.contains("ledger-ha-0.ledger-ha-headless"),
            "{script}"
        );
        assert!(script.contains("--init"), "{script}");
        let voter = &stateful_set["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(voter["startupProbe"]["httpGet"]["path"], "/health");
        assert!(
            voter["startupProbe"]["failureThreshold"].as_i64().unwrap() >= 60,
            "a slow WAL replay must not trip liveness: {}",
            voter["startupProbe"]
        );
        assert_eq!(
            stateful_set["spec"]["volumeClaimTemplates"][0]["spec"]["storageClassName"],
            "local-path"
        );
        assert_eq!(
            stateful_set["spec"]["volumeClaimTemplates"][0]["spec"]["resources"]["requests"]["storage"],
            "1Gi"
        );

        let services: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "Service")
            .collect();
        assert!(services.iter().any(|service| {
            service["metadata"]["name"] == "ledger-ha-headless"
                && service["spec"]["publishNotReadyAddresses"] == true
        }));
        let pdb = object(&objects, "PodDisruptionBudget");
        assert_eq!(pdb["spec"]["minAvailable"], 2);
        let service = services
            .iter()
            .find(|service| service["metadata"]["name"] == "ledger-ha")
            .expect("ledger API Service");
        assert!(
            service["spec"]["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|port| port["name"] == "status" && port["port"] == 7102),
            "{service}"
        );
        let console = object(&objects, "Ingress");
        assert_eq!(console["metadata"]["name"], "ledger-ha-console");
        assert_eq!(
            console["spec"]["rules"][0]["host"],
            "ledger.match-eu-1.example"
        );
        assert_eq!(
            console["spec"]["rules"][0]["http"]["paths"][0]["backend"]["service"]["name"],
            "ledger-ha-console"
        );
        assert_eq!(
            console["spec"]["rules"][0]["http"]["paths"][0]["backend"]["service"]["port"]["name"],
            "status"
        );
        assert!(
            services.iter().any(|service| {
                service["metadata"]["name"] == "ledger-ha-console"
                    && service["spec"]["selector"]["statefulset.kubernetes.io/pod-name"]
                        == "ledger-ha-0"
            }),
            "pinned console Service"
        );
        let policy = object(&objects, "NetworkPolicy");
        assert!(!policy.to_string().contains("ipBlock"), "{policy}");
        assert!(
            policy.to_string().contains("ingress-nginx"),
            "console ingress namespace is admitted: {policy}"
        );
        assert!(
            policy.to_string().contains("control-plane"),
            "manager console proxy namespace is admitted: {policy}"
        );

        let deployments: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "Deployment")
            .collect();
        let ingestor = deployments
            .iter()
            .find(|deployment| deployment["metadata"]["name"] == "ledger-ha-ingestor-11")
            .expect("ingestor deployment");
        assert!(
            ingestor["spec"].get("replicas").is_none(),
            "the HPA owns the ingestor scale: {ingestor}"
        );
        assert_eq!(
            ingestor["spec"]["template"]["spec"]["serviceAccountName"],
            "ledger-ha-ingestor"
        );
        assert_eq!(
            ingestor["spec"]["template"]["spec"]["automountServiceAccountToken"],
            true
        );
        let ingestor_args: Vec<&str> =
            ingestor["spec"]["template"]["spec"]["containers"][0]["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap())
                .collect();
        assert!(ingestor_args.contains(&"--lease-name"));
        assert!(ingestor_args.contains(&"ledger-ha-ingestor"));
        let status_flag = ingestor_args
            .iter()
            .position(|arg| *arg == "--status-addr")
            .expect("ingestor status address");
        assert_eq!(ingestor_args[status_flag + 1], "0.0.0.0:7103");
        assert_eq!(
            ingestor["spec"]["template"]["metadata"]["annotations"]["prometheus.io/scrape"],
            "true"
        );
        assert_eq!(
            ingestor["spec"]["template"]["metadata"]["annotations"]["prometheus.io/port"],
            "7103"
        );
        assert_eq!(
            ingestor["spec"]["template"]["spec"]["containers"][0]["ports"][0]["containerPort"],
            7103
        );
        assert!(
            policy.to_string().contains("\"port\":7103"),
            "observability can scrape the ingestor status port: {policy}"
        );

        let hpa = object(&objects, "HorizontalPodAutoscaler");
        assert_eq!(hpa["metadata"]["name"], "ledger-ha-ingestor-11-hpa");
        assert_eq!(
            hpa["spec"]["scaleTargetRef"]["name"],
            "ledger-ha-ingestor-11"
        );
        assert_eq!(hpa["spec"]["minReplicas"], 1);
        assert_eq!(hpa["spec"]["maxReplicas"], 3);
        assert_eq!(
            hpa["spec"]["metrics"][0]["resource"]["target"]["averageUtilization"],
            70
        );

        assert!(
            objects
                .iter()
                .any(|object| object["kind"] == "ServiceAccount"
                    && object["metadata"]["name"] == "ledger-ha-ingestor")
        );
        assert!(objects.iter().any(|object| object["kind"] == "Role"
            && object["metadata"]["name"] == "ledger-ha-ingestor-lease"));
        assert!(objects.iter().any(|object| object["kind"] == "RoleBinding"
            && object["metadata"]["name"] == "ledger-ha-ingestor-lease"));

        let dispatcher = deployments
            .iter()
            .find(|deployment| deployment["metadata"]["name"] == "ledger-ha-dispatcher")
            .expect("dispatcher deployment");
        assert_eq!(dispatcher["spec"]["replicas"], 1);
        let args: Vec<&str> = dispatcher["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.contains(&"11=me-btcusdt-leader.match-eu-1.svc.cluster.local:21001=0"));
        assert!(args.contains(&"--batch-max"));
        assert_eq!(args[args.len() - 1], "1", "batching is off by default");

        // A cell may opt into dispatcher coalescing; the value is rendered
        // verbatim and rejected outside the engine's 1..=128 edge.
        let mut batching = catalog.clone();
        batching
            .ledger_services
            .get_mut("ledger-ha")
            .unwrap()
            .spec
            .workers
            .dispatcher_batch_max = 128;
        let objects = render_ledger_service(&batching, "ledger-ha", None).unwrap();
        let dispatcher = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment"
                    && object["metadata"]["name"] == "ledger-ha-dispatcher"
            })
            .expect("dispatcher deployment");
        let args: Vec<&str> = dispatcher["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert_eq!(args[args.len() - 1], "128");

        batching
            .ledger_services
            .get_mut("ledger-ha")
            .unwrap()
            .spec
            .workers
            .dispatcher_batch_max = 129;
        let error = render_ledger_service(&batching, "ledger-ha", None).unwrap_err();
        assert_eq!(error.issues[0].code, "ledger_service_workers");

        // A per-pod digest join must be rejected at render time instead of
        // producing voters the kubelet cannot start (InvalidImageName).
        let mut broken = catalog.clone();
        broken
            .ledger_services
            .get_mut("ledger-ha")
            .unwrap()
            .spec
            .image =
            "matchengine-ledger@sha256:aaaa\nmatchengine-ledger@sha256:bbbb\nmatchengine-ledger@sha256:cccc"
                .to_string();
        let error = render_ledger_service(&broken, "ledger-ha", None).unwrap_err();
        assert_eq!(error.issues[0].code, "ledger_service_image");
        assert!(error.issues[0].message.contains("whitespace"));
    }

    #[test]
    fn options_target_retirement_follows_the_ledger_phase() {
        // A calendar-delisted date with an unsettled ledger contract stays in
        // the dynamic BFF catalog so historical positions resolve metadata.
        for phase in ["expired", "settling", "settled"] {
            assert!(
                !option_target_retired(Phase::Delisted, Some(phase)),
                "{phase} must not be retired"
            );
        }
        assert!(option_target_retired(Phase::Delisted, Some("delisted")));
        assert!(option_target_retired(Phase::Expired, Some("delisted")));
        // With no LiveContract projection the calendar remains the fallback.
        assert!(option_target_retired(Phase::Delisted, None));
        assert!(!option_target_retired(Phase::Expired, None));
    }

    #[test]
    fn reference_options_manifest_renders() {
        use crate::model::LedgerService;
        use crate::model::{
            MarketDataService, OptionExpiry, OptionLedgerService, OptionSeries, OptionUnderlying,
            OptionsRiskPolicy,
        };
        let mut catalog = demo_catalog();
        let spot: LedgerService = serde_json::from_value(json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": { "cell": "eu-1", "image": "matchengine-ledger:test", "replicas": 3 }
        }))
        .unwrap();
        catalog.ledger_services.insert(spot.name.clone(), spot);
        for document in
            serde_yaml::Deserializer::from_str(include_str!("../deploy/options-qqq.yaml"))
        {
            let value = serde_yaml::Value::deserialize(document).unwrap();
            let mut value: Value = serde_json::to_value(value).unwrap();
            value["name"] = value["metadata"]["name"].clone();
            value["namespace"] = value["metadata"]["namespace"].clone();
            match value["kind"].as_str().unwrap() {
                "OptionUnderlying" => {
                    let underlying: OptionUnderlying = serde_json::from_value(value).unwrap();
                    catalog
                        .option_underlyings
                        .insert(underlying.name.clone(), underlying);
                }
                "OptionExpiry" => {
                    let expiry: OptionExpiry = serde_json::from_value(value).unwrap();
                    catalog.option_expiries.insert(expiry.name.clone(), expiry);
                }
                "OptionsRiskPolicy" => {
                    let policy: OptionsRiskPolicy = serde_json::from_value(value).unwrap();
                    catalog
                        .options_risk_policies
                        .insert(policy.name.clone(), policy);
                }
                "OptionSeries" => {
                    let series: OptionSeries = serde_json::from_value(value).unwrap();
                    catalog.option_series.insert(series.name.clone(), series);
                }
                "OptionLedgerService" => {
                    let service: OptionLedgerService = serde_json::from_value(value).unwrap();
                    catalog
                        .option_ledger_services
                        .insert(service.name.clone(), service);
                }
                "SymbolShard" => {
                    let shard: crate::model::SymbolShard = serde_json::from_value(value).unwrap();
                    catalog.shards.insert(shard.name.clone(), shard);
                }
                "TradingSymbol" => {
                    let symbol: TradingSymbol = serde_json::from_value(value).unwrap();
                    catalog.symbols.insert(symbol.name.clone(), symbol);
                }
                "SymbolDeployment" => {
                    let deployment: SymbolDeployment = serde_json::from_value(value).unwrap();
                    catalog
                        .deployments
                        .insert(deployment.name.clone(), deployment);
                }
                "SymbolRoute" => {
                    let route: crate::model::SymbolRoute = serde_json::from_value(value).unwrap();
                    catalog.routes.insert(route.name.clone(), route);
                }
                "MarketDataService" => {
                    let service: MarketDataService = serde_json::from_value(value).unwrap();
                    catalog
                        .market_data_services
                        .insert(service.name.clone(), service);
                }
                _ => {}
            }
        }
        let objects = render_option_ledger_service(&catalog, "options-qqq", None).unwrap();
        assert!(
            objects.iter().any(|object| object["kind"] == "StatefulSet"
                && object["metadata"]["name"] == "options-qqq")
        );
        assert_eq!(
            objects
                .iter()
                .filter(|object| object["kind"] == "Deployment")
                .count(),
            1,
            "one combined worker-supervisor pod"
        );
        let deployment = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment"
                    && object["metadata"]["name"] == "options-qqq-worker-supervisor"
            })
            .expect("worker supervisor");
        let container = &deployment["spec"]["template"]["spec"]["containers"][0];
        let args = container["args"].as_array().unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--max-processes" && pair[1] == "1024"),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg == "--binary"),
            "per-worker binaries replace the default: {args:?}"
        );
        let mounts = container["volumeMounts"].as_array().unwrap();
        assert!(
            mounts
                .iter()
                .any(|mount| mount["mountPath"] == "/etc/options-targets"),
            "{mounts:?}"
        );
        let env = container["env"].as_array().unwrap();
        assert!(
            env.iter().any(|row| row["name"] == "RUST_LOG"
                && row["value"]
                    .as_str()
                    .unwrap()
                    .contains("options_risk=error")),
            "{env:?}"
        );
        let config = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == "options-qqq-workers"
            })
            .expect("combined workers ConfigMap");
        let workers: Value =
            serde_json::from_str(config["data"]["workers.json"].as_str().unwrap()).unwrap();
        let rows = workers["workers"].as_array().unwrap();
        assert_eq!(
            5,
            rows.len(),
            "one dispatcher/ingestor/bridge plus one batched expiry and risk child"
        );
        let mut names = BTreeSet::new();
        let mut binaries = BTreeSet::new();
        for worker in rows {
            assert!(names.insert(worker["name"].as_str().unwrap().to_string()));
            binaries.insert(worker["binary"].as_str().unwrap().to_string());
        }
        assert_eq!(5, names.len());
        assert_eq!(
            1,
            rows.iter()
                .filter(|worker| worker["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("expiry-")))
                .count()
        );
        assert_eq!(
            1,
            rows.iter()
                .filter(|worker| worker["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("risk-")))
                .count()
        );
        for binary in [
            "/usr/local/bin/options-dispatcher",
            "/usr/local/bin/options-ingestor",
            "/usr/local/bin/options-bridge",
            "/usr/local/bin/options-risk",
            "/usr/local/bin/options-expiry",
        ] {
            assert!(binaries.contains(binary), "missing {binary}: {binaries:?}");
        }
        for name in ["dispatcher", "ingestor", "bridge"] {
            assert!(names.contains(name), "missing {name}: {names:?}");
        }
        let expiry = rows
            .iter()
            .find(|worker| {
                worker["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("expiry-"))
            })
            .expect("expiry child");
        let expiry_args = expiry["args"].as_array().unwrap();
        assert!(
            expiry_args
                .windows(2)
                .any(|pair| pair[0] == "--contracts-file"),
            "{expiry}"
        );
        let expiry_file: Value =
            serde_json::from_str(config["data"]["expiry-0.json"].as_str().unwrap()).unwrap();
        assert_eq!(82, expiry_file["contracts"].as_array().unwrap().len());
        let risk = rows
            .iter()
            .find(|worker| worker["name"] == "risk-0")
            .expect("risk child");
        assert_eq!(
            82,
            risk["args"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|arg| *arg == "--contract")
                .count()
        );
        let dispatcher = rows
            .iter()
            .find(|worker| worker["name"] == "dispatcher")
            .expect("dispatcher child");
        assert!(
            dispatcher["args"]
                .as_array()
                .unwrap()
                .windows(2)
                .any(|pair| {
                    pair[0] == "--targets" && pair[1] == "/etc/options-targets/targets.json"
                }),
            "{dispatcher}"
        );
        for absent in [
            "options-qqq-risk-supervisor",
            "options-qqq-expiry-supervisor",
            "options-qqq-risk-workers",
            "options-qqq-expiry-workers",
        ] {
            assert!(
                !objects
                    .iter()
                    .any(|object| object["metadata"]["name"] == absent),
                "unexpected {absent}"
            );
        }
        let registrations: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "MarketDataRegistration")
            .collect();
        assert_eq!(82, registrations.len());
        let symbols: BTreeSet<&str> = registrations
            .iter()
            .map(|registration| registration["spec"]["symbol"].as_str().unwrap())
            .collect();
        assert_eq!(82, symbols.len());
        assert!(symbols.contains("qqq-400c"));
        assert!(symbols.contains("qqq-400p"));
        assert!(symbols.contains("qqq-800c"));
        assert!(symbols.contains("qqq-800p"));
        assert!(symbols.contains("qqq-options"));
        assert!(symbols.contains("qqq-options-450c"));
        for registration in &registrations {
            let spec = &registration["spec"];
            assert_eq!("option", spec["product"]);
            let symbol = spec["symbol"].as_str().unwrap();
            assert_eq!(spec["target_id"], symbol);
            assert_eq!(spec["market_data_symbol"], symbol);
            assert!(spec["contract_id"].as_u64().is_some());
            let api_symbol = spec["api_symbol"].as_str().unwrap();
            assert!(api_symbol.starts_with("QQQ-"), "{api_symbol}");
            assert!(
                api_symbol.ends_with("-C") || api_symbol.ends_with("-P"),
                "{api_symbol}"
            );
            assert_eq!(2, spec["quote_decimals"]);
            assert!(spec["price_tick"].is_string());
            assert!(spec["quantity_step"].is_string());
            assert!(
                registration["spec"]["engine"]["http_addr"]
                    .as_str()
                    .unwrap()
                    .contains("me-qqq-options-slot-"),
                "{registration}"
            );
            assert!(
                registration["spec"]["feed"]["subject_prefix"]
                    .as_str()
                    .unwrap()
                    .starts_with("md.eu-1.qqq-options-marketdata."),
                "{registration}"
            );
        }
        let bootstrap = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == "options-qqq-bootstrap"
            })
            .and_then(|object| object["data"]["contracts.json"].as_str())
            .expect("contracts bootstrap");
        for contract in 1..=82 {
            assert!(bootstrap.contains(&format!("\"contract\": {contract}")));
        }
        let workers = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == "options-qqq-workers"
            })
            .and_then(|object| object["data"]["workers.json"].as_str())
            .expect("workers config");
        let workers: Value = serde_json::from_str(workers).unwrap();
        let dispatcher = workers["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|worker| worker["name"] == "dispatcher")
            .expect("dispatcher child");
        let args = dispatcher["args"].as_array().unwrap();
        assert!(
            args.windows(2).any(
                |pair| pair[0] == "--targets" && pair[1] == "/etc/options-targets/targets.json"
            ),
            "{args:?}"
        );
        let supervisor = objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment"
                    && object["metadata"]["name"] == "options-qqq-worker-supervisor"
            })
            .expect("worker supervisor");
        assert_eq!(supervisor["spec"]["replicas"], 1);
        let targets = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == "options-qqq-targets"
            })
            .and_then(|object| object["data"]["targets.json"].as_str())
            .expect("targets config");
        let targets: Value = serde_json::from_str(targets).unwrap();
        assert!(
            targets["targets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|target| target["engine"]
                    .as_str()
                    .is_some_and(|value| value.contains("me-qqq-options-slot-0"))),
            "{targets}"
        );
        let market_data =
            render_market_data_service(&catalog, "qqq-options-marketdata", None).unwrap();
        let deployment = market_data
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .expect("market-data deployment");
        assert_ne!(deployment["spec"]["replicas"], 0);
        assert!(
            market_data
                .iter()
                .any(|object| object["kind"] == "ServiceAccount")
        );

        // OrderSystem.spec.optionsDiscovery resolves the same contract set into
        // a separate, unhashed dynamic target file (#56/D1b/D2). The root
        // catalogRevision must be monotonic when a chain is removed, so it uses
        // the ledger chain revision rather than the max per-family revision.
        catalog
            .option_ledger_services
            .get_mut("options-qqq")
            .unwrap()
            .status
            .chain = Some(crate::model::OptionChainStatus {
            revision: 777,
            next_listing_at_ms: 0,
            expiries: Vec::new(),
            ready_contracts: 0,
            total_contracts: 0,
        });
        let system: OrderSystem = serde_json::from_value(json!({
            "name": "orders-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-order-system:test",
                "port": 24300,
                "shards": [{"name": "users-1", "userIdMin": 0, "userIdMax": 999}],
                "targets": [],
                "optionsDiscovery": [{
                    "ledgerService": "options-qqq",
                    "pricerAddr": "http://options-pricer.match-eu-1.svc.cluster.local:24810",
                    "marketDataAddr": "http://options-marketdata.match-eu-1.svc.cluster.local:24804"
                }]
            }
        }))
        .unwrap();
        catalog.order_systems.insert(system.name.clone(), system);
        let orders = render_order_system(&catalog, "orders-qqq", None).unwrap();
        let dynamic = orders
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap"
                    && object["metadata"]["name"] == "orders-qqq-options-targets"
            })
            .and_then(|object| object["data"]["options-targets.json"].as_str())
            .expect("dynamic options targets");
        let dynamic: Value = serde_json::from_str(dynamic).unwrap();
        assert_eq!(dynamic["catalogRevision"], 777);
        let rows = dynamic["targets"].as_array().unwrap();
        assert_eq!(82, rows.len());
        assert!(rows.iter().all(|row| row["product"] == "options"));
        assert!(rows.iter().all(|row| {
            row["optionsLedgerAddr"]
                .as_str()
                .is_some_and(|addr| addr.contains("options-qqq.match-eu-1.svc.cluster.local:7400"))
        }));
        assert!(
            rows.iter()
                .all(|row| row["optionsContract"].as_u64().is_some())
        );
        assert!(
            rows.iter()
                .all(|row| row["optionsTarget"].as_u64().is_some())
        );
        // #63g/#63h BFF target catalog carries multiplier and expiry/cutoff terms.
        for row in rows {
            assert!(row["optionsMultiplier"].is_string(), "{row}");
            assert!(row["optionsLastTradeTs"].is_u64(), "{row}");
            assert!(row["optionsSettlementTs"].is_u64(), "{row}");
            assert!(row["optionsCutoffTime"].is_u64(), "{row}");
        }
        let deployment = orders
            .iter()
            .find(|object| {
                object["kind"] == "Deployment" && object["metadata"]["name"] == "orders-qqq"
            })
            .unwrap();
        let args = deployment["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(args.windows(2).any(|pair| pair[0] == "--options-targets"
            && pair[1] == "/etc/order-system-options/options-targets.json"));
        // The static config hash must not include the dynamic file: a new date
        // updates the mounted ConfigMap without rolling the BFF.
        let hash =
            deployment["spec"]["template"]["metadata"]["annotations"]["matching.io/config-hash"]
                .as_str()
                .unwrap()
                .to_string();
        let again = render_order_system(&catalog, "orders-qqq", None).unwrap();
        let deployment = again
            .iter()
            .find(|object| {
                object["kind"] == "Deployment" && object["metadata"]["name"] == "orders-qqq"
            })
            .unwrap();
        assert_eq!(
            hash,
            deployment["spec"]["template"]["metadata"]["annotations"]["matching.io/config-hash"]
                .as_str()
                .unwrap()
        );
    }

    #[test]
    fn discovery_only_market_data_stays_up_and_registers_a_symbol() {
        use crate::model::MarketDataService;
        let mut catalog = demo_catalog();
        let service: MarketDataService = serde_json::from_value(json!({
            "name": "options-marketdata",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-marketdata:test",
                "replicas": 1,
                "transport": {
                    "mode": "nats",
                    "natsUrl": "nats://nats.match-eu-1.svc.cluster.local:4222"
                },
                "discovery": { "k8s": true }
            }
        }))
        .unwrap();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let objects = render_market_data_service(&catalog, "options-marketdata", None).unwrap();
        let deployment = objects
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .expect("deployment");
        assert_ne!(deployment["spec"]["replicas"], 0);
        assert!(
            objects
                .iter()
                .any(|object| object["kind"] == "HorizontalPodAutoscaler")
        );
        assert!(
            objects
                .iter()
                .any(|object| object["kind"] == "ServiceAccount")
        );
        assert!(objects.iter().any(|object| {
            object["kind"] == "Role"
                && object["metadata"]["name"] == "match-marketdata-registrations"
        }));
    }

    #[test]
    fn reference_options_shard_uses_the_discovery_nats_prefix() {
        let mut catalog = demo_catalog();
        for document in
            serde_yaml::Deserializer::from_str(include_str!("../deploy/options-qqq.yaml"))
        {
            let value = serde_yaml::Value::deserialize(document).unwrap();
            let mut value: Value = serde_json::to_value(value).unwrap();
            value["name"] = value["metadata"]["name"].clone();
            value["namespace"] = value["metadata"]["namespace"].clone();
            match value["kind"].as_str().unwrap() {
                "SymbolShard" => {
                    let shard: crate::model::SymbolShard = serde_json::from_value(value).unwrap();
                    catalog.shards.insert(shard.name.clone(), shard);
                }
                "TradingSymbol" => {
                    let symbol: TradingSymbol = serde_json::from_value(value).unwrap();
                    catalog.symbols.insert(symbol.name.clone(), symbol);
                }
                "SymbolDeployment" => {
                    let deployment: SymbolDeployment = serde_json::from_value(value).unwrap();
                    catalog
                        .deployments
                        .insert(deployment.name.clone(), deployment);
                }
                "MarketDataService" => {
                    let service: crate::model::MarketDataService =
                        serde_json::from_value(value).unwrap();
                    catalog
                        .market_data_services
                        .insert(service.name.clone(), service);
                }
                _ => {}
            }
        }
        let objects = render_shard(&catalog, "me-qqq-options", &RenderOptions::default()).unwrap();
        let processes: Value = serde_json::from_str(
            object(&objects, "ConfigMap")["data"]["processes.json"]
                .as_str()
                .expect("supervisor process list"),
        )
        .unwrap();
        let rows = processes["processes"].as_array().unwrap();
        assert_eq!(rows.len(), 82);
        for (slot, row) in rows.iter().enumerate() {
            assert_eq!(
                row["marketData"]["natsSubjectPrefix"],
                format!("md.eu-1.qqq-options-marketdata.{slot}")
            );
            assert_eq!(
                row["marketData"]["natsUrl"],
                "nats://nats.match-eu-1.svc.cluster.local:4222"
            );
            assert_eq!(
                row["marketData"]["streamBase"],
                2001 + slot as u64 * 10,
                "{row}"
            );
        }
    }

    #[test]
    fn option_ledger_renders_contracts_policy_and_workers() {
        use crate::model::LedgerService;
        use crate::model::OptionExpiry;
        use crate::model::OptionLedgerService;
        use crate::model::OptionSeries;
        use crate::model::OptionUnderlying;
        use crate::model::OptionsRiskPolicy;

        let mut catalog = demo_catalog();
        let ledger: LedgerService = serde_json::from_value(json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:test",
                "replicas": 3
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(ledger.name.clone(), ledger);
        let underlying: OptionUnderlying = serde_json::from_value(json!({
            "name": "qqq",
            "namespace": "match-eu-1",
            "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
        }))
        .unwrap();
        catalog
            .option_underlyings
            .insert(underlying.name.clone(), underlying);
        let expiry: OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-261225",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 1798156800000_u64,
                "lastTradeTs": 1798070400000_u64,
                "settlementTs": 1798243200000_u64,
                "settlementPrice": "600",
                "minSources": 1
            }
        }))
        .unwrap();
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-261225-500-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-261225",
                "symbol": "btcusdt",
                "strike": "500",
                "right": "call",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        catalog.option_series.insert(series.name.clone(), series);
        let policy: OptionsRiskPolicy = serde_json::from_value(json!({
            "name": "qqq-policy",
            "namespace": "match-eu-1",
            "spec": { "underlying": "QQQ" }
        }))
        .unwrap();
        catalog
            .options_risk_policies
            .insert(policy.name.clone(), policy);
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "replicas": 1,
                "spotLedger": "ledger-ha",
                "riskPolicy": "qqq-policy",
                // This test covers the legacy per-contract layout explicitly;
                // new cells default to the combined supervisor.
                "workers": { "mode": "per_contract" },
                "contracts": [{
                    "contract": 1,
                    "target": 31,
                    "series": "qqq-261225-500-c",
                    "engineId": 1
                }]
            }
        }))
        .unwrap();
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service);

        let objects = render_option_ledger_service(&catalog, "options-qqq", None).unwrap();
        let kinds: Vec<&str> = objects
            .iter()
            .map(|object| object["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"StatefulSet"));
        assert!(kinds.contains(&"ConfigMap"));
        assert!(kinds.contains(&"NetworkPolicy"));
        assert_eq!(
            kinds.iter().filter(|kind| **kind == "Deployment").count(),
            5,
            "dispatcher, ingestor, bridge, expiry, risk: {kinds:?}"
        );
        let sts = object(&objects, "StatefulSet");
        let script = sts["spec"]["template"]["spec"]["containers"][0]["args"][0]
            .as_str()
            .unwrap();
        assert!(script.contains("--bootstrap-contracts /etc/options/contracts.json"));
        assert!(script.contains("--bootstrap-risk-policy /etc/options/risk-policy.json"));
        assert!(script.contains("--status-addr 0.0.0.0:7402"));
        let config = object(&objects, "ConfigMap");
        let contracts = config["data"]["contracts.json"].as_str().unwrap();
        assert!(contracts.contains("\"right\": \"Call\""));
        assert!(contracts.contains("\"underlying\": \"QQQ\""));
        let policy = config["data"]["risk-policy.json"].as_str().unwrap();
        assert!(policy.contains("\"underlying\": \"QQQ\""));
        let deployments: Vec<&Value> = objects
            .iter()
            .filter(|object| object["kind"] == "Deployment")
            .collect();
        let dispatcher = deployments
            .iter()
            .find(|object| object["metadata"]["name"] == "options-qqq-dispatcher")
            .unwrap();
        let args = dispatcher["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--targets" && pair[1] == "/etc/options/targets.json"),
            "{args:?}"
        );
        let targets = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == "options-qqq-targets"
            })
            .and_then(|object| object["data"]["targets.json"].as_str())
            .expect("targets config");
        let targets: Value = serde_json::from_str(targets).unwrap();
        assert!(
            targets["targets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|target| target["target"] == 31
                    && target["engine"].as_str().is_some_and(
                        |value| value.contains("-leader.match-eu-1.svc.cluster.local:")
                    )),
            "{targets}"
        );
        let expiry = deployments
            .iter()
            .find(|object| object["metadata"]["name"] == "options-qqq-expiry-1")
            .unwrap();
        let args = expiry["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|arg| arg == "--settlement-price"));
        let risk = deployments
            .iter()
            .find(|object| object["metadata"]["name"] == "options-qqq-risk-1")
            .unwrap();
        let args = risk["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|arg| arg == "--max-decisions"));

        let mut service = catalog
            .option_ledger_services
            .get("options-qqq")
            .cloned()
            .expect("options service");
        service.spec.console_host = "options-ledger.match-eu-1.example".to_string();
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service);
        let objects = render_option_ledger_service(&catalog, "options-qqq", None).unwrap();
        let console = objects
            .iter()
            .find(|object| {
                object["kind"] == "Service" && object["metadata"]["name"] == "options-qqq-console"
            })
            .expect("options console service");
        assert_eq!(
            console["spec"]["selector"]["statefulset.kubernetes.io/pod-name"],
            "options-qqq-0"
        );
        let ingress = objects
            .iter()
            .find(|object| {
                object["kind"] == "Ingress" && object["metadata"]["name"] == "options-qqq-console"
            })
            .expect("options console ingress");
        assert_eq!(
            ingress["spec"]["rules"][0]["host"],
            "options-ledger.match-eu-1.example"
        );
        let policy = object(&objects, "NetworkPolicy");
        let console_admitted = policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                    == "ingress-nginx"
                    && rule["ports"][0]["port"] == 7402
            });
        assert!(console_admitted, "{policy}");
        let manager_admitted = policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["namespaceSelector"]["matchLabels"]["matching.io/role"]
                    == "control-plane"
                    && rule["ports"][0]["port"] == 7402
            });
        assert!(manager_admitted, "{policy}");
    }

    #[test]
    fn option_worker_contracts_are_batched_per_cell() {
        assert_eq!(contract_chunks(&[], 0), vec![Vec::<u32>::new()]);
        assert_eq!(contract_chunks(&[11, 12, 13], 0), vec![vec![11, 12, 13]]);
        assert_eq!(
            contract_chunks(&[11, 12, 13], 2),
            vec![vec![11, 12], vec![13]]
        );
        let ids: Vec<u32> = (1..=1_000).collect();
        assert_eq!(
            contract_chunks(&ids, 256).len(),
            4,
            "a 1,000-contract cell stays at four children per worker type"
        );
        let workers = crate::model::OptionLedgerWorkers::default();
        assert_eq!(workers.contracts_per_worker, 0);
        let args = option_expiry_batch_args("ledger:7400", "/etc/options/expiry-0.json", &workers);
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--contracts-file" && pair[1] == "/etc/options/expiry-0.json"
        }));
    }

    #[test]
    fn perp_ledger_renders_http_status_probes_and_scrape_annotations() {
        use crate::model::LedgerService;
        use crate::model::PerpLedgerService;

        let mut catalog = demo_catalog();
        let ledger: LedgerService = serde_json::from_value(json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:test",
                "replicas": 3
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(ledger.name.clone(), ledger);
        let service: PerpLedgerService = serde_json::from_value(json!({
            "name": "perp-btcusdt",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-perp-ledger:test",
                "replicas": 3,
                "spotLedger": "ledger-ha",
                "readBudget": {
                    "maxInflightReads": 128,
                    "maxInflightReadUnits": 2048,
                    "readUnitsPerSec": 50000
                },
                "markets": [{"symbol": "btcusdt", "target": 31, "instrument": 1}]
            }
        }))
        .unwrap();
        catalog
            .perp_ledger_services
            .insert(service.name.clone(), service);

        let objects = render_perp_ledger_service(&catalog, "perp-btcusdt", None).unwrap();
        let sts = object(&objects, "StatefulSet");
        let container = &sts["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(container["startupProbe"]["httpGet"]["path"], "/health");
        assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/ready");
        assert_eq!(container["readinessProbe"]["httpGet"]["port"], "status");
        assert_eq!(container["livenessProbe"]["httpGet"]["path"], "/health");
        let ports = container["ports"].as_array().unwrap();
        assert!(ports.iter().any(|port| port["name"] == "status"));
        assert_eq!(
            ports.iter().find(|port| port["name"] == "status").unwrap()["containerPort"],
            7202
        );
        let annotations = &sts["spec"]["template"]["metadata"]["annotations"];
        assert_eq!(annotations["prometheus.io/scrape"], "true");
        assert_eq!(annotations["prometheus.io/port"], "7202");
        assert_eq!(annotations["prometheus.io/path"], "/metrics");
        let script = container["args"][0].as_str().unwrap();
        assert!(script.contains("--status-addr 0.0.0.0:7202"), "{script}");
        assert!(script.contains("--max-inflight-reads 128"), "{script}");
        assert!(
            script.contains("--max-inflight-read-units 2048"),
            "{script}"
        );
        assert!(script.contains("--read-units-per-sec 50000"), "{script}");

        let headless = objects
            .iter()
            .find(|object| {
                object["kind"] == "Service" && object["metadata"]["name"] == "perp-btcusdt-headless"
            })
            .expect("headless service");
        assert!(
            headless["spec"]["ports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|port| port["name"] == "status" && port["port"] == 7202)
        );

        let policy = object(&objects, "NetworkPolicy");
        let observability = policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                    == "match-observability"
                    && rule["ports"][0]["port"] == 7202
            });
        assert!(observability, "{policy}");

        let mut worker_catalog = catalog.clone();
        let worker_service = worker_catalog
            .perp_ledger_services
            .get_mut("perp-btcusdt")
            .expect("perp service");
        worker_service.spec.workers.dispatcher = true;
        let worker_objects =
            render_perp_ledger_service(&worker_catalog, "perp-btcusdt", None).unwrap();
        let dispatcher = worker_objects
            .iter()
            .find(|object| {
                object["kind"] == "Deployment"
                    && object["metadata"]["name"] == "perp-btcusdt-dispatcher"
            })
            .expect("perp dispatcher deployment");
        let dispatcher_args: Vec<&str> =
            dispatcher["spec"]["template"]["spec"]["containers"][0]["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap())
                .collect();
        let status_flag = dispatcher_args
            .iter()
            .position(|arg| *arg == "--status-addr")
            .expect("dispatcher status address");
        assert_eq!(dispatcher_args[status_flag + 1], "0.0.0.0:7202");
        let dispatcher_container = &dispatcher["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(dispatcher_container["ports"][0]["containerPort"], 7202);
        let port_name = dispatcher_container["ports"][0]["name"]
            .as_str()
            .expect("dispatcher status port name");
        assert!(
            !port_name.is_empty() && port_name.len() <= 15,
            "Kubernetes port names are limited to 15 characters: {port_name}"
        );
        assert_eq!(
            dispatcher_container["readinessProbe"]["httpGet"]["port"],
            port_name
        );
        assert_eq!(
            dispatcher_container["livenessProbe"]["httpGet"]["port"],
            port_name
        );
        assert_eq!(
            dispatcher_container["readinessProbe"]["httpGet"]["path"],
            "/ready"
        );
        assert_eq!(
            dispatcher_container["livenessProbe"]["httpGet"]["path"],
            "/health"
        );
        assert_eq!(
            dispatcher["spec"]["template"]["metadata"]["annotations"]["prometheus.io/port"],
            "7202"
        );

        let mut service = catalog
            .perp_ledger_services
            .get("perp-btcusdt")
            .cloned()
            .expect("perp service");
        service.spec.console_host = "perp-ledger.match-eu-1.example".to_string();
        catalog
            .perp_ledger_services
            .insert(service.name.clone(), service);
        let objects = render_perp_ledger_service(&catalog, "perp-btcusdt", None).unwrap();
        let console = objects
            .iter()
            .find(|object| {
                object["kind"] == "Service" && object["metadata"]["name"] == "perp-btcusdt-console"
            })
            .expect("perp console service");
        assert_eq!(
            console["spec"]["selector"]["statefulset.kubernetes.io/pod-name"],
            "perp-btcusdt-0"
        );
        let ingress = objects
            .iter()
            .find(|object| {
                object["kind"] == "Ingress" && object["metadata"]["name"] == "perp-btcusdt-console"
            })
            .expect("perp console ingress");
        assert_eq!(
            ingress["spec"]["rules"][0]["host"],
            "perp-ledger.match-eu-1.example"
        );
        let policy = object(&objects, "NetworkPolicy");
        let console_admitted = policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                    == "ingress-nginx"
                    && rule["ports"][0]["port"] == 7202
            });
        assert!(console_admitted, "{policy}");
        let manager_admitted = policy["spec"]["ingress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| {
                rule["from"][0]["namespaceSelector"]["matchLabels"]["matching.io/role"]
                    == "control-plane"
                    && rule["ports"][0]["port"] == 7202
            });
        assert!(manager_admitted, "{policy}");
    }

    fn delivery_catalog() -> Catalog {
        let mut catalog = demo_catalog();
        let ledger: LedgerService = serde_json::from_value(json!({
            "name": "ledger-ha",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-ledger:test",
                "replicas": 3
            }
        }))
        .unwrap();
        catalog.ledger_services.insert(ledger.name.clone(), ledger);

        let shard = catalog.shards.get_mut("fx-eu-01").unwrap();
        shard.spec.packing.mode = PackingMode::Supervisor;
        shard.spec.packing.max_processes_per_pod = 4;

        let symbol: TradingSymbol = serde_json::from_value(json!({
            "name": "btcusd-261225",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 101,
                "base": { "code": "BTC", "class": "crypto", "decimals": 8 },
                "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                "priceDecimals": 2,
                "priceTick": "0.1",
                "baseLot": "1",
                "feeAssetPolicy": "quote",
                "stp": "cancel_resting"
            }
        }))
        .unwrap();
        catalog.symbols.insert(symbol.name.clone(), symbol);
        let deployment: SymbolDeployment = serde_json::from_value(json!({
            "name": "btcusd-261225-g1",
            "namespace": "match-eu-1",
            "spec": {
                "symbolRef": "btcusd-261225",
                "generation": 1,
                "shardRef": "fx-eu-01",
                "placement": { "slot": 2, "httpPort": 21003 },
                "desiredState": "Active"
            }
        }))
        .unwrap();
        catalog
            .deployments
            .insert(deployment.name.clone(), deployment);
        let route: crate::model::SymbolRoute = serde_json::from_value(json!({
            "name": "btcusd-261225",
            "namespace": "match-eu-1",
            "spec": {
                "symbolRef": "btcusd-261225",
                "cellRef": "eu-1",
                "activeDeploymentRef": "btcusd-261225-g1",
                "state": "Active"
            }
        }))
        .unwrap();
        catalog.routes.insert(route.name.clone(), route);

        let service: DeliveryLedgerService = serde_json::from_value(json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:test",
                "replicas": 1,
                "storage": { "className": "local-path", "size": "1Gi" },
                "apiPort": 7500,
                "instancePrefix": "delivery",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "contracts": [
                    {
                        "symbol": "btcusdt",
                        "target": 1,
                        "contract": 1,
                        "expiryTs": 1798185600000_u64,
                        "displayAlias": "BTCUSD_QUARTER",
                        "mark": { "mockIndex": "60000" }
                    },
                    {
                        "symbol": "btcusd-261225",
                        "target": 2,
                        "contract": 2,
                        "contractType": "nextQuarter",
                        "displayAlias": "BTCUSD_NEXT_QUARTER",
                        "expiryTs": 1806048000000_u64,
                        "mark": { "live": false, "mockIndex": "61000" }
                    }
                ]
            }
        }))
        .unwrap();
        catalog
            .delivery_ledger_services
            .insert(service.name.clone(), service);
        catalog
    }

    fn find_named<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
        objects
            .iter()
            .find(|object| object["kind"] == kind && object["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("missing {kind} {name}"))
    }

    #[test]
    fn delivery_ledger_renders_voters_contracts_and_worker_supervisor() {
        let catalog = delivery_catalog();
        let objects = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap();

        let sts = find_named(&objects, "StatefulSet", "delivery-btc");
        assert_eq!(sts["spec"]["updateStrategy"]["type"], "OnDelete");
        assert_eq!(sts["spec"]["replicas"], 1);
        assert_eq!(
            sts["spec"]["selector"]["matchLabels"],
            json!({
                "app.kubernetes.io/name": "match-delivery-ledger",
                "app.kubernetes.io/instance": "delivery-btc"
            })
        );
        let container = &sts["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(container["name"], "delivery-ledger");
        let script = container["args"][0].as_str().unwrap();
        assert!(script.contains("--id \"${POD_ORDINAL}\""), "{script}");
        assert!(script.contains("--api-addr 0.0.0.0:7500"), "{script}");
        assert!(script.contains("--raft-addr 0.0.0.0:7501"), "{script}");
        assert!(script.contains("--status-addr 0.0.0.0:7502"), "{script}");
        assert!(
            script.contains("--bootstrap-contracts /etc/delivery/contracts.json"),
            "{script}"
        );
        assert!(script.contains("--max-inflight-reads 256"), "{script}");
        assert!(script.contains("--init"), "{script}");
        assert!(
            script.contains(
                "0=delivery-btc-0.delivery-btc-headless.${POD_NAMESPACE}.svc.cluster.local:7501"
            ),
            "{script}"
        );
        let mounts = container["volumeMounts"].as_array().unwrap();
        assert!(
            mounts.iter().any(|mount| {
                mount["mountPath"] == "/etc/delivery" && mount["readOnly"] == true
            })
        );
        let volumes = sts["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .unwrap();
        assert!(
            volumes
                .iter()
                .any(|volume| { volume["configMap"]["name"] == "delivery-btc-contracts" })
        );

        for suffix in ["headless", "", "console", "mark"] {
            let name = if suffix.is_empty() {
                "delivery-btc".to_string()
            } else {
                format!("delivery-btc-{suffix}")
            };
            find_named(&objects, "Service", &name);
        }
        let headless = find_named(&objects, "Service", "delivery-btc-headless");
        assert_eq!(headless["spec"]["clusterIP"], "None");
        assert_eq!(headless["spec"]["publishNotReadyAddresses"], true);
        let mark = find_named(&objects, "Service", "delivery-btc-mark");
        assert_eq!(mark["spec"]["ports"][0]["port"], 7505);
        assert_eq!(mark["spec"]["ports"][0]["name"], "mark");
        assert_eq!(
            mark["spec"]["selector"]["app.kubernetes.io/component"],
            "worker-supervisor"
        );
        find_named(&objects, "PodDisruptionBudget", "delivery-btc");
        find_named(&objects, "NetworkPolicy", "delivery-btc");

        let contracts_cm = find_named(&objects, "ConfigMap", "delivery-btc-contracts");
        let contracts: Value =
            serde_json::from_str(contracts_cm["data"]["contracts.json"].as_str().unwrap()).unwrap();
        let contracts = contracts.as_array().unwrap();
        assert_eq!(contracts.len(), 2);
        let first = &contracts[0];
        assert_eq!(first["contract"], 1);
        assert_eq!(first["target"], 1);
        assert_eq!(first["symbolId"], 3);
        assert_eq!(first["base"], "BTC");
        assert_eq!(first["quote"], "USDT");
        assert_eq!(first["multiplier"], "100");
        assert_eq!(first["priceTick"], "0.1");
        assert_eq!(first["maxLeverage"], 20);
        assert_eq!(first["settlementFee"], "0.0005");
        assert_eq!(first["expiryTs"], 1_798_185_600_000_u64);
        assert_eq!(first["lastTradeTs"], 1_798_185_600_000_u64);
        assert_eq!(first["settlementTs"], 1_798_185_605_000_u64);
        assert_eq!(first["status"], "Trading");
        assert_eq!(first["contractType"], "currentQuarter");
        assert_eq!(first["displayAlias"], "BTCUSD_QUARTER");
        assert_eq!(first["mockIndex"], "60000");
        let tiers = first["marginTiers"].as_array().unwrap();
        assert_eq!(tiers.len(), 1);
        assert_eq!(tiers[0]["maxNotionalBase"], "1000000");
        assert_eq!(tiers[0]["maxLeverage"], 20);
        assert_eq!(tiers[0]["maintenanceMarginRate"], "0.01");
        assert_eq!(tiers[0]["maintenanceAmountBase"], "0");
        let second = &contracts[1];
        assert_eq!(second["contract"], 2);
        assert_eq!(second["contractType"], "nextQuarter");
        assert_eq!(second["status"], "Trading");
        assert_eq!(second["mockIndex"], "61000");

        let workers_cm = find_named(&objects, "ConfigMap", "delivery-btc-workers");
        let workers: Value =
            serde_json::from_str(workers_cm["data"]["workers.json"].as_str().unwrap()).unwrap();
        let children = workers["workers"].as_array().unwrap();
        assert_eq!(children.len(), 6);
        let child = |name: &str| {
            children
                .iter()
                .find(|child| child["name"] == name)
                .unwrap_or_else(|| panic!("missing worker {name}"))
        };
        let args = |name: &str| -> Vec<String> {
            child(name)["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            child("dispatcher")["binary"],
            "/usr/local/bin/delivery-dispatcher"
        );
        let dispatcher = args("dispatcher");
        assert!(
            dispatcher
                .contains(&"1=me-btcusdt-leader.match-eu-1.svc.cluster.local:21001=1".to_string()),
            "{dispatcher:?}"
        );
        assert!(
            dispatcher
                .contains(&"2=fx-eu-01-slot-2.match-eu-1.svc.cluster.local:21003=2".to_string()),
            "{dispatcher:?}"
        );
        assert!(
            dispatcher
                .windows(2)
                .any(|pair| pair[0] == "--cell" && pair[1] == "0")
        );
        let ingestor = args("ingestor");
        assert!(
            ingestor.contains(&"--start-at-oldest".to_string()),
            "a new delivery target must replay retained events instead of tail-starting: {ingestor:?}"
        );
        assert!(
            ingestor.contains(
                &"1=me-btcusdt-leader.match-eu-1.svc.cluster.local:21001=1=1".to_string()
            ),
            "{ingestor:?}"
        );
        assert!(
            ingestor
                .contains(&"2=fx-eu-01-slot-2.match-eu-1.svc.cluster.local:21003=2=2".to_string()),
            "{ingestor:?}"
        );
        let bridge = args("bridge");
        assert!(bridge.windows(2).any(|pair| {
            pair[0] == "--delivery-addr"
                && pair[1] == "delivery-btc.match-eu-1.svc.cluster.local:7500"
        }));
        assert!(bridge.windows(2).any(|pair| {
            pair[0] == "--spot-addr" && pair[1] == "ledger-ha.match-eu-1.svc.cluster.local:7100"
        }));
        assert!(
            bridge
                .windows(2)
                .any(|pair| { pair[0] == "--escrow-user" && pair[1] == "18446744073709551615" })
        );
        assert!(
            bridge
                .windows(2)
                .any(|pair| pair[0] == "--asset" && pair[1] == "BTC")
        );
        assert!(
            bridge
                .windows(2)
                .any(|pair| pair[0] == "--poll-ms" && pair[1] == "250")
        );
        assert!(bridge.windows(2).any(|pair| {
            pair[0] == "--spot-route"
                && pair[1] == "0:max=ledger-ha.match-eu-1.svc.cluster.local:7100"
        }));
        assert_eq!(bridge.last().map(String::as_str), Some("run"));
        let mark = args("mark");
        assert!(mark.windows(2).any(|pair| {
            pair[0] == "--contracts-file" && pair[1] == "/etc/delivery/contracts.json"
        }));
        assert!(
            mark.windows(2)
                .any(|pair| pair[0] == "--listen" && pair[1] == "0.0.0.0:7505")
        );
        assert!(mark.contains(&"--live".to_string()));
        let expiry = args("expiry");
        assert_eq!(expiry.iter().filter(|arg| *arg == "--contract").count(), 2);
        assert!(
            expiry
                .windows(2)
                .any(|pair| { pair[0] == "--mark-addr" && pair[1] == "http://127.0.0.1:7505" })
        );
        assert!(
            expiry
                .windows(2)
                .any(|pair| pair[0] == "--interval-ms" && pair[1] == "5000")
        );
        assert!(
            expiry
                .windows(2)
                .any(|pair| pair[0] == "--max-positions" && pair[1] == "1000")
        );
        assert!(
            expiry
                .windows(2)
                .any(|pair| { pair[0] == "--settlement-window-ms" && pair[1] == "1800000" })
        );
        assert!(
            expiry
                .windows(2)
                .any(|pair| { pair[0] == "--settlement-samples" && pair[1] == "1800" })
        );
        let liquidator = args("liquidator");
        assert_eq!(
            liquidator.iter().filter(|arg| *arg == "--contract").count(),
            2
        );
        assert!(
            liquidator
                .windows(2)
                .any(|pair| pair[0] == "--worker-id" && pair[1] == "1")
        );
        assert!(
            liquidator
                .windows(2)
                .any(|pair| { pair[0] == "--max-decisions" && pair[1] == "32" })
        );

        let worker = find_named(&objects, "Deployment", "delivery-btc-workers");
        assert_eq!(worker["spec"]["replicas"], 1);
        assert_eq!(
            worker["spec"]["selector"]["matchLabels"],
            json!({
                "app.kubernetes.io/name": "match-delivery-ledger",
                "app.kubernetes.io/instance": "delivery-btc",
                "app.kubernetes.io/component": "worker-supervisor"
            })
        );
        let wc = &worker["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            wc["command"][0],
            "/usr/local/bin/delivery-worker-supervisor"
        );
        let wargs: Vec<&str> = wc["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(wargs.windows(2).any(|pair| {
            pair[0] == "--config" && pair[1] == "/etc/delivery-supervisor/workers.json"
        }));
        assert!(
            wargs
                .windows(2)
                .any(|pair| pair[0] == "--supervisor-addr" && pair[1] == "0.0.0.0:9090")
        );
        assert!(
            wargs
                .windows(2)
                .any(|pair| pair[0] == "--max-processes" && pair[1] == "64")
        );
        assert_eq!(wc["ports"][1]["containerPort"], 7505);
        assert_eq!(wc["ports"][1]["name"], "mark");
        assert_eq!(wc["resources"]["requests"]["cpu"], "50m");
        assert_eq!(wc["resources"]["requests"]["memory"], "128Mi");
        assert_eq!(wc["resources"]["limits"]["cpu"], "750m");
        assert_eq!(wc["resources"]["limits"]["memory"], "768Mi");
        assert_eq!(wc["securityContext"]["readOnlyRootFilesystem"], true);
        let wmounts = wc["volumeMounts"].as_array().unwrap();
        assert!(
            wmounts
                .iter()
                .any(|mount| mount["mountPath"] == "/etc/delivery-supervisor")
        );
        assert!(
            wmounts.iter().any(|mount| {
                mount["mountPath"] == "/etc/delivery" && mount["readOnly"] == true
            })
        );
    }

    #[test]
    fn delivery_ledger_paused_scales_voters_and_workers_to_zero() {
        let mut catalog = delivery_catalog();
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .paused = true;
        let objects = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap();
        let sts = find_named(&objects, "StatefulSet", "delivery-btc");
        assert_eq!(sts["spec"]["replicas"], 0);
        let worker = find_named(&objects, "Deployment", "delivery-btc-workers");
        assert_eq!(worker["spec"]["replicas"], 0);
    }

    #[test]
    fn delivery_ledger_render_validates_contracts_and_engines() {
        let mut catalog = delivery_catalog();
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .replicas = 2;
        let error = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap_err();
        assert_eq!(error.issues[0].code, "delivery_ledger_service_replicas");

        let mut catalog = delivery_catalog();
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .asset = "ETH".to_string();
        let error = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap_err();
        assert_eq!(error.issues[0].code, "delivery_ledger_service_asset");

        let mut catalog = delivery_catalog();
        let service = catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap();
        service.spec.contracts[1].target = service.spec.contracts[0].target;
        let error = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap_err();
        assert_eq!(error.issues[0].code, "delivery_ledger_service_contract");

        let mut catalog = delivery_catalog();
        catalog
            .delivery_ledger_services
            .get_mut("delivery-btc")
            .unwrap()
            .spec
            .contracts[1]
            .symbol = "missing-symbol".to_string();
        let error = render_delivery_ledger_service(&catalog, "delivery-btc", None).unwrap_err();
        assert_eq!(error.issues[0].code, "delivery_ledger_service_symbol");
    }

    #[test]
    fn delivery_registration_phase_prefers_the_live_projection() {
        let contract: crate::model::DeliveryContractSpec = serde_json::from_value(json!({
            "symbol": "btcusd-270326",
            "expiryTs": 1_806_048_000_000u64,
            "status": "Trading",
        }))
        .unwrap();
        for (live, expected) in [
            (crate::model::LiveContractPhase::Ready, "listed"),
            (crate::model::LiveContractPhase::Trading, "trading"),
            (crate::model::LiveContractPhase::CloseOnly, "close_only"),
            (crate::model::LiveContractPhase::Expired, "expired"),
            (crate::model::LiveContractPhase::Settling, "settling"),
            (crate::model::LiveContractPhase::Settled, "settled"),
            (crate::model::LiveContractPhase::Delisted, "delisted"),
        ] {
            assert_eq!(
                delivery_registration_phase(&contract, Some(live)),
                expected,
                "{live:?}"
            );
        }
        assert_eq!(delivery_registration_phase(&contract, None), "trading");
        let delisted: crate::model::DeliveryContractSpec = serde_json::from_value(json!({
            "symbol": "btcusd-261225",
            "expiryTs": 1_798_185_600_000u64,
            "status": "Delisted",
        }))
        .unwrap();
        assert_eq!(delivery_registration_phase(&delisted, None), "delisted");
    }
}
