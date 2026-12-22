//! In-memory catalog with optional JSON persistence.
//!
//! The live deployment keeps desired state in the `matching.io/v1` CRDs (etcd via the Kubernetes
//! API server). Postgres is optional for audit/approval history and read models; it is not a
//! second copy of desired state. The demo keeps one JSON document so it can restart without a
//! database while preserving the same object model.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bundle::ShardBundle;
use crate::error::ApiError;
use crate::images::{ImageChoice, ImageInventory};
use crate::model::{
    Cell, DeliveryLedgerService, DeploymentState, LedgerService, MarketDataService, OptionExpiry,
    OptionLedgerService, OptionSeries, OptionUnderlying, OptionsRiskPolicy, OrderSystem,
    PerpLedgerService, SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, TradingTerminal,
    delivery_display_symbol, option_display_symbol,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: u64,
    /// Unix seconds; the GUI formats it.
    pub at: u64,
    /// Unix milliseconds for precise ordering when several mutations land in one second.
    #[serde(default)]
    pub at_ms: u64,
    pub actor: String,
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub detail: String,
    /// Manager request that produced this entry; `system` for seed/background work.
    #[serde(default)]
    pub request_id: String,
    /// Operator/gateway-supplied change reason (`X-Audit-Reason`).
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub operation_id: String,
    #[serde(default)]
    pub approval_id: String,
    /// Origin of the action (`manager`, `console`, `system`).
    #[serde(default)]
    pub source: String,
    /// Changed entity snapshots/field diffs; `null` for remote console actions
    /// whose target state is not in the manager catalog.
    #[serde(default)]
    pub before: Value,
    #[serde(default)]
    pub after: Value,
    #[serde(default)]
    pub diff: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    #[serde(default)]
    pub cells: BTreeMap<String, Cell>,
    #[serde(default)]
    pub shards: BTreeMap<String, SymbolShard>,
    #[serde(default)]
    pub symbols: BTreeMap<String, TradingSymbol>,
    #[serde(default)]
    pub deployments: BTreeMap<String, SymbolDeployment>,
    #[serde(default)]
    pub routes: BTreeMap<String, SymbolRoute>,
    #[serde(default)]
    pub market_data_services: BTreeMap<String, MarketDataService>,
    #[serde(default)]
    pub order_systems: BTreeMap<String, OrderSystem>,
    #[serde(default)]
    pub ledger_services: BTreeMap<String, LedgerService>,
    #[serde(default)]
    pub perp_ledger_services: BTreeMap<String, PerpLedgerService>,
    #[serde(default)]
    pub delivery_ledger_services: BTreeMap<String, DeliveryLedgerService>,
    #[serde(default)]
    pub option_underlyings: BTreeMap<String, OptionUnderlying>,
    #[serde(default)]
    pub option_expiries: BTreeMap<String, OptionExpiry>,
    #[serde(default)]
    pub option_series: BTreeMap<String, OptionSeries>,
    #[serde(default)]
    pub options_risk_policies: BTreeMap<String, OptionsRiskPolicy>,
    #[serde(default)]
    pub option_ledger_services: BTreeMap<String, OptionLedgerService>,
    #[serde(default)]
    pub trading_terminals: BTreeMap<String, TradingTerminal>,
    #[serde(default)]
    pub audit: Vec<AuditEntry>,
    #[serde(default)]
    pub next_audit_id: u64,
}

impl Catalog {
    /// Upsert a bundle. Validation happens before this call.
    pub fn insert_bundle(&mut self, bundle: ShardBundle) {
        self.cells.insert(bundle.cell.name.clone(), bundle.cell);
        self.shards.insert(bundle.shard.name.clone(), bundle.shard);
        for symbol in bundle.symbols {
            self.symbols.insert(symbol.name.clone(), symbol);
        }
        for deployment in bundle.deployments {
            self.deployments.insert(deployment.name.clone(), deployment);
        }
        for route in bundle.routes {
            self.routes.insert(route.name.clone(), route);
        }
    }

    pub fn deployment(&self, name: &str) -> Option<&SymbolDeployment> {
        self.deployments.get(name)
    }

    /// The shard whose rendered Kubernetes workload carries this name.
    /// Equal to the catalog name unless `spec.workloadName` pins a previous one.
    pub fn shard_by_workload(&self, workload: &str) -> Option<&SymbolShard> {
        self.shards
            .values()
            .find(|shard| shard.workload_name() == workload)
    }

    pub fn option_underlying(&self, name: &str) -> Option<&OptionUnderlying> {
        self.option_underlyings.get(name)
    }

    /// Lookup helper used by the console/API proxies.
    pub fn delivery_ledger_service(&self, name: &str) -> Option<&DeliveryLedgerService> {
        self.delivery_ledger_services.get(name)
    }

    pub fn perp_ledger_service(&self, name: &str) -> Option<&PerpLedgerService> {
        self.perp_ledger_services.get(name)
    }

    pub fn option_expiry(&self, name: &str) -> Option<&OptionExpiry> {
        self.option_expiries.get(name)
    }

    /// Public display labels keyed by the internal engine/CR symbol.
    ///
    /// CR names stay lowercase and Kubernetes-safe. The console uses one
    /// dash-separated convention for every product: options are
    /// `QQQ-261225-500-C`, perps are `BTC-USDT-PERP`, delivery contracts are
    /// `BTC-USD-261225`, and spot is `GBP-USD`.
    pub fn symbol_labels(&self) -> BTreeMap<String, String> {
        let option_labels: BTreeMap<&str, String> = self
            .option_series
            .values()
            .filter_map(|series| {
                let expiry = self.option_expiry(&series.spec.expiry)?;
                let underlying = self.option_underlying(&series.spec.underlying)?;
                Some((
                    series.spec.symbol.as_str(),
                    option_display_symbol(
                        &underlying.spec.code,
                        expiry.spec.expiry_ts,
                        &series.spec.strike,
                        &series.spec.right,
                    ),
                ))
            })
            .collect();
        let option_symbols: BTreeSet<&str> = self
            .option_series
            .values()
            .map(|series| series.spec.symbol.as_str())
            .collect();
        let perp_symbols: BTreeSet<&str> = self
            .perp_ledger_services
            .values()
            .flat_map(|service| service.spec.markets.iter())
            .map(|market| market.symbol.as_str())
            .collect();
        let delivery_contracts: BTreeMap<&str, u64> = self
            .delivery_ledger_services
            .values()
            .flat_map(|service| service.spec.contracts.iter())
            .filter(|contract| contract.expiry_ts > 0)
            .map(|contract| (contract.symbol.as_str(), contract.expiry_ts))
            .collect();
        self.symbols
            .values()
            .map(|symbol| {
                let label = if let Some(label) = option_labels.get(symbol.name.as_str()) {
                    label.clone()
                } else if option_symbols.contains(symbol.name.as_str()) {
                    // Keep the internal name when a referenced option series
                    // is incomplete rather than showing a misleading spot pair.
                    symbol.name.clone()
                } else {
                    let base = symbol.spec.base.code.trim().to_ascii_uppercase();
                    let quote = symbol.spec.quote.code.trim().to_ascii_uppercase();
                    if base.is_empty() || quote.is_empty() {
                        symbol.name.clone()
                    } else if perp_symbols.contains(symbol.name.as_str()) {
                        format!("{base}-{quote}-PERP")
                    } else if let Some(expiry_ts) = delivery_contracts.get(symbol.name.as_str()) {
                        delivery_display_symbol(&base, &quote, *expiry_ts)
                    } else {
                        format!("{base}-{quote}")
                    }
                };
                (symbol.name.clone(), label)
            })
            .collect()
    }

    pub fn route_for_symbol(&self, symbol: &str) -> Option<&SymbolRoute> {
        self.routes.values().find(|r| r.spec.symbol_ref == symbol)
    }

    /// Deployments bound to a shard, sorted by slot (that is the container order in the pod).
    pub fn shard_deployments(&self, shard: &str) -> Vec<&SymbolDeployment> {
        let mut deployments: Vec<&SymbolDeployment> = self
            .deployments
            .values()
            .filter(|d| d.spec.shard_ref == shard)
            .collect();
        deployments.sort_by_key(|d| d.spec.placement.slot);
        deployments
    }

    pub fn shard_processes(&self, shard: &str) -> usize {
        self.shard_deployments(shard).len()
    }

    /// Symbols a market-data service should serve right now.
    ///
    /// Stopping a symbol sets its engine deployment to `Disabled`; the symbol then
    /// leaves every feed and rejoins when it is started again. A symbol with a
    /// shadow/draining/migrating deployment counts as active so a cutover never
    /// drops the feed before the replacement is serving.
    pub fn market_data_symbols(&self, service: &MarketDataService) -> Vec<String> {
        service
            .spec
            .symbol_names()
            .into_iter()
            .filter(|symbol| {
                self.deployments.values().any(|deployment| {
                    deployment.spec.symbol_ref == *symbol
                        && deployment.spec.desired_state != DeploymentState::Disabled
                })
            })
            .collect()
    }

    pub fn audit(&mut self, actor: &str, action: &str, target: &str, detail: impl Into<String>) {
        let context = crate::request_id::current_context();
        let request_id = context
            .as_ref()
            .map(|value| value.request_id.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "system".to_string());
        let actor = context
            .as_ref()
            .map(|value| value.actor.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| actor.to_string());
        let reason = context
            .as_ref()
            .map(|value| value.reason.clone())
            .unwrap_or_default();
        let operation_id = context
            .as_ref()
            .map(|value| value.operation_id.clone())
            .unwrap_or_default();
        let approval_id = context
            .as_ref()
            .map(|value| value.approval_id.clone())
            .unwrap_or_default();
        let source = if action.starts_with("console") {
            "console"
        } else if context.is_some() {
            "manager"
        } else {
            "system"
        };
        let at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        self.next_audit_id += 1;
        self.audit.push(AuditEntry {
            id: self.next_audit_id,
            at: now_epoch(),
            at_ms,
            actor,
            action: action.to_string(),
            target: target.to_string(),
            detail: detail.into(),
            request_id,
            reason,
            operation_id,
            approval_id,
            source: source.to_string(),
            before: Value::Null,
            after: Value::Null,
            diff: Value::Null,
        });
    }

    pub fn recent_audit(&self, limit: usize) -> Vec<AuditEntry> {
        let mut entries = self.audit.clone();
        entries.reverse();
        entries.truncate(limit);
        entries
    }

    /// All audit entries in reverse chronological order (newest first).
    pub fn audit_newest_first(&self) -> Vec<AuditEntry> {
        let mut entries = self.audit.clone();
        entries.reverse();
        entries
    }

    /// Strip runtime status so a restart starts from desired state only.
    pub fn without_status(&self) -> Self {
        let mut catalog = self.clone();
        for shard in catalog.shards.values_mut() {
            shard.status = Default::default();
        }
        for deployment in catalog.deployments.values_mut() {
            deployment.status = Default::default();
        }
        for route in catalog.routes.values_mut() {
            route.status = Default::default();
        }
        for service in catalog.market_data_services.values_mut() {
            service.status = Default::default();
        }
        for order_system in catalog.order_systems.values_mut() {
            order_system.status = Default::default();
        }
        for terminal in catalog.trading_terminals.values_mut() {
            terminal.status = Default::default();
        }
        for symbol in catalog.symbols.values_mut() {
            symbol.status = Default::default();
        }
        for service in catalog.perp_ledger_services.values_mut() {
            service.status = Default::default();
        }
        for service in catalog.delivery_ledger_services.values_mut() {
            service.status = Default::default();
        }
        for service in catalog.option_ledger_services.values_mut() {
            service.status = Default::default();
        }
        catalog
    }
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One manager mutation operation exposed at `/api/v1/operations`. Operations
/// are created for every manager API mutation (and keyed by `Idempotency-Key`
/// when supplied) so clients can inspect progress/result and stream updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub id: String,
    pub request_id: String,
    #[serde(default)]
    pub idempotency_key: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub actor: String,
    /// `running`, `succeeded` or `failed`.
    pub state: String,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub error: String,
    pub started_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub result: Value,
}

#[derive(Debug, Clone)]
pub struct StoredIdempotency {
    pub fingerprint: String,
    pub status: u16,
    pub body: Value,
    pub operation_id: String,
}

/// One manager-observability component in `/api/v1/health` and `/api/v1/ready`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthComponent {
    /// `ok`, `warning`, `degraded`, `unavailable`, `not-configured` or
    /// `not-applicable`.
    pub status: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
}

impl HealthComponent {
    pub fn new(status: &str, message: impl Into<String>) -> Self {
        Self {
            status: status.to_string(),
            message: message.into(),
            fields: BTreeMap::new(),
        }
    }

    pub fn with_field(mut self, key: &str, value: impl Serialize) -> Self {
        self.fields.insert(
            key.to_string(),
            serde_json::to_value(value).unwrap_or(Value::Null),
        );
        self
    }

    pub fn is_fatal(&self) -> bool {
        matches!(self.status.as_str(), "degraded" | "unavailable")
    }
}

/// Runtime health reported by the store backend. Offline stores report
/// `not-applicable` components; the CRD backend probes the API server, its
/// informer watches, the operator Lease and published backup freshness.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeHealth {
    pub kubernetes_api: HealthComponent,
    pub crd_watches: HealthComponent,
    pub operator: HealthComponent,
    pub backup: HealthComponent,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, String>,
}

impl RuntimeHealth {
    pub fn offline() -> Self {
        let offline = || {
            HealthComponent::new(
                "not-applicable",
                "offline store: Kubernetes API, watches and operator Lease are not used",
            )
        };
        Self {
            kubernetes_api: offline(),
            crd_watches: offline(),
            operator: offline(),
            backup: HealthComponent::new(
                "not-applicable",
                "offline store: backup status ConfigMap is not used",
            ),
            links: BTreeMap::new(),
        }
    }
}

/// Persistence contract behind [`Store`].
///
/// The manager always mutates an in-memory cache first; this backend receives the previous and
/// next catalog and makes the change durable. The CRD implementation writes through the
/// Kubernetes API server; it never opens an etcd connection.
#[async_trait]
pub trait CatalogStore: Send + Sync {
    /// Stable name shown by diagnostics.
    fn mode(&self) -> &'static str;

    /// Namespace of the manager-readable backup-status ConfigMap.
    fn backup_status_namespace(&self) -> &str {
        crate::backup::BACKUP_STATUS_NAMESPACE
    }

    /// Persist `after`, given the cache state in `before`.
    async fn persist(&self, before: &Catalog, after: &Catalog) -> Result<(), ApiError>;

    /// List images cached by Kubernetes nodes and used by running engine pods.
    ///
    /// Backends without a Kubernetes client return an empty inventory; the manager still offers
    /// the references recorded in the catalog.
    async fn cluster_images(
        &self,
        _repositories: &BTreeSet<String>,
    ) -> Result<Vec<ImageChoice>, ApiError> {
        Ok(Vec::new())
    }

    /// Read the manager-visible backup status published by the backup Jobs.
    ///
    /// The CRD backend reads the `match-backup-status` ConfigMap in `match-control`; offline
    /// backends return `None` and the GUI shows the not-configured state.
    async fn backup_status(
        &self,
        _shard: &str,
    ) -> Result<Option<crate::backup::PublishedBackupStatus>, ApiError> {
        Ok(None)
    }

    /// Live shard observation (pods + engine probes). Offline stores return `None` so the
    /// caller falls back to the CR-status observation.
    async fn observe_shard(
        &self,
        _catalog: &Catalog,
        _shard: &crate::model::SymbolShard,
    ) -> Option<crate::observe::LiveObservation<crate::reconcile::ShardObservation>> {
        None
    }

    /// Live market-data observation (Deployment/pods + `/ready`/`/metrics`). Offline stores
    /// return `None` so the caller falls back to CR status.
    async fn observe_market_data(
        &self,
        _catalog: &Catalog,
        _service: &crate::model::MarketDataService,
    ) -> Option<crate::observe::LiveObservation<crate::reconcile::MarketDataObservation>> {
        None
    }

    /// Current Kubernetes `metadata.resourceVersion` for one CRD object.
    fn object_resource_version(
        &self,
        _kind: crate::crd::CrdKind,
        _namespace: &str,
        _name: &str,
    ) -> Option<String> {
        None
    }

    /// Readiness/observability snapshot for the manager health endpoints.
    async fn runtime_health(
        &self,
        _catalog: &Catalog,
        _operator_lease_namespace: &str,
        _operator_lease_name: &str,
    ) -> RuntimeHealth {
        RuntimeHealth::offline()
    }

    /// Read pod logs (bounded tail) through the Kubernetes API. Offline stores
    /// report that logs require the CRD backend.
    async fn pod_logs(
        &self,
        _namespace: &str,
        _pod: &str,
        _container: Option<&str>,
        _tail: usize,
    ) -> Result<String, ApiError> {
        Err(ApiError::new(
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "logs_unavailable",
            "pod logs require the CRD-backed manager",
        ))
    }

    /// Fetch the operator's Prometheus text endpoint through the cluster network.
    async fn operator_metrics(&self, _namespace: &str, _service: &str) -> Result<String, ApiError> {
        Err(ApiError::new(
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "operator_metrics_unavailable",
            "operator metrics require the CRD-backed manager",
        ))
    }
}

/// No-op backend used by tests and the offline demo.
#[derive(Debug, Default)]
pub struct MemoryCatalogStore;

#[async_trait]
impl CatalogStore for MemoryCatalogStore {
    fn mode(&self) -> &'static str {
        "memory"
    }

    async fn persist(&self, _before: &Catalog, _after: &Catalog) -> Result<(), ApiError> {
        Ok(())
    }
}

/// JSON file backend used by the local demo.
#[derive(Debug)]
pub struct JsonCatalogStore {
    path: PathBuf,
}

#[async_trait]
impl CatalogStore for JsonCatalogStore {
    fn mode(&self) -> &'static str {
        "json"
    }

    async fn persist(&self, _before: &Catalog, after: &Catalog) -> Result<(), ApiError> {
        persist_catalog(&self.path, after)
    }
}

/// Process-wide catalog cache plus a pluggable persistence backend.
///
/// Writes are serialized by `mutation`; the cache is replaced only after the backend accepts the
/// new catalog. The CRD backend bootstraps this cache from informers and keeps it refreshed from
/// Kubernetes watches.
pub struct Store {
    state: Arc<RwLock<Catalog>>,
    backend: Arc<dyn CatalogStore>,
    mutation: tokio::sync::Mutex<()>,
    audit_log: Option<Arc<crate::audit::AuditLog>>,
    operator_lease_namespace: String,
    operator_lease_name: String,
    operator_metrics_service: String,
    operations: Arc<RwLock<Vec<OperationRecord>>>,
    idempotency: Arc<RwLock<BTreeMap<String, StoredIdempotency>>>,
    operation_tx: tokio::sync::broadcast::Sender<OperationRecord>,
    request_guard: tokio::sync::Mutex<()>,
}

/// One audit row recorded outside the catalog mutation model, such as a
/// proxied console action. The request context supplies request/actor/reason
/// IDs when present.
pub struct AuditRecord<'a> {
    pub actor: &'a str,
    pub action: &'a str,
    pub target: &'a str,
    pub detail: String,
    pub before: Value,
    pub after: Value,
    pub diff: Value,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("backend", &self.backend.mode())
            .finish_non_exhaustive()
    }
}

impl Store {
    pub fn in_memory(seed_demo: bool) -> Self {
        Self::in_memory_with_audit(seed_demo, None).expect("in-memory audit log is optional")
    }

    pub fn in_memory_with_audit(
        seed_demo: bool,
        audit_log: Option<PathBuf>,
    ) -> Result<Self, ApiError> {
        let mut catalog = if seed_demo {
            demo_catalog()
        } else {
            Catalog::default()
        };
        let audit_log = if let Some(path) = audit_log {
            let (log, loaded) = crate::audit::AuditLog::open(&path)?;
            crate::audit::merge_loaded_audit(&mut catalog, loaded);
            Some(Arc::new(log))
        } else {
            None
        };
        Ok(Self {
            state: Arc::new(RwLock::new(catalog)),
            backend: Arc::new(MemoryCatalogStore),
            mutation: tokio::sync::Mutex::new(()),
            audit_log,
            operator_lease_namespace: String::new(),
            operator_lease_name: String::new(),
            operator_metrics_service: String::new(),
            operations: Arc::new(RwLock::new(Vec::new())),
            idempotency: Arc::new(RwLock::new(BTreeMap::new())),
            operation_tx: tokio::sync::broadcast::channel(64).0,
            request_guard: tokio::sync::Mutex::new(()),
        })
    }

    /// Load a catalog from `path` when it exists; otherwise start from `seed_demo` and persist
    /// the seed so a restart is stable.
    pub fn open(path: Option<PathBuf>, seed_demo: bool) -> Result<Self, ApiError> {
        Self::open_with_audit(path, seed_demo, None)
    }

    /// Like [`Store::open`], with an optional append-only JSONL audit log.
    pub fn open_with_audit(
        path: Option<PathBuf>,
        seed_demo: bool,
        audit_log: Option<PathBuf>,
    ) -> Result<Self, ApiError> {
        let mut catalog = match &path {
            Some(path) if path.exists() => {
                let bytes = std::fs::read(path)
                    .map_err(|e| ApiError::internal(format!("read {}: {e}", path.display())))?;
                serde_json::from_slice(&bytes)
                    .map_err(|e| ApiError::internal(format!("parse {}: {e}", path.display())))?
            }
            _ => {
                if seed_demo {
                    demo_catalog()
                } else {
                    Catalog::default()
                }
            }
        };
        let backend: Arc<dyn CatalogStore> = match &path {
            Some(path) => Arc::new(JsonCatalogStore { path: path.clone() }),
            None => Arc::new(MemoryCatalogStore),
        };
        let audit_log = if let Some(path) = audit_log {
            let (log, loaded) = crate::audit::AuditLog::open(&path)?;
            crate::audit::merge_loaded_audit(&mut catalog, loaded);
            Some(Arc::new(log))
        } else {
            None
        };
        if seed_demo && let Some(path) = &path {
            persist_catalog(path, &catalog)?;
        }
        Ok(Self {
            state: Arc::new(RwLock::new(catalog)),
            backend,
            mutation: tokio::sync::Mutex::new(()),
            audit_log,
            operator_lease_namespace: String::new(),
            operator_lease_name: String::new(),
            operator_metrics_service: String::new(),
            operations: Arc::new(RwLock::new(Vec::new())),
            idempotency: Arc::new(RwLock::new(BTreeMap::new())),
            operation_tx: tokio::sync::broadcast::channel(64).0,
            request_guard: tokio::sync::Mutex::new(()),
        })
    }

    /// Build a store whose desired state lives in CRDs in the Kubernetes API server.
    ///
    /// The cache is bootstrapped by listing the CRDs and then kept fresh by one watcher per kind.
    /// This uses the normal kubeconfig/in-cluster configuration; there is no direct etcd client.
    pub async fn crd(default_namespace: String, seed_demo: bool) -> Result<Self, ApiError> {
        Self::crd_with_backup_status(
            default_namespace,
            crate::backup::BACKUP_STATUS_NAMESPACE.to_string(),
            seed_demo,
        )
        .await
    }

    /// Build a CRD-backed store with an explicit backup-status ConfigMap namespace.
    pub async fn crd_with_backup_status(
        default_namespace: String,
        backup_status_namespace: String,
        seed_demo: bool,
    ) -> Result<Self, ApiError> {
        Self::crd_with_backup_status_and_audit(
            default_namespace,
            backup_status_namespace,
            seed_demo,
            None,
        )
        .await
    }

    pub async fn crd_with_backup_status_and_audit(
        default_namespace: String,
        backup_status_namespace: String,
        seed_demo: bool,
        audit_log: Option<PathBuf>,
    ) -> Result<Self, ApiError> {
        let client = kube::Client::try_default()
            .await
            .map_err(|error| ApiError::internal(format!("load Kubernetes client: {error}")))?;
        let mut initial = Catalog::default();
        let audit_log = if let Some(path) = audit_log {
            let (log, loaded) = crate::audit::AuditLog::open(&path)?;
            crate::audit::merge_loaded_audit(&mut initial, loaded);
            Some(Arc::new(log))
        } else {
            None
        };
        let state = Arc::new(RwLock::new(initial));
        let backend = crate::crd::CrdCatalogStore::new(
            client,
            state.clone(),
            default_namespace.clone(),
            backup_status_namespace,
            std::time::Duration::from_secs(1),
        )
        .await?;
        let operator_lease_namespace = std::env::var("OPERATOR_LEASE_NAMESPACE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if default_namespace == "match-quickstart" {
                    default_namespace.clone()
                } else {
                    "match-control".to_string()
                }
            });
        let operator_lease_name = std::env::var("OPERATOR_LEASE_NAME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if default_namespace == "match-quickstart" {
                    "quickstart-operator".to_string()
                } else {
                    "match-engine-operator".to_string()
                }
            });
        let operator_metrics_service = std::env::var("OPERATOR_METRICS_SERVICE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if operator_lease_name == "quickstart-operator" {
                    "quickstart-operator-metrics".to_string()
                } else if operator_lease_name == "match-engine-operator" {
                    "match-operator-metrics".to_string()
                } else {
                    format!("{operator_lease_name}-metrics")
                }
            });
        let store = Self {
            state,
            backend: Arc::new(backend),
            mutation: tokio::sync::Mutex::new(()),
            audit_log,
            operator_lease_namespace,
            operator_lease_name,
            operator_metrics_service,
            operations: Arc::new(RwLock::new(Vec::new())),
            idempotency: Arc::new(RwLock::new(BTreeMap::new())),
            operation_tx: tokio::sync::broadcast::channel(64).0,
            request_guard: tokio::sync::Mutex::new(()),
        };
        let seedable = {
            let catalog = store.snapshot();
            catalog.cells.is_empty() && catalog.shards.is_empty() && catalog.symbols.is_empty()
        };
        if seed_demo && seedable {
            let mut candidate = store.snapshot();
            for bundle in crate::bundle::demo_bundles() {
                candidate.insert_bundle(bundle);
            }
            candidate.audit(
                "system",
                "seed",
                "crd-catalog",
                "seeded the built-in demo shards into CRDs",
            );
            store.commit(candidate).await?;
        }
        Ok(store)
    }

    pub fn mode(&self) -> &'static str {
        self.backend.mode()
    }

    /// Namespace of the manager-readable backup-status ConfigMap.
    pub fn backup_status_namespace(&self) -> &str {
        self.backend.backup_status_namespace()
    }

    /// Read the backup status published by the backup/status Jobs.
    pub async fn backup_status(
        &self,
        shard: &str,
    ) -> Result<Option<crate::backup::PublishedBackupStatus>, ApiError> {
        self.backend.backup_status(shard).await
    }

    pub fn operator_lease_namespace(&self) -> &str {
        &self.operator_lease_namespace
    }

    pub fn operator_lease_name(&self) -> &str {
        &self.operator_lease_name
    }

    pub fn operator_metrics_service(&self) -> &str {
        &self.operator_metrics_service
    }

    /// Runtime readiness snapshot (Kubernetes API, CRD watches, operator Lease
    /// and backup freshness) for the manager health/readiness endpoints.
    pub async fn runtime_health(&self, catalog: &Catalog) -> RuntimeHealth {
        let mut health = self
            .backend
            .runtime_health(
                catalog,
                &self.operator_lease_namespace,
                &self.operator_lease_name,
            )
            .await;
        if !self.operator_lease_namespace.is_empty()
            && !self.operator_metrics_service.is_empty()
            && !health.links.contains_key("operatorMetricsService")
        {
            health.links.insert(
                "operatorMetricsService".to_string(),
                format!(
                    "{}/{}",
                    self.operator_lease_namespace, self.operator_metrics_service
                ),
            );
        }
        health
    }

    pub async fn pod_logs(
        &self,
        namespace: &str,
        pod: &str,
        container: Option<&str>,
        tail: usize,
    ) -> Result<String, ApiError> {
        self.backend.pod_logs(namespace, pod, container, tail).await
    }

    pub async fn operator_metrics(&self) -> Result<String, ApiError> {
        self.backend
            .operator_metrics(
                &self.operator_lease_namespace,
                &self.operator_metrics_service,
            )
            .await
    }

    /// Resource version for one CRD-shaped object. The CRD backend returns the
    /// Kubernetes `metadata.resourceVersion`; offline stores use a deterministic
    /// content hash so optimistic concurrency preconditions are still testable.
    pub fn object_resource_version(
        &self,
        kind: crate::crd::CrdKind,
        namespace: &str,
        name: &str,
    ) -> Option<String> {
        if let Some(version) = self.backend.object_resource_version(kind, namespace, name) {
            return Some(version);
        }
        let catalog = self.snapshot();
        let value = match kind {
            crate::crd::CrdKind::Cell => serde_json::to_value(catalog.cells.get(name)?).ok()?,
            crate::crd::CrdKind::Shard => serde_json::to_value(catalog.shards.get(name)?).ok()?,
            crate::crd::CrdKind::Symbol => serde_json::to_value(catalog.symbols.get(name)?).ok()?,
            crate::crd::CrdKind::Deployment => {
                serde_json::to_value(catalog.deployments.get(name)?).ok()?
            }
            crate::crd::CrdKind::Route => serde_json::to_value(catalog.routes.get(name)?).ok()?,
            crate::crd::CrdKind::MarketData => {
                serde_json::to_value(catalog.market_data_services.get(name)?).ok()?
            }
            crate::crd::CrdKind::OrderSystem => {
                serde_json::to_value(catalog.order_systems.get(name)?).ok()?
            }
            crate::crd::CrdKind::LedgerService => {
                serde_json::to_value(catalog.ledger_services.get(name)?).ok()?
            }
            crate::crd::CrdKind::PerpLedgerService => {
                serde_json::to_value(catalog.perp_ledger_services.get(name)?).ok()?
            }
            crate::crd::CrdKind::DeliveryLedgerService => {
                serde_json::to_value(catalog.delivery_ledger_services.get(name)?).ok()?
            }
            crate::crd::CrdKind::OptionUnderlying => {
                serde_json::to_value(catalog.option_underlyings.get(name)?).ok()?
            }
            crate::crd::CrdKind::OptionExpiry => {
                serde_json::to_value(catalog.option_expiries.get(name)?).ok()?
            }
            crate::crd::CrdKind::OptionSeries => {
                serde_json::to_value(catalog.option_series.get(name)?).ok()?
            }
            crate::crd::CrdKind::OptionsRiskPolicy => {
                serde_json::to_value(catalog.options_risk_policies.get(name)?).ok()?
            }
            crate::crd::CrdKind::OptionLedgerService => {
                serde_json::to_value(catalog.option_ledger_services.get(name)?).ok()?
            }
            crate::crd::CrdKind::TradingTerminal => {
                serde_json::to_value(catalog.trading_terminals.get(name)?).ok()?
            }
            crate::crd::CrdKind::LiveContract => return None,
        };
        let bytes = serde_json::to_vec(&value).ok()?;
        let digest = blake3::hash(&bytes);
        Some(digest.to_hex()[..16].to_string())
    }

    /// Create a running operation record and broadcast it.
    pub fn start_operation(
        &self,
        request_id: &str,
        idempotency_key: &str,
        method: &str,
        path: &str,
        actor: &str,
    ) -> OperationRecord {
        let id = format!("op-{}", &crate::request_id::generate()[4..]);
        let record = OperationRecord {
            id,
            request_id: request_id.to_string(),
            idempotency_key: idempotency_key.to_string(),
            method: method.to_string(),
            path: path.to_string(),
            actor: actor.to_string(),
            state: "running".to_string(),
            status: 0,
            error: String::new(),
            started_at: now_epoch(),
            finished_at: None,
            result: Value::Null,
        };
        {
            let mut operations = self.operations.write().unwrap();
            operations.insert(0, record.clone());
            operations.truncate(500);
        }
        let _ = self.operation_tx.send(record.clone());
        record
    }

    /// Complete an operation record and broadcast the terminal state.
    pub fn finish_operation(
        &self,
        id: &str,
        status: u16,
        body: &Value,
        failed: bool,
    ) -> Option<OperationRecord> {
        let updated = {
            let mut operations = self.operations.write().unwrap();
            let record = operations.iter_mut().find(|record| record.id == id)?;
            record.state = if failed { "failed" } else { "succeeded" }.to_string();
            record.status = status;
            record.finished_at = Some(now_epoch());
            record.result = body.clone();
            if failed {
                record.error = body
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| body.get("error").and_then(Value::as_str))
                    .unwrap_or("request failed")
                    .to_string();
            }
            record.clone()
        };
        let _ = self.operation_tx.send(updated.clone());
        Some(updated)
    }

    pub fn operations(&self, limit: usize) -> Vec<OperationRecord> {
        self.operations
            .read()
            .unwrap()
            .iter()
            .take(limit.clamp(1, 500))
            .cloned()
            .collect()
    }

    pub fn operation(&self, id: &str) -> Option<OperationRecord> {
        self.operations
            .read()
            .unwrap()
            .iter()
            .find(|record| record.id == id)
            .cloned()
    }

    pub fn subscribe_operations(&self) -> tokio::sync::broadcast::Receiver<OperationRecord> {
        self.operation_tx.subscribe()
    }

    /// Serialize requests that carry a resourceVersion precondition or an
    /// Idempotency-Key so concurrent duplicates see each other's result and
    /// stale optimistic-concurrency checks cannot race past the handler.
    pub async fn lock_request_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.request_guard.lock().await
    }

    pub fn cached_idempotent(
        &self,
        method: &str,
        path_and_query: &str,
        key: &str,
    ) -> Option<StoredIdempotency> {
        let cache_key = format!("{method} {path_and_query} {key}");
        self.idempotency.read().unwrap().get(&cache_key).cloned()
    }

    pub fn store_idempotent(
        &self,
        method: &str,
        path_and_query: &str,
        key: &str,
        stored: StoredIdempotency,
    ) {
        let cache_key = format!("{method} {path_and_query} {key}");
        let mut cache = self.idempotency.write().unwrap();
        if cache.len() >= 1000
            && let Some(first) = cache.keys().next().cloned()
        {
            cache.remove(&first);
        }
        cache.insert(cache_key, stored);
    }

    /// Live observation for one shard: Kubernetes pods + engine probes when the backend has a
    /// Kubernetes client, otherwise the operator-written CR status.
    pub async fn live_shard_observation(
        &self,
        catalog: &Catalog,
        shard: &crate::model::SymbolShard,
    ) -> crate::observe::LiveObservation<crate::reconcile::ShardObservation> {
        match self.backend.observe_shard(catalog, shard).await {
            Some(live) => live,
            None => crate::observe::observe_shard(None, catalog, shard).await,
        }
    }

    /// Live observation for one market-data service: Deployment/pods + HTTP probes when the
    /// backend has a Kubernetes client, otherwise CR status.
    pub async fn live_market_data_observation(
        &self,
        catalog: &Catalog,
        service: &crate::model::MarketDataService,
    ) -> crate::observe::LiveObservation<crate::reconcile::MarketDataObservation> {
        match self.backend.observe_market_data(catalog, service).await {
            Some(live) => live,
            None => crate::observe::observe_market_data(None, catalog, service).await,
        }
    }

    /// Engine images available for an upgrade: catalog references plus node-cached and running
    /// images reported by the Kubernetes API. A cluster listing failure degrades to catalog
    /// references with a warning instead of failing the GUI.
    pub async fn available_images(&self, shard: Option<&str>) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let mut workload = None;
        let current = match shard {
            Some(name) => {
                let shard = catalog.shards.get(name).ok_or_else(|| {
                    ApiError::not_found("shard_not_found", format!("unknown shard {name}"))
                })?;
                workload = Some(shard.workload_name().to_string());
                Some(shard.spec.image.clone())
            }
            None => None,
        };
        // Running engine pods carry the rendered workload name in
        // `matching.io/cluster`, which can differ from the catalog name after a
        // `spec.workloadName` rename.
        self.available_images_for(&catalog, current, workload.as_deref())
            .await
    }

    /// Market-data images available for an update. The current image is the service's configured
    /// image; running market-data pods are annotated in the same inventory.
    pub async fn available_market_data_images(
        &self,
        service_name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let service = catalog
            .market_data_services
            .get(service_name)
            .ok_or_else(|| {
                ApiError::not_found(
                    "market_data_not_found",
                    format!("unknown market-data service {service_name}"),
                )
            })?;
        let current = Some(service.spec.image.clone());
        self.available_images_for(&catalog, current, Some(service_name))
            .await
    }

    /// Order-system images available for an update. The current image is the system's configured
    /// image; running user-shard pods are annotated in the same inventory.
    pub async fn available_order_system_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let system = catalog.order_systems.get(name).ok_or_else(|| {
            ApiError::not_found(
                "order_system_not_found",
                format!("unknown order system {name}"),
            )
        })?;
        let current = Some(system.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    /// Ledger images available for an update. The current image is the cell's
    /// configured image; running voter pods are annotated in the same inventory.
    pub async fn available_ledger_service_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let service = catalog.ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "ledger_service_not_found",
                format!("unknown ledger service {name}"),
            )
        })?;
        let current = Some(service.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    /// Perp-ledger images available for an update. The current image is the
    /// cell's configured image; running voter pods are annotated in the same
    /// inventory.
    pub async fn available_perp_ledger_service_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let service = catalog.perp_ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "perp_ledger_service_not_found",
                format!("unknown perp ledger service {name}"),
            )
        })?;
        let current = Some(service.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    /// Delivery-ledger images available for an update. The current image is
    /// the cell's configured image; running voter pods are annotated in the
    /// same inventory.
    pub async fn available_delivery_ledger_service_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let service = catalog.delivery_ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "delivery_ledger_service_not_found",
                format!("unknown delivery ledger service {name}"),
            )
        })?;
        let current = Some(service.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    /// Option-ledger images available for an update. The current image is the
    /// cell's configured image; running voter pods are annotated in the same
    /// inventory.
    pub async fn available_option_ledger_service_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let service = catalog.option_ledger_services.get(name).ok_or_else(|| {
            ApiError::not_found(
                "option_ledger_service_not_found",
                format!("unknown option ledger service {name}"),
            )
        })?;
        let current = Some(service.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    /// Trading-terminal images available for an update. The current image is the terminal's
    /// configured image; running terminal pods are annotated in the same inventory.
    pub async fn available_trading_terminal_images(
        &self,
        name: &str,
    ) -> Result<ImageInventory, ApiError> {
        let catalog = self.snapshot();
        let terminal = catalog.trading_terminals.get(name).ok_or_else(|| {
            ApiError::not_found(
                "trading_terminal_not_found",
                format!("unknown trading terminal {name}"),
            )
        })?;
        let current = Some(terminal.spec.image.clone());
        self.available_images_for(&catalog, current, Some(name))
            .await
    }

    async fn available_images_for(
        &self,
        catalog: &Catalog,
        current: Option<String>,
        key: Option<&str>,
    ) -> Result<ImageInventory, ApiError> {
        let repository = current
            .as_deref()
            .and_then(crate::images::parse_image)
            .map(|image| image.repository);
        // The engine picker must not offer market-data images (or vice versa); scope the
        // inventory to the current image's repository when one is configured.
        let repositories: BTreeSet<String> = match &repository {
            Some(repository) => BTreeSet::from([repository.clone()]),
            None => crate::images::catalog_repositories(catalog),
        };
        let mut entries: BTreeMap<String, ImageChoice> = crate::images::catalog_images(catalog)
            .into_iter()
            .filter(|image| {
                repository
                    .as_ref()
                    .is_none_or(|repository| &image.repository == repository)
            })
            .map(|image| (image.reference.clone(), image))
            .collect();
        let mut warning = None;
        match self.backend.cluster_images(&repositories).await {
            Ok(images) => crate::images::merge_cluster(&mut entries, images),
            Err(error) => warning = Some(error.to_string()),
        }
        let mut items: Vec<ImageChoice> = entries.into_values().collect();
        crate::images::annotate(&mut items, current.as_deref(), key);
        // Pods carry the rendered workload name; report the catalog shard name
        // so a shard renamed with `spec.workloadName` is not listed under its
        // previous name in the image picker.
        for image in &mut items {
            for running in &mut image.running_shards {
                if let Some(shard) = catalog.shard_by_workload(running) {
                    *running = shard.name.clone();
                }
            }
            image.running_shards.sort();
            image.running_shards.dedup();
        }
        Ok(ImageInventory {
            items,
            current,
            repository,
            warning,
        })
    }

    pub fn snapshot(&self) -> Catalog {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Apply a mutation and persist the result. The closure returns an `ApiError` to abort
    /// without changing state. Mutations are serialized; the cache is updated only after the
    /// backend accepts the candidate.
    pub async fn mutate<T>(
        &self,
        f: impl FnOnce(&mut Catalog) -> Result<T, ApiError> + Send,
    ) -> Result<T, ApiError> {
        let _guard = self.mutation.lock().await;
        let before = self.snapshot();
        let mut candidate = before.clone();
        let result = f(&mut candidate)?;
        let new_entries = stamp_audit_entries(&before, &mut candidate);
        self.backend.persist(&before, &candidate).await?;
        if let Some(log) = &self.audit_log {
            log.append(&new_entries)?;
        }
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = candidate;
        Ok(result)
    }

    /// Append one audit entry for work outside the catalog mutation model (for
    /// example a console proxy action forwarded to an engine or ledger).
    pub async fn record_audit(&self, record: AuditRecord<'_>) -> Result<(), ApiError> {
        self.mutate(|catalog| {
            catalog.audit(record.actor, record.action, record.target, record.detail);
            if let Some(entry) = catalog.audit.last_mut() {
                entry.before = record.before.clone();
                entry.after = record.after.clone();
                entry.diff = record.diff.clone();
            }
            Ok(())
        })
        .await
    }

    /// Replace the whole catalog, used by CRD seeding and restore tooling.
    pub async fn commit(&self, mut candidate: Catalog) -> Result<(), ApiError> {
        let _guard = self.mutation.lock().await;
        let before = self.snapshot();
        let new_entries = stamp_audit_entries(&before, &mut candidate);
        self.backend.persist(&before, &candidate).await?;
        if let Some(log) = &self.audit_log {
            log.append(&new_entries)?;
        }
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = candidate;
        Ok(())
    }

    pub fn audit_log_path(&self) -> Option<&Path> {
        self.audit_log.as_ref().map(|log| log.path())
    }
}

/// Attach the computed catalog before/after diff to every audit row produced by
/// this mutation. If a mutation changed desired state without calling
/// `Catalog::audit`, add a fallback row so no mutation is silently unlogged.
fn stamp_audit_entries(before: &Catalog, candidate: &mut Catalog) -> Vec<AuditEntry> {
    let start_id = before.next_audit_id;
    let diff = crate::audit::catalog_diff(before, candidate);
    let has_entries = candidate.audit.iter().any(|entry| entry.id > start_id);
    if !diff.is_empty() && !has_entries {
        let context = crate::request_id::current_context();
        let target = context
            .as_ref()
            .map(|value| value.path.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "catalog".to_string());
        candidate.audit(
            "api",
            "mutate-catalog",
            &target,
            format!("unclassified mutation: {}", diff.summary()),
        );
    }
    for entry in &mut candidate.audit {
        if entry.id > start_id && entry.diff.is_null() {
            entry.before = diff.before.clone();
            entry.after = diff.after.clone();
            entry.diff = diff.diff.clone();
        }
    }
    candidate
        .audit
        .iter()
        .filter(|entry| entry.id > start_id)
        .cloned()
        .collect()
}

fn persist_catalog(path: &Path, catalog: &Catalog) -> Result<(), ApiError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| ApiError::internal(format!("create {}: {e}", parent.display())))?;
    }
    let body = serde_json::to_vec_pretty(catalog)
        .map_err(|e| ApiError::internal(format!("encode catalog: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)
        .map_err(|e| ApiError::internal(format!("write {}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| ApiError::internal(format!("rename {}: {e}", path.display())))?;
    Ok(())
}

/// Demo catalog: one packed FX shard with two symbols and one dedicated crypto shard.
pub fn demo_catalog() -> Catalog {
    let mut catalog = Catalog::default();
    for bundle in crate::bundle::demo_bundles() {
        catalog.insert_bundle(bundle);
    }
    catalog.audit("system", "seed", "catalog", "loaded demo shards");
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_data_symbols_follow_deployment_state() {
        use crate::model::{MarketDataService, MarketDataServiceSpec};

        let mut catalog = demo_catalog();
        let service = MarketDataService {
            name: "fx-marketdata".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: MarketDataServiceSpec {
                history: None,
                mark_sources: Vec::new(),
                options_mark: None,
                discovery: Default::default(),
                cell: "eu-1".to_string(),
                symbols: vec![
                    "eurusd".to_string(),
                    "gbpusd".to_string(),
                    "btcusdt".to_string(),
                ],
                feed_groups: Vec::new(),
                image: "matchengine-marketdata:test".to_string(),
                release: Default::default(),
                replicas: 1,
                transport: Default::default(),
                websocket: Default::default(),
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        };
        assert_eq!(
            catalog.market_data_symbols(&service),
            ["eurusd", "gbpusd", "btcusdt"]
        );

        catalog
            .deployments
            .get_mut("eurusd-g1")
            .unwrap()
            .spec
            .desired_state = DeploymentState::Disabled;
        assert_eq!(catalog.market_data_symbols(&service), ["gbpusd", "btcusdt"]);

        for deployment in catalog.deployments.values_mut() {
            deployment.spec.desired_state = DeploymentState::Disabled;
        }
        assert!(catalog.market_data_symbols(&service).is_empty());
    }

    #[test]
    fn symbol_labels_use_one_dash_separated_convention() {
        use serde_json::json;

        let mut catalog = demo_catalog();
        let underlying: crate::model::OptionUnderlying = serde_json::from_value(json!({
            "name": "qqq",
            "namespace": "match-eu-1",
            "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
        }))
        .unwrap();
        let expiry: crate::model::OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-261225",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 1_798_156_800_000_u64,
                "lastTradeTs": 1_798_070_400_000_u64,
                "settlementTs": 1_798_243_200_000_u64,
                "settlementPrice": "600",
                "minSources": 1
            }
        }))
        .unwrap();
        let series: crate::model::OptionSeries = serde_json::from_value(json!({
            "name": "qqq-261225-500-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-261225",
                "symbol": "qqq-options",
                "strike": "500.00",
                "right": "call",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        let orphan: crate::model::OptionSeries = serde_json::from_value(json!({
            "name": "qqq-orphan",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "missing-expiry",
                "symbol": "qqq-orphan",
                "strike": "500",
                "right": "put",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        catalog
            .option_underlyings
            .insert(underlying.name.clone(), underlying);
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        catalog.option_series.insert(series.name.clone(), series);
        catalog.option_series.insert(orphan.name.clone(), orphan);
        for (name, symbol_id) in [("qqq-options", 7_u32), ("qqq-orphan", 8_u32)] {
            let symbol: crate::model::TradingSymbol = serde_json::from_value(json!({
                "name": name,
                "namespace": "match-eu-1",
                "spec": {
                    "symbolId": symbol_id,
                    "base": { "code": "QQQ", "class": "etf", "decimals": 2 },
                    "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                    "priceDecimals": 2,
                    "priceTick": "0.01",
                    "baseLot": "1"
                }
            }))
            .unwrap();
            catalog.symbols.insert(symbol.name.clone(), symbol);
        }

        let perp_symbol: crate::model::TradingSymbol = serde_json::from_value(json!({
            "name": "btcusdt-perp",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 9,
                "base": { "code": "BTC", "class": "crypto", "decimals": 8 },
                "quote": { "code": "USDT", "class": "stablecoin", "decimals": 6 },
                "priceDecimals": 2,
                "priceTick": "0.01",
                "baseLot": "0.0001"
            }
        }))
        .unwrap();
        let perp_service: crate::model::PerpLedgerService = serde_json::from_value(json!({
            "name": "perp-btcusdt",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-perp-ledger:test",
                "spotLedger": "ledger-ha",
                "markets": [{
                    "symbol": "btcusdt-perp",
                    "target": 1,
                    "instrument": 1
                }]
            }
        }))
        .unwrap();
        catalog
            .symbols
            .insert(perp_symbol.name.clone(), perp_symbol);
        catalog
            .perp_ledger_services
            .insert(perp_service.name.clone(), perp_service);

        let delivery_symbol: crate::model::TradingSymbol = serde_json::from_value(json!({
            "name": "btcusd-261225",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 10,
                "base": { "code": "BTC", "class": "crypto", "decimals": 8 },
                "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                "priceDecimals": 2,
                "priceTick": "0.1",
                "baseLot": "1"
            }
        }))
        .unwrap();
        let delivery_service: crate::model::DeliveryLedgerService = serde_json::from_value(json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:test",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "contracts": [{
                    "symbol": "btcusd-261225",
                    "target": 1,
                    "contract": 1,
                    "expiryTs": 1_798_185_600_000_u64
                }]
            }
        }))
        .unwrap();
        catalog
            .symbols
            .insert(delivery_symbol.name.clone(), delivery_symbol);
        catalog
            .delivery_ledger_services
            .insert(delivery_service.name.clone(), delivery_service);

        let labels = catalog.symbol_labels();
        assert_eq!(
            labels.get("qqq-options"),
            Some(&"QQQ-261225-500-C".to_string())
        );
        assert_eq!(labels.get("eurusd"), Some(&"EUR-USD".to_string()));
        assert_eq!(labels.get("gbpusd"), Some(&"GBP-USD".to_string()));
        assert_eq!(labels.get("btcusdt"), Some(&"BTC-USDT".to_string()));
        assert_eq!(
            labels.get("btcusdt-perp"),
            Some(&"BTC-USDT-PERP".to_string())
        );
        assert_eq!(
            labels.get("btcusd-261225"),
            Some(&"BTC-USD-261225".to_string())
        );
        assert_eq!(labels.get("qqq-orphan"), Some(&"qqq-orphan".to_string()));
    }

    #[test]
    fn demo_catalog_has_packed_reserved_and_dedicated_shards() {
        let catalog = demo_catalog();
        assert_eq!(catalog.cells.len(), 1);
        assert_eq!(catalog.shards.len(), 3);
        assert_eq!(catalog.shard_processes("fx-eu-01"), 2);
        assert_eq!(catalog.shard_processes("fx-eu-02"), 0);
        assert_eq!(catalog.shard_processes("me-btcusdt"), 1);
        assert_eq!(catalog.audit.len(), 1);
    }

    #[test]
    fn persistence_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "k8s-control-plane-test-{}-{}",
            std::process::id(),
            now_epoch()
        ));
        let path = dir.join("catalog.json");
        let store = Store::open(Some(path.clone()), true).unwrap();
        let snapshot = store.snapshot();
        drop(store);
        let reopened = Store::open(Some(path.clone()), false).unwrap();
        assert_eq!(reopened.snapshot().shards.len(), snapshot.shards.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn memory_store_mutates_through_the_async_facade() {
        let store = Store::in_memory(true);
        assert_eq!(store.mode(), "memory");
        store
            .mutate(|catalog| {
                catalog.audit("test", "check", "memory", "ok");
                Ok(())
            })
            .await
            .unwrap();
        let snapshot = store.snapshot();
        let entry = snapshot
            .audit
            .iter()
            .find(|entry| entry.action == "check")
            .expect("check audit entry");
        assert_eq!(entry.request_id, "system");
    }

    #[tokio::test]
    async fn json_store_persists_async_mutations() {
        let dir = std::env::temp_dir().join(format!(
            "k8s-control-plane-async-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("catalog.json");
        let store = Store::open(Some(path.clone()), true).unwrap();
        assert_eq!(store.mode(), "json");
        store
            .mutate(|catalog| {
                catalog.audit("test", "async-json", "catalog", "persisted");
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        let reopened = Store::open(Some(path), false).unwrap();
        assert!(
            reopened
                .snapshot()
                .audit
                .iter()
                .any(|entry| entry.action == "async-json")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn durable_audit_log_survives_reopen_and_carries_request_context() {
        let dir = std::env::temp_dir().join(format!(
            "k8s-control-plane-durable-audit-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let catalog_path = dir.join("catalog.json");
        let audit_path = dir.join("audit.jsonl");
        let store =
            Store::open_with_audit(Some(catalog_path.clone()), true, Some(audit_path.clone()))
                .unwrap();
        let context = crate::request_id::RequestContext {
            request_id: "trace-store-1".to_string(),
            actor: "alice".to_string(),
            reason: "ticket OPS-77".to_string(),
            operation_id: "op-77".to_string(),
            approval_id: "CHG-77".to_string(),
            method: "POST".to_string(),
            path: "/api/v1/shards/fx-eu-02/upgrade".to_string(),
        };
        crate::request_id::scope_context(context, async {
            store
                .mutate(|catalog| {
                    if let Some(shard) = catalog.shards.get_mut("fx-eu-02") {
                        shard.spec.paused = true;
                    }
                    catalog.audit("api", "upgrade-shard", "fx-eu-02", "changed by test");
                    Ok(())
                })
                .await
                .unwrap();
        })
        .await;
        let snapshot = store.snapshot();
        let entry = snapshot
            .audit
            .iter()
            .find(|entry| entry.action == "upgrade-shard")
            .expect("upgrade audit entry");
        assert_eq!(entry.request_id, "trace-store-1");
        assert_eq!(entry.actor, "alice");
        assert_eq!(entry.reason, "ticket OPS-77");
        assert_eq!(entry.operation_id, "op-77");
        assert_eq!(entry.approval_id, "CHG-77");
        assert_eq!(entry.source, "manager");
        assert!(entry.at_ms > 0);
        assert_eq!(entry.diff["changed"][0]["entity"], "shards/fx-eu-02");
        assert_eq!(entry.before["shards/fx-eu-02"]["spec"]["paused"], false);
        assert_eq!(entry.after["shards/fx-eu-02"]["spec"]["paused"], true);
        let first_id = entry.id;
        assert_eq!(store.audit_log_path(), Some(audit_path.as_path()));
        drop(store);

        let reopened =
            Store::open_with_audit(Some(catalog_path.clone()), false, Some(audit_path.clone()))
                .unwrap();
        assert!(
            reopened
                .snapshot()
                .audit
                .iter()
                .any(|entry| entry.id == first_id && entry.actor == "alice")
        );
        reopened
            .mutate(|catalog| {
                catalog.audit("api", "upgrade-shard", "fx-eu-02", "second change");
                Ok(())
            })
            .await
            .unwrap();
        let second = reopened
            .snapshot()
            .audit
            .iter()
            .find(|entry| entry.detail == "second change")
            .cloned()
            .unwrap();
        assert!(second.id > first_id);
        assert_eq!(second.request_id, "system");
        drop(reopened);
        let lines: Vec<Value> = std::fs::read_to_string(&audit_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        // Only the two mutation rows are appended; loaded history is not rewritten.
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["actor"], "alice");
        assert_eq!(lines[1]["detail"], "second change");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unclassified_mutation_gets_a_fallback_audit_row_with_diff() {
        let mut cell = demo_catalog().cells.remove("eu-1").expect("demo cell");
        cell.name = "c1".to_string();
        cell.namespace = "ns".to_string();
        let store = Store::in_memory(false);
        store
            .mutate(|catalog| {
                catalog.cells.insert(cell.name.clone(), cell);
                Ok(())
            })
            .await
            .unwrap();
        let snapshot = store.snapshot();
        let entry = snapshot
            .audit
            .iter()
            .find(|entry| entry.action == "mutate-catalog")
            .expect("fallback audit row");
        assert_eq!(entry.target, "catalog");
        assert_eq!(entry.diff["added"][0]["entity"], "cells/c1");
        assert_eq!(entry.diff["added"][0]["after"]["name"], "c1");
    }
}
