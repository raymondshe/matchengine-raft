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

use crate::bundle::ShardBundle;
use crate::error::ApiError;
use crate::images::{ImageChoice, ImageInventory};
use crate::model::{
    Cell, DeploymentState, LedgerService, MarketDataService, OptionExpiry, OptionLedgerService,
    OptionSeries, OptionUnderlying, OptionsRiskPolicy, OrderSystem, PerpLedgerService,
    SymbolDeployment, SymbolRoute, SymbolShard, TradingSymbol, TradingTerminal,
    option_display_symbol,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: u64,
    /// Unix seconds; the GUI formats it.
    pub at: u64,
    pub actor: String,
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub detail: String,
    /// Manager request that produced this entry; `system` for seed/background work.
    #[serde(default)]
    pub request_id: String,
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

    pub fn option_expiry(&self, name: &str) -> Option<&OptionExpiry> {
        self.option_expiries.get(name)
    }

    /// Public display labels keyed by the internal engine/CR symbol.
    ///
    /// CR names stay lowercase and Kubernetes-safe. The console uses one
    /// dash-separated convention for every product: options are
    /// `QQQ-261225-500-C`, perps are `BTC-USDT-PERP`, and spot is `GBP-USD`.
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
        self.next_audit_id += 1;
        self.audit.push(AuditEntry {
            id: self.next_audit_id,
            at: now_epoch(),
            actor: actor.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            detail: detail.into(),
            request_id: crate::request_id::current_or_system(),
        });
    }

    pub fn recent_audit(&self, limit: usize) -> Vec<AuditEntry> {
        let mut entries = self.audit.clone();
        entries.reverse();
        entries.truncate(limit);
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
        catalog
    }
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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
        let catalog = if seed_demo {
            demo_catalog()
        } else {
            Catalog::default()
        };
        Self {
            state: Arc::new(RwLock::new(catalog)),
            backend: Arc::new(MemoryCatalogStore),
            mutation: tokio::sync::Mutex::new(()),
        }
    }

    /// Load a catalog from `path` when it exists; otherwise start from `seed_demo` and persist
    /// the seed so a restart is stable.
    pub fn open(path: Option<PathBuf>, seed_demo: bool) -> Result<Self, ApiError> {
        let catalog = match &path {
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
        if seed_demo && let Some(path) = &path {
            persist_catalog(path, &catalog)?;
        }
        Ok(Self {
            state: Arc::new(RwLock::new(catalog)),
            backend,
            mutation: tokio::sync::Mutex::new(()),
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
        let client = kube::Client::try_default()
            .await
            .map_err(|error| ApiError::internal(format!("load Kubernetes client: {error}")))?;
        let state = Arc::new(RwLock::new(Catalog::default()));
        let backend = crate::crd::CrdCatalogStore::new(
            client,
            state.clone(),
            default_namespace,
            backup_status_namespace,
            std::time::Duration::from_secs(1),
        )
        .await?;
        let store = Self {
            state,
            backend: Arc::new(backend),
            mutation: tokio::sync::Mutex::new(()),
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
        self.backend.persist(&before, &candidate).await?;
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = candidate;
        Ok(result)
    }

    /// Replace the whole catalog, used by CRD seeding and restore tooling.
    pub async fn commit(&self, candidate: Catalog) -> Result<(), ApiError> {
        let _guard = self.mutation.lock().await;
        let before = self.snapshot();
        self.backend.persist(&before, &candidate).await?;
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = candidate;
        Ok(())
    }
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
}
