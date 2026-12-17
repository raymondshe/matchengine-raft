//! CRD-backed desired state.
//!
//! The manager never talks to etcd. It writes the sixteen catalog CRDs through the Kubernetes API
//! server, bootstraps its cache from list calls and keeps it fresh with one watcher per kind.
//! Status is written through the CRD status subresource and is rate-limited; audit history stays
//! in memory (an external append-only store in production) and is never persisted in etcd.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use kube::Client;
use kube::api::{Api, ApiResource, DeleteParams, DynamicObject, ListParams, PostParams};
use kube::runtime::watcher::{self, Event};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::error::ApiError;
use crate::model::{
    Cell, LedgerService, LiveContract, MarketDataService, OptionExpiry, OptionLedgerService,
    OptionSeries, OptionUnderlying, OptionsRiskPolicy, OrderSystem, PerpLedgerService,
    SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, TradingTerminal,
};
use crate::store::{Catalog, CatalogStore};

/// CRD API group. The version is deliberately one shared version for every catalog kind.
pub const GROUP: &str = "matching.io";
pub const VERSION: &str = "v1";
pub const DEFAULT_NAMESPACE: &str = "match-eu-1";

/// One of the control-plane CRD kinds. Fifteen are desired-state catalog
/// CRDs; `LiveContract` is the operator-written read model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CrdKind {
    Cell,
    Shard,
    Symbol,
    Deployment,
    Route,
    MarketData,
    OrderSystem,
    LedgerService,
    PerpLedgerService,
    OptionUnderlying,
    OptionExpiry,
    OptionSeries,
    OptionsRiskPolicy,
    OptionLedgerService,
    TradingTerminal,
    LiveContract,
}

impl CrdKind {
    pub const ALL: [Self; 16] = [
        Self::Cell,
        Self::Shard,
        Self::Symbol,
        Self::Deployment,
        Self::Route,
        Self::MarketData,
        Self::OrderSystem,
        Self::LedgerService,
        Self::PerpLedgerService,
        Self::OptionUnderlying,
        Self::OptionExpiry,
        Self::OptionSeries,
        Self::OptionsRiskPolicy,
        Self::OptionLedgerService,
        Self::TradingTerminal,
        Self::LiveContract,
    ];

    pub fn kind(self) -> &'static str {
        match self {
            Self::Cell => "Cell",
            Self::Shard => "SymbolShard",
            Self::Symbol => "TradingSymbol",
            Self::Deployment => "SymbolDeployment",
            Self::Route => "SymbolRoute",
            Self::MarketData => "MarketDataService",
            Self::OrderSystem => "OrderSystem",
            Self::LedgerService => "LedgerService",
            Self::PerpLedgerService => "PerpLedgerService",
            Self::OptionUnderlying => "OptionUnderlying",
            Self::OptionExpiry => "OptionExpiry",
            Self::OptionSeries => "OptionSeries",
            Self::OptionsRiskPolicy => "OptionsRiskPolicy",
            Self::OptionLedgerService => "OptionLedgerService",
            Self::TradingTerminal => "TradingTerminal",
            Self::LiveContract => "LiveContract",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Cell => "cells",
            Self::Shard => "symbolshards",
            Self::Symbol => "tradingsymbols",
            Self::Deployment => "symboldeployments",
            Self::Route => "symbolroutes",
            Self::MarketData => "marketdataservices",
            Self::OrderSystem => "ordersystems",
            Self::LedgerService => "ledgerservices",
            Self::PerpLedgerService => "perp-ledgerservices",
            Self::OptionUnderlying => "optionunderlyings",
            Self::OptionExpiry => "optionexpiries",
            Self::OptionSeries => "optionseries",
            Self::OptionsRiskPolicy => "optionsriskpolicies",
            Self::OptionLedgerService => "option-ledgerservices",
            Self::TradingTerminal => "tradingterminals",
            Self::LiveContract => "livecontracts",
        }
    }

    pub fn singular(self) -> &'static str {
        match self {
            Self::Cell => "cell",
            Self::Shard => "symbolshard",
            Self::Symbol => "tradingsymbol",
            Self::Deployment => "symboldeployment",
            Self::Route => "symbolroute",
            Self::MarketData => "marketdataservice",
            Self::OrderSystem => "ordersystem",
            Self::LedgerService => "ledgerservice",
            Self::PerpLedgerService => "perp-ledgerservice",
            Self::OptionUnderlying => "optionunderlying",
            Self::OptionExpiry => "optionexpiry",
            Self::OptionSeries => "optionseries",
            Self::OptionsRiskPolicy => "optionsriskpolicy",
            Self::OptionLedgerService => "option-ledgerservice",
            Self::TradingTerminal => "tradingterminal",
            Self::LiveContract => "livecontract",
        }
    }

    pub fn api_resource(self) -> ApiResource {
        ApiResource {
            group: GROUP.to_string(),
            version: VERSION.to_string(),
            api_version: format!("{GROUP}/{VERSION}"),
            kind: self.kind().to_string(),
            plural: self.plural().to_string(),
        }
    }

    fn from_kind(kind: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.kind() == kind)
    }
}

/// Resolve a dynamic object's kind to one of the catalog CRDs.
pub fn object_kind(object: &DynamicObject) -> Option<CrdKind> {
    object
        .types
        .as_ref()
        .and_then(|types| CrdKind::from_kind(&types.kind))
}

/// Generate the sixteen control-plane CustomResourceDefinition manifests.
///
/// The schema deliberately preserves unknown fields inside `spec`/`status`: the manager already
/// validates the catalog before writing it, and the exact typed CRD schema is a follow-up. The
/// important contract here is the group/version, names, namespacing and the status subresource.
pub fn crd_manifests() -> Vec<Value> {
    let mut manifests: Vec<Value> = CrdKind::ALL
        .into_iter()
        .map(|kind| {
            json!({
                "apiVersion": "apiextensions.k8s.io/v1",
                "kind": "CustomResourceDefinition",
                "metadata": {
                    "name": format!("{}.{GROUP}", kind.plural()),
                },
                "spec": {
                    "group": GROUP,
                    "scope": "Namespaced",
                    "names": {
                        "kind": kind.kind(),
                        "listKind": format!("{}List", kind.kind()),
                        "plural": kind.plural(),
                        "singular": kind.singular(),
                    },
                    "versions": [{
                        "name": VERSION,
                        "served": true,
                        "storage": true,
                        "additionalPrinterColumns": [
                            {
                                "name": "Phase",
                                "type": "string",
                                "jsonPath": ".status.phase"
                            },
                            {
                                "name": "Age",
                                "type": "date",
                                "jsonPath": ".metadata.creationTimestamp"
                            }
                        ],
                        "subresources": {
                            "status": {}
                        },
                        "schema": {
                            "openAPIV3Schema": {
                                "type": "object",
                                "properties": {
                                    "spec": {
                                        "type": "object",
                                        "x-kubernetes-preserve-unknown-fields": true
                                    },
                                    "status": {
                                        "type": "object",
                                        "x-kubernetes-preserve-unknown-fields": true
                                    }
                                }
                            }
                        }
                    }]
                }
            })
        })
        .collect();
    // Auxiliary CRD for the market-data data plane. The manager store does not
    // model it yet; the operations plan/controller writes registrations and the
    // market-data service lists them read-only through the API server.
    manifests.push(json!({
        "apiVersion": "apiextensions.k8s.io/v1",
        "kind": "CustomResourceDefinition",
        "metadata": {
            "name": format!("marketdataregistrations.{GROUP}"),
        },
        "spec": {
            "group": GROUP,
            "scope": "Namespaced",
            "names": {
                "kind": "MarketDataRegistration",
                "listKind": "MarketDataRegistrationList",
                "plural": "marketdataregistrations",
                "singular": "marketdataregistration",
            },
            "versions": [{
                "name": VERSION,
                "served": true,
                "storage": true,
                "additionalPrinterColumns": [
                    {
                        "name": "Symbol",
                        "type": "string",
                        "jsonPath": ".spec.symbol"
                    },
                    {
                        "name": "Product",
                        "type": "string",
                        "jsonPath": ".spec.product"
                    },
                    {
                        "name": "Feed",
                        "type": "string",
                        "jsonPath": ".spec.feed.transport"
                    },
                    {
                        "name": "Age",
                        "type": "date",
                        "jsonPath": ".metadata.creationTimestamp"
                    }
                ],
                "subresources": {
                    "status": {}
                },
                "schema": {
                    "openAPIV3Schema": {
                        "type": "object",
                        "properties": {
                            "spec": {
                                "type": "object",
                                "x-kubernetes-preserve-unknown-fields": true
                            },
                            "status": {
                                "type": "object",
                                "x-kubernetes-preserve-unknown-fields": true
                            }
                        }
                    }
                }
            }]
        }
    }));
    manifests
}

/// Render the CRDs as a multi-document YAML file suitable for `kubectl apply -f`.
pub fn crd_manifest_yaml() -> Result<String, ApiError> {
    let mut out = String::new();
    for (index, manifest) in crd_manifests().iter().enumerate() {
        if index > 0 {
            out.push_str("---\n");
        }
        out.push_str(
            &serde_yaml::to_string(manifest)
                .map_err(|error| ApiError::internal(format!("encode CRD YAML: {error}")))?,
        );
    }
    Ok(out)
}

fn namespace_or_default(namespace: &str, default_namespace: &str) -> String {
    if namespace.trim().is_empty() {
        default_namespace.to_string()
    } else {
        namespace.to_string()
    }
}

fn object_with_spec_status<T: Serialize, S: Serialize>(
    kind: CrdKind,
    name: &str,
    namespace: &str,
    spec: &T,
    status: Option<&S>,
    default_namespace: &str,
) -> DynamicObject {
    let mut data = json!({ "spec": spec });
    if let Some(status) = status {
        data["status"] = json!(status);
    }
    DynamicObject::new(name, &kind.api_resource())
        .within(&namespace_or_default(namespace, default_namespace))
        .data(data)
}

pub fn cell_object(cell: &Cell, default_namespace: &str) -> DynamicObject {
    object_with_spec_status::<_, ()>(
        CrdKind::Cell,
        &cell.name,
        &cell.namespace,
        &cell.spec,
        None,
        default_namespace,
    )
}

pub fn shard_object(shard: &SymbolShard, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::Shard,
        &shard.name,
        &shard.namespace,
        &shard.spec,
        Some(&shard.status),
        default_namespace,
    )
}

pub fn symbol_object(symbol: &TradingSymbol, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::Symbol,
        &symbol.name,
        &symbol.namespace,
        &symbol.spec,
        Some(&symbol.status),
        default_namespace,
    )
}

pub fn deployment_object(deployment: &SymbolDeployment, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::Deployment,
        &deployment.name,
        &deployment.namespace,
        &deployment.spec,
        Some(&deployment.status),
        default_namespace,
    )
}

pub fn route_object(route: &SymbolRoute, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::Route,
        &route.name,
        &route.namespace,
        &route.spec,
        Some(&route.status),
        default_namespace,
    )
}

pub fn market_data_service_object(
    service: &MarketDataService,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::MarketData,
        &service.name,
        &service.namespace,
        &service.spec,
        Some(&service.status),
        default_namespace,
    )
}

pub fn order_system_object(system: &OrderSystem, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OrderSystem,
        &system.name,
        &system.namespace,
        &system.spec,
        Some(&system.status),
        default_namespace,
    )
}

pub fn ledger_service_object(service: &LedgerService, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::LedgerService,
        &service.name,
        &service.namespace,
        &service.spec,
        Some(&service.status),
        default_namespace,
    )
}

pub fn perp_ledger_service_object(
    service: &PerpLedgerService,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::PerpLedgerService,
        &service.name,
        &service.namespace,
        &service.spec,
        Some(&service.status),
        default_namespace,
    )
}

pub fn option_underlying_object(
    underlying: &OptionUnderlying,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OptionUnderlying,
        &underlying.name,
        &underlying.namespace,
        &underlying.spec,
        Some(&underlying.status),
        default_namespace,
    )
}

pub fn option_expiry_object(expiry: &OptionExpiry, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OptionExpiry,
        &expiry.name,
        &expiry.namespace,
        &expiry.spec,
        Some(&expiry.status),
        default_namespace,
    )
}

pub fn option_series_object(series: &OptionSeries, default_namespace: &str) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OptionSeries,
        &series.name,
        &series.namespace,
        &series.spec,
        Some(&series.status),
        default_namespace,
    )
}

pub fn options_risk_policy_object(
    policy: &OptionsRiskPolicy,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OptionsRiskPolicy,
        &policy.name,
        &policy.namespace,
        &policy.spec,
        Some(&policy.status),
        default_namespace,
    )
}

pub fn option_ledger_service_object(
    service: &OptionLedgerService,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::OptionLedgerService,
        &service.name,
        &service.namespace,
        &service.spec,
        Some(&service.status),
        default_namespace,
    )
}

pub fn trading_terminal_object(
    terminal: &TradingTerminal,
    default_namespace: &str,
) -> DynamicObject {
    object_with_spec_status(
        CrdKind::TradingTerminal,
        &terminal.name,
        &terminal.namespace,
        &terminal.spec,
        Some(&terminal.status),
        default_namespace,
    )
}

/// Build the CRD object for one projected live contract. Labels let readers
/// watch a product/cell/family slice without parsing every status.
pub fn live_contract_object(contract: &LiveContract, default_namespace: &str) -> DynamicObject {
    let mut object = object_with_spec_status(
        CrdKind::LiveContract,
        &contract.name,
        &contract.namespace,
        &contract.spec,
        Some(&contract.status),
        default_namespace,
    );
    let labels = object.metadata.labels.get_or_insert_with(BTreeMap::new);
    labels.insert("matching.io/live-contract".to_string(), "true".to_string());
    labels.insert(
        "matching.io/product".to_string(),
        contract.spec.product.as_str().to_string(),
    );
    labels.insert("matching.io/cell".to_string(), contract.spec.cell.clone());
    if !contract.spec.family.is_empty() {
        labels.insert(
            "matching.io/contract-family".to_string(),
            contract.spec.family.clone(),
        );
    }
    object
}

fn metadata_namespace(object: &DynamicObject, default_namespace: &str) -> String {
    object
        .metadata
        .namespace
        .clone()
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or_else(|| default_namespace.to_string())
}

fn parse_spec<T: DeserializeOwned>(object: &DynamicObject) -> Option<T> {
    serde_json::from_value(object.data.get("spec")?.clone()).ok()
}

fn parse_status<T: DeserializeOwned + Default>(object: &DynamicObject) -> T {
    object
        .data
        .get("status")
        .and_then(|status| serde_json::from_value(status.clone()).ok())
        .unwrap_or_default()
}

fn parse_name(object: &DynamicObject) -> Option<String> {
    object.metadata.name.clone()
}

pub fn cell_from_object(object: &DynamicObject) -> Option<Cell> {
    Some(Cell {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
    })
}

pub fn shard_from_object(object: &DynamicObject) -> Option<SymbolShard> {
    Some(SymbolShard {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn symbol_from_object(object: &DynamicObject) -> Option<TradingSymbol> {
    Some(TradingSymbol {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn deployment_from_object(object: &DynamicObject) -> Option<SymbolDeployment> {
    Some(SymbolDeployment {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn route_from_object(object: &DynamicObject) -> Option<SymbolRoute> {
    Some(SymbolRoute {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn market_data_service_from_object(object: &DynamicObject) -> Option<MarketDataService> {
    Some(MarketDataService {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn order_system_from_object(object: &DynamicObject) -> Option<OrderSystem> {
    Some(OrderSystem {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn ledger_service_from_object(object: &DynamicObject) -> Option<LedgerService> {
    Some(LedgerService {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn perp_ledger_service_from_object(object: &DynamicObject) -> Option<PerpLedgerService> {
    Some(PerpLedgerService {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn option_underlying_from_object(object: &DynamicObject) -> Option<OptionUnderlying> {
    Some(OptionUnderlying {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn option_expiry_from_object(object: &DynamicObject) -> Option<OptionExpiry> {
    Some(OptionExpiry {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn option_series_from_object(object: &DynamicObject) -> Option<OptionSeries> {
    Some(OptionSeries {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn options_risk_policy_from_object(object: &DynamicObject) -> Option<OptionsRiskPolicy> {
    Some(OptionsRiskPolicy {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn option_ledger_service_from_object(object: &DynamicObject) -> Option<OptionLedgerService> {
    Some(OptionLedgerService {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn trading_terminal_from_object(object: &DynamicObject) -> Option<TradingTerminal> {
    Some(TradingTerminal {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

pub fn live_contract_from_object(object: &DynamicObject) -> Option<LiveContract> {
    Some(LiveContract {
        name: parse_name(object)?,
        namespace: metadata_namespace(object, DEFAULT_NAMESPACE),
        spec: parse_spec(object)?,
        status: parse_status(object),
    })
}

/// Convert a catalog to its fifteen desired-state CRD object sets, used for CRD/etcd backup and restore tests.
pub fn catalog_to_objects(catalog: &Catalog, default_namespace: &str) -> Vec<DynamicObject> {
    let mut objects = Vec::new();
    objects.extend(
        catalog
            .cells
            .values()
            .map(|cell| cell_object(cell, default_namespace)),
    );
    objects.extend(
        catalog
            .shards
            .values()
            .map(|shard| shard_object(shard, default_namespace)),
    );
    objects.extend(
        catalog
            .symbols
            .values()
            .map(|symbol| symbol_object(symbol, default_namespace)),
    );
    objects.extend(
        catalog
            .deployments
            .values()
            .map(|deployment| deployment_object(deployment, default_namespace)),
    );
    objects.extend(
        catalog
            .routes
            .values()
            .map(|route| route_object(route, default_namespace)),
    );
    objects.extend(
        catalog
            .market_data_services
            .values()
            .map(|service| market_data_service_object(service, default_namespace)),
    );
    objects.extend(
        catalog
            .order_systems
            .values()
            .map(|system| order_system_object(system, default_namespace)),
    );
    objects.extend(
        catalog
            .ledger_services
            .values()
            .map(|service| ledger_service_object(service, default_namespace)),
    );
    objects.extend(
        catalog
            .perp_ledger_services
            .values()
            .map(|service| perp_ledger_service_object(service, default_namespace)),
    );
    objects.extend(
        catalog
            .option_underlyings
            .values()
            .map(|underlying| option_underlying_object(underlying, default_namespace)),
    );
    objects.extend(
        catalog
            .option_expiries
            .values()
            .map(|expiry| option_expiry_object(expiry, default_namespace)),
    );
    objects.extend(
        catalog
            .option_series
            .values()
            .map(|series| option_series_object(series, default_namespace)),
    );
    objects.extend(
        catalog
            .options_risk_policies
            .values()
            .map(|policy| options_risk_policy_object(policy, default_namespace)),
    );
    objects.extend(
        catalog
            .option_ledger_services
            .values()
            .map(|service| option_ledger_service_object(service, default_namespace)),
    );
    objects.extend(
        catalog
            .trading_terminals
            .values()
            .map(|terminal| trading_terminal_object(terminal, default_namespace)),
    );
    objects
}

/// Rebuild a catalog from CRD objects. Audit history is intentionally not part of CRDs.
pub fn catalog_from_objects(
    objects: impl IntoIterator<Item = DynamicObject>,
    default_namespace: &str,
) -> Catalog {
    let mut catalog = Catalog::default();
    for object in objects {
        let kind = object
            .types
            .as_ref()
            .and_then(|types| CrdKind::from_kind(&types.kind));
        let Some(kind) = kind else { continue };
        upsert_object(&mut catalog, kind, &object, default_namespace);
    }
    catalog
}

fn upsert_object(
    catalog: &mut Catalog,
    kind: CrdKind,
    object: &DynamicObject,
    default_namespace: &str,
) {
    let namespace = metadata_namespace(object, default_namespace);
    match kind {
        CrdKind::Cell => {
            if let Some(mut cell) = cell_from_object(object) {
                cell.namespace = namespace.clone();
                catalog.cells.insert(cell.name.clone(), cell);
            }
        }
        CrdKind::Shard => {
            if let Some(mut shard) = shard_from_object(object) {
                shard.namespace = namespace.clone();
                catalog.shards.insert(shard.name.clone(), shard);
            }
        }
        CrdKind::Symbol => {
            if let Some(mut symbol) = symbol_from_object(object) {
                symbol.namespace = namespace.clone();
                catalog.symbols.insert(symbol.name.clone(), symbol);
            }
        }
        CrdKind::Deployment => {
            if let Some(mut deployment) = deployment_from_object(object) {
                deployment.namespace = namespace.clone();
                catalog
                    .deployments
                    .insert(deployment.name.clone(), deployment);
            }
        }
        CrdKind::Route => {
            if let Some(mut route) = route_from_object(object) {
                route.namespace = namespace.clone();
                catalog.routes.insert(route.name.clone(), route);
            }
        }
        CrdKind::MarketData => {
            if let Some(mut service) = market_data_service_from_object(object) {
                service.namespace = namespace.clone();
                catalog
                    .market_data_services
                    .insert(service.name.clone(), service);
            }
        }
        CrdKind::OrderSystem => {
            if let Some(mut system) = order_system_from_object(object) {
                system.namespace = namespace.clone();
                catalog.order_systems.insert(system.name.clone(), system);
            }
        }
        CrdKind::LedgerService => {
            if let Some(mut service) = ledger_service_from_object(object) {
                service.namespace = namespace.clone();
                catalog
                    .ledger_services
                    .insert(service.name.clone(), service);
            }
        }
        CrdKind::PerpLedgerService => {
            if let Some(mut service) = perp_ledger_service_from_object(object) {
                service.namespace = namespace.clone();
                catalog
                    .perp_ledger_services
                    .insert(service.name.clone(), service);
            }
        }
        CrdKind::OptionUnderlying => {
            if let Some(mut underlying) = option_underlying_from_object(object) {
                underlying.namespace = namespace.clone();
                catalog
                    .option_underlyings
                    .insert(underlying.name.clone(), underlying);
            }
        }
        CrdKind::OptionExpiry => {
            if let Some(mut expiry) = option_expiry_from_object(object) {
                expiry.namespace = namespace.clone();
                catalog.option_expiries.insert(expiry.name.clone(), expiry);
            }
        }
        CrdKind::OptionSeries => {
            if let Some(mut series) = option_series_from_object(object) {
                series.namespace = namespace.clone();
                catalog.option_series.insert(series.name.clone(), series);
            }
        }
        CrdKind::OptionsRiskPolicy => {
            if let Some(mut policy) = options_risk_policy_from_object(object) {
                policy.namespace = namespace.clone();
                catalog
                    .options_risk_policies
                    .insert(policy.name.clone(), policy);
            }
        }
        CrdKind::OptionLedgerService => {
            if let Some(mut service) = option_ledger_service_from_object(object) {
                service.namespace = namespace.clone();
                catalog
                    .option_ledger_services
                    .insert(service.name.clone(), service);
            }
        }
        CrdKind::TradingTerminal => {
            if let Some(mut terminal) = trading_terminal_from_object(object) {
                terminal.namespace = namespace.clone();
                catalog
                    .trading_terminals
                    .insert(terminal.name.clone(), terminal);
            }
        }
        // The LiveContract read model is projected by the operator and is not
        // part of the desired-state catalog.
        CrdKind::LiveContract => {}
    }
    debug!(?kind, name = ?object.metadata.name, namespace, "catalog cache upsert");
}

fn remove_object(catalog: &mut Catalog, kind: CrdKind, object: &DynamicObject) {
    let Some(name) = object.metadata.name.as_deref() else {
        return;
    };
    match kind {
        CrdKind::Cell => {
            catalog.cells.remove(name);
        }
        CrdKind::Shard => {
            catalog.shards.remove(name);
        }
        CrdKind::Symbol => {
            catalog.symbols.remove(name);
        }
        CrdKind::Deployment => {
            catalog.deployments.remove(name);
        }
        CrdKind::Route => {
            catalog.routes.remove(name);
        }
        CrdKind::MarketData => {
            catalog.market_data_services.remove(name);
        }
        CrdKind::OrderSystem => {
            catalog.order_systems.remove(name);
        }
        CrdKind::LedgerService => {
            catalog.ledger_services.remove(name);
        }
        CrdKind::PerpLedgerService => {
            catalog.perp_ledger_services.remove(name);
        }
        CrdKind::OptionUnderlying => {
            catalog.option_underlyings.remove(name);
        }
        CrdKind::OptionExpiry => {
            catalog.option_expiries.remove(name);
        }
        CrdKind::OptionSeries => {
            catalog.option_series.remove(name);
        }
        CrdKind::OptionsRiskPolicy => {
            catalog.options_risk_policies.remove(name);
        }
        CrdKind::OptionLedgerService => {
            catalog.option_ledger_services.remove(name);
        }
        CrdKind::TradingTerminal => {
            catalog.trading_terminals.remove(name);
        }
        CrdKind::LiveContract => {}
    }
}

fn remove_kind(catalog: &mut Catalog, kind: CrdKind) {
    match kind {
        CrdKind::Cell => catalog.cells.clear(),
        CrdKind::Shard => catalog.shards.clear(),
        CrdKind::Symbol => catalog.symbols.clear(),
        CrdKind::Deployment => catalog.deployments.clear(),
        CrdKind::Route => catalog.routes.clear(),
        CrdKind::MarketData => catalog.market_data_services.clear(),
        CrdKind::OrderSystem => catalog.order_systems.clear(),
        CrdKind::LedgerService => catalog.ledger_services.clear(),
        CrdKind::PerpLedgerService => catalog.perp_ledger_services.clear(),
        CrdKind::OptionUnderlying => catalog.option_underlyings.clear(),
        CrdKind::OptionExpiry => catalog.option_expiries.clear(),
        CrdKind::OptionSeries => catalog.option_series.clear(),
        CrdKind::OptionsRiskPolicy => catalog.options_risk_policies.clear(),
        CrdKind::OptionLedgerService => catalog.option_ledger_services.clear(),
        CrdKind::TradingTerminal => catalog.trading_terminals.clear(),
        CrdKind::LiveContract => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObjectKey {
    pub kind: CrdKind,
    pub namespace: String,
    pub name: String,
}

impl ObjectKey {
    pub fn from_object(
        kind: CrdKind,
        object: &DynamicObject,
        default_namespace: &str,
    ) -> Option<Self> {
        Some(Self {
            kind,
            namespace: metadata_namespace(object, default_namespace),
            name: object.metadata.name.clone()?,
        })
    }
}

#[derive(Debug, Clone)]
pub enum ObjectChange {
    Create(DynamicObject),
    Update(DynamicObject),
    Status(DynamicObject),
    Delete(ObjectKey),
}

fn objects_by_key(
    catalog: &Catalog,
    default_namespace: &str,
) -> BTreeMap<ObjectKey, DynamicObject> {
    let mut objects = BTreeMap::new();
    for object in catalog_to_objects(catalog, default_namespace) {
        let Some(kind) = object
            .types
            .as_ref()
            .and_then(|types| CrdKind::from_kind(&types.kind))
        else {
            continue;
        };
        if let Some(key) = ObjectKey::from_object(kind, &object, default_namespace) {
            objects.insert(key, object);
        }
    }
    objects
}

/// Compute the minimal set of CRD writes between two catalog snapshots.
///
/// A spec change uses the normal resource; a status-only change uses the `/status` subresource.
/// This keeps the status write rate independent of spec writes and makes the diff testable without
/// a live API server.
pub fn diff_catalog(
    before: &Catalog,
    after: &Catalog,
    default_namespace: &str,
) -> Vec<ObjectChange> {
    let before = objects_by_key(before, default_namespace);
    let after = objects_by_key(after, default_namespace);
    let mut changes = Vec::new();
    for (key, object) in &after {
        match before.get(key) {
            None => changes.push(ObjectChange::Create(object.clone())),
            Some(previous) => {
                let spec_changed = previous.data.get("spec") != object.data.get("spec");
                let status_changed = previous.data.get("status") != object.data.get("status");
                if spec_changed {
                    changes.push(ObjectChange::Update(object.clone()));
                }
                if status_changed {
                    changes.push(ObjectChange::Status(object.clone()));
                }
            }
        }
    }
    for key in before.keys() {
        if !after.contains_key(key) {
            changes.push(ObjectChange::Delete(key.clone()));
        }
    }
    changes
}

fn kube_error(action: &str, error: kube::Error) -> ApiError {
    ApiError::new(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "kubernetes_api",
        format!("{action}: {error}"),
    )
}

#[derive(Debug)]
struct StatusWriteThrottle {
    min_interval: Duration,
    last: AsyncMutex<BTreeMap<ObjectKey, Instant>>,
}

impl StatusWriteThrottle {
    fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last: AsyncMutex::new(BTreeMap::new()),
        }
    }

    async fn wait(&self, key: &ObjectKey) {
        if self.min_interval.is_zero() {
            return;
        }
        let last = self.last.lock().await.get(key).copied();
        if let Some(last) = last {
            let elapsed = last.elapsed();
            if elapsed < self.min_interval {
                tokio::time::sleep(self.min_interval - elapsed).await;
            }
        }
        self.last.lock().await.insert(key.clone(), Instant::now());
    }
}

/// One catalog kind scoped to the manager's cell namespace.
///
/// `--crd-namespace` is the cell boundary: a manager configured for
/// `match-quickstart` must not cache every other cell's CRs. An empty
/// namespace keeps the old cell-wide behavior for callers that need it.
fn catalog_api(client: &Client, kind: CrdKind, namespace: &str) -> Api<DynamicObject> {
    if namespace.is_empty() {
        Api::all_with(client.clone(), &kind.api_resource())
    } else {
        Api::namespaced_with(client.clone(), namespace, &kind.api_resource())
    }
}

/// CRD-backed catalog store.
pub struct CrdCatalogStore {
    client: Client,
    default_namespace: String,
    backup_status_namespace: String,
    state: Arc<RwLock<Catalog>>,
    resource_versions: Arc<RwLock<BTreeMap<ObjectKey, String>>>,
    status_throttle: StatusWriteThrottle,
}

impl std::fmt::Debug for CrdCatalogStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrdCatalogStore")
            .field("default_namespace", &self.default_namespace)
            .field("backup_status_namespace", &self.backup_status_namespace)
            .finish_non_exhaustive()
    }
}

impl CrdCatalogStore {
    /// Bootstrap the cache from the API server and spawn the informer tasks.
    pub async fn new(
        client: Client,
        state: Arc<RwLock<Catalog>>,
        default_namespace: String,
        backup_status_namespace: String,
        status_interval: Duration,
    ) -> Result<Self, ApiError> {
        let store = Self {
            client,
            default_namespace,
            backup_status_namespace,
            state,
            resource_versions: Arc::new(RwLock::new(BTreeMap::new())),
            status_throttle: StatusWriteThrottle::new(status_interval),
        };
        store.bootstrap().await?;
        store.spawn_watchers();
        Ok(store)
    }

    async fn bootstrap(&self) -> Result<(), ApiError> {
        let mut catalog = Catalog::default();
        for kind in CrdKind::ALL {
            let api = catalog_api(&self.client, kind, &self.default_namespace);
            let list = api
                .list(&ListParams::default())
                .await
                .map_err(|error| kube_error(&format!("list {}", kind.plural()), error))?;
            for object in list.items {
                if let Some(key) = ObjectKey::from_object(kind, &object, &self.default_namespace)
                    && let Some(rv) = object.metadata.resource_version.clone()
                {
                    self.resource_versions.write().unwrap().insert(key, rv);
                }
                upsert_object(&mut catalog, kind, &object, &self.default_namespace);
            }
        }
        let mut cache = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        catalog.audit = cache.audit.clone();
        catalog.next_audit_id = cache.next_audit_id;
        *cache = catalog;
        Ok(())
    }

    fn spawn_watchers(&self) {
        for kind in CrdKind::ALL {
            let client = self.client.clone();
            let state = self.state.clone();
            let resource_versions = self.resource_versions.clone();
            let default_namespace = self.default_namespace.clone();
            tokio::spawn(async move {
                loop {
                    let api = catalog_api(&client, kind, &default_namespace);
                    let mut stream =
                        std::pin::pin!(watcher::watcher(api, watcher::Config::default()));
                    let mut init: Option<BTreeMap<String, DynamicObject>> = None;
                    while let Some(event) = stream.next().await {
                        match event {
                            Ok(Event::Init) => {
                                init = Some(BTreeMap::new());
                            }
                            Ok(Event::InitApply(object)) => {
                                if let Some(buffer) = init.as_mut() {
                                    if let Some(name) = object.metadata.name.clone() {
                                        buffer.insert(name, object);
                                    }
                                } else {
                                    apply_watch_object(
                                        &state,
                                        &resource_versions,
                                        kind,
                                        &object,
                                        &default_namespace,
                                    );
                                }
                            }
                            Ok(Event::InitDone) => {
                                if let Some(buffer) = init.take() {
                                    replace_kind(
                                        &state,
                                        &resource_versions,
                                        kind,
                                        buffer.into_values().collect(),
                                        &default_namespace,
                                    );
                                }
                            }
                            Ok(Event::Apply(object)) => {
                                apply_watch_object(
                                    &state,
                                    &resource_versions,
                                    kind,
                                    &object,
                                    &default_namespace,
                                );
                            }
                            Ok(Event::Delete(object)) => {
                                remove_watch_object(
                                    &state,
                                    &resource_versions,
                                    kind,
                                    &object,
                                    &default_namespace,
                                );
                            }
                            Err(error) => {
                                warn!(?kind, %error, "CRD watch failed; reconnecting");
                                break;
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            });
        }
    }

    fn api_for(&self, kind: CrdKind, namespace: &str) -> Api<DynamicObject> {
        catalog_api(&self.client, kind, namespace)
    }

    async fn resource_version(&self, key: &ObjectKey) -> Result<String, ApiError> {
        if let Some(rv) = self.resource_versions.read().unwrap().get(key).cloned() {
            return Ok(rv);
        }
        let api = self.api_for(key.kind, &key.namespace);
        let object = api
            .get(&key.name)
            .await
            .map_err(|error| kube_error(&format!("get {} {}", key.kind.kind(), key.name), error))?;
        object
            .metadata
            .resource_version
            .ok_or_else(|| ApiError::internal(format!("{} has no resourceVersion", key.name)))
    }

    fn record_version(&self, key: &ObjectKey, object: &DynamicObject) {
        if let Some(rv) = object.metadata.resource_version.clone() {
            self.resource_versions
                .write()
                .unwrap()
                .insert(key.clone(), rv);
        }
    }

    async fn create_object(&self, object: DynamicObject) -> Result<(), ApiError> {
        let Some(key) = ObjectKey::from_object(
            object
                .types
                .as_ref()
                .and_then(|types| CrdKind::from_kind(&types.kind))
                .unwrap_or(CrdKind::Cell),
            &object,
            &self.default_namespace,
        ) else {
            return Ok(());
        };
        let api = self.api_for(key.kind, &key.namespace);
        let created = api
            .create(&PostParams::default(), &object)
            .await
            .map_err(|error| {
                kube_error(&format!("create {} {}", key.kind.kind(), key.name), error)
            })?;
        self.record_version(&key, &created);
        Ok(())
    }

    async fn update_object(&self, mut object: DynamicObject) -> Result<(), ApiError> {
        let Some(key) = ObjectKey::from_object(
            object
                .types
                .as_ref()
                .and_then(|types| CrdKind::from_kind(&types.kind))
                .unwrap_or(CrdKind::Cell),
            &object,
            &self.default_namespace,
        ) else {
            return Ok(());
        };
        object.metadata.resource_version = Some(self.resource_version(&key).await?);
        let api = self.api_for(key.kind, &key.namespace);
        let updated = api
            .replace(&key.name, &PostParams::default(), &object)
            .await
            .map_err(|error| {
                kube_error(&format!("replace {} {}", key.kind.kind(), key.name), error)
            })?;
        self.record_version(&key, &updated);
        Ok(())
    }

    async fn update_status(&self, mut object: DynamicObject) -> Result<(), ApiError> {
        let Some(key) = ObjectKey::from_object(
            object
                .types
                .as_ref()
                .and_then(|types| CrdKind::from_kind(&types.kind))
                .unwrap_or(CrdKind::Cell),
            &object,
            &self.default_namespace,
        ) else {
            return Ok(());
        };
        self.status_throttle.wait(&key).await;
        object.metadata.resource_version = Some(self.resource_version(&key).await?);
        let api = self.api_for(key.kind, &key.namespace);
        let updated = api
            .replace_status(&key.name, &PostParams::default(), &object)
            .await
            .map_err(|error| {
                kube_error(&format!("status {} {}", key.kind.kind(), key.name), error)
            })?;
        self.record_version(&key, &updated);
        Ok(())
    }

    async fn delete_object(&self, key: &ObjectKey) -> Result<(), ApiError> {
        let api = self.api_for(key.kind, &key.namespace);
        match api.delete(&key.name, &DeleteParams::default()).await {
            Ok(_) => {}
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => {
                return Err(kube_error(
                    &format!("delete {} {}", key.kind.kind(), key.name),
                    error,
                ));
            }
        }
        self.resource_versions.write().unwrap().remove(key);
        Ok(())
    }
}

#[async_trait]
impl CatalogStore for CrdCatalogStore {
    fn mode(&self) -> &'static str {
        "crd"
    }

    fn backup_status_namespace(&self) -> &str {
        &self.backup_status_namespace
    }

    async fn persist(&self, before: &Catalog, after: &Catalog) -> Result<(), ApiError> {
        for change in diff_catalog(before, after, &self.default_namespace) {
            match change {
                ObjectChange::Create(object) => self.create_object(object).await?,
                ObjectChange::Update(object) => self.update_object(object).await?,
                ObjectChange::Status(object) => self.update_status(object).await?,
                ObjectChange::Delete(key) => self.delete_object(&key).await?,
            }
        }
        Ok(())
    }

    async fn cluster_images(
        &self,
        repositories: &BTreeSet<String>,
    ) -> Result<Vec<crate::images::ImageChoice>, ApiError> {
        crate::images::cluster_images(&self.client, repositories).await
    }

    async fn backup_status(
        &self,
        shard: &str,
    ) -> Result<Option<crate::backup::PublishedBackupStatus>, ApiError> {
        crate::backup::read_backup_status(&self.client, &self.backup_status_namespace, shard)
            .await
            .map_err(|error| ApiError::internal(format!("read backup status: {error:#}")))
    }

    async fn observe_shard(
        &self,
        catalog: &Catalog,
        shard: &crate::model::SymbolShard,
    ) -> Option<crate::observe::LiveObservation<crate::reconcile::ShardObservation>> {
        Some(crate::observe::observe_shard(Some(&self.client), catalog, shard).await)
    }

    async fn observe_market_data(
        &self,
        catalog: &Catalog,
        service: &crate::model::MarketDataService,
    ) -> Option<crate::observe::LiveObservation<crate::reconcile::MarketDataObservation>> {
        Some(crate::observe::observe_market_data(Some(&self.client), catalog, service).await)
    }
}

fn apply_watch_object(
    state: &Arc<RwLock<Catalog>>,
    resource_versions: &Arc<RwLock<BTreeMap<ObjectKey, String>>>,
    kind: CrdKind,
    object: &DynamicObject,
    default_namespace: &str,
) {
    if let Some(key) = ObjectKey::from_object(kind, object, default_namespace)
        && let Some(rv) = object.metadata.resource_version.clone()
    {
        resource_versions.write().unwrap().insert(key, rv);
    }
    let mut catalog = state.write().unwrap();
    upsert_object(&mut catalog, kind, object, default_namespace);
}

fn remove_watch_object(
    state: &Arc<RwLock<Catalog>>,
    resource_versions: &Arc<RwLock<BTreeMap<ObjectKey, String>>>,
    kind: CrdKind,
    object: &DynamicObject,
    default_namespace: &str,
) {
    if let Some(key) = ObjectKey::from_object(kind, object, default_namespace) {
        resource_versions.write().unwrap().remove(&key);
    }
    let mut catalog = state.write().unwrap();
    remove_object(&mut catalog, kind, object);
}

fn replace_kind(
    state: &Arc<RwLock<Catalog>>,
    resource_versions: &Arc<RwLock<BTreeMap<ObjectKey, String>>>,
    kind: CrdKind,
    objects: Vec<DynamicObject>,
    default_namespace: &str,
) {
    {
        let mut versions = resource_versions.write().unwrap();
        versions.retain(|key, _| key.kind != kind);
        for object in &objects {
            if let Some(key) = ObjectKey::from_object(kind, object, default_namespace)
                && let Some(rv) = object.metadata.resource_version.clone()
            {
                versions.insert(key, rv);
            }
        }
    }
    let mut catalog = state.write().unwrap();
    remove_kind(&mut catalog, kind);
    for object in &objects {
        upsert_object(&mut catalog, kind, object, default_namespace);
    }
}

/// Namespaced objects grouped by kind, useful for RBAC examples and tests.
pub fn object_names_by_kind(
    catalog: &Catalog,
    default_namespace: &str,
) -> BTreeMap<CrdKind, BTreeSet<String>> {
    let mut names: BTreeMap<CrdKind, BTreeSet<String>> = BTreeMap::new();
    for object in catalog_to_objects(catalog, default_namespace) {
        let Some(kind) = object
            .types
            .as_ref()
            .and_then(|types| CrdKind::from_kind(&types.kind))
        else {
            continue;
        };
        if let Some(name) = object.metadata.name {
            names.entry(kind).or_default().insert(name);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::demo_catalog;

    #[test]
    fn manifests_have_status_subresources_and_namespacing() {
        let manifests = crd_manifests();
        assert_eq!(manifests.len(), CrdKind::ALL.len() + 1);
        let (catalog, auxiliary) = manifests.split_at(CrdKind::ALL.len());
        assert_eq!(
            auxiliary[0]["spec"]["names"]["kind"],
            "MarketDataRegistration"
        );
        for manifest in catalog {
            assert_eq!(manifest["apiVersion"], "apiextensions.k8s.io/v1");
            assert_eq!(manifest["kind"], "CustomResourceDefinition");
            assert_eq!(manifest["spec"]["group"], GROUP);
            assert_eq!(manifest["spec"]["scope"], "Namespaced");
            assert_eq!(manifest["spec"]["versions"][0]["name"], VERSION);
            assert_eq!(
                manifest["spec"]["versions"][0]["subresources"]["status"],
                json!({})
            );
            assert_eq!(
                manifest["spec"]["versions"][0]["additionalPrinterColumns"][0]["name"],
                "Phase"
            );
            let kind = manifest["spec"]["names"]["kind"].as_str().unwrap();
            assert!(
                CrdKind::ALL
                    .iter()
                    .any(|candidate| candidate.kind() == kind),
                "{kind}"
            );
        }
        let yaml = crd_manifest_yaml().unwrap();
        assert_eq!(
            yaml.matches("kind: CustomResourceDefinition").count(),
            CrdKind::ALL.len() + 1
        );
        assert!(yaml.contains("status: {}"));
        assert!(yaml.contains("marketdataservices.matching.io"));
        assert!(yaml.contains("marketdataregistrations.matching.io"));
    }

    #[test]
    fn market_data_service_round_trips_through_a_crd_object() {
        use crate::model::{
            MarketDataFeedGroup, MarketDataService, MarketDataServiceSpec, MarketDataTransport,
            MarketDataTransportMode,
        };

        let service = MarketDataService {
            name: "eu-1-feeds".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: vec!["eurusd".to_string()],
                feed_groups: vec![MarketDataFeedGroup {
                    name: "fx-a".to_string(),
                    symbols: vec!["eurusd".to_string()],
                    stream_base: 2001,
                    channel: Some(
                        "aeron:udp?endpoint=239.1.2.11:24001|interface={pod_ip}|ttl=1".into(),
                    ),
                }],
                image: "registry.example.com/matchengine-marketdata@sha256:abc".to_string(),
                release: Default::default(),
                replicas: 2,
                transport: MarketDataTransport {
                    mode: MarketDataTransportMode::Multicast,
                    channel: Some("aeron:udp?endpoint=239.1.2.10:24001|interface={pod_ip}".into()),
                    ..Default::default()
                },
                websocket: Default::default(),
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        let object = market_data_service_object(&service, DEFAULT_NAMESPACE);
        let catalog = catalog_from_objects([object], DEFAULT_NAMESPACE);
        assert_eq!(
            catalog.market_data_services.get("eu-1-feeds"),
            Some(&service)
        );
    }

    #[test]
    fn trading_terminal_round_trips_through_a_crd_object() {
        use crate::model::{
            Condition, Phase, TradingTerminal, TradingTerminalSpec, TradingTerminalStatus,
        };

        let terminal = TradingTerminal {
            name: "eu-1-terminal".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: TradingTerminalSpec {
                cell: "eu-1".to_string(),
                image: "matchengine-trading-terminal:arm64-v5".to_string(),
                replicas: 2,
                autoscaling: Default::default(),
                port: 8080,
                ingress: "terminal.match-eu-1.example".to_string(),
                tls_secret: String::new(),
                md_upstream: "http://global-marketdata.match-eu-1.svc.cluster.local:24804"
                    .to_string(),
                desk_upstream: "http://orders.match-eu-1.svc.cluster.local:24300".to_string(),
                dns_upstream: String::new(),
                resources: None,
                paused: false,
                previous_image: Some("matchengine-trading-terminal:arm64-v4".to_string()),
            },
            status: TradingTerminalStatus {
                phase: Phase::Ready,
                conditions: vec![Condition::true_("Available")],
                replicas: 2,
                ready_replicas: 2,
                url: "http://terminal.match-eu-1.example/".to_string(),
                message: String::new(),
            },
        };
        let object = trading_terminal_object(&terminal, DEFAULT_NAMESPACE);
        assert_eq!(
            object.types.as_ref().map(|types| types.kind.as_str()),
            Some("TradingTerminal")
        );
        let catalog = catalog_from_objects([object], DEFAULT_NAMESPACE);
        assert_eq!(
            catalog.trading_terminals.get("eu-1-terminal"),
            Some(&terminal)
        );
    }

    #[test]
    fn live_contract_round_trips_through_a_crd_object() {
        let contract: LiveContract = serde_json::from_value(json!({
            "name": "option-qqq-261225-600-c",
            "namespace": "match-eu-1",
            "spec": {
                "schema": 1,
                "cell": "eu-1",
                "product": "option",
                "contractId": "qqq-261225-600-c",
                "symbol": "qqq-600c",
                "symbolId": 3,
                "family": "QQQ-261225",
                "generation": 1,
                "contractHash": "blake3:abc",
                "terms": {
                    "assetClass": "etf",
                    "base": "QQQ",
                    "quote": "USD",
                    "settlement": "USD",
                    "tick": "0.01",
                    "lot": "1",
                    "minOrder": "1",
                    "maxOrder": "1000",
                    "strike": "600",
                    "right": "call",
                    "expiryTs": 1798156800000_u64,
                    "fee": { "maker": "0", "taker": "0" }
                },
                "engine": {
                    "engineId": "qqq-600c-q1",
                    "shard": "quick-options-261225",
                    "packing": "supervisor",
                    "httpAddr": "quick-options-slot-0.match-quickstart.svc.cluster.local:21201",
                    "grpcAddr": "quick-options-slot-0.match-quickstart.svc.cluster.local:22201",
                    "members": [],
                    "symbolId": 3,
                    "release": "matchengine-raft:0.0.35"
                },
                "feed": {
                    "registration": "option-quick-options-ledger-1",
                    "transport": "nats",
                    "subjectPrefix": "md.quickstart.quickstart-marketdata.0",
                    "streamBase": 2001,
                    "wireVersion": 7
                },
                "ledger": {
                    "kind": "option",
                    "service": "quick-options-ledger",
                    "addr": "quick-options-ledger.match-quickstart.svc.cluster.local:7400",
                    "target": 1,
                    "contract": 1
                },
                "grouping": {
                    "group": "QQQ-261225",
                    "underlying": "QQQ",
                    "expiryTs": 1798156800000_u64
                },
                "source": {
                    "owner": "match-operator",
                    "observedGeneration": 1,
                    "projectedFrom": ["OptionSeries/qqq-261225-600-c"]
                },
                "createdAtMs": 1
            },
            "status": {
                "revision": 1,
                "observedRevision": 1,
                "phase": "trading",
                "ready": true,
                "feedReady": true,
                "feedObservedAtMs": 1,
                "contractApplied": true,
                "updatedAtMs": 1
            }
        }))
        .unwrap();
        let object = live_contract_object(&contract, DEFAULT_NAMESPACE);
        assert_eq!(
            object.types.as_ref().map(|types| types.kind.as_str()),
            Some("LiveContract")
        );
        assert_eq!(
            object
                .metadata
                .labels
                .as_ref()
                .unwrap()
                .get("matching.io/product"),
            Some(&"option".to_string())
        );
        assert_eq!(
            object
                .metadata
                .labels
                .as_ref()
                .unwrap()
                .get("matching.io/contract-family"),
            Some(&"QQQ-261225".to_string())
        );
        let restored = live_contract_from_object(&object).expect("round trip");
        assert_eq!(restored, contract);
    }

    #[test]
    fn checked_in_crds_match_the_generator() {
        assert_eq!(
            include_str!("../deploy/crds.yaml"),
            crd_manifest_yaml().expect("CRD YAML")
        );
    }

    #[test]
    fn catalog_backup_and_restore_round_trip_preserves_desired_state() {
        let catalog = demo_catalog();
        let objects = catalog_to_objects(&catalog, DEFAULT_NAMESPACE);
        let restored = catalog_from_objects(objects, DEFAULT_NAMESPACE);

        assert_eq!(restored.cells, catalog.cells);
        assert_eq!(restored.shards, catalog.shards);
        assert_eq!(restored.symbols, catalog.symbols);
        assert_eq!(restored.deployments, catalog.deployments);
        assert_eq!(restored.routes, catalog.routes);
        assert_eq!(restored.market_data_services, catalog.market_data_services);
        assert_eq!(restored.trading_terminals, catalog.trading_terminals);
        // Audit is deliberately outside the CRDs.
        assert!(restored.audit.is_empty());
        assert_eq!(restored.next_audit_id, 0);
    }

    #[test]
    fn diff_uses_status_subresource_for_status_only_changes() {
        let catalog = demo_catalog();
        let mut before = catalog.clone();
        let mut after = catalog.clone();
        let deployment = after.deployments.get_mut("eurusd-g1").unwrap();
        deployment.status.phase = crate::model::Phase::Ready;
        deployment.status.ready = true;
        let changes = diff_catalog(&before, &after, DEFAULT_NAMESPACE);
        assert_eq!(changes.len(), 1);
        assert!(matches!(changes[0], ObjectChange::Status(_)));

        before
            .deployments
            .get_mut("eurusd-g1")
            .unwrap()
            .spec
            .config_hash = "old".into();
        after
            .deployments
            .get_mut("eurusd-g1")
            .unwrap()
            .spec
            .config_hash = "new".into();
        let changes = diff_catalog(&before, &after, DEFAULT_NAMESPACE);
        assert!(
            changes
                .iter()
                .any(|change| matches!(change, ObjectChange::Update(_)))
        );
    }

    #[test]
    fn diff_creates_and_deletes_objects() {
        let before = Catalog::default();
        let after = demo_catalog();
        let changes = diff_catalog(&before, &after, DEFAULT_NAMESPACE);
        assert!(
            changes
                .iter()
                .all(|change| matches!(change, ObjectChange::Create(_)))
        );
        assert_eq!(
            changes.len(),
            after.cells.len()
                + after.shards.len()
                + after.symbols.len()
                + after.deployments.len()
                + after.routes.len()
        );

        let changes = diff_catalog(&after, &before, DEFAULT_NAMESPACE);
        assert!(
            changes
                .iter()
                .all(|change| matches!(change, ObjectChange::Delete(_)))
        );
    }

    #[tokio::test]
    async fn status_throttle_allows_zero_interval() {
        let throttle = StatusWriteThrottle::new(Duration::ZERO);
        let key = ObjectKey {
            kind: CrdKind::Symbol,
            namespace: "ns".to_string(),
            name: "eurusd".to_string(),
        };
        throttle.wait(&key).await;
        throttle.wait(&key).await;
    }
}
