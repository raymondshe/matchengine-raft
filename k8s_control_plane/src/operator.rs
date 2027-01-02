//! Cell operator: Lease election, CRD watches, workload reconciliation and status.
//!
//! The operator is the only component that applies rendered workloads. It watches the six
//! catalog CRDs, renders each shard and market-data service through the same deterministic
//! renderer as the manager, server-side-applies the desired StatefulSet/Deployment/Services/
//! PDB/NetworkPolicy/ConfigMap/PVC, prunes managed objects that are no longer desired, labels the
//! dedicated-shard leader pod for the leader Service, and writes status/route conditions back
//! through the CRD status subresource.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use futures::future::join_all;
use k8s_openapi::api::apps::v1::{Deployment, StatefulSet};
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::api::core::v1::{ConfigMap, ContainerStatus, Node, PersistentVolumeClaim, Pod};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use k8s_openapi::jiff::Timestamp;
use kube::Client;
use kube::api::{
    Api, ApiResource, DeleteParams, DynamicObject, ListParams, Patch, PatchParams, PostParams,
};
use kube::runtime::watcher::{self, Event};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::api::{format_bytes, format_cpu};
use crate::crd::{self, CrdKind, DEFAULT_NAMESPACE, ObjectKey};
use crate::metrics::Metrics;
use crate::model::{
    CapacityBlock, Condition, DeliveryLedgerServiceStatus, DeploymentState, DeploymentStatus,
    LedgerServiceStatus, LiveContract, LiveContractSettlement, LiveContractTombstone,
    MarketDataService, MarketDataSymbolStatus, OptionChainExpiry, OptionChainStatus,
    OptionLedgerServiceStatus, OptionListingStatus, OptionShardTemplate,
    OrderSystemDisruptionValue, OrderSystemHpaStatus, OrderSystemPdbStatus, OrderSystemProduct,
    OrderSystemShardStatus, OrderSystemStatus, PackingMode, PerpLedgerServiceStatus, Phase,
    PhaseStatus, Release, ReleaseBlock, Resources, RouteState, RouteStatus, ShardClass,
    ShardNodeStatus, ShardRolloutStatus, ShardStatus, ShardSymbolStatus, SymbolDeployment,
    SymbolRoute, SymbolShard, TradingSymbol, TradingSymbolStatus, TradingTerminal,
    TradingTerminalStatus, desired_config_hash, dns_label, option_expiry_phase,
};
use crate::options_chain;
use crate::reconcile::MarketDataObservation;
use crate::render::{
    DELIVERY_LEDGER_SERVICE_LABEL, LEDGER_SERVICE_LABEL, MANAGED_BY, MARKET_DATA_LABEL,
    OPTION_LEDGER_SERVICE_LABEL, ORDER_SYSTEM_LABEL, PERP_LEDGER_SERVICE_LABEL, Profile,
    RenderOptions, TRADING_TERMINAL_LABEL, escalate_ledger_voter_memory,
    normalize_ledger_voter_resources, render_delivery_ledger_service_with_live,
    render_ledger_service, render_market_data_service, render_option_ledger_service_with_live,
    render_order_system_with_live, render_perp_ledger_service, render_shard,
    render_trading_terminal,
};
use crate::store::Catalog;
use crate::validate::{parse_cpu_millis, parse_memory_bytes, per_pod_totals};

const FIELD_MANAGER: &str = "match-engine-operator";
const LEADER_LABEL: &str = "matching.io/role";
const RETAIN_UNTIL_ANNOTATION: &str = "matching.io/retain-until";
const RETAINED_AT_ANNOTATION: &str = "matching.io/retained-at";
pub(crate) const RELEASE_WIRE_ANNOTATION: &str = "matching.io/release-wire";
pub(crate) const RELEASE_SNAPSHOT_ANNOTATION: &str = "matching.io/release-snapshot";
pub(crate) const RELEASE_MIXED_SAFE_ANNOTATION: &str = "matching.io/release-mixed-safe";
/// Maximum applied-index gap tolerated before promoting new voters.
const MEMBERSHIP_CATCH_UP_LAG: u64 = 128;

/// Runtime options for the cell operator.
#[derive(Debug, Clone)]
pub struct OperatorOptions {
    pub profile: Profile,
    pub resync: Duration,
    pub observe_timeout: Duration,
    pub lease_namespace: String,
    pub lease_name: String,
    pub identity: String,
    pub lease_duration: Duration,
    pub lease_renew: Duration,
    /// Restrict CRD/workload watches and pruning to one namespace. `None` is cell-wide.
    pub namespace: Option<String>,
    /// How long orphaned shard PVCs are retained before deletion. `0` marks them for
    /// manual deletion instead of starting a timer.
    pub retention_seconds: u64,
    pub dry_run: bool,
}

impl OperatorOptions {
    pub fn validate(&self) -> Result<()> {
        if self.lease_duration.is_zero() {
            bail!("lease duration must be greater than zero");
        }
        if self.lease_renew.is_zero() {
            bail!("lease renew interval must be greater than zero");
        }
        if self.lease_renew >= self.lease_duration {
            bail!("lease renew interval must be shorter than the lease duration");
        }
        if self.observe_timeout.is_zero() {
            bail!("observe timeout must be greater than zero");
        }
        Ok(())
    }
}

/// Run the operator until cancellation or leadership loss.
pub async fn run(client: Client, options: OperatorOptions, metrics: Arc<Metrics>) -> Result<()> {
    options.validate()?;
    info!(
        identity = %options.identity,
        lease = %format!("{}/{}", options.lease_namespace, options.lease_name),
        "cell operator starting"
    );
    let mut keeper = LeaseKeeper::acquire(client.clone(), &options, metrics.clone()).await?;
    metrics.set_leader(true);
    info!("leader lease acquired; starting CRD watches");
    let mut apply_cache = ApplyCache::default();
    // One keep-alive pool for every engine/market-data probe. Creating a new
    // reqwest client each reconcile reconnected to all 400+ option endpoints
    // every 5 seconds and was the dominant idle CPU cost.
    let http = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .context("build operator HTTP probe client")?;

    let (tx, mut rx) = mpsc::channel(1);
    spawn_watchers(client.clone(), tx, options.namespace.clone());
    let mut resync = std::pin::pin!(tokio::time::sleep(Duration::ZERO));

    loop {
        tokio::select! {
            _ = resync.as_mut() => {}
            Some(()) = rx.recv() => {}
            _ = keeper.lost() => {
                metrics.set_leader(false);
                bail!("leader lease lost; stopping reconciliation")
            }
        }
        let started = Instant::now();
        let mut next_resync = options.resync.max(Duration::from_secs(1));
        let fence = keeper.fence();
        let result = with_leadership_fence(
            &fence,
            reconcile_once(&client, &options, &mut apply_cache, &http),
        )
        .await;
        if fence.is_lost() {
            metrics.set_leader(false);
            bail!("leader lease lost; stopping reconciliation");
        }
        match result {
            Ok(stats) => {
                if stats.option_retirements_pending > 0 || stats.delivery_retirements_pending > 0 {
                    // A retirement drain has a short grace window and live
                    // process/ConfigMap checks; retry promptly instead of
                    // waiting the full catalog resync.
                    next_resync = Duration::from_secs(2).min(next_resync);
                }
                metrics.observe_reconcile(
                    stats.applied,
                    stats.pruned,
                    stats.status_writes,
                    stats.rollouts,
                    stats.action_failures,
                    started.elapsed(),
                );
                info!(
                    shards = stats.shards,
                    market_data_services = stats.market_data_services,
                    order_systems = stats.order_systems,
                    ledger_services = stats.ledger_services,
                    perp_ledger_services = stats.perp_ledger_services,
                    delivery_ledger_services = stats.delivery_ledger_services,
                    option_ledger_services = stats.option_ledger_services,
                    trading_terminals = stats.trading_terminals,
                    trading_terminal_statuses = stats.trading_terminal_statuses,
                    desired_objects = stats.desired_objects,
                    applied = stats.applied,
                    pruned = stats.pruned,
                    status_writes = stats.status_writes,
                    bootstraps = stats.bootstraps,
                    membership_changes = stats.membership_changes,
                    config_writes = stats.config_writes,
                    rollouts = stats.rollouts,
                    capacity_blocks = stats.capacity_blocks,
                    retention_marks = stats.retention_marks,
                    retention_deletes = stats.retention_deletes,
                    pvc_labels = stats.pvc_labels,
                    migration_actions = stats.migration_actions,
                    action_failures = stats.action_failures,
                    live_contracts = stats.live_contracts,
                    resource_recoveries = stats.resource_recoveries,
                    option_retirements_pending = stats.option_retirements_pending,
                    delivery_retirements_pending = stats.delivery_retirements_pending,
                    "reconcile complete"
                );
            }
            Err(error) => {
                metrics.observe_failure();
                warn!(
                    error = %format!("{error:#}"),
                    "reconcile failed; retrying on the next watch/resync"
                );
            }
        }
        resync
            .as_mut()
            .reset(tokio::time::Instant::now() + next_resync);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperatorRenewalAction {
    Renewed,
    LostOtherHolder,
    RetryTransient,
    LostExpired,
}

fn classify_operator_renewal(
    outcome: Result<bool, ()>,
    elapsed_since_success: Duration,
    lease_duration: Duration,
) -> OperatorRenewalAction {
    match outcome {
        Ok(true) => OperatorRenewalAction::Renewed,
        Ok(false) => OperatorRenewalAction::LostOtherHolder,
        Err(()) if elapsed_since_success >= lease_duration => OperatorRenewalAction::LostExpired,
        Err(()) => OperatorRenewalAction::RetryTransient,
    }
}

struct LeaseKeeper {
    lost: watch::Receiver<bool>,
}

tokio::task_local! {
    static LEADERSHIP_FENCE: LeaseFence;
}

/// Leadership state shared with an in-flight reconcile. The renewal task flips
/// the watch channel on renewal failure, loss to another holder, or task exit;
/// every mutating API call checks it immediately before sending the request.
#[derive(Clone)]
struct LeaseFence {
    lost: watch::Receiver<bool>,
}

impl LeaseFence {
    fn is_lost(&self) -> bool {
        *self.lost.borrow() || self.lost.has_changed().is_err()
    }

    fn ensure_leader(&self) -> Result<()> {
        if self.is_lost() {
            bail!("leader lease lost; refusing to mutate")
        } else {
            Ok(())
        }
    }

    async fn cancelled(&self) {
        let mut lost = self.lost.clone();
        loop {
            if *lost.borrow() {
                return;
            }
            if lost.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Checks the leadership fence attached to the current reconcile. Mutations
/// outside a fenced reconcile fail closed.
fn ensure_leader() -> Result<()> {
    match LEADERSHIP_FENCE.try_with(LeaseFence::ensure_leader) {
        Ok(result) => result,
        Err(_) => bail!("mutation attempted outside a leadership-fenced reconcile"),
    }
}

/// Runs a reconcile under its leadership fence. Losing the Lease cancels the
/// in-flight observation/probe/rollout future instead of waiting for it to
/// finish and then selecting the next reconcile.
async fn with_leadership_fence<T, F>(fence: &LeaseFence, future: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    let guard = fence.clone();
    LEADERSHIP_FENCE
        .scope(fence.clone(), async move {
            tokio::select! {
                biased;
                _ = guard.cancelled() => bail!("leader lease lost; stopping reconciliation"),
                result = future => result,
            }
        })
        .await
}

impl LeaseKeeper {
    async fn acquire(
        client: Client,
        options: &OperatorOptions,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        let api = Api::<Lease>::namespaced(client.clone(), &options.lease_namespace);
        loop {
            match try_acquire(&api, options, &metrics).await {
                Ok(Some(lease)) => {
                    info!(
                        holder = options.identity,
                        resource_version = ?lease.metadata.resource_version,
                        "leader lease acquired"
                    );
                    return Ok(Self::spawn_renewal(api, lease, options.clone(), metrics));
                }
                Ok(None) => {
                    debug!("leader lease held by another operator; waiting");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(error) => {
                    warn!(%error, "lease acquire failed; retrying");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }

    fn spawn_renewal(
        api: Api<Lease>,
        _initial: Lease,
        options: OperatorOptions,
        metrics: Arc<Metrics>,
    ) -> Self {
        let (tx, rx) = watch::channel(false);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(options.lease_renew);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_ok = Instant::now();
            let mut failing = false;
            loop {
                ticker.tick().await;
                let result = tokio::time::timeout(
                    options.lease_duration,
                    renew_once(
                        &api,
                        &options.lease_name,
                        &options.identity,
                        options.lease_duration,
                        &metrics,
                    ),
                )
                .await;
                let outcome = match &result {
                    Ok(Ok(renewed)) => Ok(*renewed),
                    Ok(Err(_)) | Err(_) => Err(()),
                };
                let failure = match &result {
                    Ok(Err(error)) => Some(format!("{error:#}")),
                    Err(_) => Some(format!(
                        "renew timed out after {:?}",
                        options.lease_duration
                    )),
                    Ok(Ok(_)) => None,
                };
                match classify_operator_renewal(outcome, last_ok.elapsed(), options.lease_duration)
                {
                    OperatorRenewalAction::Renewed => {
                        last_ok = Instant::now();
                        if failing {
                            failing = false;
                            info!("leader lease renewal recovered");
                        } else {
                            debug!("leader lease renewed");
                        }
                    }
                    OperatorRenewalAction::LostOtherHolder => {
                        warn!("leader lease moved to another holder");
                        let _ = tx.send(true);
                        return;
                    }
                    OperatorRenewalAction::LostExpired => {
                        warn!(
                            error = failure.as_deref().unwrap_or("unknown"),
                            "leader lease renewal failed past lease duration"
                        );
                        let _ = tx.send(true);
                        return;
                    }
                    OperatorRenewalAction::RetryTransient => {
                        if !failing {
                            failing = true;
                            warn!(
                                error = failure.as_deref().unwrap_or("unknown"),
                                "leader lease renewal failed; retrying within lease duration"
                            );
                        } else {
                            debug!(
                                error = failure.as_deref().unwrap_or("unknown"),
                                "leader lease renewal still failing"
                            );
                        }
                    }
                }
            }
        });
        Self { lost: rx }
    }

    fn fence(&self) -> LeaseFence {
        LeaseFence {
            lost: self.lost.clone(),
        }
    }

    async fn lost(&mut self) {
        while !*self.lost.borrow() {
            if self.lost.changed().await.is_err() {
                return;
            }
        }
    }
}

fn annotate_lease(lease: &mut Lease, metrics: &Metrics) {
    let annotations = lease.metadata.annotations.get_or_insert_with(BTreeMap::new);
    annotations.insert(
        "matching.io/last-reconcile-at".to_string(),
        metrics.last_reconcile_at().to_string(),
    );
    annotations.insert(
        "matching.io/last-reconcile-success-at".to_string(),
        metrics.last_reconcile_success_at().to_string(),
    );
    annotations.insert(
        "matching.io/last-reconcile-duration-ms".to_string(),
        metrics.last_reconcile_duration_ms().to_string(),
    );
}

async fn try_acquire(
    api: &Api<Lease>,
    options: &OperatorOptions,
    metrics: &Metrics,
) -> Result<Option<Lease>> {
    let now = Timestamp::now();
    let duration = lease_seconds(options.lease_duration);
    match api.get(&options.lease_name).await {
        Ok(mut lease) => {
            let spec = lease.spec.get_or_insert_with(LeaseSpec::default);
            let same_holder = spec.holder_identity.as_deref() == Some(options.identity.as_str());
            if !lease_acquisition_allowed(spec, &options.identity, now.as_second()) {
                return Ok(None);
            }
            let previous_holder = spec.holder_identity.clone();
            if !same_holder {
                spec.acquire_time = Some(MicroTime(now));
                spec.lease_transitions = Some(spec.lease_transitions.unwrap_or(0) + 1);
            }
            spec.holder_identity = Some(options.identity.clone());
            spec.lease_duration_seconds = Some(duration);
            spec.renew_time = Some(MicroTime(now));
            annotate_lease(&mut lease, metrics);
            let updated = api
                .replace(&options.lease_name, &PostParams::default(), &lease)
                .await
                .context("replace leader lease")?;
            info!(previous_holder = ?previous_holder, "leader lease acquired or renewed");
            Ok(Some(updated))
        }
        Err(kube::Error::Api(error)) if error.code == 404 => {
            let mut lease = Lease {
                metadata: ObjectMeta {
                    name: Some(options.lease_name.clone()),
                    namespace: Some(options.lease_namespace.clone()),
                    ..ObjectMeta::default()
                },
                spec: Some(LeaseSpec {
                    holder_identity: Some(options.identity.clone()),
                    lease_duration_seconds: Some(duration),
                    acquire_time: Some(MicroTime(now)),
                    renew_time: Some(MicroTime(now)),
                    lease_transitions: Some(0),
                    ..LeaseSpec::default()
                }),
            };
            annotate_lease(&mut lease, metrics);
            match api.create(&PostParams::default(), &lease).await {
                Ok(lease) => Ok(Some(lease)),
                Err(kube::Error::Api(error)) if error.code == 409 => Ok(None),
                Err(error) => Err(error).context("create leader lease"),
            }
        }
        Err(error) => Err(error).context("get leader lease"),
    }
}

async fn renew_once(
    api: &Api<Lease>,
    lease_name: &str,
    identity: &str,
    duration: Duration,
    metrics: &Metrics,
) -> Result<bool> {
    let mut lease = api.get(lease_name).await.context("get leader lease")?;
    let spec = lease.spec.get_or_insert_with(LeaseSpec::default);
    if spec.holder_identity.as_deref() != Some(identity) {
        return Ok(false);
    }
    spec.renew_time = Some(MicroTime(Timestamp::now()));
    spec.lease_duration_seconds = Some(lease_seconds(duration));
    annotate_lease(&mut lease, metrics);
    api.replace(lease_name, &PostParams::default(), &lease)
        .await
        .context("renew leader lease")?;
    Ok(true)
}

fn lease_seconds(duration: Duration) -> i32 {
    i32::try_from(duration.as_secs()).unwrap_or(i32::MAX)
}

fn lease_acquisition_allowed(spec: &LeaseSpec, identity: &str, now_secs: i64) -> bool {
    let same_holder = spec.holder_identity.as_deref() == Some(identity);
    same_holder || lease_expired(spec, now_secs)
}

fn lease_expired(spec: &LeaseSpec, now_secs: i64) -> bool {
    let Some(renew_time) = spec.renew_time.as_ref() else {
        return true;
    };
    let duration = spec.lease_duration_seconds.unwrap_or(0).max(0) as i64;
    now_secs.saturating_sub(renew_time.0.as_second()) >= duration
}

fn spawn_watchers(client: Client, tx: mpsc::Sender<()>, namespace: Option<String>) {
    for kind in CrdKind::ALL {
        let client = client.clone();
        let tx = tx.clone();
        let namespace = namespace.clone();
        tokio::spawn(async move {
            loop {
                let api = match namespace.as_deref() {
                    Some(namespace) => Api::<DynamicObject>::namespaced_with(
                        client.clone(),
                        namespace,
                        &kind.api_resource(),
                    ),
                    None => Api::<DynamicObject>::all_with(client.clone(), &kind.api_resource()),
                };
                // Status subresource updates do not bump `metadata.generation`.
                // Reconcile only on a generation change, a delete, or a full
                // initial sync; otherwise the operator wakes itself on every
                // status write and never goes idle.
                let mut generations = WatchGenerations::default();
                let mut stream = std::pin::pin!(watcher::watcher(api, watcher::Config::default()));
                while let Some(event) = stream.next().await {
                    match event {
                        Ok(Event::Apply(object)) => {
                            if generations.observe(&object) {
                                let _ = tx.try_send(());
                            }
                        }
                        Ok(Event::Delete(object)) => {
                            generations.forget(&object);
                            let _ = tx.try_send(());
                        }
                        Ok(Event::InitApply(object)) => {
                            generations.observe(&object);
                        }
                        Ok(Event::InitDone) => {
                            let _ = tx.try_send(());
                        }
                        Ok(Event::Init) => {}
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

/// Generation cache for one CRD watch stream.
///
/// The API server bumps `metadata.generation` for spec writes when the CRD has
/// a status subresource, but not for status or metadata-only writes. Using it
/// as the watch predicate keeps the operator from reconciling on its own status
/// updates while still reacting immediately to every spec change; the periodic
/// resync catches metadata-only changes.
#[derive(Default)]
struct WatchGenerations {
    seen: BTreeMap<String, i64>,
}

impl WatchGenerations {
    /// Record an object and return whether its generation is new.
    fn observe(&mut self, object: &DynamicObject) -> bool {
        let generation = object.metadata.generation.unwrap_or(0);
        let key = watch_key(object);
        if self
            .seen
            .get(&key)
            .is_some_and(|previous| generation <= *previous)
        {
            return false;
        }
        self.seen.insert(key, generation);
        true
    }

    fn forget(&mut self, object: &DynamicObject) {
        self.seen.remove(&watch_key(object));
    }
}

fn watch_key(object: &DynamicObject) -> String {
    let namespace = object.metadata.namespace.as_deref().unwrap_or("");
    let name = object.metadata.name.as_deref().unwrap_or("");
    format!("{namespace}/{name}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkloadKind {
    ConfigMap,
    ServiceAccount,
    Role,
    RoleBinding,
    Service,
    PodDisruptionBudget,
    NetworkPolicy,
    // Registrations are applied before the engine StatefulSets so a newly
    // added spot/perp symbol is discoverable before its first trade.
    MarketDataRegistration,
    StatefulSet,
    Deployment,
    HorizontalPodAutoscaler,
    Ingress,
    PersistentVolumeClaim,
}

impl WorkloadKind {
    const ALL: [Self; 13] = [
        Self::ConfigMap,
        Self::ServiceAccount,
        Self::Role,
        Self::RoleBinding,
        Self::Service,
        Self::PodDisruptionBudget,
        Self::NetworkPolicy,
        Self::MarketDataRegistration,
        Self::StatefulSet,
        Self::Deployment,
        Self::HorizontalPodAutoscaler,
        Self::Ingress,
        Self::PersistentVolumeClaim,
    ];

    fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "ConfigMap" => Some(Self::ConfigMap),
            "ServiceAccount" => Some(Self::ServiceAccount),
            "Role" => Some(Self::Role),
            "RoleBinding" => Some(Self::RoleBinding),
            "Service" => Some(Self::Service),
            "PodDisruptionBudget" => Some(Self::PodDisruptionBudget),
            "NetworkPolicy" => Some(Self::NetworkPolicy),
            "StatefulSet" => Some(Self::StatefulSet),
            "Deployment" => Some(Self::Deployment),
            "HorizontalPodAutoscaler" => Some(Self::HorizontalPodAutoscaler),
            "Ingress" => Some(Self::Ingress),
            "PersistentVolumeClaim" => Some(Self::PersistentVolumeClaim),
            "MarketDataRegistration" => Some(Self::MarketDataRegistration),
            _ => None,
        }
    }

    fn api_resource(self) -> ApiResource {
        let (group, version, kind, plural) = match self {
            Self::ConfigMap => ("", "v1", "ConfigMap", "configmaps"),
            Self::ServiceAccount => ("", "v1", "ServiceAccount", "serviceaccounts"),
            Self::Role => ("rbac.authorization.k8s.io", "v1", "Role", "roles"),
            Self::RoleBinding => (
                "rbac.authorization.k8s.io",
                "v1",
                "RoleBinding",
                "rolebindings",
            ),
            Self::Service => ("", "v1", "Service", "services"),
            Self::PodDisruptionBudget => (
                "policy",
                "v1",
                "PodDisruptionBudget",
                "poddisruptionbudgets",
            ),
            Self::NetworkPolicy => (
                "networking.k8s.io",
                "v1",
                "NetworkPolicy",
                "networkpolicies",
            ),
            Self::StatefulSet => ("apps", "v1", "StatefulSet", "statefulsets"),
            Self::Deployment => ("apps", "v1", "Deployment", "deployments"),
            Self::HorizontalPodAutoscaler => (
                "autoscaling",
                "v2",
                "HorizontalPodAutoscaler",
                "horizontalpodautoscalers",
            ),
            Self::Ingress => ("networking.k8s.io", "v1", "Ingress", "ingresses"),
            Self::PersistentVolumeClaim => {
                ("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims")
            }
            Self::MarketDataRegistration => (
                "matching.io",
                "v1",
                "MarketDataRegistration",
                "marketdataregistrations",
            ),
        };
        ApiResource {
            group: group.to_string(),
            version: version.to_string(),
            api_version: if group.is_empty() {
                version.to_string()
            } else {
                format!("{group}/{version}")
            },
            kind: kind.to_string(),
            plural: plural.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkloadKey {
    pub kind: WorkloadKind,
    pub namespace: String,
    pub name: String,
}

fn workload_key(value: &Value) -> Result<WorkloadKey> {
    let kind = value
        .get("kind")
        .and_then(Value::as_str)
        .and_then(WorkloadKind::from_kind)
        .ok_or_else(|| anyhow!("rendered object has no supported kind"))?;
    let name = value
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("rendered {kind:?} has no metadata.name"))?;
    let namespace = value
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("rendered {kind:?} {name} has no metadata.namespace"))?;
    Ok(WorkloadKey {
        kind,
        namespace: namespace.to_string(),
        name: name.to_string(),
    })
}

/// A periodic full apply corrects external drift; between full passes only
/// rendered objects whose content changed are sent to the API server. Without
/// this, every 5-second resync re-applied all 384 quickstart objects and the
/// operator paid the full server-side-apply cost while the chain was idle.
const FULL_APPLY_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Debug, Default)]
struct ApplyCache {
    hashes: BTreeMap<WorkloadKey, [u8; 32]>,
    last_full: Option<Instant>,
}

impl ApplyCache {
    fn full_due(&self) -> bool {
        self.last_full
            .is_none_or(|last| last.elapsed() >= FULL_APPLY_INTERVAL)
    }

    fn matches(&self, key: &WorkloadKey, hash: &[u8; 32]) -> bool {
        self.hashes.get(key) == Some(hash)
    }

    fn record(&mut self, key: &WorkloadKey, hash: [u8; 32]) {
        self.hashes.insert(key.clone(), hash);
    }

    fn retain_desired(&mut self, desired: &BTreeMap<WorkloadKey, Value>) {
        self.hashes.retain(|key, _| desired.contains_key(key));
    }
}

fn object_hash(value: &Value) -> [u8; 32] {
    blake3::hash(&serde_json::to_vec(value).unwrap_or_default()).into()
}

#[derive(Debug, Default)]
struct ReconcileStats {
    shards: usize,
    market_data_services: usize,
    order_systems: usize,
    ledger_services: usize,
    perp_ledger_services: usize,
    delivery_ledger_services: usize,
    option_ledger_services: usize,
    trading_terminals: usize,
    trading_terminal_statuses: usize,
    desired_objects: usize,
    applied: usize,
    pruned: usize,
    status_writes: usize,
    bootstraps: usize,
    membership_changes: usize,
    config_writes: usize,
    rollouts: usize,
    ledger_rollouts: usize,
    perp_ledger_rollouts: usize,
    delivery_ledger_rollouts: usize,
    option_ledger_rollouts: usize,
    option_chain_creates: usize,
    option_retirements_pending: usize,
    delivery_chain_creates: usize,
    delivery_retirements_pending: usize,
    capacity_blocks: usize,
    retention_marks: usize,
    retention_deletes: usize,
    pvc_labels: usize,
    migration_actions: usize,
    action_failures: usize,
    live_contracts: usize,
    resource_recoveries: usize,
}

struct CrdView {
    catalog: Catalog,
    objects: BTreeMap<ObjectKey, DynamicObject>,
    live_contracts: BTreeMap<String, LiveContract>,
}

impl CrdView {
    fn object(&self, kind: CrdKind, namespace: &str, name: &str) -> Option<&DynamicObject> {
        self.objects.get(&ObjectKey {
            kind,
            namespace: namespace_or_default(namespace).to_string(),
            name: name.to_string(),
        })
    }
}

async fn load_view(client: &Client, namespace: Option<&str>) -> Result<CrdView> {
    let mut objects = Vec::new();
    for kind in CrdKind::ALL {
        let api = match namespace {
            Some(namespace) => Api::<DynamicObject>::namespaced_with(
                client.clone(),
                namespace,
                &kind.api_resource(),
            ),
            None => Api::<DynamicObject>::all_with(client.clone(), &kind.api_resource()),
        };
        let list = api
            .list(&ListParams::default())
            .await
            .with_context(|| format!("list {}", kind.plural()))?;
        objects.extend(list.items);
    }
    let catalog = crd::catalog_from_objects(objects.iter().cloned(), DEFAULT_NAMESPACE);
    let mut live_contracts = BTreeMap::new();
    for object in &objects {
        if crd::object_kind(object) == Some(CrdKind::LiveContract)
            && let Some(contract) = crd::live_contract_from_object(object)
        {
            live_contracts.insert(contract.name.clone(), contract);
        }
    }
    let mut by_key = BTreeMap::new();
    for object in objects {
        let Some(kind) = crd::object_kind(&object) else {
            continue;
        };
        if let Some(key) = ObjectKey::from_object(kind, &object, DEFAULT_NAMESPACE) {
            by_key.insert(key, object);
        }
    }
    Ok(CrdView {
        catalog,
        objects: by_key,
        live_contracts,
    })
}

fn namespace_or_default(namespace: &str) -> &str {
    if namespace.is_empty() {
        DEFAULT_NAMESPACE
    } else {
        namespace
    }
}

fn render_options(shard: &SymbolShard, options: &OperatorOptions) -> RenderOptions {
    RenderOptions {
        profile: options.profile,
        namespace: Some(namespace_or_default(&shard.namespace).to_string()),
        image_pull_policy: None,
        storage_class: None,
        replicas: None,
        non_root: Some(true),
    }
}

/// Resolve the strike anchor for one listing policy.
async fn resolve_chain_anchor(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    http: &reqwest::Client,
) -> Result<String> {
    let listing = service
        .spec
        .listing
        .as_ref()
        .ok_or_else(|| anyhow!("spec.listing is not configured"))?;
    match listing.strike.anchor.trim().to_ascii_lowercase().as_str() {
        "fixed" => {
            if listing.strike.fixed_anchor.trim().is_empty() {
                bail!("strike.anchor is fixed but fixedAnchor is empty");
            }
            Ok(listing.strike.fixed_anchor.clone())
        }
        "previous_close" => {
            let url = listing.strike.previous_close_url.trim();
            if url.is_empty() {
                bail!(
                    "strike.anchor is previous_close but strike.previousCloseUrl is empty; set a closing-price endpoint or use live_index/fixed"
                );
            }
            let value: Value = http
                .get(url)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .with_context(|| format!("GET {url}"))?
                .error_for_status()
                .with_context(|| format!("GET {url}"))?
                .json()
                .await
                .with_context(|| format!("decode {url}"))?;
            let (price, ts_ms) = parse_previous_close(&value)
                .with_context(|| format!("parse previous close from {url}"))?;
            if let Some(ts_ms) = ts_ms {
                let now_ms = crate::store::now_epoch().saturating_mul(1_000);
                if now_ms.saturating_sub(ts_ms) > listing.strike.max_anchor_age_ms {
                    bail!(
                        "previous close is stale by {} ms",
                        now_ms.saturating_sub(ts_ms)
                    );
                }
            }
            Ok(price)
        }
        "live_index" => {
            let underlying = catalog
                .option_underlying(&listing.underlying)
                .ok_or_else(|| anyhow!("unknown option underlying {}", listing.underlying))?;
            let code = &underlying.spec.code;
            let base = catalog
                .order_systems
                .values()
                .flat_map(|system| system.spec.targets.iter())
                .find(|target| {
                    target.product == OrderSystemProduct::Options
                        && target
                            .options_underlying
                            .as_deref()
                            .is_some_and(|value| value.eq_ignore_ascii_case(code))
                        && target
                            .options_pricer_addr
                            .as_deref()
                            .is_some_and(|value| !value.trim().is_empty())
                })
                .and_then(|target| target.options_pricer_addr.clone())
                .or_else(|| {
                    // A discovery cell has no static options target; the
                    // contracts and their targets are generated. Use the
                    // discovery entry's pricer for the live-index anchor.
                    catalog
                        .order_systems
                        .values()
                        .flat_map(|system| system.spec.options_discovery.iter())
                        .find(|discovery| {
                            (discovery.ledger_service.is_empty()
                                || discovery.ledger_service == service.name)
                                && !discovery.pricer_addr.trim().is_empty()
                        })
                        .map(|discovery| discovery.pricer_addr.clone())
                })
                .ok_or_else(|| {
                    anyhow!("no options pricer target for underlying {code}; cannot resolve {code} anchor")
                })?;
            let id = option_underlying_id(code);
            let url = format!("{}/v1/mark/{id}", base.trim_end_matches('/'));
            let value: Value = http
                .get(&url)
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .with_context(|| format!("GET {url}"))?
                .error_for_status()
                .with_context(|| format!("GET {url}"))?
                .json()
                .await
                .with_context(|| format!("decode {url}"))?;
            let price = value
                .get("underlyingPrice")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("pricer mark has no underlyingPrice"))?;
            if let Some(ts_ms) = value.get("underlyingTsMs").and_then(Value::as_u64) {
                let now_ms = crate::store::now_epoch().saturating_mul(1_000);
                if now_ms.saturating_sub(ts_ms) > listing.strike.max_anchor_age_ms {
                    bail!(
                        "pricer anchor is stale by {} ms",
                        now_ms.saturating_sub(ts_ms)
                    );
                }
            }
            Ok(price.to_string())
        }
        other => bail!("unsupported listing strike anchor {other:?}"),
    }
}

/// Parses a closing price from the supported history shapes:
/// - `{ "close": "650.12", "tsMs": 1797022800000 }`
/// - `[[openTime, open, high, low, close, ...], ...]` (Binance klines)
/// - `[{ "close": "...", "closeTime": ... }, ...]`
///
/// The last row wins. A string is returned unchanged so the planner keeps the
/// source's exact decimal precision.
fn parse_previous_close(value: &Value) -> Result<(String, Option<u64>)> {
    let numberish = |value: &Value| -> Option<String> {
        match value {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    };
    let timestamp = |value: &Value| -> Option<u64> {
        value
            .get("tsMs")
            .or_else(|| value.get("ts_ms"))
            .or_else(|| value.get("closeTime"))
            .or_else(|| value.get("close_time"))
            .and_then(Value::as_u64)
    };
    if let Some(object) = value.as_object() {
        let price = object
            .get("close")
            .or_else(|| object.get("price"))
            .and_then(numberish)
            .ok_or_else(|| anyhow!("expected a close/price field"))?;
        return Ok((price, timestamp(value)));
    }
    let rows = value
        .as_array()
        .ok_or_else(|| anyhow!("expected an object or an array"))?;
    let last = rows.last().ok_or_else(|| anyhow!("empty history array"))?;
    if let Some(row) = last.as_array() {
        let price = row
            .get(4)
            .and_then(numberish)
            .ok_or_else(|| anyhow!("kline row has no close at index 4"))?;
        let ts = row.get(6).and_then(Value::as_u64);
        return Ok((price, ts));
    }
    let price = last
        .get("close")
        .or_else(|| last.get("price"))
        .and_then(numberish)
        .ok_or_else(|| anyhow!("history row has no close/price field"))?;
    Ok((price, timestamp(last)))
}

/// Same `asset_id` derivation as `options_ledger::types::asset_id`.
fn option_underlying_id(code: &str) -> u32 {
    let hash = blake3::hash(code.as_bytes());
    u32::from_le_bytes(hash.as_bytes()[..4].try_into().expect("4-byte hash")).max(1)
}

const OPTION_CHAIN_LABEL: &str = "matching.io/options-chain";
const OPTION_CHAIN_DATE_LABEL: &str = "matching.io/options-chain-date";
const OPTION_RETIRE_SINCE_ANNOTATION: &str = "matching.io/options-retire-since-ms";
/// Time allowed after pausing an expired option date before its generated
/// objects are deleted. The interval covers kubelet ConfigMap projection,
/// worker target reload, and any in-flight dispatcher/ingestor/expiry/risk
/// drain. The operator reconciles every few seconds while a retirement is
/// pending, so the date leaves immediately once the drain is verified.
const OPTION_RETIRE_DRAIN_GRACE_MS: u64 = 60_000;
/// Time allowed after disabling a retired delivery contract deployment/route
/// before generated CRs are deleted. Covers ConfigMap projection, worker/file
/// reload and live drain verification.
const DELIVERY_RETIRE_DRAIN_GRACE_MS: u64 = 60_000;

fn chain_labels(service: &str, expiry: &str) -> BTreeMap<String, String> {
    let date = expiry.rsplit_once('-').map_or(expiry, |(_, date)| date);
    BTreeMap::from([
        (OPTION_CHAIN_LABEL.to_string(), service.to_string()),
        (OPTION_CHAIN_DATE_LABEL.to_string(), date.to_string()),
    ])
}

/// Deletes one operator-generated object. A missing object is not an error.
async fn delete_generated_object(
    client: &Client,
    namespace: &str,
    kind: CrdKind,
    name: &str,
) -> Result<bool> {
    let api =
        Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &kind.api_resource());
    ensure_leader()?;
    match api.delete(name, &DeleteParams::default()).await {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("delete {} {namespace}/{name}", kind.kind()))
        }
    }
}

fn option_retire_retention_elapsed(
    expiry: &crate::model::OptionExpirySpec,
    keep_expired_days: u32,
    now_ms: u64,
) -> bool {
    now_ms
        >= expiry
            .settlement_ts
            .saturating_add(expiry.settlement_delay_ms)
            .saturating_add(u64::from(keep_expired_days).saturating_mul(86_400_000))
}

/// True when a date is safe to retire: the ledger reports every contract
/// `Delisted`, or terminally `Settled` after the configured post-settlement
/// delist delay (a settled ledger contract has no open orders and every
/// position has been settled, so only the retained settlement history remains),
/// or the terminal ring already archived it (missing from a reachable ledger
/// and the CR is `Delisted`), and the retention window has elapsed. A calendar
/// `Delisted` with a non-terminal ledger contract is never enough.
fn should_retire_option(
    calendar: Phase,
    ledger_status: Option<&str>,
    expiry: &crate::model::OptionExpirySpec,
    keep_expired_days: u32,
    now_ms: u64,
) -> bool {
    let delisted = ledger_status.is_some_and(|status| status.eq_ignore_ascii_case("Delisted"));
    let settled = ledger_status.is_some_and(|status| status.eq_ignore_ascii_case("Settled"));
    let settled_at = expiry
        .settlement_ts
        .saturating_add(expiry.settlement_delay_ms);
    let settled_after_delist =
        settled && now_ms >= settled_at.saturating_add(expiry.delist_after_ms);
    let archived = ledger_status.is_none() && calendar == Phase::Delisted;
    let retention_elapsed = option_retire_retention_elapsed(expiry, keep_expired_days, now_ms);
    (delisted || settled_after_delist || archived) && retention_elapsed
}

/// One option expiry date discovered from labels and catalog references.
/// The discovery intentionally does not depend on the date still appearing in
/// `OptionLedgerService.spec.contracts`: a manifest re-apply or a manual
/// symbol shutdown removes those bindings before resources are retired, and
/// manifest-owned chains carry no generated labels.
#[derive(Debug, Default, Clone)]
struct OptionChainDate {
    date: String,
    expiries: BTreeSet<String>,
    series: BTreeSet<String>,
    symbols: BTreeSet<String>,
    deployments: BTreeSet<String>,
    routes: BTreeSet<String>,
    shards: BTreeSet<String>,
    contracts: BTreeSet<u32>,
    targets: BTreeSet<u64>,
    /// Ledger contract ids supplied directly by active service bindings.
    bound_contracts: BTreeSet<u32>,
    /// Engine symbol ids used as provisional contract ids for series whose
    /// binding was already removed. A manifest-owned chain can use different
    /// `symbolId` and ledger contract ids, so retirement resolves these
    /// against the ledger summary's `symbol_id -> contract_id` mapping.
    unbound_symbol_ids: BTreeSet<u32>,
    unresolved_series: BTreeSet<String>,
    retire_since_ms: Option<u64>,
    /// At least one generated `OptionExpiry` for this date carries the
    /// manager's administrative-close directive. The worker must settle the
    /// ledger contract (orders/positions/holds) before cleanup removes the
    /// binding/target/worker.
    admin_close: bool,
}

fn option_chain_labels(object: &DynamicObject) -> Option<(String, String)> {
    let labels = object.metadata.labels.as_ref()?;
    let chain = labels.get(OPTION_CHAIN_LABEL)?.trim();
    let date = labels.get(OPTION_CHAIN_DATE_LABEL)?.trim();
    if chain.is_empty() || date.is_empty() {
        return None;
    }
    Some((chain.to_string(), date.to_string()))
}

fn option_service_retired_dates(service: &crate::model::OptionLedgerService) -> BTreeSet<String> {
    service
        .spec
        .listing
        .as_ref()
        .map(|listing| listing.retired_dates.iter().cloned().collect())
        .unwrap_or_default()
}

/// Keep the per-expiry clone template available after its source `SymbolShard`
/// is retired and deleted. The live shard wins so template edits refresh the
/// snapshot; once deleted, the last snapshot remains in the service status.
fn option_template_shard(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
) -> Option<OptionShardTemplate> {
    let listing = service.spec.listing.as_ref()?;
    if !listing.placement.shard_per_expiry {
        return None;
    }
    let name = listing.placement.template_shard_name();
    if name.is_empty() {
        return None;
    }
    if let Some(shard) = catalog.shards.get(name) {
        return Some(OptionShardTemplate {
            name: name.to_string(),
            spec: shard.spec.clone(),
        });
    }
    service
        .status
        .template_shard
        .as_ref()
        .filter(|template| template.name == name)
        .cloned()
}

/// A per-expiry template shard can be deleted once its spec is snapshotted in
/// service status and no deployment still references it. The template CR was
/// historically the static expiration date's shard; keeping it after that
/// chain retires leaks a reserved shard into every engine catalog and panel.
fn option_template_shard_reapable<'a>(
    catalog: &'a Catalog,
    service: &'a crate::model::OptionLedgerService,
) -> Option<&'a str> {
    let listing = service.spec.listing.as_ref()?;
    if !listing.placement.shard_per_expiry {
        return None;
    }
    let name = listing.placement.template_shard_name();
    if name.is_empty() || !catalog.shards.contains_key(name) {
        return None;
    }
    let snapshot = service.status.template_shard.as_ref()?;
    if snapshot.name != name {
        return None;
    }
    if catalog
        .deployments
        .values()
        .any(|deployment| deployment.spec.shard_ref == name)
    {
        return None;
    }
    Some(name)
}

async fn mark_option_date_retired(
    client: &Client,
    namespace: &str,
    service: &crate::model::OptionLedgerService,
    retired_dates: &mut BTreeSet<String>,
    date: &str,
) -> Result<()> {
    if retired_dates.contains(date) {
        return Ok(());
    }
    let mut next = retired_dates.clone();
    next.insert(date.to_string());
    let dates: Vec<String> = next.iter().cloned().collect();
    let api = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        namespace,
        &CrdKind::OptionLedgerService.api_resource(),
    );
    ensure_leader()?;
    api.patch(
        &service.name,
        &PatchParams::default(),
        &Patch::Merge(json!({
            "spec": {
                "listing": {
                    "retiredDates": dates
                }
            }
        })),
    )
    .await
    .with_context(|| {
        format!(
            "record retired option date {date} on OptionLedgerService {namespace}/{}",
            service.name
        )
    })?;
    *retired_dates = next;
    Ok(())
}

fn option_retire_since(object: &DynamicObject) -> Option<u64> {
    object
        .metadata
        .annotations
        .as_ref()?
        .get(OPTION_RETIRE_SINCE_ANNOTATION)?
        .parse::<u64>()
        .ok()
}

/// Discover every generated options date for one service, including orphaned
/// objects whose service binding is already gone. Labels on any generated
/// kind seed a date; catalog references then fill in its series, symbols,
/// deployments, routes, shards, contract ids and retired targets.
fn discover_option_chain_dates(
    catalog: &Catalog,
    view: &CrdView,
    service: &crate::model::OptionLedgerService,
) -> Vec<OptionChainDate> {
    let namespace = namespace_or_default(&service.namespace).to_string();
    let mut dates: BTreeMap<String, OptionChainDate> = BTreeMap::new();
    for (key, object) in &view.objects {
        if key.namespace != namespace {
            continue;
        }
        if !matches!(
            key.kind,
            CrdKind::OptionExpiry
                | CrdKind::OptionSeries
                | CrdKind::Symbol
                | CrdKind::Deployment
                | CrdKind::Route
                | CrdKind::Shard
        ) {
            continue;
        }
        let Some((chain, date)) = option_chain_labels(object) else {
            continue;
        };
        if chain != service.name {
            continue;
        }
        let entry = dates
            .entry(date.clone())
            .or_insert_with(|| OptionChainDate {
                date,
                ..Default::default()
            });
        if entry.retire_since_ms.is_none() {
            entry.retire_since_ms = option_retire_since(object);
        }
        match key.kind {
            CrdKind::OptionExpiry => {
                entry.expiries.insert(key.name.clone());
                if catalog
                    .option_expiries
                    .get(&key.name)
                    .is_some_and(|expiry| expiry.spec.admin_close)
                {
                    entry.admin_close = true;
                }
            }
            CrdKind::OptionSeries => {
                entry.series.insert(key.name.clone());
            }
            CrdKind::Symbol => {
                entry.symbols.insert(key.name.clone());
            }
            CrdKind::Deployment => {
                entry.deployments.insert(key.name.clone());
            }
            CrdKind::Route => {
                entry.routes.insert(key.name.clone());
            }
            CrdKind::Shard => {
                entry.shards.insert(key.name.clone());
            }
            _ => {}
        }
    }

    // Manifest-owned chains (for example the historical static quickstart
    // chain) predate the generator and carry no chain labels. Discover them
    // from the catalog's OptionSeries/OptionExpiry ownership instead so an
    // expired, settled date can be swept just like a generated one. A service
    // owns one underlying/cell, so all series for the listing underlying and
    // an existing OptionExpiry belong to this retirement universe.
    if let Some(listing) = service.spec.listing.as_ref() {
        let underlying = listing.underlying.trim();
        if !underlying.is_empty() {
            for series in catalog.option_series.values() {
                if !series.namespace.is_empty() && series.namespace != namespace {
                    continue;
                }
                if series.spec.underlying.trim() != underlying {
                    continue;
                }
                let Some(expiry) = catalog.option_expiries.get(&series.spec.expiry) else {
                    continue;
                };
                let date = options_chain::option_date_label(&series.spec.expiry).to_string();
                let entry = dates
                    .entry(date.clone())
                    .or_insert_with(|| OptionChainDate {
                        date,
                        ..Default::default()
                    });
                entry.expiries.insert(expiry.name.clone());
                entry.series.insert(series.name.clone());
                if expiry.spec.admin_close {
                    entry.admin_close = true;
                }
            }
        }
    }

    for entry in dates.values_mut() {
        if entry.expiries.iter().any(|name| {
            catalog
                .option_expiries
                .get(name)
                .is_some_and(|expiry| expiry.spec.admin_close)
        }) {
            entry.admin_close = true;
        }
        // Series labels may carry the expiry even when the expiry CR itself
        // lacks a label (for example after a partial manual edit).
        for series_name in entry.series.clone() {
            if let Some(series) = catalog.option_series.get(&series_name) {
                entry.expiries.insert(series.spec.expiry.clone());
            }
        }
        // Expand from a labelled expiry to service-owned generated series.
        for series in catalog.option_series.values() {
            if entry.expiries.contains(&series.spec.expiry)
                && catalog
                    .symbols
                    .get(&series.spec.symbol)
                    .is_some_and(|symbol| symbol.spec.owner == service.name)
            {
                entry.series.insert(series.name.clone());
            }
        }
        for series_name in entry.series.clone() {
            let Some(series) = catalog.option_series.get(&series_name) else {
                continue;
            };
            entry.expiries.insert(series.spec.expiry.clone());
            entry.symbols.insert(series.spec.symbol.clone());
            match catalog.symbols.get(&series.spec.symbol) {
                Some(symbol) => {
                    // The ledger contract/target binding is authoritative
                    // when one exists; TradingSymbol.symbolId is the engine
                    // symbol id and can differ for manifest-owned chains.
                    if !service
                        .spec
                        .contracts
                        .iter()
                        .any(|binding| binding.series == series_name)
                    {
                        entry.contracts.insert(symbol.spec.symbol_id);
                        entry.targets.insert(u64::from(symbol.spec.symbol_id));
                        entry.unbound_symbol_ids.insert(symbol.spec.symbol_id);
                    }
                }
                None => {
                    entry.unresolved_series.insert(series_name);
                }
            }
        }
        let bound_symbols: BTreeSet<String> = entry
            .series
            .iter()
            .filter(|series_name| {
                service
                    .spec
                    .contracts
                    .iter()
                    .any(|binding| binding.series == **series_name)
            })
            .filter_map(|series_name| {
                catalog
                    .option_series
                    .get(series_name)
                    .map(|series| series.spec.symbol.clone())
            })
            .collect();
        for symbol_name in entry.symbols.clone() {
            if bound_symbols.contains(&symbol_name) {
                continue;
            }
            if let Some(symbol) = catalog.symbols.get(&symbol_name) {
                entry.contracts.insert(symbol.spec.symbol_id);
                entry.targets.insert(u64::from(symbol.spec.symbol_id));
                entry.unbound_symbol_ids.insert(symbol.spec.symbol_id);
            }
        }
        for deployment in catalog.deployments.values() {
            if entry.symbols.contains(&deployment.spec.symbol_ref) {
                entry.deployments.insert(deployment.name.clone());
                entry.shards.insert(deployment.spec.shard_ref.clone());
            }
        }
        for route in catalog.routes.values() {
            if entry.symbols.contains(&route.spec.symbol_ref) {
                entry.routes.insert(route.name.clone());
            }
        }
        for binding in &service.spec.contracts {
            if entry.series.contains(&binding.series) || entry.contracts.contains(&binding.contract)
            {
                entry.series.insert(binding.series.clone());
                entry.contracts.insert(binding.contract);
                entry.targets.insert(binding.target);
                entry.bound_contracts.insert(binding.contract);
                if let Some(series) = catalog.option_series.get(&binding.series) {
                    entry.expiries.insert(series.spec.expiry.clone());
                }
            }
        }
        if entry.retire_since_ms.is_none() {
            for expiry_name in &entry.expiries {
                if let Some(object) = view.object(CrdKind::OptionExpiry, &namespace, expiry_name) {
                    entry.retire_since_ms = option_retire_since(object);
                    if entry.retire_since_ms.is_some() {
                        break;
                    }
                }
            }
        }
    }
    dates.into_values().collect()
}

fn option_chain_expiry<'a>(
    catalog: &'a Catalog,
    chain: &OptionChainDate,
) -> Option<(String, &'a crate::model::OptionExpiry)> {
    chain.expiries.iter().find_map(|name| {
        catalog
            .option_expiries
            .get(name)
            .map(|expiry| (name.clone(), expiry))
    })
}

/// Replace provisional engine symbol ids on an unbound manifest-owned chain
/// with the ledger's authoritative contract/target ids. This matters after
/// the first retirement pass removes the service binding: the static QQQ
/// chain's `TradingSymbol.symbolId` values (3..22) differ from its ledger
/// contract ids (1..20).
fn resolve_option_chain_contracts(chain: &mut OptionChainDate, summary: &OptionLedgerSummary) {
    for symbol_id in chain.unbound_symbol_ids.clone() {
        let Some(mapped) = summary.contracts_by_symbol_id.get(&symbol_id) else {
            continue;
        };
        if !chain.bound_contracts.contains(&symbol_id) {
            chain.contracts.remove(&symbol_id);
            chain.targets.remove(&u64::from(symbol_id));
        }
        chain.contracts.insert(mapped.contract);
        chain.targets.insert(mapped.target);
    }
}

/// A whole date retires only when every known contract is terminal in the
/// ledger (or archived after a calendar `Delisted`) and the retention window
/// elapsed. Unresolved generated series are only safe after the calendar is
/// also `Delisted`.
fn option_chain_should_retire(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    chain: &OptionChainDate,
    statuses: &BTreeMap<u32, String>,
    now_ms: u64,
) -> bool {
    let Some(listing) = service.spec.listing.as_ref() else {
        return false;
    };
    let Some((_, expiry)) = option_chain_expiry(catalog, chain) else {
        return false;
    };
    if !option_retire_retention_elapsed(&expiry.spec, listing.retention.keep_expired_days, now_ms) {
        return false;
    }
    let (calendar, _) = option_expiry_phase(&expiry.spec, now_ms);
    if !chain.unresolved_series.is_empty() && calendar != Phase::Delisted {
        return false;
    }
    if chain.contracts.is_empty() {
        return calendar == Phase::Delisted;
    }
    chain.contracts.iter().all(|contract| {
        should_retire_option(
            calendar,
            statuses.get(contract).map(String::as_str),
            &expiry.spec,
            listing.retention.keep_expired_days,
            now_ms,
        )
    })
}

/// Whether one discovered options date is eligible for staged retirement.
/// Dates recorded in `retiredDates` are administratively closed: the manager
/// wrote that entry explicitly (or the operator wrote it after a normal
/// ledger-gated retirement), so cleanup runs even when the listing planner is
/// disabled, paused or dry-run and even if the ledger is unreachable. Normal
/// expiry retirement still requires an enabled planner and a ledger status
/// with Delisted/settled-retention proof.
fn option_chain_retire_eligible(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    chain: &OptionChainDate,
    listing_enabled: bool,
    admin_dates: &BTreeSet<String>,
    statuses: Option<&BTreeMap<u32, String>>,
    now_ms: u64,
) -> bool {
    admin_dates.contains(&chain.date)
        || (listing_enabled
            && statuses.is_some_and(|statuses| {
                option_chain_should_retire(catalog, service, chain, statuses, now_ms)
            }))
}

/// True when every contract of an administratively closed date is `Delisted`
/// in the reachable ledger summary (or absent because the terminal contract
/// ring archived it). The operator keeps the binding/target/worker until this
/// holds so the expiry worker can expire working orders, settle positions and
/// release frozen margin.
fn option_admin_close_settled(
    statuses: Option<&BTreeMap<u32, String>>,
    contracts: &BTreeSet<u32>,
) -> bool {
    statuses.is_some_and(|statuses| {
        contracts.iter().all(|contract| {
            statuses
                .get(contract)
                .is_none_or(|status| status.eq_ignore_ascii_case("Delisted"))
        })
    })
}

fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn json_targets_have_retired(
    value: &Value,
    contracts: &BTreeSet<u32>,
    targets: &BTreeSet<u64>,
) -> bool {
    let Some(rows) = value.get("targets").and_then(Value::as_array) else {
        return false;
    };
    rows.iter().any(|row| {
        let contract = row
            .get("contract")
            .or_else(|| row.get("optionsContract"))
            .and_then(json_u64)
            .and_then(|id| u32::try_from(id).ok());
        let target = row
            .get("target")
            .or_else(|| row.get("optionsTarget"))
            .and_then(json_u64);
        contract.is_some_and(|id| contracts.contains(&id))
            || target.is_some_and(|id| targets.contains(&id))
    })
}

fn worker_references_retired(worker: &Value, contracts: &BTreeSet<u32>) -> bool {
    let Some(args) = worker.get("args").and_then(Value::as_array) else {
        return false;
    };
    args.windows(2).any(|pair| {
        pair[0].as_str() == Some("--contract")
            && pair[1]
                .as_str()
                .and_then(|value| value.parse::<u32>().ok())
                .is_some_and(|contract| contracts.contains(&contract))
    })
}

fn worker_config_has_retired(data: &BTreeMap<String, String>, contracts: &BTreeSet<u32>) -> bool {
    if contracts.is_empty() {
        return false;
    }
    if let Some(raw) = data.get("workers.json")
        && let Ok(value) = serde_json::from_str::<Value>(raw)
        && let Some(workers) = value.get("workers").and_then(Value::as_array)
        && workers
            .iter()
            .any(|worker| worker_references_retired(worker, contracts))
    {
        return true;
    }
    for (name, raw) in data {
        if !name.starts_with("expiry-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(rows) = value.get("contracts").and_then(Value::as_array)
            && rows.iter().any(|row| {
                row.get("contract")
                    .and_then(json_u64)
                    .and_then(|id| u32::try_from(id).ok())
                    .is_some_and(|id| contracts.contains(&id))
            })
        {
            return true;
        }
    }
    false
}

fn worker_processes_drained(value: &Value, contracts: &BTreeSet<u32>) -> bool {
    if value
        .get("configError")
        .is_some_and(|error| !error.is_null())
    {
        return false;
    }
    let desired: Vec<&Value> = value
        .get("desired")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let desired_names: BTreeSet<&str> = desired
        .iter()
        .filter_map(|worker| worker.get("name").and_then(Value::as_str))
        .collect();
    if desired
        .iter()
        .any(|worker| worker_references_retired(worker, contracts))
    {
        return false;
    }
    let Some(running) = value.get("running").and_then(Value::as_array) else {
        return false;
    };
    running.iter().all(|worker| {
        let Some(name) = worker.get("name").and_then(Value::as_str) else {
            return false;
        };
        desired_names.contains(name) && !worker_references_retired(worker, contracts)
    })
}

fn engine_processes_drained(processes: &Value, retired_symbols: &BTreeSet<String>) -> bool {
    let Some(running) = processes.get("running").and_then(Value::as_array) else {
        return false;
    };
    !running.iter().any(|worker| {
        worker
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| retired_symbols.contains(name))
    })
}

async fn fetch_config_map_data(
    client: &Client,
    namespace: &str,
    name: &str,
) -> Result<Option<BTreeMap<String, String>>, kube::Error> {
    match Api::<ConfigMap>::namespaced(client.clone(), namespace)
        .get(name)
        .await
    {
        Ok(config) => Ok(Some(config.data.unwrap_or_default())),
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(None),
        Err(error) => Err(error),
    }
}

async fn patch_option_retire_since_object(
    client: &Client,
    namespace: &str,
    kind: CrdKind,
    name: &str,
    now_ms: u64,
) -> Result<bool> {
    let api =
        Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &kind.api_resource());
    ensure_leader()?;
    match api
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(json!({
                "metadata": {
                    "annotations": {
                        OPTION_RETIRE_SINCE_ANNOTATION: now_ms.to_string()
                    }
                }
            })),
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!(
                "mark retirement drain start on {} {namespace}/{name}",
                kind.kind()
            )
        }),
    }
}

async fn patch_option_chain_retire_since(
    client: &Client,
    namespace: &str,
    catalog: &Catalog,
    chain: &OptionChainDate,
    now_ms: u64,
) -> Result<bool> {
    if let Some((expiry_name, _)) = option_chain_expiry(catalog, chain)
        && patch_option_retire_since_object(
            client,
            namespace,
            CrdKind::OptionExpiry,
            &expiry_name,
            now_ms,
        )
        .await?
    {
        return Ok(true);
    }
    let candidates: Vec<(CrdKind, &String)> = chain
        .series
        .iter()
        .map(|name| (CrdKind::OptionSeries, name))
        .chain(chain.symbols.iter().map(|name| (CrdKind::Symbol, name)))
        .chain(
            chain
                .deployments
                .iter()
                .map(|name| (CrdKind::Deployment, name)),
        )
        .chain(chain.routes.iter().map(|name| (CrdKind::Route, name)))
        .chain(chain.shards.iter().map(|name| (CrdKind::Shard, name)))
        .collect();
    for (kind, name) in candidates {
        if patch_option_retire_since_object(client, namespace, kind, name, now_ms).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn worker_and_target_drain_complete(
    client: &Client,
    http: &reqwest::Client,
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    namespace: &str,
    chain: &OptionChainDate,
) -> bool {
    // Live worker ConfigMap first: it is rendered from active bindings and
    // contains the expiry terms plus the risk --contract list.
    match fetch_config_map_data(
        client,
        namespace,
        &format!("{}-workers", dns_label(&service.name)),
    )
    .await
    {
        Ok(Some(data)) => {
            if worker_config_has_retired(&data, &chain.contracts) {
                return false;
            }
        }
        Ok(None) => {}
        Err(error) => {
            debug!(service = %service.name, %error, "cannot read option worker config for drain");
            return false;
        }
    }
    // Dispatcher/ingestor target projection.
    match fetch_config_map_data(
        client,
        namespace,
        &format!("{}-targets", dns_label(&service.name)),
    )
    .await
    {
        Ok(Some(data)) => {
            if let Some(raw) = data.get("targets.json")
                && serde_json::from_str::<Value>(raw).is_ok_and(|value| {
                    json_targets_have_retired(&value, &chain.contracts, &chain.targets)
                })
            {
                return false;
            }
        }
        Ok(None) => {}
        Err(error) => {
            debug!(service = %service.name, %error, "cannot read option targets config for drain");
            return false;
        }
    }
    // BFF dynamic options targets for every order system that discovers this
    // ledger cell.
    for system in catalog.order_systems.values() {
        if !system
            .spec
            .options_discovery
            .iter()
            .any(|discovery| discovery.ledger_service.trim() == service.name)
        {
            continue;
        }
        let system_ns = if system.namespace.is_empty() {
            namespace
        } else {
            system.namespace.as_str()
        };
        match fetch_config_map_data(
            client,
            system_ns,
            &format!("{}-options-targets", dns_label(&system.name)),
        )
        .await
        {
            Ok(Some(data)) => {
                if let Some(raw) = data.get("options-targets.json")
                    && serde_json::from_str::<Value>(raw).is_ok_and(|value| {
                        json_targets_have_retired(&value, &chain.contracts, &chain.targets)
                    })
                {
                    return false;
                }
            }
            Ok(None) => {}
            Err(error) => {
                debug!(system = %system.name, %error, "cannot read BFF options targets for drain");
                return false;
            }
        }
    }
    // Market-data registrations for the retired contracts must be pruned
    // before the generating CRs disappear.
    let mdr_api = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        namespace,
        &WorkloadKind::MarketDataRegistration.api_resource(),
    );
    let selector = format!("matching.io/option-ledger-service={}", service.name);
    match mdr_api.list(&ListParams::default().labels(&selector)).await {
        Ok(list) => {
            let still_registered = list.items.iter().any(|object| {
                object
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get("matching.io/option-contract"))
                    .and_then(|contract| contract.parse::<u32>().ok())
                    .is_some_and(|contract| chain.contracts.contains(&contract))
            });
            if still_registered {
                return false;
            }
        }
        Err(error) => {
            debug!(service = %service.name, %error, "cannot verify option registrations drained");
            return false;
        }
    }
    // Worker processes in supervisor mode must have reloaded the rendered
    // config (no stale expiry child or retired risk contract); per-contract
    // worker pods must be gone.
    let worker_selector = format!(
        "app.kubernetes.io/instance={},matching.io/option-role in (expiry,risk,workers)",
        service.name
    );
    let pods = match Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&worker_selector))
        .await
    {
        Ok(list) => list.items,
        Err(error) => {
            debug!(service = %service.name, %error, "cannot list option worker pods for drain");
            return false;
        }
    };
    for pod in pods {
        if pod.metadata.deletion_timestamp.is_some() {
            return false;
        }
        let labels = pod.metadata.labels.as_ref();
        if labels
            .and_then(|labels| labels.get("matching.io/option-contract"))
            .and_then(|contract| contract.parse::<u32>().ok())
            .is_some_and(|contract| chain.contracts.contains(&contract))
        {
            return false;
        }
        let Some(role) = labels
            .and_then(|labels| labels.get("matching.io/option-role"))
            .map(String::as_str)
        else {
            continue;
        };
        if role != "workers" {
            continue;
        }
        let Some(ip) = pod
            .status
            .as_ref()
            .and_then(|status| status.pod_ip.as_deref())
        else {
            return false;
        };
        let url = format!("http://{ip}:9090/processes");
        let Ok(response) = http.get(&url).timeout(Duration::from_secs(2)).send().await else {
            return false;
        };
        if !response.status().is_success() {
            return false;
        }
        let Ok(value) = response.json::<Value>().await else {
            return false;
        };
        if !worker_processes_drained(&value, &chain.contracts) {
            return false;
        }
    }
    true
}

async fn engine_drain_complete(
    client: &Client,
    http: &reqwest::Client,
    catalog: &Catalog,
    namespace: &str,
    chain: &OptionChainDate,
) -> bool {
    if chain.deployments.iter().any(|name| {
        catalog
            .deployments
            .get(name)
            .is_some_and(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
    }) || chain.routes.iter().any(|name| {
        catalog
            .routes
            .get(name)
            .is_some_and(|route| route.spec.state != RouteState::Disabled)
    }) {
        return false;
    }
    for shard_name in &chain.shards {
        let Some(shard) = catalog.shards.get(shard_name) else {
            continue;
        };
        let workload = shard.workload_name();
        let selector = format!("matching.io/shard={workload}");
        let pods = match Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&selector))
            .await
        {
            Ok(list) => list.items,
            Err(error) => {
                debug!(shard = %shard_name, %error, "cannot list shard pods for option drain");
                return false;
            }
        };
        let supervisor = shard.spec.packing.mode == crate::model::PackingMode::Supervisor;
        for pod in pods {
            if pod.metadata.deletion_timestamp.is_some() {
                return false;
            }
            if supervisor {
                let Some(ip) = pod
                    .status
                    .as_ref()
                    .and_then(|status| status.pod_ip.as_deref())
                else {
                    return false;
                };
                let url = format!("http://{ip}:9090/processes");
                let Ok(response) = http.get(&url).timeout(Duration::from_secs(2)).send().await
                else {
                    return false;
                };
                if !response.status().is_success() {
                    return false;
                }
                let Ok(value) = response.json::<Value>().await else {
                    return false;
                };
                if !engine_processes_drained(&value, &chain.symbols) {
                    return false;
                }
            } else {
                let containers = pod
                    .spec
                    .as_ref()
                    .map(|spec| spec.containers.as_slice())
                    .unwrap_or(&[]);
                if containers.iter().any(|container| {
                    chain
                        .symbols
                        .iter()
                        .any(|symbol| container.name == dns_label(symbol))
                }) {
                    return false;
                }
            }
        }
    }
    true
}

/// Whether an OptionLedgerService's listing planner should materialize or
/// retire chains during this reconcile. Pausing the options cell must freeze
/// its generated chains as well as its voters/workers.
fn option_listing_enabled_for_operator(service: &crate::model::OptionLedgerService) -> bool {
    !service.spec.paused
        && service
            .spec
            .listing
            .as_ref()
            .is_some_and(|listing| listing.enabled && !listing.dry_run)
}

#[derive(Debug, Default)]
struct OptionRetireOutcome {
    changed: bool,
    pending: usize,
    failed: BTreeSet<String>,
}

/// Retires expired options dates after the retention window (#56/D3).
///
/// Discovery uses labels plus catalog references and works even after
/// `OptionLedgerService.spec.contracts` lost the bindings (including unlabeled
/// manifest-owned chains). Each eligible date is paused in place first:
/// its bindings are removed (dispatcher/ingestor targets, expiry/risk workers,
/// BFF targets and market-data registrations), its routes go `Disabled`, and
/// its engine deployments go `Disabled` so supervisors send SIGTERM and flush.
/// Only after the grace interval and live verification that workers, targets,
/// feeds and engine children have drained does the operator delete the
/// generated CRs and date shard. Ledger settlement history is never touched;
/// PVCs then follow the shard retention path.
async fn retire_option_chains(
    client: &Client,
    view: &CrdView,
    http: &reqwest::Client,
) -> OptionRetireOutcome {
    let catalog = &view.catalog;
    let now = crate::store::now_epoch().saturating_mul(1_000);
    let mut outcome = OptionRetireOutcome::default();
    for service in catalog.option_ledger_services.values() {
        let admin_dates = option_service_retired_dates(service);
        let listing_enabled = option_listing_enabled_for_operator(service);
        if !listing_enabled && admin_dates.is_empty() {
            continue;
        }
        let Some(listing) = service.spec.listing.as_ref() else {
            continue;
        };
        let namespace = namespace_or_default(&service.namespace);
        let mut chains = discover_option_chain_dates(catalog, view, service);
        if chains.is_empty() {
            continue;
        }
        // Dates listed in `retiredDates` are administratively closed: the
        // manager only writes that entry on an explicit chain close or after
        // the normal ledger/retention path, so they drain and clean up even
        // when the planner is disabled, paused or dry-run. Normal expiry
        // retirement still requires an enabled planner and ledger status.
        let needs_ledger = (listing_enabled
            && chains
                .iter()
                .any(|chain| !admin_dates.contains(&chain.date)))
            || chains
                .iter()
                .any(|chain| admin_dates.contains(&chain.date) && chain.admin_close);
        let summary = if needs_ledger {
            fetch_option_ledger_summary(http, service, namespace).await
        } else {
            None
        };
        if let Some(summary) = &summary {
            for chain in &mut chains {
                resolve_option_chain_contracts(chain, summary);
            }
        }
        let statuses = summary.as_ref().map(|summary| &summary.contracts);
        let eligible: Vec<OptionChainDate> = chains
            .into_iter()
            .filter(|chain| {
                option_chain_retire_eligible(
                    catalog,
                    service,
                    chain,
                    listing_enabled,
                    &admin_dates,
                    statuses,
                    now,
                )
            })
            .collect();
        if eligible.is_empty() {
            continue;
        }
        let mut retired_dates = option_service_retired_dates(service);
        let result: Result<(bool, usize)> = async {
            let mut changed = false;
            let mut pending = 0usize;
            let mut dates_pending = Vec::new();
            let mut date_stop_actions = Vec::new();
            let mut retire_series = BTreeSet::new();
            let mut retire_contracts = BTreeSet::new();
            for chain in &eligible {
                if chain.admin_close && !option_admin_close_settled(statuses, &chain.contracts) {
                    // The expiry worker still owns the ledger close: expire
                    // working orders, settle open positions and release
                    // holds/margin before bindings, targets and workers are
                    // removed.
                    pending += 1;
                    continue;
                }
                let bindings_present = service.spec.contracts.iter().any(|binding| {
                    retire_series.contains(&binding.series)
                        || chain.series.contains(&binding.series)
                        || chain.contracts.contains(&binding.contract)
                });
                let routes_active = chain.routes.iter().any(|name| {
                    catalog
                        .routes
                        .get(name)
                        .is_some_and(|route| route.spec.state != RouteState::Disabled)
                });
                let deployments_active = chain.deployments.iter().any(|name| {
                    catalog.deployments.get(name).is_some_and(|deployment| {
                        deployment.spec.desired_state != DeploymentState::Disabled
                    })
                });
                if bindings_present || routes_active || deployments_active {
                    retire_series.extend(chain.series.iter().cloned());
                    retire_contracts.extend(chain.contracts.iter().copied());
                    date_stop_actions.push(chain);
                } else {
                    dates_pending.push(chain);
                }
            }
            if !date_stop_actions.is_empty() {
                if !retire_series.is_empty() {
                    let remaining: Vec<crate::model::OptionContractBinding> = service
                        .spec
                        .contracts
                        .iter()
                        .filter(|binding| {
                            !retire_series.contains(&binding.series)
                                && !retire_contracts.contains(&binding.contract)
                        })
                        .cloned()
                        .collect();
                    if remaining.len() != service.spec.contracts.len() {
                        let api = Api::<DynamicObject>::namespaced_with(
                            client.clone(),
                            namespace,
                            &CrdKind::OptionLedgerService.api_resource(),
                        );
                        ensure_leader()?;
                        api.patch(
                            &service.name,
                            &PatchParams::default(),
                            &Patch::Merge(json!({ "spec": { "contracts": remaining } })),
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "remove retiring bindings from OptionLedgerService {}",
                                service.name
                            )
                        })?;
                        changed = true;
                    }
                }
                for chain in &date_stop_actions {
                    for route_name in &chain.routes {
                        let Some(route) = catalog.routes.get(route_name) else {
                            continue;
                        };
                        if route.spec.state == RouteState::Disabled {
                            continue;
                        }
                        let api = Api::<DynamicObject>::namespaced_with(
                            client.clone(),
                            namespace,
                            &CrdKind::Route.api_resource(),
                        );
                        ensure_leader()?;
                        match api
                            .patch(
                                route_name,
                                &PatchParams::default(),
                                &Patch::Merge(json!({ "spec": { "state": "Disabled" } })),
                            )
                            .await
                        {
                            Ok(_) => changed = true,
                            Err(kube::Error::Api(error)) if error.code == 404 => {}
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!("disable option route {namespace}/{route_name}")
                                });
                            }
                        }
                    }
                    for deployment_name in &chain.deployments {
                        let Some(deployment) = catalog.deployments.get(deployment_name) else {
                            continue;
                        };
                        if deployment.spec.desired_state == DeploymentState::Disabled {
                            continue;
                        }
                        let api = Api::<DynamicObject>::namespaced_with(
                            client.clone(),
                            namespace,
                            &CrdKind::Deployment.api_resource(),
                        );
                        ensure_leader()?;
                        match api
                            .patch(
                                deployment_name,
                                &PatchParams::default(),
                                &Patch::Merge(json!({
                                    "spec": { "desiredState": "Disabled" }
                                })),
                            )
                            .await
                        {
                            Ok(_) => changed = true,
                            Err(kube::Error::Api(error)) if error.code == 404 => {}
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!(
                                        "disable option deployment {namespace}/{deployment_name}"
                                    )
                                });
                            }
                        }
                    }
                    if patch_option_chain_retire_since(client, namespace, catalog, chain, now)
                        .await?
                    {
                        changed = true;
                    }
                    info!(
                        service = %service.name,
                        date = %chain.date,
                        contracts = chain.contracts.len(),
                        series = chain.series.len(),
                        deployments = chain.deployments.len(),
                        routes = chain.routes.len(),
                        "pausing option date for graceful retirement"
                    );
                    pending += 1;
                }
            }
            for chain in dates_pending {
                let Some(since) = chain.retire_since_ms else {
                    if patch_option_chain_retire_since(client, namespace, catalog, chain, now)
                        .await?
                    {
                        changed = true;
                    }
                    pending += 1;
                    continue;
                };
                if now < since.saturating_add(OPTION_RETIRE_DRAIN_GRACE_MS) {
                    pending += 1;
                    continue;
                }
                if !worker_and_target_drain_complete(
                    client, http, catalog, service, namespace, chain,
                )
                .await
                {
                    pending += 1;
                    continue;
                }
                if !engine_drain_complete(client, http, catalog, namespace, chain).await {
                    pending += 1;
                    continue;
                }
                // Every live consumer is drained; suppress future
                // rematerialization of this date, then delete generated
                // objects and the date shard. Never touch ledger history.
                mark_option_date_retired(
                    client,
                    namespace,
                    service,
                    &mut retired_dates,
                    &chain.date,
                )
                .await?;
                let mut deleted = false;
                for name in &chain.deployments {
                    deleted |=
                        delete_generated_object(client, namespace, CrdKind::Deployment, name)
                            .await?;
                }
                for name in &chain.routes {
                    deleted |=
                        delete_generated_object(client, namespace, CrdKind::Route, name).await?;
                }
                for name in &chain.series {
                    deleted |=
                        delete_generated_object(client, namespace, CrdKind::OptionSeries, name)
                            .await?;
                }
                for name in &chain.symbols {
                    let still_used = catalog.option_series.values().any(|series| {
                        series.spec.symbol == *name && !chain.series.contains(&series.name)
                    });
                    if !still_used {
                        deleted |=
                            delete_generated_object(client, namespace, CrdKind::Symbol, name)
                                .await?;
                    }
                }
                for (expiry_name, _) in chain.expiries.iter().filter_map(|name| {
                    catalog
                        .option_expiries
                        .get(name)
                        .map(|expiry| (name.clone(), expiry))
                }) {
                    let expiry_still_used = catalog.option_series.values().any(|series| {
                        series.spec.expiry == expiry_name && !chain.series.contains(&series.name)
                    });
                    if !expiry_still_used {
                        deleted |= delete_generated_object(
                            client,
                            namespace,
                            CrdKind::OptionExpiry,
                            &expiry_name,
                        )
                        .await?;
                    }
                }
                let template = listing.placement.template_shard_name().to_string();
                let mut shard_names = chain.shards.clone();
                if listing.placement.shard_per_expiry {
                    shard_names.insert(template.clone());
                }
                for shard_name in shard_names {
                    let in_use = catalog.deployments.values().any(|deployment| {
                        deployment.spec.shard_ref == shard_name
                            && deployment.spec.desired_state != DeploymentState::Disabled
                            && !chain.deployments.contains(&deployment.name)
                    });
                    if in_use {
                        continue;
                    }
                    if listing.placement.shard_per_expiry && shard_name == template {
                        let api = Api::<DynamicObject>::namespaced_with(
                            client.clone(),
                            namespace,
                            &CrdKind::Shard.api_resource(),
                        );
                        ensure_leader()?;
                        match api
                            .patch(
                                &shard_name,
                                &PatchParams::default(),
                                &Patch::Merge(json!({ "spec": { "paused": true } })),
                            )
                            .await
                        {
                            Ok(_) => deleted = true,
                            Err(kube::Error::Api(error)) if error.code == 404 => {}
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!("pause option shard template {shard_name}")
                                });
                            }
                        }
                    } else if listing.placement.shard_per_expiry {
                        deleted |=
                            delete_generated_object(client, namespace, CrdKind::Shard, &shard_name)
                                .await?;
                    } else {
                        let api = Api::<DynamicObject>::namespaced_with(
                            client.clone(),
                            namespace,
                            &CrdKind::Shard.api_resource(),
                        );
                        ensure_leader()?;
                        match api
                            .patch(
                                &shard_name,
                                &PatchParams::default(),
                                &Patch::Merge(json!({ "spec": { "paused": true } })),
                            )
                            .await
                        {
                            Ok(_) => deleted = true,
                            Err(kube::Error::Api(error)) if error.code == 404 => {}
                            Err(error) => {
                                return Err(error).with_context(|| {
                                    format!("pause empty option shard {shard_name}")
                                });
                            }
                        }
                    }
                }
                changed |= deleted;
                info!(
                    service = %service.name,
                    date = %chain.date,
                    contracts = chain.contracts.len(),
                    "retired option date after drain, retention and ledger delist"
                );
            }
            Ok((changed, pending))
        }
        .await;
        match result {
            Ok((changed, pending)) => {
                outcome.changed |= changed;
                outcome.pending += pending;
            }
            Err(error) => {
                warn!(service = %service.name, %error, "cannot retire option date");
                outcome.failed.insert(service.name.clone());
            }
        }
    }
    // Delete empty per-expiry template shards once their clone spec has been
    // persisted in `OptionLedgerService.status.templateShard`. This runs even
    // when no date is currently pending, so an already-paused legacy template
    // left by an earlier release is cleaned up on the first reconcile after
    // its snapshot is written.
    for service in catalog.option_ledger_services.values() {
        let Some(template) = option_template_shard_reapable(catalog, service) else {
            continue;
        };
        let namespace = namespace_or_default(&service.namespace);
        match delete_generated_object(client, namespace, CrdKind::Shard, template).await {
            Ok(deleted) => {
                if deleted {
                    outcome.changed = true;
                    info!(
                        service = %service.name,
                        shard = %template,
                        "deleted retired option template shard after persisting its clone spec"
                    );
                }
            }
            Err(error) => {
                warn!(service = %service.name, shard = %template, %error, "cannot delete retired option template shard");
                outcome.failed.insert(service.name.clone());
            }
        }
    }
    outcome
}

/// Create one generated catalog object. An existing object with the same spec
/// is idempotent; a different spec is an immutable chain conflict.
async fn apply_generated_object(
    client: &Client,
    kind: CrdKind,
    mut object: DynamicObject,
    extra_labels: BTreeMap<String, String>,
) -> Result<bool> {
    let name = object
        .metadata
        .name
        .clone()
        .ok_or_else(|| anyhow!("generated {} has no name", kind.kind()))?;
    let namespace = object
        .metadata
        .namespace
        .clone()
        .unwrap_or_else(|| DEFAULT_NAMESPACE.to_string());
    object
        .metadata
        .labels
        .get_or_insert_with(BTreeMap::new)
        .extend(extra_labels);
    let api =
        Api::<DynamicObject>::namespaced_with(client.clone(), &namespace, &kind.api_resource());
    match api.get(&name).await {
        Ok(existing) => {
            if existing.data.get("spec") == object.data.get("spec") {
                Ok(false)
            } else {
                bail!(
                    "{} {namespace}/{name} exists with different immutable terms",
                    kind.kind()
                )
            }
        }
        Err(kube::Error::Api(error)) if error.code == 404 => {
            ensure_leader()?;
            match api.create(&PostParams::default(), &object).await {
                Ok(_) => Ok(true),
                Err(kube::Error::Api(error)) if error.code == 409 => {
                    let existing = api.get(&name).await?;
                    if existing.data.get("spec") == object.data.get("spec") {
                        Ok(false)
                    } else {
                        bail!(
                            "{} {namespace}/{name} was created with different terms",
                            kind.kind()
                        )
                    }
                }
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether a DeliveryLedgerService listing planner should materialize or
/// retire quarterly contracts during this reconcile. Pausing the cell freezes
/// its generated chains as well as its voters/workers.
fn delivery_listing_enabled_for_operator(service: &crate::model::DeliveryLedgerService) -> bool {
    !service.spec.paused
        && service
            .spec
            .listing
            .as_ref()
            .is_some_and(|listing| listing.enabled && !listing.dry_run)
}

fn delivery_chain_labels(service: &str, family: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "matching.io/delivery-chain".to_string(),
            service.to_string(),
        ),
        (
            "matching.io/delivery-quarter".to_string(),
            family.to_string(),
        ),
    ])
}

/// Materialize every enabled quarterly delivery listing and reconcile
/// retiring generated contracts. Generated objects are applied without
/// deleting old symbols immediately: retired contracts stay bound until the
/// ledger reports `Delisted` (or, for administratively closed static
/// contracts, `retire_delivery_contracts` removes the binding once observed).
async fn materialize_delivery_chains(
    client: &Client,
    catalog: &Catalog,
    http: &reqwest::Client,
) -> (bool, BTreeSet<String>, usize) {
    let mut changed = false;
    let mut failed = BTreeSet::new();
    let mut creates = 0;
    let now_ms = crate::store::now_epoch().saturating_mul(1_000);
    for service in catalog.delivery_ledger_services.values() {
        if !delivery_listing_enabled_for_operator(service) {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let statuses = fetch_delivery_ledger_statuses(http, service, namespace).await;
        let materialized = match crate::delivery_chain::materialize_with_status(
            catalog,
            service,
            now_ms,
            statuses.as_ref(),
        ) {
            Ok(materialized) => materialized,
            Err(error) => {
                warn!(service = %service.name, %error, "cannot materialize delivery quarterly listing");
                failed.insert(service.name.clone());
                continue;
            }
        };
        if !materialized.changed {
            continue;
        }
        let result: Result<usize> = async {
            let mut service_creates = 0;
            for symbol in &materialized.symbols {
                let family = materialized
                    .plan
                    .current
                    .as_ref()
                    .filter(|planned| planned.contract.symbol == symbol.name)
                    .map(|planned| planned.family.clone())
                    .or_else(|| {
                        materialized
                            .plan
                            .next
                            .as_ref()
                            .filter(|planned| planned.contract.symbol == symbol.name)
                            .map(|planned| planned.family.clone())
                    })
                    .unwrap_or_else(|| symbol.name.clone());
                if apply_generated_object(
                    client,
                    CrdKind::Symbol,
                    crd::symbol_object(symbol, namespace),
                    delivery_chain_labels(&service.name, &family),
                )
                .await?
                {
                    service_creates += 1;
                }
            }
            for deployment in &materialized.deployments {
                let family = materialized
                    .plan
                    .current
                    .as_ref()
                    .filter(|planned| planned.contract.symbol == deployment.spec.symbol_ref)
                    .map(|planned| planned.family.clone())
                    .or_else(|| {
                        materialized
                            .plan
                            .next
                            .as_ref()
                            .filter(|planned| planned.contract.symbol == deployment.spec.symbol_ref)
                            .map(|planned| planned.family.clone())
                    })
                    .unwrap_or_else(|| deployment.spec.symbol_ref.clone());
                if apply_generated_object(
                    client,
                    CrdKind::Deployment,
                    crd::deployment_object(deployment, namespace),
                    delivery_chain_labels(&service.name, &family),
                )
                .await?
                {
                    service_creates += 1;
                }
            }
            for route in &materialized.routes {
                let family = materialized
                    .plan
                    .current
                    .as_ref()
                    .filter(|planned| planned.contract.symbol == route.spec.symbol_ref)
                    .map(|planned| planned.family.clone())
                    .or_else(|| {
                        materialized
                            .plan
                            .next
                            .as_ref()
                            .filter(|planned| planned.contract.symbol == route.spec.symbol_ref)
                            .map(|planned| planned.family.clone())
                    })
                    .unwrap_or_else(|| route.spec.symbol_ref.clone());
                if apply_generated_object(
                    client,
                    CrdKind::Route,
                    crd::route_object(route, namespace),
                    delivery_chain_labels(&service.name, &family),
                )
                .await?
                {
                    service_creates += 1;
                }
            }
            let contracts_changed = materialized.contracts != service.spec.contracts;
            let retired_changed = materialized.retired_contracts != service.spec.retired_contracts;
            if contracts_changed || retired_changed {
                let mut patch = serde_json::Map::new();
                if contracts_changed {
                    patch.insert("contracts".to_string(), json!(materialized.contracts));
                }
                if retired_changed {
                    patch.insert(
                        "retiredContracts".to_string(),
                        json!(materialized.retired_contracts),
                    );
                }
                let api = Api::<DynamicObject>::namespaced_with(
                    client.clone(),
                    namespace,
                    &CrdKind::DeliveryLedgerService.api_resource(),
                );
                ensure_leader()?;
                api.patch(
                    &service.name,
                    &PatchParams::default(),
                    &Patch::Merge(json!({ "spec": patch })),
                )
                .await
                .with_context(|| {
                    format!(
                        "update quarterly contracts on DeliveryLedgerService {}",
                        service.name
                    )
                })?;
            }
            Ok(service_creates)
        }
        .await;
        match result {
            Ok(count) => {
                creates += count;
                changed = true;
                info!(
                    service = %service.name,
                    retired = materialized.retired_symbols.len(),
                    retiring = materialized.retiring_contracts.len(),
                    contracts = materialized.contracts.len(),
                    "materialized delivery quarterly listing"
                );
            }
            Err(error) => {
                warn!(service = %service.name, %error, "cannot apply delivery quarterly listing");
                failed.insert(service.name.clone());
            }
        }
    }
    (changed, failed, creates)
}

fn parse_delivery_ledger_summary(value: &Value) -> Option<BTreeMap<u32, String>> {
    let contracts = value.get("contracts")?.as_array()?;
    let mut statuses = BTreeMap::new();
    for contract in contracts {
        let id = contract
            .get("contract_id")
            .or_else(|| contract.get("contractId"))
            .and_then(json_u64);
        let status = contract.get("status").and_then(Value::as_str);
        if let (Some(id), Some(status)) = (id, status)
            && let Ok(id) = u32::try_from(id)
        {
            statuses.insert(id, status.to_string());
        }
    }
    Some(statuses)
}

/// One status-listener request per delivery cell returns replicated contract
/// statuses for retirement gating.
async fn fetch_delivery_ledger_statuses(
    http: &reqwest::Client,
    service: &crate::model::DeliveryLedgerService,
    namespace: &str,
) -> Option<BTreeMap<u32, String>> {
    let console_url = format!(
        "http://{}-console.{namespace}.svc.cluster.local:{}/console/api/summary",
        dns_label(&service.name),
        service.spec.api_port.saturating_add(2)
    );
    let response = http
        .get(&console_url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    parse_delivery_ledger_summary(&value)
}

fn delivery_worker_references_retired(worker: &Value, contract: u32) -> bool {
    let Some(args) = worker.get("args").and_then(Value::as_array) else {
        return false;
    };
    args.windows(2).any(|pair| match pair[0].as_str() {
        Some("--contract" | "--admin-close") => {
            pair[1].as_str().and_then(|value| value.parse::<u32>().ok()) == Some(contract)
        }
        Some("--admin-close-price") => {
            pair[1]
                .as_str()
                .and_then(|value| value.split_once('='))
                .and_then(|(id, _)| id.parse::<u32>().ok())
                == Some(contract)
        }
        _ => false,
    })
}

fn delivery_worker_config_has_retired(data: &BTreeMap<String, String>, contract: u32) -> bool {
    let Some(raw) = data.get("workers.json") else {
        return false;
    };
    serde_json::from_str::<Value>(raw).is_ok_and(|value| {
        value
            .get("workers")
            .and_then(Value::as_array)
            .is_some_and(|workers| {
                workers
                    .iter()
                    .any(|worker| delivery_worker_references_retired(worker, contract))
            })
    })
}

fn delivery_contracts_config_has_retired(data: &BTreeMap<String, String>, contract: u32) -> bool {
    let Some(raw) = data.get("contracts.json") else {
        return false;
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(rows)) => rows.iter().any(|row| {
            row.get("contract")
                .and_then(json_u64)
                .and_then(|id| u32::try_from(id).ok())
                == Some(contract)
        }),
        _ => false,
    }
}

fn json_delivery_targets_have_retired(value: &Value, contract: u32, symbol: &str) -> bool {
    let Some(rows) = value.get("targets").and_then(Value::as_array) else {
        return false;
    };
    rows.iter().any(|row| {
        let contract_id = row
            .get("deliveryContract")
            .and_then(json_u64)
            .and_then(|id| u32::try_from(id).ok());
        let id = row.get("id").and_then(Value::as_str);
        contract_id == Some(contract) || (id.is_some_and(|id| id == symbol))
    })
}

fn delivery_worker_processes_drained(value: &Value, contract: u32) -> bool {
    if value
        .get("configError")
        .is_some_and(|error| !error.is_null())
    {
        return false;
    }
    let desired: Vec<&Value> = value
        .get("desired")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let desired_names: BTreeSet<&str> = desired
        .iter()
        .filter_map(|worker| worker.get("name").and_then(Value::as_str))
        .collect();
    if desired
        .iter()
        .any(|worker| delivery_worker_references_retired(worker, contract))
    {
        return false;
    }
    let Some(running) = value.get("running").and_then(Value::as_array) else {
        return false;
    };
    running.iter().all(|worker| {
        let Some(name) = worker.get("name").and_then(Value::as_str) else {
            return false;
        };
        desired_names.contains(name) && !delivery_worker_references_retired(worker, contract)
    })
}

fn delivery_symbol_referenced_elsewhere(catalog: &Catalog, symbol: &str) -> bool {
    catalog.delivery_ledger_services.values().any(|service| {
        service
            .spec
            .contracts
            .iter()
            .any(|contract| contract.symbol == symbol)
    }) || catalog.perp_ledger_services.values().any(|service| {
        service
            .spec
            .markets
            .iter()
            .any(|market| market.symbol == symbol)
    }) || catalog
        .option_series
        .values()
        .any(|series| series.spec.symbol == symbol)
}

async fn patch_delivery_retire_since(
    client: &Client,
    namespace: &str,
    service: &str,
    contract: u32,
    now_ms: u64,
) -> Result<()> {
    let key = format!("matching.io/delivery-retire-since-{contract}");
    let api = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        namespace,
        &CrdKind::DeliveryLedgerService.api_resource(),
    );
    ensure_leader()?;
    match api
        .patch(
            service,
            &PatchParams::default(),
            &Patch::Merge(json!({
                "metadata": { "annotations": { key: now_ms.to_string() } }
            })),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(error)) if error.code == 404 => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn delivery_engine_drain_complete(
    client: &Client,
    http: &reqwest::Client,
    catalog: &Catalog,
    namespace: &str,
    deployments: &[&SymbolDeployment],
    routes: &[&SymbolRoute],
    symbol: &str,
) -> bool {
    if deployments
        .iter()
        .any(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        || routes
            .iter()
            .any(|route| route.spec.state != RouteState::Disabled)
    {
        return false;
    }
    let symbols: BTreeSet<String> = BTreeSet::from([symbol.to_string()]);
    let mut shards = BTreeSet::new();
    for deployment in deployments {
        shards.insert(deployment.spec.shard_ref.clone());
    }
    for shard_name in shards {
        let Some(shard) = catalog.shards.get(&shard_name) else {
            continue;
        };
        let workload = shard.workload_name();
        let selector = format!("matching.io/shard={workload}");
        let pods = match Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&selector))
            .await
        {
            Ok(list) => list.items,
            Err(error) => {
                debug!(shard = %shard_name, %error, "cannot list shard pods for delivery drain");
                return false;
            }
        };
        let supervisor = shard.spec.packing.mode == PackingMode::Supervisor;
        for pod in pods {
            if pod.metadata.deletion_timestamp.is_some() {
                return false;
            }
            if supervisor {
                let Some(ip) = pod
                    .status
                    .as_ref()
                    .and_then(|status| status.pod_ip.as_deref())
                else {
                    return false;
                };
                let url = format!("http://{ip}:9090/processes");
                let Ok(response) = http.get(&url).timeout(Duration::from_secs(2)).send().await
                else {
                    return false;
                };
                if !response.status().is_success() {
                    return false;
                }
                let Ok(value) = response.json::<Value>().await else {
                    return false;
                };
                if !engine_processes_drained(&value, &symbols) {
                    return false;
                }
            } else {
                let containers = pod
                    .spec
                    .as_ref()
                    .map(|spec| spec.containers.as_slice())
                    .unwrap_or(&[]);
                if containers
                    .iter()
                    .any(|container| container.name == dns_label(symbol))
                {
                    return false;
                }
            }
        }
    }
    true
}

#[derive(Debug, Default)]
struct DeliveryRetireOutcome {
    changed: bool,
    pending: usize,
    failed: BTreeSet<String>,
}

fn json_contains_string(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text == needle,
        Value::Array(items) => items.iter().any(|item| json_contains_string(item, needle)),
        Value::Object(map) => map.values().any(|item| json_contains_string(item, needle)),
        _ => false,
    }
}

/// Remove a retired delivery symbol from static market-data declarations.
/// Delivery symbols normally reach market data via `MarketDataRegistration`,
/// but a manager-created symbol may also have been auto-attached to static
/// feed groups; cleanup must drop those references before deleting the symbol
/// CR so the market-data renderer/config stops serving the retired symbol.
async fn remove_retired_symbol_from_market_data(
    client: &Client,
    namespace: &str,
    catalog: &Catalog,
    symbol: &str,
) -> Result<bool> {
    let mut changed = false;
    for service in catalog.market_data_services.values() {
        let references = service.spec.symbols.iter().any(|name| name == symbol)
            || service
                .spec
                .feed_groups
                .iter()
                .any(|group| group.symbols.iter().any(|name| name == symbol))
            || service
                .spec
                .mark_sources
                .iter()
                .any(|mark| mark.symbol == symbol);
        if !references {
            continue;
        }
        let symbols: Vec<String> = service
            .spec
            .symbols
            .iter()
            .filter(|name| name.as_str() != symbol)
            .cloned()
            .collect();
        let mut feed_groups = service.spec.feed_groups.clone();
        for group in &mut feed_groups {
            group.symbols.retain(|name| name != symbol);
        }
        feed_groups.retain(|group| !group.symbols.is_empty());
        let mark_sources: Vec<_> = service
            .spec
            .mark_sources
            .iter()
            .filter(|mark| mark.symbol != symbol)
            .cloned()
            .collect();
        let api = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            namespace,
            &CrdKind::MarketData.api_resource(),
        );
        ensure_leader()?;
        api.patch(
            &service.name,
            &PatchParams::default(),
            &Patch::Merge(json!({
                "spec": {
                    "symbols": symbols,
                    "feedGroups": feed_groups,
                    "markSources": mark_sources,
                }
            })),
        )
        .await
        .with_context(|| {
            format!(
                "remove retired symbol {symbol} from MarketDataService {}",
                service.name
            )
        })?;
        changed = true;
        info!(
            service = %service.name,
            symbol,
            "removed retired delivery symbol from static market-data config"
        );
    }
    Ok(changed)
}

#[allow(clippy::too_many_arguments)]
async fn delivery_drain_complete(
    client: &Client,
    http: &reqwest::Client,
    catalog: &Catalog,
    view: &CrdView,
    service: &crate::model::DeliveryLedgerService,
    namespace: &str,
    contract: u32,
    symbol: &str,
    deployments: &[&SymbolDeployment],
    routes: &[&SymbolRoute],
) -> bool {
    match fetch_config_map_data(
        client,
        namespace,
        &format!("{}-workers", dns_label(&service.name)),
    )
    .await
    {
        Ok(Some(data)) => {
            if delivery_worker_config_has_retired(&data, contract) {
                return false;
            }
        }
        Ok(None) => {}
        Err(error) => {
            debug!(service = %service.name, %error, "cannot read delivery worker config for drain");
            return false;
        }
    }
    match fetch_config_map_data(
        client,
        namespace,
        &format!("{}-contracts", dns_label(&service.name)),
    )
    .await
    {
        Ok(Some(data)) => {
            if delivery_contracts_config_has_retired(&data, contract) {
                return false;
            }
        }
        Ok(None) => {}
        Err(error) => {
            debug!(service = %service.name, %error, "cannot read delivery contracts config for drain");
            return false;
        }
    }
    for market_data in catalog.market_data_services.values() {
        match fetch_config_map_data(client, namespace, &format!("{}-config", market_data.name))
            .await
        {
            Ok(Some(data)) => {
                if let Some(raw) = data.get("marketdata.json")
                    && serde_json::from_str::<Value>(raw)
                        .is_ok_and(|value| json_contains_string(&value, symbol))
                {
                    return false;
                }
            }
            Ok(None) => {}
            Err(error) => {
                debug!(service = %market_data.name, %error, "cannot read market-data config for delivery drain");
                return false;
            }
        }
    }
    for system in catalog.order_systems.values() {
        if !system
            .spec
            .delivery_discovery
            .iter()
            .any(|discovery| discovery.ledger_service.trim() == service.name)
        {
            continue;
        }
        let system_ns = if system.namespace.is_empty() {
            namespace
        } else {
            system.namespace.as_str()
        };
        match fetch_config_map_data(
            client,
            system_ns,
            &format!("{}-delivery-targets", dns_label(&system.name)),
        )
        .await
        {
            Ok(Some(data)) => {
                if let Some(raw) = data.get("delivery-targets.json")
                    && serde_json::from_str::<Value>(raw).is_ok_and(|value| {
                        json_delivery_targets_have_retired(&value, contract, symbol)
                    })
                {
                    return false;
                }
            }
            Ok(None) => {}
            Err(error) => {
                debug!(system = %system.name, %error, "cannot read BFF delivery targets for drain");
                return false;
            }
        }
    }
    let mdr_api = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        namespace,
        &WorkloadKind::MarketDataRegistration.api_resource(),
    );
    let selector = format!("{DELIVERY_LEDGER_SERVICE_LABEL}={}", service.name);
    match mdr_api.list(&ListParams::default().labels(&selector)).await {
        Ok(list) => {
            let still_registered = list.items.iter().any(|object| {
                object
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get("matching.io/delivery-contract"))
                    .and_then(|value| value.parse::<u32>().ok())
                    == Some(contract)
            });
            if still_registered {
                return false;
            }
        }
        Err(error) => {
            debug!(service = %service.name, %error, "cannot verify delivery registrations drained");
            return false;
        }
    }
    let worker_selector = format!(
        "app.kubernetes.io/name=match-delivery-ledger,app.kubernetes.io/instance={},app.kubernetes.io/component=worker-supervisor",
        service.name
    );
    let pods = match Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&worker_selector))
        .await
    {
        Ok(list) => list.items,
        Err(error) => {
            debug!(service = %service.name, %error, "cannot list delivery worker pods for drain");
            return false;
        }
    };
    for pod in pods {
        if pod.metadata.deletion_timestamp.is_some() {
            return false;
        }
        let Some(ip) = pod
            .status
            .as_ref()
            .and_then(|status| status.pod_ip.as_deref())
        else {
            return false;
        };
        let url = format!("http://{ip}:9090/processes");
        let Ok(response) = http.get(&url).timeout(Duration::from_secs(2)).send().await else {
            return false;
        };
        if !response.status().is_success() {
            return false;
        }
        let Ok(value) = response.json::<Value>().await else {
            return false;
        };
        if !delivery_worker_processes_drained(&value, contract) {
            return false;
        }
    }
    if !delivery_engine_drain_complete(
        client,
        http,
        catalog,
        namespace,
        deployments,
        routes,
        symbol,
    )
    .await
    {
        return false;
    }
    // The read-model projection must have observed source removal and
    // tombstoned the retired LiveContract before the generating CRs vanish.
    let live_contract =
        view.live_contracts.values().any(|live| {
            live.spec.product == crate::model::LiveProduct::Delivery
                && live.spec.symbol == symbol
                && live.spec.ledger.as_ref().is_some_and(|ledger| {
                    ledger.service == service.name && ledger.contract == contract
                })
                && live.status.tombstone.is_none()
                && live.status.phase != crate::model::LiveContractPhase::Delisted
        });
    !live_contract
}

/// Drain and clean resources for contracts listed in
/// `DeliveryLedgerService.spec.retiredContracts`. Bindings are removed only
/// after the ledger reports `Delisted`; generated engine deployments/routes
/// are then disabled, worker/target/registration/process drains verified
/// after the grace window, and finally generated CRs are deleted. Ledger
/// settlement history and the retired-contract record are retained.
async fn retire_delivery_contracts(
    client: &Client,
    view: &CrdView,
    http: &reqwest::Client,
) -> DeliveryRetireOutcome {
    let catalog = &view.catalog;
    let now = crate::store::now_epoch().saturating_mul(1_000);
    let mut outcome = DeliveryRetireOutcome::default();
    for service in catalog.delivery_ledger_services.values() {
        if service.spec.retired_contracts.is_empty() {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let statuses = fetch_delivery_ledger_statuses(http, service, namespace).await;
        let result: Result<(bool, usize)> = async {
            let mut changed = false;
            let mut pending = 0usize;
            let mut remove_contracts: BTreeSet<u32> = BTreeSet::new();
            let mut still_bound = 0usize;
            for retired in &service.spec.retired_contracts {
                let bound = service
                    .spec
                    .contracts
                    .iter()
                    .any(|contract| contract.contract == retired.contract);
                if !bound {
                    continue;
                }
                still_bound += 1;
                let delisted = statuses.as_ref().is_some_and(|statuses| {
                    statuses
                        .get(&retired.contract)
                        .is_some_and(|status| status.eq_ignore_ascii_case("Delisted"))
                });
                if delisted {
                    remove_contracts.insert(retired.contract);
                } else {
                    pending += 1;
                }
            }
            if !remove_contracts.is_empty() {
                let remaining: Vec<_> = service
                    .spec
                    .contracts
                    .iter()
                    .filter(|contract| !remove_contracts.contains(&contract.contract))
                    .cloned()
                    .collect();
                let api = Api::<DynamicObject>::namespaced_with(
                    client.clone(),
                    namespace,
                    &CrdKind::DeliveryLedgerService.api_resource(),
                );
                ensure_leader()?;
                api.patch(
                    &service.name,
                    &PatchParams::default(),
                    &Patch::Merge(json!({ "spec": { "contracts": remaining } })),
                )
                .await
                .with_context(|| {
                    format!(
                        "remove retired delivery contract bindings from DeliveryLedgerService {}",
                        service.name
                    )
                })?;
                changed = true;
                info!(
                    service = %service.name,
                    contracts = ?remove_contracts,
                    "removed delisted delivery contract bindings; starting resource drain"
                );
            }
            for retired in &service.spec.retired_contracts {
                if service
                    .spec
                    .contracts
                    .iter()
                    .any(|contract| contract.contract == retired.contract)
                {
                    continue;
                }
                let symbol = retired.symbol.trim();
                if symbol.is_empty() {
                    continue;
                }
                if remove_retired_symbol_from_market_data(client, namespace, catalog, symbol)
                    .await?
                {
                    changed = true;
                    pending += 1;
                    continue;
                }
                let deployments: Vec<&SymbolDeployment> = catalog
                    .deployments
                    .values()
                    .filter(|deployment| deployment.spec.symbol_ref == symbol)
                    .collect();
                let routes: Vec<&SymbolRoute> = catalog
                    .routes
                    .values()
                    .filter(|route| route.spec.symbol_ref == symbol)
                    .collect();
                let has_symbol = catalog.symbols.contains_key(symbol);
                if deployments.is_empty() && routes.is_empty() && !has_symbol {
                    continue;
                }
                for deployment in &deployments {
                    if deployment.spec.desired_state == DeploymentState::Disabled {
                        continue;
                    }
                    let api = Api::<DynamicObject>::namespaced_with(
                        client.clone(),
                        namespace,
                        &CrdKind::Deployment.api_resource(),
                    );
                    ensure_leader()?;
                    match api
                        .patch(
                            &deployment.name,
                            &PatchParams::default(),
                            &Patch::Merge(json!({
                                "spec": { "desiredState": "Disabled" }
                            })),
                        )
                        .await
                    {
                        Ok(_) => changed = true,
                        Err(kube::Error::Api(error)) if error.code == 404 => {}
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!(
                                    "disable delivery deployment {namespace}/{}",
                                    deployment.name
                                )
                            });
                        }
                    }
                }
                for route in &routes {
                    if route.spec.state == RouteState::Disabled {
                        continue;
                    }
                    let api = Api::<DynamicObject>::namespaced_with(
                        client.clone(),
                        namespace,
                        &CrdKind::Route.api_resource(),
                    );
                    ensure_leader()?;
                    match api
                        .patch(
                            &route.name,
                            &PatchParams::default(),
                            &Patch::Merge(json!({ "spec": { "state": "Disabled" } })),
                        )
                        .await
                    {
                        Ok(_) => changed = true,
                        Err(kube::Error::Api(error)) if error.code == 404 => {}
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!("disable delivery route {namespace}/{}", route.name)
                            });
                        }
                    }
                }
                let annotation_key =
                    format!("matching.io/delivery-retire-since-{}", retired.contract);
                let since = view
                    .object(CrdKind::DeliveryLedgerService, namespace, &service.name)
                    .and_then(|object| object.metadata.annotations.as_ref())
                    .and_then(|annotations| annotations.get(&annotation_key))
                    .and_then(|value| value.parse::<u64>().ok());
                let Some(since) = since else {
                    patch_delivery_retire_since(
                        client,
                        namespace,
                        &service.name,
                        retired.contract,
                        now,
                    )
                    .await?;
                    changed = true;
                    pending += 1;
                    continue;
                };
                if now < since.saturating_add(DELIVERY_RETIRE_DRAIN_GRACE_MS) {
                    pending += 1;
                    continue;
                }
                if !delivery_drain_complete(
                    client,
                    http,
                    catalog,
                    view,
                    service,
                    namespace,
                    retired.contract,
                    symbol,
                    &deployments,
                    &routes,
                )
                .await
                {
                    pending += 1;
                    continue;
                }
                let mut deleted = false;
                for deployment in &deployments {
                    deleted |= delete_generated_object(
                        client,
                        namespace,
                        CrdKind::Deployment,
                        &deployment.name,
                    )
                    .await?;
                }
                for route in &routes {
                    deleted |=
                        delete_generated_object(client, namespace, CrdKind::Route, &route.name)
                            .await?;
                }
                if has_symbol && !delivery_symbol_referenced_elsewhere(catalog, symbol) {
                    deleted |=
                        delete_generated_object(client, namespace, CrdKind::Symbol, symbol).await?;
                }
                if deleted {
                    changed = true;
                }
                info!(
                    service = %service.name,
                    contract = retired.contract,
                    %symbol,
                    deleted,
                    "retired delivery contract resources cleaned"
                );
                let _ = still_bound;
            }
            Ok((changed, pending))
        }
        .await;
        match result {
            Ok((service_changed, pending)) => {
                outcome.changed |= service_changed;
                outcome.pending += pending;
            }
            Err(error) => {
                warn!(service = %service.name, %error, "cannot retire delivery contract resources");
                outcome.failed.insert(service.name.clone());
            }
        }
    }
    outcome
}

/// One generated per-date shard must fully retire before the planner
/// materializes its successor. Historical static bindings (owned by the
/// manifest) and already-retired generated dates do not block rotation.
fn generated_expired_chain_pending(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    now_ms: u64,
) -> bool {
    let Some(listing) = service.spec.listing.as_ref() else {
        return false;
    };
    catalog.option_series.values().any(|series| {
        series.spec.underlying == listing.underlying
            && catalog
                .symbols
                .get(&series.spec.symbol)
                .is_some_and(|symbol| symbol.spec.owner == service.name)
            && catalog
                .option_expiry(&series.spec.expiry)
                .is_some_and(|expiry| expiry.spec.last_trade_ts <= now_ms)
    })
}

fn option_chain_listing_partial(chain: &OptionChainStatus) -> bool {
    chain.expiries.iter().any(|expiry| {
        !matches!(expiry.phase, Phase::Settled | Phase::Delisted) && expiry.ready < expiry.contracts
    })
}

/// Materialize every enabled listing and apply its generated CRs.
async fn materialize_option_chains(
    client: &Client,
    catalog: &Catalog,
    http: &reqwest::Client,
) -> (bool, BTreeSet<String>, usize) {
    let mut changed = false;
    let mut failed = BTreeSet::new();
    let mut creates = 0;
    let now_ms = crate::store::now_epoch().saturating_mul(1_000);
    // Two services may share a supervisor shard; reserve the first service's
    // slots for the next plan in this reconcile.
    let mut planning_catalog = catalog.clone();
    for service in catalog.option_ledger_services.values() {
        if !option_listing_enabled_for_operator(service) {
            continue;
        }
        if service.spec.listing.as_ref().is_some_and(|listing| {
            listing.placement.shard_per_expiry
                && generated_expired_chain_pending(catalog, service, now_ms)
        }) {
            debug!(
                service = %service.name,
                "deferring next option date until the expired per-date shard retires"
            );
            continue;
        }
        let anchor = match resolve_chain_anchor(catalog, service, http).await {
            Ok(anchor) => anchor,
            Err(error) => {
                // The pricer that serves a live-index anchor is created by the
                // same OptionLedgerService render. On a clean namespace it is
                // not running yet, so this must be a retryable warning rather
                // than a render failure: render the base service and retry the
                // chain materialization on the next reconcile.
                warn!(service = %service.name, %error, "cannot resolve options chain anchor; deferring chain materialization");
                continue;
            }
        };
        let retired_dates = option_service_retired_dates(service);
        let materialized = match options_chain::materialize_with_retired(
            catalog,
            service,
            now_ms,
            Some(&anchor),
            &retired_dates,
        ) {
            Ok(materialized) => materialized,
            Err(error) => {
                warn!(service = %service.name, %error, "cannot materialize options chain");
                failed.insert(service.name.clone());
                continue;
            }
        };
        if !materialized.changed {
            continue;
        }
        let result: Result<usize> = async {
            let mut creates = 0;
            for shard in &materialized.shards {
                let labels = chain_labels(&service.name, &shard.name);
                if apply_generated_object(
                    client,
                    CrdKind::Shard,
                    crd::shard_object(shard, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            for expiry in &materialized.expiries {
                let labels = chain_labels(&service.name, &expiry.name);
                if apply_generated_object(
                    client,
                    CrdKind::OptionExpiry,
                    crd::option_expiry_object(expiry, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            for symbol in &materialized.symbols {
                let date = materialized
                    .series
                    .iter()
                    .find(|series| series.spec.symbol == symbol.name)
                    .map(|series| series.spec.expiry.as_str())
                    .unwrap_or(&service.name);
                let labels = chain_labels(&service.name, date);
                if apply_generated_object(
                    client,
                    CrdKind::Symbol,
                    crd::symbol_object(symbol, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            for deployment in &materialized.deployments {
                let date = materialized
                    .series
                    .iter()
                    .find(|series| series.name == deployment.spec.symbol_ref)
                    .map(|series| series.spec.expiry.as_str())
                    .unwrap_or(&service.name);
                let labels = chain_labels(&service.name, date);
                if apply_generated_object(
                    client,
                    CrdKind::Deployment,
                    crd::deployment_object(deployment, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            for route in &materialized.routes {
                let date = materialized
                    .series
                    .iter()
                    .find(|series| series.name == route.spec.symbol_ref)
                    .map(|series| series.spec.expiry.as_str())
                    .unwrap_or(&service.name);
                let labels = chain_labels(&service.name, date);
                if apply_generated_object(
                    client,
                    CrdKind::Route,
                    crd::route_object(route, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            for series in &materialized.series {
                let labels = chain_labels(&service.name, &series.spec.expiry);
                if apply_generated_object(
                    client,
                    CrdKind::OptionSeries,
                    crd::option_series_object(series, DEFAULT_NAMESPACE),
                    labels,
                )
                .await?
                {
                    creates += 1;
                }
            }
            if materialized.bindings != service.spec.contracts {
                let namespace = if service.namespace.is_empty() {
                    DEFAULT_NAMESPACE
                } else {
                    &service.namespace
                };
                let api = Api::<DynamicObject>::namespaced_with(
                    client.clone(),
                    namespace,
                    &CrdKind::OptionLedgerService.api_resource(),
                );
                ensure_leader()?;
                api.patch(
                    &service.name,
                    &PatchParams::default(),
                    &Patch::Merge(json!({ "spec": { "contracts": materialized.bindings } })),
                )
                .await
                .with_context(|| {
                    format!("append bindings to OptionLedgerService {}", service.name)
                })?;
            }
            Ok(creates)
        }
        .await;
        match result {
            Ok(count) => {
                creates += count;
                changed = true;
                for shard in &materialized.shards {
                    planning_catalog
                        .shards
                        .insert(shard.name.clone(), shard.clone());
                }
                for expiry in &materialized.expiries {
                    planning_catalog
                        .option_expiries
                        .insert(expiry.name.clone(), expiry.clone());
                }
                for series in &materialized.series {
                    planning_catalog
                        .option_series
                        .insert(series.name.clone(), series.clone());
                }
                for symbol in &materialized.symbols {
                    planning_catalog
                        .symbols
                        .insert(symbol.name.clone(), symbol.clone());
                }
                for deployment in &materialized.deployments {
                    planning_catalog
                        .deployments
                        .insert(deployment.name.clone(), deployment.clone());
                }
                for route in &materialized.routes {
                    planning_catalog
                        .routes
                        .insert(route.name.clone(), route.clone());
                }
                if let Some(service) = planning_catalog
                    .option_ledger_services
                    .get_mut(&service.name)
                {
                    service.spec.contracts = materialized.bindings.clone();
                }
            }
            Err(error) => {
                warn!(service = %service.name, %error, "cannot apply options chain");
                failed.insert(service.name.clone());
            }
        }
    }
    (changed, failed, creates)
}

async fn reconcile_once(
    client: &Client,
    options: &OperatorOptions,
    apply_cache: &mut ApplyCache,
    http: &reqwest::Client,
) -> Result<ReconcileStats> {
    let mut view = load_view(client, options.namespace.as_deref()).await?;
    let mut stats = ReconcileStats {
        shards: view.catalog.shards.len(),
        market_data_services: view.catalog.market_data_services.len(),
        order_systems: view.catalog.order_systems.len(),
        ledger_services: view.catalog.ledger_services.len(),
        perp_ledger_services: view.catalog.perp_ledger_services.len(),
        delivery_ledger_services: view.catalog.delivery_ledger_services.len(),
        option_ledger_services: view.catalog.option_ledger_services.len(),
        trading_terminals: view.catalog.trading_terminals.len(),
        ..ReconcileStats::default()
    };
    let mut failed_option_ledger_services = BTreeSet::new();
    let mut failed_delivery_ledger_services = BTreeSet::new();
    if !options.dry_run {
        let (chain_changed, chain_failed, chain_creates) =
            materialize_option_chains(client, &view.catalog, http).await;
        if chain_changed {
            // Retirement must see bindings/objects materialized in the same
            // reconcile, otherwise its binding patch could overwrite them.
            view = load_view(client, options.namespace.as_deref()).await?;
        }
        let retire = retire_option_chains(client, &view, http).await;
        stats.option_chain_creates = chain_creates;
        stats.option_retirements_pending = retire.pending;
        failed_option_ledger_services.extend(chain_failed);
        failed_option_ledger_services.extend(retire.failed.iter().cloned());
        let (delivery_changed, delivery_failed, delivery_creates) =
            materialize_delivery_chains(client, &view.catalog, http).await;
        stats.delivery_chain_creates = delivery_creates;
        failed_delivery_ledger_services.extend(delivery_failed);
        if retire.changed || delivery_changed {
            // The retirement pass must see the generated CRs and the
            // appended or removed bindings in this same reconcile.
            view = load_view(client, options.namespace.as_deref()).await?;
        }
        let retire_delivery = retire_delivery_contracts(client, &view, http).await;
        stats.delivery_retirements_pending = retire_delivery.pending;
        failed_delivery_ledger_services.extend(retire_delivery.failed.iter().cloned());
        if retire_delivery.changed {
            view = load_view(client, options.namespace.as_deref()).await?;
        }
    }
    if !options.dry_run {
        match recover_oom_ledger_resources(client, &view).await {
            Ok(recovered) if recovered > 0 => {
                stats.resource_recoveries = recovered;
                // Re-render from the patched CRs in the same reconcile so the
                // StatefulSet carries the raised memory limit immediately.
                view = load_view(client, options.namespace.as_deref()).await?;
            }
            Ok(_) => {}
            Err(error) => warn!(
                error = %format!("{error:#}"),
                "OOM resource recovery failed; continuing with current resources"
            ),
        }
    }
    let mut desired = BTreeMap::<WorkloadKey, Value>::new();
    let mut failed_shards = BTreeSet::new();
    let mut failed_market_data = BTreeSet::new();
    let mut failed_order_systems = BTreeSet::new();
    let mut failed_ledger_services = BTreeSet::new();
    let mut failed_perp_ledger_services = BTreeSet::new();
    let mut failed_trading_terminals = BTreeSet::new();

    for shard in view.catalog.shards.values() {
        match render_shard(&view.catalog, &shard.name, &render_options(shard, options)) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(shard = %shard.name, %error, "cannot render shard; skipping apply/prune");
                failed_shards.insert(shard.name.clone());
            }
        }
    }
    for service in view.catalog.market_data_services.values() {
        match render_market_data_service(&view.catalog, &service.name, None) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    service = %service.name,
                    error = %format!("{error:?}"),
                    "cannot render market-data service; skipping apply/prune"
                );
                failed_market_data.insert(service.name.clone());
            }
        }
    }
    for system in view.catalog.order_systems.values() {
        match render_order_system_with_live(&view.catalog, &system.name, None, &view.live_contracts)
        {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    system = %system.name,
                    error = %format!("{error:?}"),
                    "cannot render order system; skipping apply/prune"
                );
                failed_order_systems.insert(system.name.clone());
            }
        }
    }
    for service in view.catalog.ledger_services.values() {
        match render_ledger_service(&view.catalog, &service.name, None) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    service = %service.name,
                    error = %format!("{error:?}"),
                    "cannot render ledger service; skipping apply/prune"
                );
                failed_ledger_services.insert(service.name.clone());
            }
        }
    }
    for service in view.catalog.perp_ledger_services.values() {
        match render_perp_ledger_service(&view.catalog, &service.name, None) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    service = %service.name,
                    error = %format!("{error:?}"),
                    "cannot render perp ledger service; skipping apply/prune"
                );
                failed_perp_ledger_services.insert(service.name.clone());
            }
        }
    }
    for service in view.catalog.delivery_ledger_services.values() {
        match render_delivery_ledger_service_with_live(
            &view.catalog,
            &service.name,
            None,
            &view.live_contracts,
        ) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    service = %service.name,
                    error = %format!("{error:?}"),
                    "cannot render delivery ledger service; skipping apply/prune"
                );
                failed_delivery_ledger_services.insert(service.name.clone());
            }
        }
    }
    for service in view.catalog.option_ledger_services.values() {
        if failed_option_ledger_services.contains(&service.name) {
            continue;
        }
        match render_option_ledger_service_with_live(
            &view.catalog,
            &service.name,
            None,
            &view.live_contracts,
        ) {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    service = %service.name,
                    error = %format!("{error:?}"),
                    "cannot render option ledger service; skipping apply/prune"
                );
                failed_option_ledger_services.insert(service.name.clone());
            }
        }
    }
    for terminal in view.catalog.trading_terminals.values() {
        match render_trading_terminal(&view.catalog, &terminal.name, "") {
            Ok(objects) => {
                for object in objects.into_iter().filter(|object| !object.is_null()) {
                    let key = workload_key(&object)?;
                    desired.insert(key, object);
                }
            }
            Err(error) => {
                warn!(
                    terminal = %terminal.name,
                    error = %format!("{error:?}"),
                    "cannot render trading terminal; skipping apply/prune"
                );
                failed_trading_terminals.insert(terminal.name.clone());
            }
        }
    }
    stats.desired_objects = desired.len();
    let capacity_blocks = if options.dry_run {
        BTreeMap::new()
    } else {
        capacity_preflight(client, &desired, &view.catalog).await?
    };
    stats.capacity_blocks = capacity_blocks.len();

    if !options.dry_run {
        let full_apply = apply_cache.full_due();
        for (key, object) in &desired {
            if key.kind == WorkloadKind::StatefulSet && capacity_blocks.contains_key(&key.name) {
                continue;
            }
            let hash = object_hash(object);
            if !full_apply && apply_cache.matches(key, &hash) {
                continue;
            }
            apply_object(client, key, object).await?;
            apply_cache.record(key, hash);
            stats.applied += 1;
        }
        if full_apply {
            apply_cache.last_full = Some(Instant::now());
        }
        // Workload objects are labelled with the rendered workload name, which
        // can differ from the catalog name after a `spec.workloadName` rename.
        let failed_workloads: BTreeSet<String> = failed_shards
            .iter()
            .filter_map(|name| view.catalog.shards.get(name))
            .map(|shard| shard.workload_name().to_string())
            .collect();
        stats.pruned = prune_objects(
            client,
            &desired,
            &failed_workloads,
            &failed_market_data,
            &failed_order_systems,
            &failed_ledger_services,
            &failed_perp_ledger_services,
            &failed_delivery_ledger_services,
            &failed_option_ledger_services,
            &failed_trading_terminals,
            options.namespace.as_deref(),
        )
        .await?;
        apply_cache.retain_desired(&desired);
        stats.pvc_labels = label_shard_pvcs(client, &view).await?;
        let (marks, deletes) = reconcile_retention(client, &view, options).await?;
        stats.retention_marks = marks;
        stats.retention_deletes = deletes;
    } else {
        info!(
            desired = stats.desired_objects,
            "dry-run: skipping workload apply/prune"
        );
    }

    let observations = observe_catalog(&view.catalog, options, http).await;
    let market_data_observations = observe_market_data(client, &view.catalog, options, http).await;
    let order_system_statuses = observe_order_systems(client, &view.catalog).await;
    let ledger_observations = observe_ledger_services(client, &view.catalog, http).await;
    let perp_ledger_observations = observe_perp_ledger_services(client, &view.catalog).await;
    let delivery_ledger_observations =
        observe_delivery_ledger_services(client, &view.catalog, http).await;
    let option_ledger_observations =
        observe_option_ledger_services(client, &view.catalog, http).await;
    let trading_terminal_statuses = observe_trading_terminals(client, &view.catalog).await;
    stats.trading_terminal_statuses = trading_terminal_statuses.len();
    if !options.dry_run {
        let actions = actuate_catalog(&view.catalog, &observations, options, http).await;
        stats.bootstraps = actions.bootstraps;
        stats.membership_changes = actions.membership_changes;
        stats.config_writes = actions.config_writes;
        stats.action_failures = actions.failures;
        stats.migration_actions = execute_migrations(
            client,
            &view,
            &observations,
            &market_data_observations,
            options,
            http,
        )
        .await?;
        let rollout = rollout_shards(client, &view.catalog, &observations, http).await?;
        stats.rollouts = rollout.actions;
        stats.ledger_rollouts =
            rollout_ledger_services(client, &view.catalog, &ledger_observations).await?;
        stats.perp_ledger_rollouts = rollout_perp_ledger_services(client, &view.catalog).await?;
        stats.delivery_ledger_rollouts =
            rollout_delivery_ledger_services(client, &view.catalog).await?;
        stats.option_ledger_rollouts =
            rollout_option_ledger_services(client, &view.catalog).await?;
        stats.status_writes = write_statuses(
            client,
            &view,
            &observations,
            &rollout.release_blocks,
            &capacity_blocks,
        )
        .await?;
        stats.status_writes += write_market_data_statuses(
            client,
            &view,
            &market_data_observations,
            &failed_market_data,
        )
        .await?;
        stats.status_writes += write_order_system_statuses(
            client,
            &view,
            &order_system_statuses,
            &failed_order_systems,
        )
        .await?;
        stats.status_writes += write_ledger_service_statuses(
            client,
            &view,
            &ledger_observations,
            &failed_ledger_services,
        )
        .await?;
        stats.status_writes += write_perp_ledger_service_statuses(
            client,
            &view,
            &perp_ledger_observations,
            &failed_perp_ledger_services,
        )
        .await?;
        stats.status_writes += write_delivery_ledger_service_statuses(
            client,
            &view,
            &delivery_ledger_observations,
            &failed_delivery_ledger_services,
        )
        .await?;
        stats.status_writes += write_option_ledger_service_statuses(
            client,
            &view,
            &option_ledger_observations,
            &observations,
            &failed_option_ledger_services,
        )
        .await?;
        stats.status_writes +=
            write_option_reference_statuses(client, &view, &option_ledger_observations).await?;
        match project_live_contracts(
            client,
            &view,
            &observations,
            &market_data_observations,
            &option_ledger_observations,
            &delivery_ledger_observations,
        )
        .await
        {
            Ok(contracts) => stats.live_contracts = contracts,
            // The read model must not block the desired-state reconcile.
            Err(error) => warn!(
                error = %format!("{error:#}"),
                "cannot project live contracts"
            ),
        }
        stats.status_writes += write_trading_terminal_statuses(
            client,
            &view,
            &trading_terminal_statuses,
            &failed_trading_terminals,
        )
        .await?;
        label_leaders(client, &view.catalog, &observations).await?;
    } else {
        info!(
            deployments = observations.len(),
            market_data = market_data_observations.len(),
            order_systems = order_system_statuses.len(),
            ledger_services = ledger_observations.len(),
            perp_ledger_services = perp_ledger_observations.len(),
            delivery_ledger_services = delivery_ledger_observations.len(),
            trading_terminals = trading_terminal_statuses.len(),
            "dry-run: skipping status writes, leader labels and bootstrap/config actions"
        );
    }
    Ok(stats)
}

/// Project the operator-written `LiveContract` read model (#53a).
///
/// Only changed documents are written. Specs are stable; a phase/readiness
/// change bumps `status.revision`, and the status subresource is patched
/// separately from the spec.
async fn project_live_contracts(
    client: &Client,
    view: &CrdView,
    observations: &Observations,
    market_data: &BTreeMap<String, MarketDataObservation>,
    option_ledger: &BTreeMap<String, OptionLedgerObservation>,
    delivery_ledger: &BTreeMap<String, PerpLedgerObservation>,
) -> Result<usize> {
    let now_ms = crate::store::now_epoch().saturating_mul(1_000);
    let projection = crate::billboard::project_with_current(
        &view.catalog,
        observations,
        market_data,
        option_ledger,
        delivery_ledger,
        &view.live_contracts,
        now_ms,
    );
    let mut writes = 0;
    for update in projection.updates {
        let namespace = namespace_or_default(&update.contract.namespace);
        let api = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            namespace,
            &CrdKind::LiveContract.api_resource(),
        );
        if update.created {
            ensure_leader()?;
            api.create(
                &PostParams::default(),
                &crd::live_contract_object(&update.contract, namespace),
            )
            .await
            .with_context(|| format!("create LiveContract {namespace}/{}", update.contract.name))?;
        } else if update.spec_changed {
            ensure_leader()?;
            api.patch(
                &update.contract.name,
                &PatchParams::default(),
                &Patch::Merge(json!({ "spec": update.contract.spec })),
            )
            .await
            .with_context(|| format!("patch LiveContract {} spec", update.contract.name))?;
        }
        // CRD status is a subresource; write it explicitly even after create.
        ensure_leader()?;
        api.patch_status(
            &update.contract.name,
            &PatchParams::default(),
            &Patch::Merge(json!({ "status": update.contract.status })),
        )
        .await
        .with_context(|| format!("patch LiveContract {} status", update.contract.name))?;
        writes += 1;
    }
    writes += prune_live_contracts(client, view, &projection.current, now_ms).await?;
    Ok(writes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TombstoneAction {
    Delete,
    Keep,
    Mark,
}

/// Pure prune decision for an orphaned read model. A missing tombstone is
/// added first, an active tombstone is kept, and an elapsed one is deleted.
fn tombstone_action(status: &crate::model::LiveContractStatus, now_ms: u64) -> TombstoneAction {
    match &status.tombstone {
        Some(tombstone)
            if tombstone.retention_until_ms != 0 && tombstone.retention_until_ms <= now_ms =>
        {
            TombstoneAction::Delete
        }
        Some(_) => TombstoneAction::Keep,
        None => TombstoneAction::Mark,
    }
}

/// Tombstone and later delete read models whose source contract is gone.
/// Settlement/tombstone facts are preserved in the object until retention
/// elapses; the ledger history is never touched (#53d).
async fn prune_live_contracts(
    client: &Client,
    view: &CrdView,
    current: &std::collections::BTreeSet<String>,
    now_ms: u64,
) -> Result<usize> {
    let mut writes = 0;
    for (name, contract) in &view.live_contracts {
        if current.contains(name) {
            continue;
        }
        let namespace = namespace_or_default(&contract.namespace);
        let api = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            namespace,
            &CrdKind::LiveContract.api_resource(),
        );
        match tombstone_action(&contract.status, now_ms) {
            TombstoneAction::Delete => {
                ensure_leader()?;
                match api.delete(name, &DeleteParams::default()).await {
                    Ok(_) => writes += 1,
                    Err(kube::Error::Api(error)) if error.code == 404 => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("delete LiveContract {namespace}/{name}"));
                    }
                }
                continue;
            }
            TombstoneAction::Keep => continue,
            TombstoneAction::Mark => {}
        }
        // A source contract can disappear without ever reaching `Delisted`
        // (manual deletion or an adoption bug). Keep a tombstone for the
        // fallback retention window instead of silently losing the record.
        let mut status = contract.status.clone();
        status.tombstone = Some(LiveContractTombstone {
            retired_at_ms: now_ms,
            retention_until_ms: now_ms
                .saturating_add(crate::billboard::DEFAULT_TOMBSTONE_RETENTION_MS),
            reason: "source contract removed".to_string(),
        });
        status.revision = status.revision.saturating_add(1);
        status.observed_revision = status.revision;
        status.updated_at_ms = now_ms;
        ensure_leader()?;
        api.patch_status(
            name,
            &PatchParams::default(),
            &Patch::Merge(json!({ "status": status })),
        )
        .await
        .with_context(|| format!("tombstone LiveContract {namespace}/{name}"))?;
        writes += 1;
    }
    Ok(writes)
}

async fn apply_object(client: &Client, key: &WorkloadKey, object: &Value) -> Result<()> {
    let api = Api::<DynamicObject>::namespaced_with(
        client.clone(),
        &key.namespace,
        &key.kind.api_resource(),
    );
    let params = PatchParams::apply(FIELD_MANAGER).force();
    ensure_leader()?;
    match api.patch(&key.name, &params, &Patch::Apply(object)).await {
        Ok(_) => Ok(()),
        Err(error) if key.kind == WorkloadKind::StatefulSet && is_validation_error(&error) => {
            // A fleet adopted from `kubectl apply` can leave list entries (containers, ports,
            // env) co-owned by `kubectl-client-side-apply`. Removing a container with SSA then
            // strips the operator-owned fields but leaves a partial item behind, so the API
            // rejects the pod template (for example "containers[0].image: Required value").
            // Merge patch replaces arrays as a whole and migrates the StatefulSet cleanly.
            warn!(
                kind = ?key.kind,
                namespace = %key.namespace,
                name = %key.name,
                error = %format!("{error:#}"),
                "server-side apply failed; retrying StatefulSet with a merge patch"
            );
            let params = PatchParams::default();
            ensure_leader()?;
            api.patch(&key.name, &params, &Patch::Merge(object))
                .await
                .with_context(|| {
                    format!(
                        "merge patch {:?} {}/{} after server-side apply failed: {error:#}",
                        key.kind, key.namespace, key.name
                    )
                })?;
            Ok(())
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "server-side apply {:?} {}/{}",
                key.kind, key.namespace, key.name
            )
        }),
    }
}

fn is_validation_error(error: &kube::Error) -> bool {
    matches!(error, kube::Error::Api(response) if response.code == 422)
}

#[allow(clippy::too_many_arguments)]
async fn prune_objects(
    client: &Client,
    desired: &BTreeMap<WorkloadKey, Value>,
    failed_workloads: &BTreeSet<String>,
    failed_market_data: &BTreeSet<String>,
    failed_order_systems: &BTreeSet<String>,
    failed_ledger_services: &BTreeSet<String>,
    failed_perp_ledger_services: &BTreeSet<String>,
    failed_delivery_ledger_services: &BTreeSet<String>,
    failed_option_ledger_services: &BTreeSet<String>,
    failed_trading_terminals: &BTreeSet<String>,
    namespace: Option<&str>,
) -> Result<usize> {
    let mut pruned = 0;
    for kind in WorkloadKind::ALL {
        // Shard data PVCs share the operator's managed-by label but are owned
        // by shard retention, not workload pruning. Only market-data spool
        // claims carry MARKET_DATA_LABEL and may be pruned as workloads.
        let selector = if kind == WorkloadKind::PersistentVolumeClaim {
            format!("app.kubernetes.io/managed-by={MANAGED_BY},{MARKET_DATA_LABEL}")
        } else {
            format!("app.kubernetes.io/managed-by={MANAGED_BY}")
        };
        let list_api = match namespace {
            Some(namespace) => Api::<DynamicObject>::namespaced_with(
                client.clone(),
                namespace,
                &kind.api_resource(),
            ),
            None => Api::<DynamicObject>::all_with(client.clone(), &kind.api_resource()),
        };
        let list = list_api
            .list(&ListParams::default().labels(&selector))
            .await
            .with_context(|| format!("list managed {:?}", kind))?;
        for object in list.items {
            let Some(name) = object.metadata.name.clone() else {
                continue;
            };
            let Some(namespace) = object.metadata.namespace.clone() else {
                continue;
            };
            if kind == WorkloadKind::PersistentVolumeClaim {
                let labels = object.metadata.labels.as_ref();
                let spool = labels
                    .and_then(|labels| labels.get(MARKET_DATA_LABEL))
                    .is_some_and(|service| !service.is_empty());
                let shard = labels
                    .and_then(|labels| labels.get("matching.io/shard"))
                    .is_some();
                if !spool || shard {
                    continue;
                }
            }
            let key = WorkloadKey {
                kind,
                namespace: namespace.clone(),
                name: name.clone(),
            };
            if desired.contains_key(&key) {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get("matching.io/shard"))
                .is_some_and(|shard| failed_workloads.contains(shard))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(MARKET_DATA_LABEL))
                .is_some_and(|service| failed_market_data.contains(service))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(ORDER_SYSTEM_LABEL))
                .is_some_and(|system| failed_order_systems.contains(system))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(LEDGER_SERVICE_LABEL))
                .is_some_and(|service| failed_ledger_services.contains(service))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(PERP_LEDGER_SERVICE_LABEL))
                .is_some_and(|service| failed_perp_ledger_services.contains(service))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(DELIVERY_LEDGER_SERVICE_LABEL))
                .is_some_and(|service| failed_delivery_ledger_services.contains(service))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(OPTION_LEDGER_SERVICE_LABEL))
                .is_some_and(|service| failed_option_ledger_services.contains(service))
            {
                continue;
            }
            if object
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(TRADING_TERMINAL_LABEL))
                .is_some_and(|terminal| failed_trading_terminals.contains(terminal))
            {
                continue;
            }
            let namespaced = Api::<DynamicObject>::namespaced_with(
                client.clone(),
                &namespace,
                &kind.api_resource(),
            );
            ensure_leader()?;
            match namespaced.delete(&name, &DeleteParams::default()).await {
                Ok(_) => {
                    info!(?kind, namespace, name, "pruned managed object");
                    pruned += 1;
                }
                Err(kube::Error::Api(error)) if error.code == 404 => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("delete managed {:?} {namespace}/{name}", kind));
                }
            }
        }
    }
    Ok(pruned)
}

#[derive(Debug, Clone, Default)]
pub struct PodObservation {
    pub pod: u8,
    /// Raft node ID reported by `/health`; defaults to the pod ordinal when absent.
    pub raft_id: Option<u64>,
    pub healthy: bool,
    pub ready: bool,
    pub is_leader: bool,
    pub leader_id: Option<u64>,
    pub applied_index: Option<u64>,
    pub last_log_index: Option<u64>,
    pub voters: Vec<u64>,
    pub learners: Vec<u64>,
    pub symbol_config: Option<Value>,
    pub config_locked: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DeploymentObservation {
    pub pods: Vec<PodObservation>,
    pub leader_pod: Option<u8>,
    pub leader_pod_name: Option<String>,
    pub leader_addr: Option<String>,
    pub ready: bool,
    pub phase: Phase,
    pub applied_index: Option<u64>,
    pub lag: Option<u64>,
    pub voters: Vec<u64>,
    pub learners: Vec<u64>,
    pub configured: bool,
    pub config_locked: bool,
}

pub type Observations = BTreeMap<String, DeploymentObservation>;

#[derive(Debug, Deserialize)]
struct HealthProbe {
    #[serde(default)]
    healthy: bool,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    node_id: Option<u64>,
    #[serde(default)]
    leadership: LeadershipProbe,
    #[serde(default)]
    storage: StorageProbe,
}

#[derive(Debug, Default, Deserialize)]
struct LeadershipProbe {
    #[serde(default)]
    leader_id: Option<u64>,
    #[serde(default)]
    is_leader: bool,
}

#[derive(Debug, Default, Deserialize)]
struct StorageProbe {
    #[serde(default)]
    wal: Option<WalProbe>,
    #[serde(default)]
    state_machine: Option<StateMachineProbe>,
}

#[derive(Debug, Default, Deserialize)]
struct WalProbe {
    #[serde(default)]
    last_log_id: Option<LogIdProbe>,
}

#[derive(Debug, Default, Deserialize)]
struct StateMachineProbe {
    #[serde(default)]
    last_applied: Option<LogIdProbe>,
}

#[derive(Debug, Default, Deserialize)]
struct LogIdProbe {
    #[serde(default)]
    index: u64,
}

/// Maximum number of pod probes in flight across the whole catalog.
const CATALOG_PROBE_CONCURRENCY: usize = 32;
/// Total wall-clock budget for one catalog-wide probe pass. Probes still
/// outstanding at the deadline are dropped and their deployments fall back to
/// the unready/Pending shape until the next reconcile.
const CATALOG_OBSERVATION_BUDGET: Duration = Duration::from_secs(10);

/// Runs independent probe futures with one catalog-wide concurrency bound and
/// a total time budget. Results completed before the deadline are retained so
/// one black-holed endpoint cannot serialize or stall the rest of the catalog.
async fn collect_probes<F, T>(
    probes: Vec<F>,
    concurrency: usize,
    budget: Duration,
) -> (Vec<T>, bool)
where
    F: std::future::Future<Output = T>,
{
    let mut stream = futures::stream::iter(probes).buffer_unordered(concurrency.max(1));
    let deadline = tokio::time::Instant::now() + budget;
    let mut results = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(value)) => results.push(value),
            Ok(None) => return (results, false),
            Err(_) => return (results, true),
        }
    }
}

async fn observe_catalog(
    catalog: &Catalog,
    options: &OperatorOptions,
    http: &reqwest::Client,
) -> Observations {
    observe_catalog_with_budget(catalog, options, http, CATALOG_OBSERVATION_BUDGET).await
}

async fn observe_catalog_with_budget(
    catalog: &Catalog,
    options: &OperatorOptions,
    http: &reqwest::Client,
    budget: Duration,
) -> Observations {
    struct Target<'a> {
        shard: &'a SymbolShard,
        deployment: &'a SymbolDeployment,
        desired_config: Option<Value>,
    }

    let mut observations = BTreeMap::new();
    let mut targets = Vec::new();
    let mut probes = Vec::new();
    for shard in catalog.shards.values() {
        for deployment in catalog.shard_deployments(&shard.name) {
            if deployment.spec.desired_state == DeploymentState::Disabled {
                observations.insert(
                    deployment.name.clone(),
                    DeploymentObservation {
                        phase: Phase::Disabled,
                        ..DeploymentObservation::default()
                    },
                );
                continue;
            }
            let desired_config = catalog
                .symbols
                .get(&deployment.spec.symbol_ref)
                .map(desired_symbol_config);
            targets.push(Target {
                shard,
                deployment,
                desired_config,
            });
            for pod in 0..shard.spec.replicas {
                let http = http.clone();
                let shard = shard.clone();
                let deployment = deployment.clone();
                let deployment_name = deployment.name.clone();
                let timeout = options.observe_timeout;
                probes.push(async move {
                    let observation = observe_pod(&http, &shard, &deployment, pod, timeout).await;
                    (deployment_name, observation)
                });
            }
        }
    }
    let total = probes.len();
    let (results, timed_out) = collect_probes(probes, CATALOG_PROBE_CONCURRENCY, budget).await;
    let mut pods_by_deployment: BTreeMap<String, Vec<PodObservation>> = BTreeMap::new();
    for (deployment, observation) in results {
        pods_by_deployment
            .entry(deployment)
            .or_default()
            .push(observation);
    }
    if timed_out {
        let completed: usize = pods_by_deployment.values().map(Vec::len).sum();
        warn!(
            probes = total,
            completed,
            budget_ms = budget.as_millis() as u64,
            "catalog observation budget exhausted; continuing with partial probe results"
        );
    }
    for target in targets {
        let pods = pods_by_deployment
            .remove(&target.deployment.name)
            .unwrap_or_default();
        observations.insert(
            target.deployment.name.clone(),
            deployment_observation(
                target.shard,
                target.deployment,
                pods,
                target.desired_config.as_ref(),
            ),
        );
    }
    observations
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Coarse last-frame age so an idle service does not rewrite CR status every reconcile.
fn quantize_frame_age(age_ms: u64) -> u64 {
    match age_ms {
        0..=999 => 0,
        1_000..=4_999 => 1_000,
        5_000..=29_999 => 5_000,
        30_000..=59_999 => 30_000,
        _ => 60_000,
    }
}

#[derive(Default)]
struct MarketDataPodProbe {
    ready: Option<Value>,
    metrics: Option<Value>,
}

fn aggregate_market_data_symbols(
    symbol_names: &[String],
    probes: &[MarketDataPodProbe],
    required: usize,
    now: u64,
) -> (Vec<MarketDataSymbolStatus>, Vec<String>) {
    let mut symbols = Vec::with_capacity(symbol_names.len());
    let mut not_ready = Vec::new();
    for name in symbol_names {
        let mut ready_count = 0usize;
        let mut age = 0u64;
        let mut subscribers = 0u64;
        let mut drops = 0u64;
        for probe in probes {
            let Some(ready_symbol) = probe
                .ready
                .as_ref()
                .and_then(|value| value.get("symbols"))
                .and_then(|symbols| symbols.get(name))
            else {
                continue;
            };
            let discovered = ready_symbol
                .get("discovered")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let quarantined = ready_symbol
                .get("quarantined")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || ready_symbol
                    .get("semantic_error")
                    .is_some_and(Value::is_string);
            let pod_ready = if discovered {
                ready_symbol.get("state").and_then(Value::as_str) == Some("ready") && !quarantined
            } else {
                ready_symbol
                    .get("ready")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            if pod_ready {
                ready_count += 1;
            }
            let last_ts = ready_symbol
                .get("last_ts_ms")
                .and_then(Value::as_u64)
                .or_else(|| {
                    probe
                        .metrics
                        .as_ref()
                        .and_then(|value| value.get("symbols"))
                        .and_then(|symbols| symbols.get(name))
                        .and_then(|value| value.get("last_ts_ms"))
                        .and_then(Value::as_u64)
                });
            if let Some(ts) = last_ts.filter(|ts| *ts > 0) {
                age = age.max(quantize_frame_age(now.saturating_sub(ts)));
            }
            subscribers += probe
                .metrics
                .as_ref()
                .and_then(|value| value.get("symbols"))
                .and_then(|symbols| symbols.get(name))
                .and_then(|value| value.get("subscribers"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            drops += probe
                .metrics
                .as_ref()
                .and_then(|value| value.get("gaps"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
        }
        let ready = required > 0 && ready_count >= required;
        if !ready {
            not_ready.push(format!("{name} ({ready_count}/{required})"));
        }
        symbols.push(MarketDataSymbolStatus {
            name: name.clone(),
            ready,
            feed_lag: age,
            last_frame_age_ms: age,
            subscribers,
            drops,
        });
    }
    (symbols, not_ready)
}

async fn observe_market_data(
    client: &Client,
    catalog: &Catalog,
    options: &OperatorOptions,
    http: &reqwest::Client,
) -> BTreeMap<String, MarketDataObservation> {
    let mut observations = BTreeMap::new();
    for service in catalog.market_data_services.values() {
        let namespace = namespace_or_default(&service.namespace);
        let mut observation = MarketDataObservation {
            service: service.name.clone(),
            cell: service.spec.cell.clone(),
            paused: service.spec.paused,
            ..MarketDataObservation::default()
        };
        let deployment_api = Api::<Deployment>::namespaced(client.clone(), namespace);
        match deployment_api.get(&service.name).await {
            Ok(deployment) => {
                observation.deployment_exists = true;
                if let Some(status) = deployment.status {
                    observation.replicas = status.replicas.unwrap_or(0).max(0) as u16;
                    observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
                    observation.updated_replicas =
                        status.updated_replicas.unwrap_or(0).max(0) as u16;
                    observation.available = status.conditions.as_ref().is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition.type_.as_deref() == Some("Available")
                                && condition.status.as_deref() == Some("True")
                        })
                    });
                }
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {
                observation.message = "Deployment has not been created yet".to_string();
                observations.insert(service.name.clone(), observation);
                continue;
            }
            Err(error) => {
                observation.error = Some(format!(
                    "get Deployment {namespace}/{}: {error}",
                    service.name
                ));
                observations.insert(service.name.clone(), observation);
                continue;
            }
        }

        let pod_api = Api::<Pod>::namespaced(client.clone(), namespace);
        let selector = format!("{MARKET_DATA_LABEL}={}", service.name);
        let running = match pod_api.list(&ListParams::default().labels(&selector)).await {
            Ok(list) => list
                .items
                .into_iter()
                .filter(|pod| {
                    pod.status
                        .as_ref()
                        .and_then(|status| status.pod_ip.as_ref())
                        .is_some()
                        && pod
                            .status
                            .as_ref()
                            .and_then(|status| status.phase.as_deref())
                            == Some("Running")
                })
                .collect::<Vec<_>>(),
            Err(error) => {
                observation.error = Some(format!("list market-data pods in {namespace}: {error}"));
                observations.insert(service.name.clone(), observation);
                continue;
            }
        };
        if running.is_empty() {
            observation.message = "no running market-data pod".to_string();
            observations.insert(service.name.clone(), observation);
            continue;
        }
        let ready_pod = running.iter().find(|pod| {
            pod.status
                .as_ref()
                .and_then(|status| status.conditions.as_ref())
                .is_some_and(|conditions| {
                    conditions
                        .iter()
                        .any(|condition| condition.type_ == "Ready" && condition.status == "True")
                })
        });
        // A not-ready pod is still the best diagnostic source for the release
        // fields; probes below cover every running replica.
        let representative = ready_pod.unwrap_or(&running[0]);
        observation.image = representative
            .spec
            .as_ref()
            .and_then(|spec| spec.containers.first())
            .and_then(|container| container.image.clone())
            .unwrap_or_default();
        let annotations = representative.metadata.annotations.as_ref();
        let wire = annotations
            .and_then(|annotations| annotations.get(RELEASE_WIRE_ANNOTATION))
            .and_then(|value| value.parse::<u16>().ok());
        let snapshot = annotations
            .and_then(|annotations| annotations.get(RELEASE_SNAPSHOT_ANNOTATION))
            .and_then(|value| value.parse::<u16>().ok());
        observation.release = if wire.is_some() || snapshot.is_some() {
            let current = Release::default();
            Some(Release {
                wire_version: wire.unwrap_or(current.wire_version),
                snapshot_version: snapshot.unwrap_or(current.snapshot_version),
                mixed_version_safe: false,
            })
        } else {
            None
        };

        let port = service.spec.websocket.port;
        let probes = join_all(running.iter().map(|pod| {
            let ip = pod
                .status
                .as_ref()
                .and_then(|status| status.pod_ip.as_ref())
                .cloned()
                .unwrap_or_default();
            let http = http.clone();
            async move {
                let ready = fetch_json(
                    &http,
                    &format!("http://{ip}:{port}/ready"),
                    options.observe_timeout,
                )
                .await;
                let metrics = fetch_json(
                    &http,
                    &format!("http://{ip}:{port}/metrics"),
                    options.observe_timeout,
                )
                .await;
                MarketDataPodProbe { ready, metrics }
            }
        }))
        .await;
        let unreachable = probes.iter().filter(|probe| probe.ready.is_none()).count();

        let now = now_ms();
        // A stopped symbol has left the feed; probing it would keep the service
        // Degraded forever because it never receives frames. A discovery-only
        // service has no static symbols, so use the live `/ready` map. A
        // discovery-enabled service may still declare feed groups for the
        // engine-publisher derivation, but its live symbol set comes from the
        // registrations. Report the live `/ready` map so a newly discovered
        // spot/perp symbol is part of the feed gate (synthetic option-mark
        // symbols are not feeds and are skipped).
        let mut symbol_names = catalog.market_data_symbols(service);
        if service.spec.discovery.k8s {
            let underlying = service
                .spec
                .options_mark
                .as_ref()
                .map(|mark| mark.underlying.to_ascii_lowercase());
            let mut discovered = std::collections::BTreeSet::new();
            for probe in &probes {
                if let Some(symbols) = probe
                    .ready
                    .as_ref()
                    .and_then(|value| value.get("symbols"))
                    .and_then(Value::as_object)
                {
                    for name in symbols.keys() {
                        if !name.starts_with('!') && Some(name.to_ascii_lowercase()) != underlying {
                            discovered.insert(name.clone());
                        }
                    }
                }
            }
            symbol_names = discovered.into_iter().collect();
        }
        let replica_count = observation.replicas.max(running.len() as u16).max(1) as usize;
        let required =
            required_market_data_quorum(&service.spec.discovery.ready_quorum, replica_count);
        let (symbols, mut not_ready) =
            aggregate_market_data_symbols(&symbol_names, &probes, required, now);
        observation.symbols = symbols;
        observation.feed_ready = !observation.symbols.is_empty() && not_ready.is_empty();
        if !observation.feed_ready {
            if observation.symbols.is_empty() {
                not_ready.push("no live symbols".to_string());
            }
            if unreachable > 0 {
                not_ready.push(format!("{unreachable} pod(s) unreachable"));
            }
            observation.message = format!("feed not ready: {}", not_ready.join(", "));
        }
        observations.insert(service.name.clone(), observation);
    }
    observations
}

pub(crate) fn desired_symbol_config(symbol: &TradingSymbol) -> Value {
    json!({
        "symbol_id": symbol.spec.symbol_id,
        "base_asset": symbol.spec.base,
        "quote_asset": symbol.spec.quote,
        "price_decimals": symbol.spec.price_decimals,
        "price_tick": symbol.spec.price_tick,
        "base_lot": symbol.spec.base_lot,
        "fee_asset_policy": symbol.spec.fee_asset_policy,
        "stp": symbol.spec.stp,
    })
}

async fn fetch_json(http: &reqwest::Client, url: &str, timeout: Duration) -> Option<Value> {
    http.get(url)
        .timeout(timeout)
        .send()
        .await
        .ok()?
        .json::<Value>()
        .await
        .ok()
}

fn membership_ids(value: &Value, pointer: &str) -> Vec<u64> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

fn membership_nodes(value: &Value) -> Vec<u64> {
    value
        .pointer("/Ok/membership_config/membership/nodes")
        .and_then(Value::as_object)
        .map(|nodes| {
            nodes
                .keys()
                .filter_map(|id| id.parse::<u64>().ok())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn observe_pod(
    http: &reqwest::Client,
    shard: &SymbolShard,
    deployment: &SymbolDeployment,
    pod: u8,
    timeout: Duration,
) -> PodObservation {
    let namespace = namespace_or_default(&shard.namespace);
    let workload = shard.workload_name();
    let base = format!(
        "http://{workload}-{pod}.{workload}-headless.{namespace}.svc.cluster.local:{}",
        deployment.spec.placement.http_port
    );
    observe_pod_base(http, &base, pod, timeout).await
}

async fn observe_pod_base(
    http: &reqwest::Client,
    base: &str,
    pod: u8,
    timeout: Duration,
) -> PodObservation {
    let health_url = format!("{base}/health");
    let metrics_url = format!("{base}/metrics");
    let pretrade_url = format!("{base}/pretrade/status");
    let (health, metrics, pretrade) = tokio::join!(
        fetch_json(http, &health_url, timeout),
        fetch_json(http, &metrics_url, timeout),
        fetch_json(http, &pretrade_url, timeout),
    );
    let Some(health) = health else {
        return PodObservation {
            pod,
            error: Some(format!("{base}/health unavailable")),
            ..PodObservation::default()
        };
    };
    let probe: HealthProbe = match serde_json::from_value(health) {
        Ok(probe) => probe,
        Err(error) => {
            return PodObservation {
                pod,
                error: Some(format!("decode /health: {error}")),
                ..PodObservation::default()
            };
        }
    };
    let voters = metrics
        .as_ref()
        .map(|value| membership_ids(value, "/Ok/membership_config/membership/configs/0"))
        .unwrap_or_default();
    let nodes = metrics.as_ref().map(membership_nodes).unwrap_or_default();
    let learners: Vec<u64> = nodes
        .into_iter()
        .filter(|id| !voters.contains(id))
        .collect();
    let symbol_config = pretrade
        .as_ref()
        .and_then(|value| value.get("symbol_config").cloned());
    let config_locked = pretrade
        .as_ref()
        .and_then(|value| value.get("symbol_locked"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    PodObservation {
        pod,
        raft_id: probe.node_id.or(Some(u64::from(pod))),
        healthy: probe.healthy,
        ready: probe.healthy && probe.ready,
        is_leader: probe.leadership.is_leader,
        leader_id: probe.leadership.leader_id,
        applied_index: probe
            .storage
            .state_machine
            .and_then(|state| state.last_applied)
            .map(|log| log.index),
        last_log_index: probe
            .storage
            .wal
            .and_then(|wal| wal.last_log_id)
            .map(|log| log.index),
        voters,
        learners,
        symbol_config,
        config_locked,
        error: None,
    }
}

pub fn deployment_observation(
    shard: &SymbolShard,
    deployment: &SymbolDeployment,
    mut pods: Vec<PodObservation>,
    desired_config: Option<&Value>,
) -> DeploymentObservation {
    pods.sort_by_key(|pod| pod.pod);
    let leader_pod = pods
        .iter()
        .find(|pod| pod.is_leader)
        .map(|pod| pod.pod)
        .or_else(|| {
            pods.iter()
                .find(|pod| pod.leader_id == pod.raft_id.or(Some(u64::from(pod.pod))))
                .map(|pod| pod.pod)
        });
    let leader = leader_pod.and_then(|leader| pods.iter().find(|pod| pod.pod == leader));
    let workload = shard.workload_name();
    let leader_addr = leader_pod.map(|pod| {
        format!(
            "{workload}-{pod}.{workload}-headless.{}.svc.cluster.local:{}",
            namespace_or_default(&shard.namespace),
            deployment.spec.placement.http_port
        )
    });
    let replica_count = shard.spec.replicas as usize;
    let ready =
        pods.len() == replica_count && pods.iter().all(|pod| pod.ready) && leader_pod.is_some();
    let phase = if deployment.spec.desired_state == DeploymentState::Disabled {
        Phase::Disabled
    } else if ready {
        Phase::Ready
    } else if pods.iter().any(|pod| pod.ready) {
        Phase::Degraded
    } else {
        Phase::Pending
    };
    let applied_index = pods.iter().filter_map(|pod| pod.applied_index).max();
    let lag = {
        let last_log = pods.iter().filter_map(|pod| pod.last_log_index).max();
        let min_applied = pods.iter().filter_map(|pod| pod.applied_index).min();
        last_log
            .zip(min_applied)
            .map(|(last, applied)| last.saturating_sub(applied))
    };
    let configured = desired_config.is_some_and(|desired| {
        leader
            .and_then(|pod| pod.symbol_config.as_ref())
            .is_some_and(|observed| observed == desired)
    });
    let config_locked =
        leader.is_some_and(|pod| pod.config_locked) || pods.iter().any(|pod| pod.config_locked);
    let voters = pods
        .iter()
        .find(|pod| !pod.voters.is_empty())
        .map(|pod| pod.voters.clone())
        .unwrap_or_default();
    let learners = pods
        .iter()
        .find(|pod| !pod.learners.is_empty())
        .map(|pod| pod.learners.clone())
        .unwrap_or_default();
    DeploymentObservation {
        pods,
        leader_pod,
        leader_pod_name: leader_pod.map(|pod| format!("{workload}-{pod}")),
        leader_addr,
        ready,
        phase,
        applied_index,
        lag,
        voters,
        learners,
        configured,
        config_locked,
    }
}

#[derive(Debug, Default)]
struct ActuationStats {
    bootstraps: usize,
    membership_changes: usize,
    config_writes: usize,
    failures: usize,
}

fn process_url(shard: &SymbolShard, deployment: &SymbolDeployment, pod: u8, path: &str) -> String {
    let workload = shard.workload_name();
    format!(
        "http://{workload}-{pod}.{workload}-headless.{}.svc.cluster.local:{}/{path}",
        namespace_or_default(&shard.namespace),
        deployment.spec.placement.http_port
    )
}

fn voter_endpoints(shard: &SymbolShard, deployment: &SymbolDeployment) -> Vec<(u64, String)> {
    let offset = deployment.spec.raft_id_offset;
    let workload = shard.workload_name();
    (0..shard.spec.replicas)
        .map(|pod| {
            (
                offset.saturating_add(u64::from(pod)),
                format!(
                    "{workload}-{pod}.{workload}-headless.{}.svc.cluster.local:{}",
                    namespace_or_default(&shard.namespace),
                    deployment.spec.placement.http_port
                ),
            )
        })
        .collect()
}

async fn post_json(
    http: &reqwest::Client,
    url: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value> {
    post_json_with_header(http, url, body, timeout, None).await
}

async fn post_json_with_header(
    http: &reqwest::Client,
    url: &str,
    body: &Value,
    timeout: Duration,
    header: Option<(&str, &str)>,
) -> Result<Value> {
    let mut request = http.post(url).timeout(timeout).json(body);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    ensure_leader()?;
    let response = request
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() || value.get("Err").is_some() {
        bail!("POST {url} returned {status}: {value}");
    }
    Ok(value)
}

fn shard_actuation_allowed(shard: &crate::model::SymbolShard) -> bool {
    !shard.spec.paused
}

async fn actuate_catalog(
    catalog: &Catalog,
    observations: &Observations,
    options: &OperatorOptions,
    http: &reqwest::Client,
) -> ActuationStats {
    let mut stats = ActuationStats::default();
    for shard in catalog.shards.values() {
        if !shard_actuation_allowed(shard) {
            // A paused shard suppresses membership/image mutations. Skipping
            // it here also prevents empty/zero-replica paused shards from
            // retrying /init against pods that do not exist.
            continue;
        }
        for deployment in catalog.shard_deployments(&shard.name) {
            if deployment.spec.desired_state != DeploymentState::Active {
                continue;
            }
            let Some(observation) = observations.get(&deployment.name) else {
                continue;
            };
            if observation.pods.len() != shard.spec.replicas as usize
                || !observation.pods.iter().all(|pod| pod.healthy)
            {
                continue;
            }
            // An initialised source in an in-flight migration must not be re-actuated:
            // the migration controller temporarily moves its voter set to the target.
            // Before the source has voters/configuration, still allow /init and
            // ConfigureSymbol so a shadow can be created concurrently.
            if migration_source(catalog, deployment)
                && (!observation.voters.is_empty() || !observation.learners.is_empty())
                && observation.configured
            {
                continue;
            }
            let offset = deployment.spec.raft_id_offset;
            let desired: BTreeSet<u64> = (0..shard.spec.replicas)
                .map(|pod| offset.saturating_add(u64::from(pod)))
                .collect();
            let voters: BTreeSet<u64> = observation.voters.iter().copied().collect();
            let learners: BTreeSet<u64> = observation.learners.iter().copied().collect();
            let known: BTreeSet<u64> = voters.union(&learners).copied().collect();

            if voters.is_empty() && known.is_empty() {
                let endpoints = voter_endpoints(shard, deployment);
                match post_json(
                    http,
                    &process_url(shard, deployment, 0, "init"),
                    &json!(endpoints),
                    options.observe_timeout,
                )
                .await
                {
                    Ok(_) => {
                        stats.bootstraps += 1;
                        info!(shard = %shard.name, deployment = %deployment.name, "bootstrapped Raft group");
                    }
                    Err(error) => {
                        stats.failures += 1;
                        warn!(shard = %shard.name, deployment = %deployment.name, %error, "bootstrap failed");
                    }
                }
                continue;
            }

            if voters != desired {
                let Some(leader) = observation.leader_pod else {
                    continue;
                };
                let missing_known: Vec<u64> = desired.difference(&known).copied().collect();
                if !missing_known.is_empty() {
                    for id in missing_known {
                        let address = voter_endpoints(shard, deployment)
                            .into_iter()
                            .find(|(candidate, _)| *candidate == id)
                            .map(|(_, address)| address)
                            .unwrap_or_default();
                        match post_json(
                            http,
                            &process_url(shard, deployment, leader, "add-learner"),
                            &json!([id, address]),
                            options.observe_timeout,
                        )
                        .await
                        {
                            Ok(_) => {
                                stats.membership_changes += 1;
                                info!(shard = %shard.name, deployment = %deployment.name, node = id, "added learner");
                            }
                            Err(error) => {
                                stats.failures += 1;
                                warn!(shard = %shard.name, deployment = %deployment.name, node = id, %error, "add learner failed");
                            }
                        }
                    }
                    continue;
                }
                let desired_ids: Vec<u64> = desired.iter().copied().collect();
                // Do not promote a voter that is still replaying/installing a snapshot.
                // The index gap is a conservative proxy; wait until every desired pod
                // reports applied/last-log state and the slowest applied index is close
                // to the newest log index.
                let mut catch_up = Some((u64::MAX, 0u64));
                for pod in observation
                    .pods
                    .iter()
                    .filter(|pod| desired.contains(&pod.raft_id.unwrap_or(u64::from(pod.pod))))
                {
                    let (Some(applied), Some(last)) = (pod.applied_index, pod.last_log_index)
                    else {
                        catch_up = None;
                        break;
                    };
                    let Some((min_applied, max_log)) = catch_up else {
                        break;
                    };
                    catch_up = Some((min_applied.min(applied), max_log.max(last)));
                }
                match catch_up {
                    None => {
                        info!(
                            shard = %shard.name,
                            deployment = %deployment.name,
                            "waiting for membership status before changing voters"
                        );
                        continue;
                    }
                    Some((min_applied, max_log))
                        if max_log.saturating_sub(min_applied) > MEMBERSHIP_CATCH_UP_LAG =>
                    {
                        info!(
                            shard = %shard.name,
                            deployment = %deployment.name,
                            min_applied,
                            max_log,
                            "waiting for desired voters to catch up before membership change"
                        );
                        continue;
                    }
                    Some(_) => {}
                }
                match post_json(
                    http,
                    &process_url(shard, deployment, leader, "change-membership"),
                    &json!(desired_ids),
                    options.observe_timeout,
                )
                .await
                {
                    Ok(_) => {
                        stats.membership_changes += 1;
                        info!(shard = %shard.name, deployment = %deployment.name, "changed Raft membership");
                    }
                    Err(error) => {
                        stats.failures += 1;
                        warn!(shard = %shard.name, deployment = %deployment.name, %error, "change membership failed");
                    }
                }
                continue;
            }

            if observation.leader_pod.is_none() || observation.configured {
                continue;
            }
            if observation.config_locked {
                continue;
            }
            let Some(symbol) = catalog.symbols.get(&deployment.spec.symbol_ref) else {
                continue;
            };
            let body = json!({
                "ConfigureSymbol": {
                    "config": desired_symbol_config(symbol),
                }
            });
            match post_json(
                http,
                &process_url(
                    shard,
                    deployment,
                    observation.leader_pod.unwrap_or(0),
                    "write",
                ),
                &body,
                options.observe_timeout,
            )
            .await
            {
                Ok(_) => {
                    stats.config_writes += 1;
                    info!(shard = %shard.name, deployment = %deployment.name, "applied symbol configuration");
                }
                Err(error) => {
                    stats.failures += 1;
                    warn!(shard = %shard.name, deployment = %deployment.name, %error, "configure symbol failed");
                }
            }
        }
    }
    stats
}

/// Executes a single migration transition per shard/symbol per reconcile.
///
/// Forward: add the target's offset IDs as learners to the source leader, wait for catch-up,
/// change membership, then switch the route and drain the source. Reverse (`state: Rollback`):
/// add the source IDs back to the target leader, wait, change membership back, restore the route
/// and disable the target. The source PVCs are retained throughout.
async fn execute_migrations(
    client: &Client,
    view: &CrdView,
    observations: &Observations,
    market_data: &BTreeMap<String, MarketDataObservation>,
    options: &OperatorOptions,
    http: &reqwest::Client,
) -> Result<usize> {
    let mut actions = finish_cutovers(client, view, observations, market_data).await?;
    actions += rollback_migrations(client, view, observations, options, http).await?;

    for deployment in view.catalog.deployments.values() {
        if deployment.spec.desired_state != DeploymentState::Shadow {
            continue;
        }
        let Some(route) = view.catalog.routes.values().find(|route| {
            route.spec.symbol_ref == deployment.spec.symbol_ref
                && route.spec.active_deployment_ref != deployment.name
        }) else {
            continue;
        };
        if route.spec.state == RouteState::Rollback {
            continue;
        }
        let Some(source) = view
            .catalog
            .deployments
            .get(&route.spec.active_deployment_ref)
        else {
            continue;
        };
        if !matches!(
            source.spec.desired_state,
            DeploymentState::Active | DeploymentState::Draining
        ) || source.spec.shard_ref == deployment.spec.shard_ref
        {
            continue;
        }
        let (Some(source_shard), Some(target_shard)) = (
            view.catalog.shards.get(&source.spec.shard_ref),
            view.catalog.shards.get(&deployment.spec.shard_ref),
        ) else {
            continue;
        };
        if source_shard.spec.cell != target_shard.spec.cell {
            warn!(
                symbol = %route.spec.symbol_ref,
                "cross-cell migration is not supported by the Raft membership controller"
            );
            continue;
        }
        let (Some(source_obs), Some(target_obs)) = (
            observations.get(&source.name),
            observations.get(&deployment.name),
        ) else {
            continue;
        };
        if target_obs.pods.len() != target_shard.spec.replicas as usize
            || !target_obs.pods.iter().all(|pod| pod.healthy)
        {
            continue;
        }
        let source_ids = deployment_ids(source, source_shard.spec.replicas);
        let target_ids = deployment_ids(deployment, target_shard.spec.replicas);
        let source_set: BTreeSet<u64> = source_ids.iter().copied().collect();
        let target_set: BTreeSet<u64> = target_ids.iter().copied().collect();
        let source_voters: BTreeSet<u64> = source_obs.voters.iter().copied().collect();
        let target_voters: BTreeSet<u64> = target_obs.voters.iter().copied().collect();

        if target_voters == target_set && target_obs.leader_pod.is_some() {
            patch_spec(
                client,
                CrdKind::Route,
                &route.namespace,
                &route.name,
                json!({
                    "activeDeploymentRef": deployment.name,
                    "previousDeploymentRef": source.name,
                    "state": "Cutover"
                }),
            )
            .await?;
            actions += 1;
            info!(
                symbol = %route.spec.symbol_ref,
                source = %source.name,
                target = %deployment.name,
                "migration target is caught up; route moved to Cutover"
            );
            continue;
        }
        if source_voters == target_set {
            info!(
                symbol = %route.spec.symbol_ref,
                target = %deployment.name,
                "waiting for the target group to elect a leader after membership change"
            );
            continue;
        }
        if !source_voters.is_empty() && source_voters != source_set {
            warn!(
                symbol = %route.spec.symbol_ref,
                source = %source.name,
                voters = ?source_voters,
                "source membership is not the source generation; refusing automatic migration"
            );
            continue;
        }
        let Some(leader) = source_obs.leader_pod else {
            continue;
        };
        let known: BTreeSet<u64> = source_obs
            .voters
            .iter()
            .chain(source_obs.learners.iter())
            .copied()
            .collect();
        let missing: Vec<u64> = target_set.difference(&known).copied().collect();
        if !missing.is_empty() {
            let endpoints = voter_endpoints(target_shard, deployment);
            for id in missing {
                let Some((_, address)) = endpoints.iter().find(|(candidate, _)| *candidate == id)
                else {
                    continue;
                };
                match post_json(
                    http,
                    &process_url(source_shard, source, leader, "add-learner"),
                    &json!([id, address]),
                    options.observe_timeout,
                )
                .await
                {
                    Ok(_) => {
                        actions += 1;
                        info!(
                            symbol = %route.spec.symbol_ref,
                            source = %source.name,
                            target = %deployment.name,
                            node = id,
                            "added migration target as a learner"
                        );
                    }
                    Err(error) => warn!(
                        symbol = %route.spec.symbol_ref,
                        node = id,
                        %error,
                        "add migration learner failed"
                    ),
                }
            }
            continue;
        }

        let Some(symbol) = view.catalog.symbols.get(&deployment.spec.symbol_ref) else {
            continue;
        };
        let desired = desired_symbol_config(symbol);
        if !target_obs
            .pods
            .iter()
            .all(|pod| pod.symbol_config.as_ref() == Some(&desired))
        {
            info!(
                symbol = %route.spec.symbol_ref,
                target = %deployment.name,
                "waiting for the migration target to apply the symbol configuration"
            );
            continue;
        }
        let Some((min_applied, max_log)) = observed_indices(target_obs, &target_ids) else {
            continue;
        };
        if max_log.saturating_sub(min_applied) > MEMBERSHIP_CATCH_UP_LAG {
            info!(
                symbol = %route.spec.symbol_ref,
                target = %deployment.name,
                min_applied,
                max_log,
                "waiting for migration target catch-up"
            );
            continue;
        }
        match post_json(
            http,
            &process_url(source_shard, source, leader, "change-membership"),
            &json!(target_ids),
            options.observe_timeout,
        )
        .await
        {
            Ok(_) => {
                actions += 1;
                info!(
                    symbol = %route.spec.symbol_ref,
                    source = %source.name,
                    target = %deployment.name,
                    "changed membership to migration target voters"
                );
            }
            Err(error) => warn!(
                symbol = %route.spec.symbol_ref,
                target = %deployment.name,
                %error,
                "migration membership change failed"
            ),
        }
    }
    Ok(actions)
}

/// Whether every market-data service that declares `symbol` has observed a
/// ready feed for it. Services that do not declare the symbol (or are paused)
/// are not a cutover gate: there is no feed to wait for there.
fn market_data_feed_ready(
    view: &CrdView,
    market_data: &BTreeMap<String, MarketDataObservation>,
    symbol: &str,
) -> bool {
    for service in view.catalog.market_data_services.values() {
        if service.spec.paused
            || !service
                .spec
                .symbol_names()
                .iter()
                .any(|name| name == symbol)
        {
            continue;
        }
        let Some(observation) = market_data.get(&service.name) else {
            return false;
        };
        if !observation.feed_ready
            || !observation
                .symbols
                .iter()
                .any(|status| status.name == symbol && status.ready)
        {
            return false;
        }
    }
    // No declaring service means there is no feed to wait for.
    true
}

async fn finish_cutovers(
    client: &Client,
    view: &CrdView,
    observations: &Observations,
    market_data: &BTreeMap<String, MarketDataObservation>,
) -> Result<usize> {
    let mut actions = 0;
    for route in view.catalog.routes.values() {
        if route.spec.state != RouteState::Cutover {
            continue;
        }
        let Some(previous) = route.spec.previous_deployment_ref.as_deref() else {
            warn!(route = %route.name, "cutover route has no previousDeploymentRef");
            continue;
        };
        let (Some(source), Some(target)) = (
            view.catalog.deployments.get(previous),
            view.catalog
                .deployments
                .get(&route.spec.active_deployment_ref),
        ) else {
            continue;
        };
        let Some(target_obs) = observations.get(&target.name) else {
            continue;
        };
        if target_obs.leader_pod.is_none() {
            info!(target = %target.name, "waiting for the cutover target leader");
            continue;
        }
        if !market_data_feed_ready(view, market_data, &route.spec.symbol_ref) {
            info!(
                symbol = %route.spec.symbol_ref,
                "waiting for market-data feed readiness before finishing cutover"
            );
            continue;
        }
        if target.spec.desired_state != DeploymentState::Active {
            patch_spec(
                client,
                CrdKind::Deployment,
                &target.namespace,
                &target.name,
                json!({ "desiredState": "Active" }),
            )
            .await?;
            actions += 1;
        }
        if source.spec.desired_state != DeploymentState::Draining {
            patch_spec(
                client,
                CrdKind::Deployment,
                &source.namespace,
                &source.name,
                json!({ "desiredState": "Draining" }),
            )
            .await?;
            actions += 1;
        }
        patch_spec(
            client,
            CrdKind::Route,
            &route.namespace,
            &route.name,
            json!({ "state": "Active" }),
        )
        .await?;
        actions += 1;
        info!(
            symbol = %route.spec.symbol_ref,
            source = %source.name,
            target = %target.name,
            "migration cutover complete; source is draining"
        );
    }
    Ok(actions)
}

async fn rollback_migrations(
    client: &Client,
    view: &CrdView,
    observations: &Observations,
    options: &OperatorOptions,
    http: &reqwest::Client,
) -> Result<usize> {
    let mut actions = 0;
    for route in view.catalog.routes.values() {
        if route.spec.state != RouteState::Rollback {
            continue;
        }
        let Some(previous) = route.spec.previous_deployment_ref.as_deref() else {
            warn!(route = %route.name, "rollback requested without previousDeploymentRef");
            continue;
        };
        let (Some(source), Some(target)) = (
            view.catalog.deployments.get(previous),
            view.catalog
                .deployments
                .get(&route.spec.active_deployment_ref),
        ) else {
            continue;
        };
        let (Some(source_shard), Some(target_shard)) = (
            view.catalog.shards.get(&source.spec.shard_ref),
            view.catalog.shards.get(&target.spec.shard_ref),
        ) else {
            continue;
        };
        let source_ids = deployment_ids(source, source_shard.spec.replicas);
        let target_ids = deployment_ids(target, target_shard.spec.replicas);
        let source_set: BTreeSet<u64> = source_ids.iter().copied().collect();
        let target_set: BTreeSet<u64> = target_ids.iter().copied().collect();

        if source.spec.desired_state == DeploymentState::Disabled {
            patch_spec(
                client,
                CrdKind::Deployment,
                &source.namespace,
                &source.name,
                json!({
                    "desiredState": "Active"
                }),
            )
            .await?;
            actions += 1;
            info!(source = %source.name, "starting the rollback source deployment");
            continue;
        }
        let (Some(source_obs), Some(target_obs)) = (
            observations.get(&source.name),
            observations.get(&target.name),
        ) else {
            continue;
        };
        let source_voters: BTreeSet<u64> = source_obs.voters.iter().copied().collect();
        let target_voters: BTreeSet<u64> = target_obs.voters.iter().copied().collect();
        if source_voters == source_set && source_obs.leader_pod.is_some() {
            patch_spec(
                client,
                CrdKind::Route,
                &route.namespace,
                &route.name,
                json!({
                    "activeDeploymentRef": previous,
                    "previousDeploymentRef": null,
                    "state": "Active"
                }),
            )
            .await?;
            patch_spec(
                client,
                CrdKind::Deployment,
                &source.namespace,
                &source.name,
                json!({
                    "desiredState": "Active"
                }),
            )
            .await?;
            patch_spec(
                client,
                CrdKind::Deployment,
                &target.namespace,
                &target.name,
                json!({
                    "desiredState": "Disabled"
                }),
            )
            .await?;
            actions += 3;
            info!(
                symbol = %route.spec.symbol_ref,
                source = %source.name,
                target = %target.name,
                "migration rollback complete"
            );
            continue;
        }
        if target_voters == source_set {
            info!(
                symbol = %route.spec.symbol_ref,
                source = %source.name,
                "waiting for the rollback source group to elect a leader"
            );
            continue;
        }
        if !target_voters.is_empty() && target_voters != target_set {
            warn!(
                symbol = %route.spec.symbol_ref,
                target = %target.name,
                voters = ?target_voters,
                "target membership is not the target generation; refusing rollback"
            );
            continue;
        }
        let Some(leader) = target_obs.leader_pod else {
            continue;
        };
        let known: BTreeSet<u64> = target_obs
            .voters
            .iter()
            .chain(target_obs.learners.iter())
            .copied()
            .collect();
        let missing: Vec<u64> = source_set.difference(&known).copied().collect();
        if !missing.is_empty() {
            let endpoints = voter_endpoints(source_shard, source);
            for id in missing {
                let Some((_, address)) = endpoints.iter().find(|(candidate, _)| *candidate == id)
                else {
                    continue;
                };
                match post_json(
                    http,
                    &process_url(target_shard, target, leader, "add-learner"),
                    &json!([id, address]),
                    options.observe_timeout,
                )
                .await
                {
                    Ok(_) => {
                        actions += 1;
                        info!(
                            symbol = %route.spec.symbol_ref,
                            target = %target.name,
                            node = id,
                            "added rollback source as a learner"
                        );
                    }
                    Err(error) => warn!(
                        symbol = %route.spec.symbol_ref,
                        node = id,
                        %error,
                        "add rollback learner failed"
                    ),
                }
            }
            continue;
        }
        let Some((min_applied, max_log)) = observed_indices(source_obs, &source_ids) else {
            continue;
        };
        if max_log.saturating_sub(min_applied) > MEMBERSHIP_CATCH_UP_LAG {
            info!(
                symbol = %route.spec.symbol_ref,
                source = %source.name,
                min_applied,
                max_log,
                "waiting for rollback source catch-up"
            );
            continue;
        }
        match post_json(
            http,
            &process_url(target_shard, target, leader, "change-membership"),
            &json!(source_ids),
            options.observe_timeout,
        )
        .await
        {
            Ok(_) => {
                actions += 1;
                info!(
                    symbol = %route.spec.symbol_ref,
                    source = %source.name,
                    target = %target.name,
                    "changed membership back to rollback source voters"
                );
            }
            Err(error) => warn!(
                symbol = %route.spec.symbol_ref,
                %error,
                "rollback membership change failed"
            ),
        }
    }
    Ok(actions)
}

fn migration_source(catalog: &Catalog, deployment: &SymbolDeployment) -> bool {
    let previous = catalog.routes.values().any(|route| {
        route.spec.previous_deployment_ref.as_deref() == Some(deployment.name.as_str())
            && route.spec.active_deployment_ref != deployment.name
    });
    previous
        || catalog.deployments.values().any(|candidate| {
            candidate.spec.desired_state == DeploymentState::Shadow
                && candidate.spec.symbol_ref == deployment.spec.symbol_ref
                && candidate.spec.shard_ref != deployment.spec.shard_ref
        })
}

fn deployment_ids(deployment: &SymbolDeployment, replicas: u8) -> Vec<u64> {
    let offset = deployment.spec.raft_id_offset;
    (0..replicas)
        .map(|pod| offset.saturating_add(u64::from(pod)))
        .collect()
}

fn observed_indices(observation: &DeploymentObservation, ids: &[u64]) -> Option<(u64, u64)> {
    let wanted: BTreeSet<u64> = ids.iter().copied().collect();
    let mut min_applied = u64::MAX;
    let mut max_log = 0;
    let mut found = 0;
    for pod in &observation.pods {
        let id = pod.raft_id.unwrap_or(u64::from(pod.pod));
        if !wanted.contains(&id) {
            continue;
        }
        let applied = pod.applied_index?;
        let last = pod.last_log_index?;
        min_applied = min_applied.min(applied);
        max_log = max_log.max(last);
        found += 1;
    }
    (found == wanted.len()).then_some((min_applied, max_log))
}

async fn patch_spec(
    client: &Client,
    kind: CrdKind,
    namespace: &str,
    name: &str,
    spec: Value,
) -> Result<()> {
    let namespace = namespace_or_default(namespace);
    let api =
        Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &kind.api_resource());
    ensure_leader()?;
    api.patch(
        name,
        &PatchParams::default(),
        &Patch::Merge(json!({ "spec": spec })),
    )
    .await
    .with_context(|| format!("patch {:?} spec {namespace}/{name}", kind))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetentionAction {
    /// Mark the PVC for manual deletion instead of starting a timer.
    MarkManual,
    /// Start or continue the retention timer at this Unix-second deadline.
    MarkAt(u64),
    /// Still inside the window or intentionally retained.
    Keep,
    /// The window has elapsed; delete the PVC.
    Delete,
}

fn retention_action(annotation: Option<&str>, now: u64, window: u64) -> RetentionAction {
    match annotation {
        Some("manual") => RetentionAction::Keep,
        Some(value) => match value.parse::<u64>() {
            Ok(deadline) if now >= deadline => RetentionAction::Delete,
            Ok(_) => RetentionAction::Keep,
            Err(_) => RetentionAction::Keep,
        },
        None if window == 0 => RetentionAction::MarkManual,
        None => RetentionAction::MarkAt(now.saturating_add(window)),
    }
}

/// Applies the standard shard labels to PVCs created by the StatefulSet.
///
/// The PVC template deliberately carries no labels so an existing StatefulSet can be adopted
/// without an immutable `volumeClaimTemplates` update. The operator labels the PVCs after
/// creation; retention then has the durable `matching.io/shard` selector it needs.
async fn label_shard_pvcs(client: &Client, view: &CrdView) -> Result<usize> {
    let mut writes = 0;
    for shard in view.catalog.shards.values() {
        let namespace = namespace_or_default(&shard.namespace);
        let api = Api::<PersistentVolumeClaim>::namespaced(client.clone(), namespace);
        let cluster_id = view
            .catalog
            .cells
            .get(&shard.spec.cell)
            .map(|cell| cell.spec.cluster_id.clone())
            .unwrap_or_default();
        let workload = shard.workload_name();
        let desired = BTreeMap::from([
            (
                "app.kubernetes.io/name".to_string(),
                "match-engine".to_string(),
            ),
            (
                "app.kubernetes.io/instance".to_string(),
                workload.to_string(),
            ),
            (
                "app.kubernetes.io/managed-by".to_string(),
                MANAGED_BY.to_string(),
            ),
            ("matching.io/shard".to_string(), workload.to_string()),
            ("matching.io/cluster".to_string(), workload.to_string()),
            ("matching.io/cell".to_string(), shard.spec.cell.clone()),
            ("matching.io/cluster-id".to_string(), cluster_id),
            (
                "matching.io/environment".to_string(),
                shard.spec.environment.clone(),
            ),
        ]);
        for pod in 0..shard.spec.replicas {
            let name = format!("data-{workload}-{pod}");
            let pvc = match api.get(&name).await {
                Ok(pvc) => pvc,
                Err(kube::Error::Api(error)) if error.code == 404 => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("get PVC {namespace}/{name} for labeling"));
                }
            };
            let labels = pvc.metadata.labels.clone().unwrap_or_default();
            if desired
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
            {
                continue;
            }
            let patch = json!({ "metadata": { "labels": &desired } });
            ensure_leader()?;
            api.patch(&name, &PatchParams::default(), &Patch::Merge(patch))
                .await
                .with_context(|| format!("label PVC {namespace}/{name}"))?;
            writes += 1;
        }
    }
    Ok(writes)
}

/// Marks orphaned shard PVCs and deletes them after the configured retention window.
///
/// The PVC annotation is the durable retention record: deleting the `SymbolShard` CR removes the
/// only catalog pointer, but the PVCs remain labeled and carry their own deadline. A shard that
/// reappears clears the marker, so a transient list/read failure cannot delete live data.
async fn reconcile_retention(
    client: &Client,
    view: &CrdView,
    options: &OperatorOptions,
) -> Result<(usize, usize)> {
    let api = match options.namespace.as_deref() {
        Some(namespace) => Api::<PersistentVolumeClaim>::namespaced(client.clone(), namespace),
        None => Api::<PersistentVolumeClaim>::all(client.clone()),
    };
    let pvcs = api
        .list(&ListParams::default().labels("app.kubernetes.io/managed-by=match-engine-operator"))
        .await
        .context("list retained PVCs")?;
    let now = crate::store::now_epoch();
    let mut marks = 0;
    let mut deletes = 0;
    for pvc in pvcs.items {
        let Some(name) = pvc.metadata.name.as_deref() else {
            continue;
        };
        let Some(shard) = pvc
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get("matching.io/shard"))
        else {
            continue;
        };
        let namespace = pvc
            .metadata
            .namespace
            .as_deref()
            .unwrap_or(DEFAULT_NAMESPACE);
        let api = Api::<PersistentVolumeClaim>::namespaced(client.clone(), namespace);
        let annotations = pvc.metadata.annotations.as_ref();
        let retained = annotations.and_then(|values| values.get(RETAIN_UNTIL_ANNOTATION));

        // The PVC label carries the rendered workload name, which differs from
        // the catalog name when a shard was renamed with `spec.workloadName`.
        if view.catalog.shard_by_workload(shard).is_some() {
            if retained.is_some() {
                let patch = json!({
                    "metadata": {
                        "annotations": {
                            RETAIN_UNTIL_ANNOTATION: null,
                            RETAINED_AT_ANNOTATION: null
                        }
                    }
                });
                ensure_leader()?;
                api.patch(name, &PatchParams::default(), &Patch::Merge(patch))
                    .await
                    .with_context(|| format!("clear PVC retention on {namespace}/{name}"))?;
                marks += 1;
                info!(
                    namespace,
                    name, shard, "cancelled PVC retention because the shard exists again"
                );
            }
            continue;
        }
        if pvc.metadata.deletion_timestamp.is_some() {
            continue;
        }
        // Do not start the retention clock while the workload still exists. This
        // protects against a transient CR-list gap and lets the operator prune the
        // StatefulSet (and release its pods) before touching its PVCs.
        match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(shard)
            .await
        {
            Ok(_) => continue,
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("get StatefulSet {namespace}/{shard} for retention"));
            }
        }

        match retention_action(retained.map(String::as_str), now, options.retention_seconds) {
            RetentionAction::Keep => {}
            RetentionAction::MarkManual => {
                let patch = json!({
                    "metadata": {
                        "annotations": {
                            RETAIN_UNTIL_ANNOTATION: "manual",
                            RETAINED_AT_ANNOTATION: now.to_string()
                        }
                    }
                });
                ensure_leader()?;
                api.patch(name, &PatchParams::default(), &Patch::Merge(patch))
                    .await
                    .with_context(|| format!("mark PVC retention on {namespace}/{name}"))?;
                marks += 1;
                info!(
                    namespace,
                    name, shard, "marked orphaned PVC for manual retention"
                );
            }
            RetentionAction::MarkAt(deadline) => {
                let patch = json!({
                    "metadata": {
                        "annotations": {
                            RETAIN_UNTIL_ANNOTATION: deadline.to_string(),
                            RETAINED_AT_ANNOTATION: now.to_string()
                        }
                    }
                });
                ensure_leader()?;
                api.patch(name, &PatchParams::default(), &Patch::Merge(patch))
                    .await
                    .with_context(|| format!("mark PVC retention on {namespace}/{name}"))?;
                marks += 1;
                info!(
                    namespace,
                    name,
                    shard,
                    retain_until = deadline,
                    "marked orphaned PVC for retention"
                );
            }
            RetentionAction::Delete => {
                ensure_leader()?;
                match api.delete(name, &DeleteParams::default()).await {
                    Ok(_) => {
                        deletes += 1;
                        info!(
                            namespace,
                            name, shard, "deleted PVC after the retention window"
                        );
                    }
                    Err(kube::Error::Api(error)) if error.code == 404 => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("delete retained PVC {namespace}/{name}"));
                    }
                }
            }
        }
    }
    Ok((marks, deletes))
}

#[derive(Default)]
struct RolloutOutcome {
    actions: usize,
    release_blocks: BTreeMap<String, ReleaseBlock>,
}

async fn capacity_preflight(
    client: &Client,
    desired: &BTreeMap<WorkloadKey, Value>,
    catalog: &Catalog,
) -> Result<BTreeMap<String, CapacityBlock>> {
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .context("list nodes for capacity preflight")?;
    let pods = Api::<Pod>::all(client.clone())
        .list(&ListParams::default())
        .await
        .context("list pods for capacity preflight")?;

    let mut allocatable = BTreeMap::<String, (u64, u64)>::new();
    for node in &nodes.items {
        if node.spec.as_ref().and_then(|spec| spec.unschedulable) == Some(true) {
            continue;
        }
        let Some(name) = node.metadata.name.as_deref() else {
            continue;
        };
        let Some(quantities) = node
            .status
            .as_ref()
            .and_then(|status| status.allocatable.as_ref())
        else {
            continue;
        };
        let cpu = quantities
            .get("cpu")
            .and_then(|quantity| parse_cpu_millis(&quantity.0).ok())
            .unwrap_or(0);
        let memory = quantities
            .get("memory")
            .and_then(|quantity| parse_memory_bytes(&quantity.0).ok())
            .unwrap_or(0);
        if cpu > 0 || memory > 0 {
            allocatable.insert(name.to_string(), (cpu, memory));
        }
    }
    if allocatable.is_empty() {
        return Ok(BTreeMap::new());
    }

    let mut node_used = BTreeMap::<String, (u64, u64)>::new();
    let mut shard_used = BTreeMap::<String, BTreeMap<String, (u64, u64)>>::new();
    for pod in &pods.items {
        if pod
            .status
            .as_ref()
            .and_then(|status| status.phase.as_deref())
            .is_some_and(|phase| phase == "Succeeded" || phase == "Failed")
        {
            continue;
        }
        let Some(node) = pod.spec.as_ref().and_then(|spec| spec.node_name.as_deref()) else {
            continue;
        };
        let (cpu, memory) = pod_requests(pod);
        if cpu == 0 && memory == 0 {
            continue;
        }
        let used = node_used.entry(node.to_string()).or_default();
        used.0 = used.0.saturating_add(cpu);
        used.1 = used.1.saturating_add(memory);
        if let Some(shard) = pod
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get("matching.io/cluster"))
        {
            let per_shard = shard_used.entry(shard.clone()).or_default();
            let shard_node = per_shard.entry(node.to_string()).or_default();
            shard_node.0 = shard_node.0.saturating_add(cpu);
            shard_node.1 = shard_node.1.saturating_add(memory);
        }
    }

    let blocks = capacity_blocks_for(desired, catalog, &allocatable, &node_used, &shard_used);
    if !blocks.is_empty() {
        warn!(
            shards = blocks.len(),
            "capacity preflight blocked StatefulSet apply"
        );
    }
    Ok(blocks)
}

fn capacity_blocks_for(
    desired: &BTreeMap<WorkloadKey, Value>,
    catalog: &Catalog,
    allocatable: &BTreeMap<String, (u64, u64)>,
    node_used: &BTreeMap<String, (u64, u64)>,
    shard_used: &BTreeMap<String, BTreeMap<String, (u64, u64)>>,
) -> BTreeMap<String, CapacityBlock> {
    let mut blocks = BTreeMap::new();
    for (key, object) in desired {
        if key.kind != WorkloadKind::StatefulSet {
            continue;
        }
        let Some(shard) = catalog.shards.get(&key.name) else {
            continue;
        };
        let (per_pod_cpu, per_pod_memory) = desired_pod_requests(object);
        if per_pod_cpu == 0 && per_pod_memory == 0 {
            continue;
        }
        let replicas = object
            .pointer("/spec/replicas")
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(shard.spec.replicas));
        let cluster_cpu = per_pod_cpu.saturating_mul(replicas);
        let cluster_memory = per_pod_memory.saturating_mul(replicas);
        let empty = BTreeMap::new();
        let current = shard_used.get(&key.name).unwrap_or(&empty);

        let mut free_cpu = 0u64;
        let mut free_memory = 0u64;
        let mut max_free_cpu = 0u64;
        let mut max_free_memory = 0u64;
        for (node, (alloc_cpu, alloc_memory)) in allocatable {
            let used = node_used.get(node).copied().unwrap_or_default();
            let shard_used = current.get(node).copied().unwrap_or_default();
            let other_cpu = used.0.saturating_sub(shard_used.0);
            let other_memory = used.1.saturating_sub(shard_used.1);
            let available_cpu = alloc_cpu.saturating_sub(other_cpu);
            let available_memory = alloc_memory.saturating_sub(other_memory);
            free_cpu = free_cpu.saturating_add(available_cpu);
            free_memory = free_memory.saturating_add(available_memory);
            max_free_cpu = max_free_cpu.max(available_cpu);
            max_free_memory = max_free_memory.max(available_memory);
        }

        let block = |reason: &str, message: String| CapacityBlock {
            reason: reason.to_string(),
            message,
            per_pod_cpu_millis: per_pod_cpu,
            per_pod_memory_bytes: per_pod_memory,
            cluster_cpu_millis: cluster_cpu,
            cluster_memory_bytes: cluster_memory,
            free_cpu_millis: free_cpu,
            free_memory_bytes: free_memory,
        };
        if per_pod_cpu > max_free_cpu || per_pod_memory > max_free_memory {
            blocks.insert(
                key.name.clone(),
                block(
                    "pod_does_not_fit",
                    format!(
                        "one rendered pod requests {} CPU / {} memory, but the largest free node capacity is {} CPU / {} memory after excluding this shard",
                        format_cpu(per_pod_cpu),
                        format_bytes(per_pod_memory),
                        format_cpu(max_free_cpu),
                        format_bytes(max_free_memory)
                    ),
                ),
            );
            continue;
        }
        if cluster_cpu > free_cpu || cluster_memory > free_memory {
            blocks.insert(
                key.name.clone(),
                block(
                    "aggregate_capacity",
                    format!(
                        "{replicas} rendered pods request {} CPU / {} memory, but cluster free capacity is {} CPU / {} memory after excluding this shard",
                        format_cpu(cluster_cpu),
                        format_bytes(cluster_memory),
                        format_cpu(free_cpu),
                        format_bytes(free_memory)
                    ),
                ),
            );
        }
    }
    blocks
}

fn desired_pod_requests(object: &Value) -> (u64, u64) {
    object
        .pointer("/spec/template/spec/containers")
        .and_then(Value::as_array)
        .map(|containers| {
            containers
                .iter()
                .fold((0u64, 0u64), |(cpu, memory), container| {
                    let requests = container.pointer("/resources/requests");
                    (
                        cpu.saturating_add(
                            requests
                                .and_then(|requests| requests.get("cpu"))
                                .and_then(Value::as_str)
                                .and_then(|value| parse_cpu_millis(value).ok())
                                .unwrap_or(0),
                        ),
                        memory.saturating_add(
                            requests
                                .and_then(|requests| requests.get("memory"))
                                .and_then(Value::as_str)
                                .and_then(|value| parse_memory_bytes(value).ok())
                                .unwrap_or(0),
                        ),
                    )
                })
        })
        .unwrap_or_default()
}

fn pod_requests(pod: &Pod) -> (u64, u64) {
    pod.spec
        .as_ref()
        .map(|spec| {
            spec.containers
                .iter()
                .fold((0u64, 0u64), |(cpu, memory), container| {
                    let requests = container
                        .resources
                        .as_ref()
                        .and_then(|resources| resources.requests.as_ref());
                    (
                        cpu.saturating_add(
                            requests
                                .and_then(|requests| requests.get("cpu"))
                                .and_then(|quantity| parse_cpu_millis(&quantity.0).ok())
                                .unwrap_or(0),
                        ),
                        memory.saturating_add(
                            requests
                                .and_then(|requests| requests.get("memory"))
                                .and_then(|quantity| parse_memory_bytes(&quantity.0).ok())
                                .unwrap_or(0),
                        ),
                    )
                })
        })
        .unwrap_or_default()
}

/// One pod as the rollout decision sees it. The caller resolves Kubernetes
/// status, the target revision, quorum safety and leadership before deciding.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RolloutPod {
    name: String,
    ordinal: u8,
    revision: Option<String>,
    terminating: bool,
    ready: bool,
    running: bool,
    new_containers_starting: bool,
    leader: bool,
    removal_safe: bool,
    /// A container in this pod is OOMKilled/CrashLoopBackOff/failed and the
    /// pod is eligible for active recreation instead of waiting for readiness.
    failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShardRolloutDecision {
    /// Nothing to do.
    None,
    /// A pod from the previous action is still terminating; deleting another
    /// pod can take a second voter down in the same window.
    WaitForTerminating,
    /// A replacement pod from the target revision exists but is not Ready yet.
    WaitForReplacement,
    /// The release compatibility gate refuses the roll.
    Blocked,
    /// A quorum-safe leader is the next stale pod; hand off first.
    TransferLeader { pod: String },
    /// A quorum-safe (or non-running) stale pod can be deleted now.
    Delete { pod: String },
}

/// Pure rollout-candidate decision.
///
/// The invariants are:
/// - never delete while any rollout pod is terminating;
/// - never delete while a target-revision replacement is not Ready (unless the
///   only unready containers are newly added processes that are still starting);
/// - consider every stale pod (no skips), replacing non-running pods first,
///   then non-leaders, then higher ordinals;
/// - hold a leader until its removal is quorum-safe and leadership is handed
///   off, and skip a stale pod whose removal would break a quorum.
fn decide_shard_rollout(
    update_revision: &str,
    pods: &[RolloutPod],
    release_blocked: bool,
) -> ShardRolloutDecision {
    if pods.iter().any(|pod| pod.terminating) {
        return ShardRolloutDecision::WaitForTerminating;
    }
    // A failed container on the target revision can never become Ready by
    // itself: recreate that pod instead of holding the rollout forever.
    if let Some(pod) = pods.iter().find(|pod| {
        !pod.terminating && pod.failed && pod.revision.as_deref() == Some(update_revision)
    }) {
        return ShardRolloutDecision::Delete {
            pod: pod.name.clone(),
        };
    }
    let waiting_for_ready = pods.iter().any(|pod| {
        !pod.terminating
            && pod.revision.as_deref() == Some(update_revision)
            && !pod.ready
            && !pod.new_containers_starting
            && !pod.failed
    });
    if waiting_for_ready {
        return ShardRolloutDecision::WaitForReplacement;
    }
    let mut outdated: Vec<&RolloutPod> = pods
        .iter()
        .filter(|pod| !pod.terminating && pod.revision.as_deref() != Some(update_revision))
        .collect();
    if outdated.is_empty() {
        return ShardRolloutDecision::None;
    }
    if release_blocked {
        return ShardRolloutDecision::Blocked;
    }
    // Non-running/failed first (they hold no healthy process and can block
    // the controller), then non-leaders, then higher StatefulSet ordinals.
    outdated.sort_by_key(|pod| {
        (
            pod.running && !pod.failed,
            pod.leader,
            std::cmp::Reverse(pod.ordinal),
        )
    });
    for pod in outdated {
        if !pod.running || pod.failed {
            return ShardRolloutDecision::Delete {
                pod: pod.name.clone(),
            };
        }
        if !pod.removal_safe {
            continue;
        }
        if pod.leader {
            return ShardRolloutDecision::TransferLeader {
                pod: pod.name.clone(),
            };
        }
        return ShardRolloutDecision::Delete {
            pod: pod.name.clone(),
        };
    }
    ShardRolloutDecision::None
}

struct ShardRolloutCandidate {
    name: String,
    namespace: String,
    update_revision: String,
    pods: Vec<Pod>,
    release_block: Option<ReleaseBlock>,
    started: bool,
    done: bool,
}

/// Chooses at most one shard to advance per reconcile. Concurrent shard rolls
/// can hand a deleted pod's cached DNS address to another shard's replacement
/// pod; when every shard uses the same engine ports, peers can connect to the
/// wrong Raft group. Finishing one shard before starting the next keeps a
/// freed pod IP unused by another shard until peers have re-resolved.
fn select_rollout_shard(candidates: &[(String, bool, bool, bool)]) -> Option<&str> {
    let actionable = |(_, _, done, blocked): &(String, bool, bool, bool)| !*done && !*blocked;
    candidates
        .iter()
        .find(|(_, started, done, blocked)| *started && !*done && !*blocked)
        .or_else(|| candidates.iter().find(|candidate| actionable(candidate)))
        .map(|(name, _, _, _)| name.as_str())
}

async fn rollout_shards(
    client: &Client,
    catalog: &Catalog,
    observations: &Observations,
    http: &reqwest::Client,
) -> Result<RolloutOutcome> {
    let mut outcome = RolloutOutcome::default();
    let mut candidates: Vec<ShardRolloutCandidate> = Vec::new();
    for shard in catalog.shards.values() {
        if shard.spec.paused {
            continue;
        }
        let active: Vec<&SymbolDeployment> = catalog
            .shard_deployments(&shard.name)
            .into_iter()
            .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
            .collect();
        if active.is_empty() {
            continue;
        }
        let namespace = namespace_or_default(&shard.namespace);
        let api = Api::<StatefulSet>::namespaced(client.clone(), namespace);
        let workload = shard.workload_name();
        let stateful_set = match api.get(workload).await {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => return Err(error).context("get StatefulSet for rollout"),
        };
        let update_revision = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.update_revision.clone());
        let Some(update_revision) = update_revision else {
            continue;
        };
        // Do not compare status.currentRevision with updateRevision here: with
        // `updateStrategy: OnDelete` the StatefulSet controller can report both as the new
        // revision while every pod still runs the previous template. The pod revision/image
        // comparison below is the authoritative check.
        let pods = Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!("matching.io/cluster={workload}")))
            .await
            .with_context(|| format!("list pods for rollout {}", shard.name))?;
        if pods.items.is_empty() {
            continue;
        }
        let mut done = true;
        let mut started = false;
        for pod in &pods.items {
            let revision = pod
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get("controller-revision-hash"))
                .map(String::as_str);
            let matches = revision == Some(update_revision.as_str());
            if !matches || pod.metadata.deletion_timestamp.is_some() || !pod_ready(pod) {
                done = false;
            }
            if matches || pod.metadata.deletion_timestamp.is_some() {
                started = true;
            }
        }
        let release_block = release_block_for_pods(shard, &stateful_set, &pods.items);
        if let Some(block) = &release_block {
            warn!(
                shard = %shard.name,
                reason = %block.reason,
                message = %block.message,
                "containers rollout blocked by release compatibility"
            );
            outcome
                .release_blocks
                .insert(shard.name.clone(), block.clone());
        }
        candidates.push(ShardRolloutCandidate {
            name: shard.name.clone(),
            namespace: namespace.to_string(),
            update_revision,
            pods: pods.items,
            release_block,
            started,
            done,
        });
    }
    candidates.sort_by(|a, b| a.name.cmp(&b.name));
    let summary: Vec<(String, bool, bool, bool)> = candidates
        .iter()
        .map(|candidate| {
            (
                candidate.name.clone(),
                candidate.started,
                candidate.done,
                candidate.release_block.is_some(),
            )
        })
        .collect();
    let Some(active_shard) = select_rollout_shard(&summary).map(str::to_string) else {
        return Ok(outcome);
    };
    for candidate in candidates {
        if candidate.name != active_shard {
            continue;
        }
        let shard = &catalog.shards[&candidate.name];
        let active: Vec<&SymbolDeployment> = catalog
            .shard_deployments(&shard.name)
            .into_iter()
            .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
            .collect();
        let namespace = candidate.namespace;
        let update_revision = candidate.update_revision;
        let pods = candidate.pods;
        // A symbol that has just been added to an existing shard has no ready
        // replica and no leader anywhere yet. Its first pod can never pass the
        // Ready gate: the Raft group needs every replica before it can elect.
        // Let the roll proceed while those new containers are running so the
        // group can form; keep the gate for every existing symbol.
        let unformed: BTreeSet<&str> = active
            .iter()
            .filter(|deployment| {
                observations
                    .get(&deployment.name)
                    .is_some_and(|observation| {
                        observation.leader_pod.is_none()
                            && observation.pods.iter().all(|row| !row.ready)
                    })
            })
            .map(|deployment| deployment.spec.symbol_ref.as_str())
            .collect();
        let leader_pods: BTreeSet<&str> = active
            .iter()
            .filter_map(|deployment| observations.get(&deployment.name))
            .filter_map(|observation| observation.leader_pod_name.as_deref())
            .collect();
        let release_block = candidate.release_block;
        let rollout_pods: Vec<RolloutPod> = pods
            .iter()
            .filter_map(|pod| {
                let name = pod.metadata.name.clone()?;
                let running = pod_running(pod);
                let leader = leader_pods.contains(name.as_str());
                let revision = pod
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get("controller-revision-hash"))
                    .cloned();
                let stale = revision.as_deref() != Some(update_revision.as_str());
                Some(RolloutPod {
                    name,
                    ordinal: pod_index(pod).unwrap_or(0),
                    revision,
                    terminating: pod.metadata.deletion_timestamp.is_some(),
                    ready: pod_ready(pod),
                    running,
                    new_containers_starting: new_containers_are_starting(
                        pod,
                        &unformed,
                        shard.spec.packing.mode == PackingMode::Supervisor,
                    ),
                    leader,
                    removal_safe: !running
                        || processes_tolerate_removal(shard, &active, observations, pod),
                    failed: pod_needs_recovery(pod, stale).is_some(),
                })
            })
            .collect();
        match decide_shard_rollout(&update_revision, &rollout_pods, release_block.is_some()) {
            ShardRolloutDecision::None => {}
            ShardRolloutDecision::WaitForTerminating => {
                info!(
                    shard = %shard.name,
                    "waiting for the in-flight rollout pod to terminate"
                );
            }
            ShardRolloutDecision::WaitForReplacement => {
                info!(
                    shard = %shard.name,
                    "waiting for the rollout replacement to become ready"
                );
            }
            ShardRolloutDecision::Blocked => {
                if let Some(block) = release_block {
                    outcome.release_blocks.insert(shard.name.clone(), block);
                }
            }
            ShardRolloutDecision::TransferLeader { pod } => {
                // Hand off only a pod whose removal is already quorum-safe; deleting it
                // happens on the next reconcile so the new leader can settle first.
                let transferred = transfer_leaders(http, shard, &active, observations, &pod).await;
                if transferred > 0 {
                    outcome.actions += transferred;
                }
            }
            ShardRolloutDecision::Delete { pod } => {
                ensure_leader()?;
                match Api::<Pod>::namespaced(client.clone(), namespace.as_str())
                    .delete(&pod, &DeleteParams::default())
                    .await
                {
                    Ok(_) => {
                        outcome.actions += 1;
                        info!(
                            shard = %shard.name,
                            pod = %pod,
                            revision = %update_revision,
                            "deleted one outdated pod for shard rollout"
                        );
                    }
                    Err(kube::Error::Api(error)) if error.code == 404 => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("delete outdated pod {namespace}/{pod}"));
                    }
                }
            }
        }
    }
    Ok(outcome)
}

fn release_block_for_pods(
    shard: &SymbolShard,
    stateful_set: &StatefulSet,
    pods: &[Pod],
) -> Option<ReleaseBlock> {
    let target_images: BTreeMap<&str, &str> = stateful_set
        .spec
        .template
        .spec
        .as_ref()
        .map(|spec| {
            spec.containers
                .iter()
                .filter_map(|container| {
                    Some((
                        container.name.as_str(),
                        container
                            .image
                            .as_deref()
                            .filter(|image| !image.is_empty())?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut image_changed = false;
    for pod in pods
        .iter()
        .filter(|pod| pod.metadata.deletion_timestamp.is_none())
    {
        for container in pod
            .spec
            .as_ref()
            .map(|spec| spec.containers.as_slice())
            .unwrap_or_default()
        {
            if let Some(target_image) = target_images.get(container.name.as_str())
                && container.image.as_deref() != Some(*target_image)
            {
                image_changed = true;
            }
        }
    }
    if !image_changed {
        return None;
    }

    let target = &shard.spec.release;
    let mut current: Option<(u16, u16)> = None;
    let mut missing = false;
    let mut mixed = false;
    for pod in pods
        .iter()
        .filter(|pod| pod.metadata.deletion_timestamp.is_none())
    {
        let annotations = pod.metadata.annotations.as_ref();
        let wire = annotations
            .and_then(|annotations| annotations.get(RELEASE_WIRE_ANNOTATION))
            .and_then(|value| value.parse::<u16>().ok());
        let snapshot = annotations
            .and_then(|annotations| annotations.get(RELEASE_SNAPSHOT_ANNOTATION))
            .and_then(|value| value.parse::<u16>().ok());
        let (Some(wire), Some(snapshot)) = (wire, snapshot) else {
            missing = true;
            continue;
        };
        match current {
            Some(existing) if existing != (wire, snapshot) => mixed = true,
            None => current = Some((wire, snapshot)),
            Some(_) => {}
        }
    }

    let block = |reason: &str, message: String| ReleaseBlock {
        reason: reason.to_string(),
        message,
        current_wire_version: current.map(|(wire, _)| wire),
        current_snapshot_version: current.map(|(_, snapshot)| snapshot),
        target_wire_version: target.wire_version,
        target_snapshot_version: target.snapshot_version,
    };
    if missing {
        return Some(block(
            "release_metadata_missing",
            "one or more existing pods have no applied wire/snapshot annotations; cannot prove the image roll is compatible".to_string(),
        ));
    }
    if mixed {
        return Some(block(
            "mixed_release",
            "existing pods report more than one wire/snapshot release; inspect before rolling"
                .to_string(),
        ));
    }
    let (current_wire, current_snapshot) =
        current.unwrap_or((target.wire_version, target.snapshot_version));
    let current_release = Release {
        wire_version: current_wire,
        snapshot_version: current_snapshot,
        mixed_version_safe: false,
    };
    if !current_release.can_roll_to(target) {
        return Some(block(
            "stop_the_world_required",
            format!(
                "current wire v{current_wire}/snapshot v{current_snapshot} is incompatible with target wire v{}/snapshot v{}; a one-pod-at-a-time roll would mix incompatible peers",
                target.wire_version, target.snapshot_version
            ),
        ));
    }
    None
}

fn pod_running(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|status| status.phase.as_deref())
        .is_some_and(|phase| phase == "Running")
}

fn pod_ready(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|status| status.conditions.as_ref())
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition.type_ == "Ready" && condition.status == "True")
        })
}

fn pod_index(pod: &Pod) -> Option<u8> {
    pod.metadata
        .labels
        .as_ref()
        .and_then(|labels| labels.get("apps.kubernetes.io/pod-index"))
        .and_then(|index| index.parse().ok())
        .or_else(|| {
            pod.metadata
                .name
                .as_deref()
                .and_then(|name| name.rsplit_once('-')?.1.parse().ok())
        })
}

fn pod_has_container(pod: &Pod, name: &str) -> bool {
    pod.spec.as_ref().is_some_and(|spec| {
        spec.containers
            .iter()
            .any(|container| container.name == name)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PodFailure {
    OomKilled,
    CrashLoopBackOff,
    Terminated,
}

fn terminated_reason(state: Option<&k8s_openapi::api::core::v1::ContainerState>) -> Option<&str> {
    state
        .and_then(|state| state.terminated.as_ref())
        .and_then(|terminated| terminated.reason.as_deref())
}

fn container_failure(status: &ContainerStatus) -> Option<PodFailure> {
    let terminated = terminated_reason;
    let waiting = status
        .state
        .as_ref()
        .and_then(|state| state.waiting.as_ref())
        .and_then(|waiting| waiting.reason.as_deref());
    if terminated(status.state.as_ref()) == Some("OOMKilled")
        || terminated(status.last_state.as_ref()) == Some("OOMKilled")
    {
        return Some(PodFailure::OomKilled);
    }
    if waiting == Some("CrashLoopBackOff") {
        return Some(PodFailure::CrashLoopBackOff);
    }
    if terminated(status.state.as_ref()) == Some("Error")
        || terminated(status.last_state.as_ref()) == Some("Error")
    {
        return Some(PodFailure::Terminated);
    }
    None
}

/// Classifies a pod whose container has failed and needs active recovery.
/// An OOMKilled pod that has already been superseded by a higher resource
/// template is handled by the rollout path; otherwise two completed restarts
/// (CrashLoopBackOff/Error) trigger a pod recreation instead of waiting for
/// kubelet backoff forever.
fn pod_failure(pod: &Pod) -> Option<PodFailure> {
    let status = pod.status.as_ref()?;
    let mut fallback = None;
    if let Some(statuses) = &status.container_statuses {
        for container in statuses {
            let failure = container_failure(container);
            match failure {
                Some(PodFailure::OomKilled) => return Some(PodFailure::OomKilled),
                Some(kind) if fallback.is_none() => fallback = Some(kind),
                _ => {}
            }
        }
    }
    if fallback.is_some() {
        return fallback;
    }
    (status.phase.as_deref() == Some("Failed")).then_some(PodFailure::Terminated)
}

fn max_container_restart_count(pod: &Pod) -> i32 {
    pod.status
        .as_ref()
        .and_then(|status| status.container_statuses.as_ref())
        .map(|statuses| {
            statuses
                .iter()
                .map(|container| container.restart_count)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

fn pod_needs_recovery(pod: &Pod, stale: bool) -> Option<PodFailure> {
    if pod.metadata.deletion_timestamp.is_some() || pod_ready(pod) {
        // A ready pod is not failed for recovery; a template/resource change
        // is handled by the normal ready-gated stale rollout below.
        return None;
    }
    let failure = pod_failure(pod)?;
    let phase_failed = pod
        .status
        .as_ref()
        .and_then(|status| status.phase.as_deref())
        == Some("Failed");
    (stale || phase_failed || max_container_restart_count(pod) >= 2).then_some(failure)
}

fn pod_container_memory_limit_bytes(pod: &Pod) -> Option<u64> {
    pod.spec.as_ref()?.containers.iter().find_map(|container| {
        let quantity = container
            .resources
            .as_ref()?
            .limits
            .as_ref()?
            .get("memory")?;
        parse_memory_bytes(&quantity.0).ok()
    })
}

fn pod_container_image(pod: &Pod) -> Option<&str> {
    pod.spec.as_ref()?.containers.first()?.image.as_deref()
}

fn pod_stale_for_rollout(
    pod: &Pod,
    update_revision: &str,
    desired_image: Option<&str>,
    desired_memory_limit_bytes: Option<u64>,
) -> bool {
    let revision_old = pod
        .metadata
        .labels
        .as_ref()
        .and_then(|labels| labels.get("controller-revision-hash"))
        .is_none_or(|revision| revision != update_revision);
    let image_old = desired_image.is_some_and(|image| pod_container_image(pod) != Some(image));
    let memory_old = desired_memory_limit_bytes.is_some_and(|desired| {
        pod_container_memory_limit_bytes(pod).is_some_and(|actual| actual != desired)
    });
    revision_old || image_old || memory_old
}

/// Selects one failed/unhealthy voter pod to recreate, preferring an
/// OOMKilled stale pod, then any stale failed pod, then a pod that has
/// exhausted its restart backoff.
fn failed_voter_for_recovery<'a>(
    pods: &'a [Pod],
    update_revision: &str,
    desired_image: Option<&str>,
    desired_memory_limit_bytes: Option<u64>,
) -> Option<&'a Pod> {
    let mut best: Option<(&'a Pod, bool, bool)> = None;
    for pod in pods {
        let stale = pod_stale_for_rollout(
            pod,
            update_revision,
            desired_image,
            desired_memory_limit_bytes,
        );
        let Some(failure) = pod_needs_recovery(pod, stale) else {
            continue;
        };
        let oom = failure == PodFailure::OomKilled;
        let better = match best {
            None => true,
            Some((_, best_oom, best_stale)) => (oom, stale) > (best_oom, best_stale),
        };
        if better {
            best = Some((pod, oom, stale));
        }
    }
    best.map(|(pod, _, _)| pod)
}

/// Selects an unready stale voter when the remaining ready voters still form a
/// quorum (or the cell is single-voter and has no other way to recover).
///
/// A stale voter whose readiness/startup probe is failing can sit in
/// `Running`/unready for a long time before kubelet reaches `CrashLoopBackOff`.
/// Waiting for every replica to be ready in that state deadlocks the roll: the
/// old pod cannot become healthy and the operator will not replace it. This
/// candidate is only returned when replacing it cannot take a multi-voter cell
/// below quorum and no target-revision replacement is still starting.
fn stale_unready_voter_for_rollout<'a>(
    pods: &'a [Pod],
    update_revision: &str,
    desired_image: Option<&str>,
    desired_memory_limit_bytes: Option<u64>,
    replicas: usize,
) -> Option<&'a Pod> {
    if replicas == 0 {
        return None;
    }
    let ready = pods.iter().filter(|pod| pod_ready(pod)).count();
    if ready >= replicas {
        return None;
    }
    let quorum = replicas / 2 + 1;
    if replicas > 1 && ready < quorum {
        return None;
    }
    let target_unready = pods.iter().any(|pod| {
        !pod_ready(pod)
            && !pod_stale_for_rollout(
                pod,
                update_revision,
                desired_image,
                desired_memory_limit_bytes,
            )
    });
    if target_unready {
        return None;
    }
    pods.iter().find(|pod| {
        !pod_ready(pod)
            && pod_stale_for_rollout(
                pod,
                update_revision,
                desired_image,
                desired_memory_limit_bytes,
            )
    })
}

struct LedgerResourceTarget {
    kind: CrdKind,
    name: String,
    workload: String,
    namespace: String,
    selector: String,
    resources: Option<Resources>,
}

/// Persistent OOM remediation: when a ledger/perp-ledger/option-ledger voter
/// container was OOM-killed under its current memory limit, raise the CR's
/// `spec.resources` (doubling the limit up to 8Gi and keeping a 1/4 request)
/// before rendering. Patching the CR is what makes the change survive the
/// next reconcile instead of being reverted to a low explicit value.
async fn recover_oom_ledger_resources(client: &Client, view: &CrdView) -> Result<usize> {
    let mut targets = Vec::new();
    for service in view.catalog.ledger_services.values() {
        targets.push(LedgerResourceTarget {
            kind: CrdKind::LedgerService,
            name: service.name.clone(),
            workload: dns_label(&service.name),
            namespace: namespace_or_default(&service.namespace).to_string(),
            selector: format!(
                "app.kubernetes.io/name=match-ledger,app.kubernetes.io/instance={}",
                service.name
            ),
            resources: service.spec.resources.clone(),
        });
    }
    for service in view.catalog.perp_ledger_services.values() {
        targets.push(LedgerResourceTarget {
            kind: CrdKind::PerpLedgerService,
            name: service.name.clone(),
            workload: dns_label(&service.name),
            namespace: namespace_or_default(&service.namespace).to_string(),
            selector: format!(
                "app.kubernetes.io/name=match-perp-ledger,app.kubernetes.io/instance={}",
                service.name
            ),
            resources: service.spec.resources.clone(),
        });
    }
    for service in view.catalog.delivery_ledger_services.values() {
        targets.push(LedgerResourceTarget {
            kind: CrdKind::DeliveryLedgerService,
            name: service.name.clone(),
            workload: dns_label(&service.name),
            namespace: namespace_or_default(&service.namespace).to_string(),
            selector: format!(
                "app.kubernetes.io/name=match-delivery-ledger,app.kubernetes.io/instance={}",
                service.name
            ),
            resources: service.spec.resources.clone(),
        });
    }
    for service in view.catalog.option_ledger_services.values() {
        targets.push(LedgerResourceTarget {
            kind: CrdKind::OptionLedgerService,
            name: service.name.clone(),
            workload: dns_label(&service.name),
            namespace: namespace_or_default(&service.namespace).to_string(),
            selector: format!(
                "app.kubernetes.io/name=match-options-ledger,app.kubernetes.io/instance={}",
                service.name
            ),
            resources: service.spec.resources.clone(),
        });
    }
    let mut recovered = 0;
    for target in targets {
        let pods = match Api::<Pod>::namespaced(client.clone(), &target.namespace)
            .list(&ListParams::default().labels(&target.selector))
            .await
        {
            Ok(pods) => ledger_voter_pods(pods.items, &target.workload),
            Err(error) => {
                warn!(
                    kind = ?target.kind,
                    service = %target.name,
                    %error,
                    "cannot list ledger voter pods for OOM recovery"
                );
                Vec::new()
            }
        };
        let failed = pods
            .iter()
            .find(|pod| pod_failure(pod) == Some(PodFailure::OomKilled));
        let desired = normalize_ledger_voter_resources(target.resources.as_ref());
        let floor_needed = target.resources.as_ref().is_some_and(|resources| {
            resources.requests.memory != desired.requests.memory
                || resources.limits.memory != desired.limits.memory
        });
        let escalated = failed.and_then(|pod| {
            let observed = pod_container_memory_limit_bytes(pod).unwrap_or(0);
            escalate_ledger_voter_memory(&desired, observed)
        });
        let (next, reason) = if let Some(escalated) = escalated {
            (
                Some(escalated),
                "raised ledger voter memory after OOMKilled",
            )
        } else if floor_needed {
            (Some(desired.clone()), "persisted ledger voter memory floor")
        } else {
            (None, "")
        };
        let Some(next) = next else {
            continue;
        };
        let api = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            &target.namespace,
            &target.kind.api_resource(),
        );
        ensure_leader()?;
        let patch = json!({ "spec": { "resources": next } });
        match api
            .patch(&target.name, &PatchParams::default(), &Patch::Merge(patch))
            .await
        {
            Ok(_) => {
                recovered += 1;
                info!(
                    kind = ?target.kind,
                    service = %target.name,
                    pod = ?failed.and_then(|pod| pod.metadata.name.as_deref()),
                    from = %target
                        .resources
                        .as_ref()
                        .map(|resources| resources.limits.memory.as_str())
                        .unwrap_or("default"),
                    to = %next.limits.memory,
                    reason,
                    "updated ledger voter resources; persisted to CR spec.resources"
                );
            }
            Err(kube::Error::Api(error)) if error.code == 409 => {
                warn!(
                    kind = ?target.kind,
                    service = %target.name,
                    "ledger voter resource patch conflicted with a concurrent write; retrying next reconcile"
                );
            }
            Err(error) => warn!(
                kind = ?target.kind,
                service = %target.name,
                %error,
                "ledger voter resource patch failed; retrying next reconcile"
            ),
        }
    }
    Ok(recovered)
}

/// True when a not-ready pod's only unready containers belong to an unformed
/// (newly added) symbol and are still running.
///
/// A newly added Raft group cannot elect until every replica carries the new
/// container, so waiting for this pod to become Ready before releasing the next
/// outdated pod deadlocks the add. The rollout may continue while the new
/// container is running; a crash loop still blocks it.
fn new_containers_are_starting(pod: &Pod, unformed: &BTreeSet<&str>, supervisor: bool) -> bool {
    let Some(spec) = pod.spec.as_ref() else {
        return false;
    };
    let Some(statuses) = pod
        .status
        .as_ref()
        .and_then(|status| status.container_statuses.as_ref())
    else {
        return false;
    };
    let mut saw_unformed = false;
    for container in &spec.containers {
        let Some(status) = statuses.iter().find(|status| status.name == container.name) else {
            return false;
        };
        if status.ready {
            continue;
        }
        if supervisor && container.name == "supervisor" {
            // One supervisor container hosts every child. If at least one
            // newly added child is still forming, the aggregate Ready probe
            // cannot turn green until the other pods carry the new process
            // list. Let the rollout proceed while the supervisor is running.
            if unformed.is_empty() {
                return false;
            }
            let running = status
                .state
                .as_ref()
                .and_then(|state| state.running.as_ref())
                .is_some();
            if !running {
                return false;
            }
            saw_unformed = true;
            continue;
        }
        if !unformed.contains(container.name.as_str()) {
            return false;
        }
        let running = status
            .state
            .as_ref()
            .and_then(|state| state.running.as_ref())
            .is_some();
        if !running {
            return false;
        }
        saw_unformed = true;
    }
    saw_unformed
}

/// Returns true when removing `pod` leaves a healthy quorum for every active process it hosts.
///
/// In containers mode, processes whose container is absent from the pod (for example a symbol
/// that is still being added) are unaffected by the removal. In supervisor mode every active
/// child is hosted by the supervisor container, so all of them must remain quorate. A process
/// that is already below quorum blocks the roll because replacing one of its remaining members
/// would make the loss worse.
fn processes_tolerate_removal(
    shard: &SymbolShard,
    active: &[&SymbolDeployment],
    observations: &Observations,
    pod: &Pod,
) -> bool {
    let quorum = usize::from(shard.spec.replicas) / 2 + 1;
    let supervisor = shard.spec.packing.mode == PackingMode::Supervisor;
    let Some(index) = pod_index(pod) else {
        return false;
    };
    for deployment in active {
        if !supervisor && !pod_has_container(pod, &deployment.spec.symbol_ref) {
            continue;
        }
        let Some(observation) = observations.get(&deployment.name) else {
            return false;
        };
        let healthy = observation.pods.iter().filter(|row| row.ready).count();
        // A process with no ready replica and no leader has not formed a group
        // yet (typically a symbol just added to an existing shard). There is no
        // quorum to protect; blocking here would prevent the remaining pods from
        // ever starting the new container.
        if healthy == 0 && observation.leader_pod.is_none() {
            continue;
        }
        let candidate_healthy = observation
            .pods
            .iter()
            .any(|row| row.pod == index && row.ready);
        let remaining = healthy.saturating_sub(usize::from(candidate_healthy));
        if remaining < quorum {
            info!(
                shard = %shard.name,
                deployment = %deployment.name,
                pod = index,
                healthy,
                remaining,
                quorum,
                "holding rollout until the process can survive the pod removal"
            );
            return false;
        }
    }
    true
}

async fn transfer_leaders(
    http: &reqwest::Client,
    shard: &SymbolShard,
    active: &[&SymbolDeployment],
    observations: &Observations,
    candidate_name: &str,
) -> usize {
    let mut transferred = 0;
    for deployment in active {
        let Some(observation) = observations.get(&deployment.name) else {
            continue;
        };
        if observation.leader_pod_name.as_deref() != Some(candidate_name) {
            continue;
        }
        let Some(follower) = observation
            .pods
            .iter()
            .find(|pod| {
                pod.ready && format!("{}-{}", shard.workload_name(), pod.pod) != candidate_name
            })
            .map(|pod| pod.pod)
        else {
            warn!(
                shard = %shard.name,
                deployment = %deployment.name,
                pod = %candidate_name,
                "no ready follower for leader transfer; skipping rollout"
            );
            continue;
        };
        let leader = observation.leader_pod.unwrap_or(0);
        let url = process_url(
            shard,
            deployment,
            leader,
            "console/api/actions/transfer-leader",
        );
        match post_json_with_header(
            http,
            &url,
            &json!({ "target": follower }),
            Duration::from_millis(1_500),
            Some(("x-console-action", "1")),
        )
        .await
        {
            Ok(_) => {
                transferred += 1;
                info!(
                    shard = %shard.name,
                    deployment = %deployment.name,
                    from = leader,
                    to = follower,
                    "transferred leadership before rollout"
                );
            }
            Err(error) => {
                warn!(
                    shard = %shard.name,
                    deployment = %deployment.name,
                    %error,
                    "leader transfer failed; skipping rollout"
                );
            }
        }
    }
    transferred
}

fn deployment_status(
    existing: &DeploymentStatus,
    observation: Option<&DeploymentObservation>,
) -> DeploymentStatus {
    let mut status = existing.clone();
    let Some(observation) = observation else {
        status.phase = Phase::Pending;
        status.ready = false;
        status.leader_pod = None;
        status.leader_addr = None;
        status.conditions = vec![Condition::false_("Ready", "NoObservation")];
        return status;
    };
    status.phase = observation.phase;
    status.ready = observation.ready;
    status.leader_pod = observation.leader_pod_name.clone();
    status.leader_addr = observation.leader_addr.clone();
    status.applied_index = observation.applied_index;
    status.lag = observation.lag;
    if observation.phase == Phase::Disabled {
        status.leader_pod = None;
        status.leader_addr = None;
        status.conditions = vec![
            Condition::false_("Ready", "DeploymentDisabled"),
            Condition::false_("Configured", "DeploymentDisabled"),
        ];
        return status;
    }
    let leader = if observation.leader_pod.is_some() {
        Condition::true_("LeaderElected")
    } else {
        Condition::false_("LeaderElected", "NoLeader")
    };
    let configured = if observation.configured {
        Condition::true_("Configured")
    } else if observation.config_locked {
        Condition::false_("Configured", "LockedWithDifferentConfig")
    } else {
        Condition::false_("Configured", "Pending")
    };
    let ready = if observation.ready {
        Condition::true_("Ready")
    } else if observation.pods.iter().any(|pod| pod.ready) && !observation.configured {
        Condition::false_("Ready", "Configuring")
    } else if observation.pods.iter().any(|pod| pod.ready) {
        Condition::false_("Ready", "PodsNotReady")
    } else {
        Condition::false_("Ready", "PodsUnavailable")
    };
    status.conditions = vec![ready, leader, configured];
    status
}

fn route_status(
    existing: &RouteStatus,
    route: &SymbolRoute,
    deployment: &SymbolDeployment,
    deployment_status: &DeploymentStatus,
) -> RouteStatus {
    let mut status = existing.clone();
    status.observed_generation = u64::from(deployment.spec.generation);
    status.active_deployment_ref = route.spec.active_deployment_ref.clone();
    let configured = deployment_status
        .conditions
        .iter()
        .any(|condition| condition.kind == "Configured" && condition.status == "True");
    let ready = deployment_status.phase == Phase::Ready && configured;
    status.phase = if deployment.spec.desired_state == DeploymentState::Disabled {
        Phase::Disabled
    } else if ready {
        Phase::Ready
    } else if deployment_status.phase == Phase::Degraded {
        Phase::Degraded
    } else {
        Phase::Pending
    };
    status.leader_addr = if ready {
        deployment_status.leader_addr.clone()
    } else {
        None
    };
    status
}

async fn rollout_statuses(
    client: &Client,
    catalog: &Catalog,
) -> Result<BTreeMap<String, ShardRolloutStatus>> {
    let mut statuses = BTreeMap::new();
    for shard in catalog.shards.values() {
        let namespace = namespace_or_default(&shard.namespace);
        let api = Api::<StatefulSet>::namespaced(client.clone(), namespace);
        let workload = shard.workload_name();
        let stateful_set = match api.get(workload).await {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("get StatefulSet {namespace}/{workload} for rollout status")
                });
            }
        };
        let updated = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.updated_replicas)
            .unwrap_or(0);
        let ready = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.ready_replicas)
            .unwrap_or(0);
        statuses.insert(
            shard.name.clone(),
            shard_rollout_status(
                u16::from(shard.spec.replicas),
                updated.max(0) as u32,
                ready.max(0) as u32,
            ),
        );
    }
    Ok(statuses)
}

fn shard_rollout_status(replicas: u16, updated: u32, ready: u32) -> ShardRolloutStatus {
    let replicas = u32::from(replicas);
    let updated = updated.min(replicas);
    let ready = ready.min(replicas);
    let percent = (updated * 100).checked_div(replicas).unwrap_or(100) as u8;
    ShardRolloutStatus {
        updated_replicas: updated,
        ready_replicas: ready,
        replicas,
        percent,
        complete: updated == replicas && ready == replicas,
    }
}

fn shard_status(
    shard: &SymbolShard,
    catalog: &Catalog,
    observations: &Observations,
    observed_generation: u64,
    rollout: Option<&ShardRolloutStatus>,
    release_block: Option<&ReleaseBlock>,
    capacity_block: Option<&CapacityBlock>,
) -> ShardStatus {
    let deployments = catalog.shard_deployments(&shard.name);
    let active: Vec<&SymbolDeployment> = deployments
        .iter()
        .copied()
        .filter(|deployment| deployment.spec.desired_state != DeploymentState::Disabled)
        .collect();
    let totals = per_pod_totals(shard, &active);
    let mut symbols: Vec<ShardSymbolStatus> = deployments
        .iter()
        .filter_map(|deployment| {
            let symbol = catalog.symbols.get(&deployment.spec.symbol_ref)?;
            let observation = observations.get(&deployment.name);
            Some(ShardSymbolStatus {
                name: symbol.name.clone(),
                deployment_ref: deployment.name.clone(),
                generation: deployment.spec.generation,
                slot: deployment.spec.placement.slot,
                http_port: deployment.spec.placement.http_port,
                leader_pod: observation.and_then(|observation| {
                    observation
                        .leader_pod
                        .map(|pod| format!("{}-{pod}", shard.workload_name()))
                }),
                leader_addr: observation.and_then(|observation| observation.leader_addr.clone()),
                ready: observation
                    .is_some_and(|observation| observation.ready && observation.configured),
                applied_index: observation.and_then(|observation| observation.applied_index),
                lag: observation.and_then(|observation| observation.lag),
                config_hash: desired_config_hash(deployment, symbol),
            })
        })
        .collect();
    symbols.sort_by_key(|symbol| symbol.slot);

    let nodes: Vec<ShardNodeStatus> = (0..shard.spec.replicas)
        .map(|pod| ShardNodeStatus {
            name: format!("{}-{pod}", shard.workload_name()),
            id: pod,
            ready: !active.is_empty()
                && active.iter().all(|deployment| {
                    observations
                        .get(&deployment.name)
                        .and_then(|observation| observation.pods.iter().find(|row| row.pod == pod))
                        .is_some_and(|row| row.ready)
                }),
            processes: active.len() as u16,
        })
        .collect();

    let ready_count = active
        .iter()
        .filter(|deployment| {
            observations
                .get(&deployment.name)
                .is_some_and(|observation| observation.ready && observation.configured)
        })
        .count();
    let any_pod_ready = active.iter().any(|deployment| {
        observations
            .get(&deployment.name)
            .is_some_and(|observation| observation.pods.iter().any(|pod| pod.ready))
    });
    let rollout_active = rollout.is_some_and(|rollout| !rollout.complete);
    let phase = if active.is_empty() {
        Phase::Reserved
    } else if ready_count == active.len() {
        Phase::Ready
    } else if rollout_active && any_pod_ready {
        Phase::Progressing
    } else if ready_count > 0 || any_pod_ready {
        Phase::Degraded
    } else {
        Phase::Pending
    };
    let ready = if phase == Phase::Ready {
        Condition::true_("Ready")
    } else {
        Condition::false_(
            "Ready",
            if phase == Phase::Reserved {
                "Reserved"
            } else {
                "PodsNotReady"
            },
        )
    };
    let progress = if release_block.is_some() {
        Condition::false_("Progressing", "ReleaseBlocked")
    } else if capacity_block.is_some() {
        Condition::false_("Progressing", "CapacityBlocked")
    } else if matches!(phase, Phase::Ready | Phase::Reserved)
        && rollout.is_none_or(|rollout| rollout.complete)
    {
        // A reserved shard (no active processes: freshly reserved, or every symbol stopped with
        // the stop rollout finished) has nothing to roll. Without this branch it would report
        // `Progressing=True` forever, and the console would show `stopping…` and permanently
        // disable start.
        Condition::false_(
            "Progressing",
            if phase == Phase::Reserved {
                "Reserved"
            } else {
                "Settled"
            },
        )
    } else {
        Condition::true_("Progressing")
    };
    let release = match release_block {
        Some(block) => Condition {
            kind: "ReleaseCompatible".to_string(),
            status: "False".to_string(),
            reason: Some(block.reason.clone()),
            message: Some(block.message.clone()),
        },
        None => Condition::true_("ReleaseCompatible"),
    };
    let capacity = match capacity_block {
        Some(block) => Condition {
            kind: "CapacityAvailable".to_string(),
            status: "False".to_string(),
            reason: Some(block.reason.clone()),
            message: Some(block.message.clone()),
        },
        None => Condition::true_("CapacityAvailable"),
    };
    ShardStatus {
        observed_generation,
        phase,
        members_per_process: shard.spec.replicas,
        capacity: crate::model::ShardCapacity {
            processes: totals.processes as u16,
            cpu_request: format_cpu(totals.cpu_request_millis),
            memory_request: format_bytes(totals.memory_request_bytes),
            storage_request: shard.spec.storage.size.clone(),
        },
        symbols,
        nodes,
        rollout: rollout.cloned(),
        release_block: release_block.cloned(),
        capacity_block: capacity_block.cloned(),
        conditions: vec![ready, progress, release, capacity],
    }
}

fn symbol_status(
    existing: &TradingSymbolStatus,
    deployment: Option<&SymbolDeployment>,
    deployment_status: Option<&DeploymentStatus>,
) -> TradingSymbolStatus {
    let mut status = existing.clone();
    if let (Some(deployment), Some(deployment_status)) = (deployment, deployment_status) {
        status.phase = if deployment.spec.desired_state == DeploymentState::Disabled {
            Phase::Disabled
        } else {
            deployment_status.phase
        };
        status.config_hash = deployment.spec.config_hash.clone();
        status.applied_by = "operator".to_string();
    } else {
        status.phase = Phase::Pending;
    }
    status
}

fn market_data_status(
    service: &MarketDataService,
    catalog: &Catalog,
    observation: Option<&MarketDataObservation>,
    render_failed: bool,
) -> crate::model::MarketDataServiceStatus {
    use crate::model::MarketDataServiceStatus;

    let active = catalog.market_data_symbols(service);
    if active.is_empty() && !service.spec.discovery.k8s {
        return MarketDataServiceStatus {
            phase: Phase::Disabled,
            conditions: vec![Condition::false_("FeedReady", "NoActiveSymbols")],
            replicas: 0,
            ready_replicas: 0,
            symbols: Vec::new(),
            message: "no active symbols; deployment scaled to zero".to_string(),
            previous_image: service.status.previous_image.clone(),
            previous_release: service.status.previous_release.clone(),
        };
    }
    let observation = observation.cloned().unwrap_or_default();
    // HPA owns the live replica count; `spec.replicas` is only the upper bound
    // when `autoscaling.maxReplicas` is unset. Use the Deployment's observed
    // desired count so scaling to the HPA minimum of one reads as Ready.
    let desired = observation.replicas.max(if service.spec.paused {
        0
    } else {
        service.spec.min_replicas()
    });
    let image_pinned = service.spec.image.contains("@sha256:");
    let release_compatible = active.iter().all(|name| {
        catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == *name)
            .and_then(|deployment| catalog.shards.get(&deployment.spec.shard_ref))
            .is_none_or(|shard| {
                shard.spec.release.wire_version == service.spec.release.wire_version
            })
    });
    let all_symbols_ready = observation.feed_ready;
    let ready_replicas = observation.ready_replicas;
    let mut conditions = Vec::new();
    conditions.push(if ready_replicas > 0 || observation.available {
        Condition::true_("Available")
    } else {
        Condition::false_("DeploymentUnavailable", "NoReadyReplicas")
    });
    conditions.push(if all_symbols_ready {
        Condition::true_("FeedReady")
    } else {
        Condition::false_("FeedNotReady", "SymbolFeedUnavailable")
    });
    conditions.push(if image_pinned {
        Condition::true_("ImagePinned")
    } else {
        Condition::false_("MutableImageTag", "ImageTagNotDigest")
    });
    conditions.push(if release_compatible {
        Condition::true_("ReleaseCompatible")
    } else {
        Condition::false_("IncompatibleRelease", "WireVersionMismatch")
    });
    if service.spec.paused {
        conditions.push(Condition::true_("Paused"));
    }

    let phase = if service.spec.paused {
        Phase::Disabled
    } else if render_failed || !release_compatible {
        Phase::Failed
    } else if ready_replicas == 0 {
        if observation.replicas > 0 {
            Phase::Degraded
        } else {
            Phase::Pending
        }
    } else if ready_replicas < desired {
        Phase::Progressing
    } else if !all_symbols_ready {
        Phase::Degraded
    } else {
        Phase::Ready
    };
    let message = if service.spec.paused {
        "paused by spec".to_string()
    } else if render_failed {
        "render rejected; see operator logs for the validation error".to_string()
    } else if !release_compatible {
        "market-data release does not match every engine shard wire version".to_string()
    } else if let Some(error) = observation.error.as_deref() {
        error.to_string()
    } else if !observation.message.is_empty() {
        observation.message.clone()
    } else {
        format!(
            "{ready_replicas}/{desired} replicas ready; {} symbols ready",
            observation
                .symbols
                .iter()
                .filter(|symbol| symbol.ready)
                .count()
        )
    };

    MarketDataServiceStatus {
        phase,
        conditions,
        replicas: observation.replicas,
        ready_replicas,
        symbols: observation.symbols,
        message,
        // The live observation carries no rollback history; keep what the last image update
        // recorded so operator status writes never discard it.
        previous_image: service.status.previous_image.clone(),
        previous_release: service.status.previous_release.clone(),
    }
}

#[derive(Debug, Clone, Default)]
struct LedgerObservation {
    replicas: u16,
    ready_replicas: u16,
    pods: Vec<Pod>,
    leader_pod: Option<String>,
    leader_id: Option<u64>,
    term: Option<u64>,
    seq: Option<u64>,
    /// Replicated count of targets latched close-only (`ledger_targets_close_only`).
    close_only_targets: Option<u64>,
    error: Option<String>,
}

fn ledger_metric_u64(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let value = line.strip_prefix(name)?.trim();
        value.parse().ok()
    })
}

fn ledger_metric_is_leader(text: &str) -> bool {
    text.lines().any(|line| {
        line.starts_with("ledger_raft_state{")
            && line.contains("state=\"Leader\"")
            && line.trim_end().ends_with(" 1")
    })
}

fn ledger_voter_pods(pods: Vec<Pod>, stateful_set: &str) -> Vec<Pod> {
    pods.into_iter()
        .filter(|pod| {
            pod.metadata
                .owner_references
                .as_ref()
                .is_some_and(|references| {
                    references.iter().any(|reference| {
                        reference.kind == "StatefulSet" && reference.name == stateful_set
                    })
                })
        })
        .collect()
}

async fn observe_ledger_services(
    client: &Client,
    catalog: &Catalog,
    http: &reqwest::Client,
) -> BTreeMap<String, LedgerObservation> {
    let mut observations = BTreeMap::new();
    for service in catalog.ledger_services.values() {
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let mut observation = LedgerObservation::default();
        match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => {
                let status = stateful_set.status.clone().unwrap_or_default();
                observation.replicas = status.replicas.max(0) as u16;
                observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => observation.error = Some(format!("{name}: {error}")),
        }
        match Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!(
                "app.kubernetes.io/name=match-ledger,app.kubernetes.io/instance={}",
                service.name
            )))
            .await
        {
            Ok(pods) => {
                observation.pods = ledger_voter_pods(pods.items, &name);
                for pod in &observation.pods {
                    if !pod_ready(pod) {
                        continue;
                    }
                    let Some(ip) = pod
                        .status
                        .as_ref()
                        .and_then(|status| status.pod_ip.as_deref())
                    else {
                        continue;
                    };
                    let url = format!(
                        "http://{ip}:{}/metrics",
                        service.spec.api_port.saturating_add(2)
                    );
                    let Ok(response) = http.get(url).timeout(Duration::from_secs(2)).send().await
                    else {
                        continue;
                    };
                    let Ok(text) = response.text().await else {
                        continue;
                    };
                    observation.term = ledger_metric_u64(&text, "ledger_raft_term");
                    observation.leader_id = ledger_metric_u64(&text, "ledger_raft_leader_id");
                    observation.seq = ledger_metric_u64(&text, "ledger_seq");
                    if let Some(close_only) = ledger_metric_u64(&text, "ledger_targets_close_only")
                    {
                        observation.close_only_targets = Some(
                            observation
                                .close_only_targets
                                .map_or(close_only, |previous| previous.max(close_only)),
                        );
                    }
                    if ledger_metric_is_leader(&text) {
                        observation.leader_pod = pod.metadata.name.clone();
                    }
                }
            }
            Err(error) => {
                observation.error = Some(format!(
                    "{}: {error}",
                    observation.error.take().unwrap_or_else(|| name.clone())
                ));
            }
        }
        observations.insert(service.name.clone(), observation);
    }
    observations
}

fn ledger_service_status(
    service: &crate::model::LedgerService,
    observation: &LedgerObservation,
    failed: bool,
) -> LedgerServiceStatus {
    let replicas = observation.replicas;
    let ready = observation.ready_replicas.min(replicas);
    let missing = observation.pods.is_empty();
    let close_only_targets = observation.close_only_targets;
    let close_only_latched = close_only_targets.is_some_and(|count| count > 0);
    let phase = if failed {
        Phase::Failed
    } else if service.spec.paused {
        Phase::Disabled
    } else if missing || replicas == 0 {
        Phase::Pending
    } else if observation.error.is_some() || close_only_latched {
        Phase::Degraded
    } else if ready == replicas {
        Phase::Ready
    } else if ready > 0 {
        Phase::Progressing
    } else {
        Phase::Degraded
    };
    let leader = observation
        .leader_pod
        .as_deref()
        .map(|pod| format!("leader {pod}"))
        .unwrap_or_else(|| "no leader reported".to_string());
    let available_reason = if phase == Phase::Ready {
        None
    } else if close_only_latched && ready == replicas {
        Some("CloseOnlyTargets".to_string())
    } else {
        Some("VotersNotReady".to_string())
    };
    let mut conditions = vec![
        Condition {
            kind: "Available".to_string(),
            status: if phase == Phase::Ready {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: available_reason,
            message: Some(format!("{ready}/{replicas} voters ready")),
        },
        Condition {
            kind: "LeaderElected".to_string(),
            status: if observation.leader_pod.is_some() {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: observation
                .leader_pod
                .is_none()
                .then(|| "NoLeader".to_string()),
            message: Some(leader.clone()),
        },
    ];
    if let Some(count) = close_only_targets {
        conditions.push(Condition {
            kind: "TargetsOpen".to_string(),
            status: if count == 0 { "True" } else { "False" }.to_string(),
            reason: (count > 0).then(|| "CloseOnlyTargets".to_string()),
            message: Some(if count == 0 {
                "0 targets close-only".to_string()
            } else {
                format!(
                    "{count} target(s) latched close-only; inspect router logs and reopen explicitly with ledger-cli open-target or the console"
                )
            }),
        });
    }
    LedgerServiceStatus {
        phase,
        conditions,
        replicas,
        ready_replicas: ready,
        leader_pod: observation.leader_pod.clone(),
        leader_id: observation.leader_id,
        term: observation.term,
        seq: observation.seq,
        message: if failed {
            "render rejected; see operator logs for the validation error".to_string()
        } else if let Some(error) = &observation.error {
            error.clone()
        } else if service.spec.paused {
            "paused by spec".to_string()
        } else if let Some(count) = close_only_targets.filter(|count| *count > 0) {
            format!(
                "{ready}/{replicas} voters ready; {leader}; {count} target(s) latched close-only"
            )
        } else {
            format!("{ready}/{replicas} voters ready; {leader}")
        },
        previous_image: service.status.previous_image.clone(),
    }
}

async fn write_ledger_service_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, LedgerObservation>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for service in view.catalog.ledger_services.values() {
        let observation = observations.get(&service.name).cloned().unwrap_or_default();
        let status = ledger_service_status(service, &observation, failed.contains(&service.name));
        writes += write_status(
            client,
            view,
            CrdKind::LedgerService,
            &service.namespace,
            &service.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

/// Roll one stale perp voter at a time. A voter set that is not fully ready
/// is left alone (so a bad image cannot take the cell below quorum), except a
/// failed/OOMKilled voter is always recreated: it is not contributing to the
/// healthy quorum and waiting for all replicas ready would deadlock recovery.
async fn rollout_perp_ledger_services(client: &Client, catalog: &Catalog) -> Result<usize> {
    let mut actions = 0;
    for service in catalog.perp_ledger_services.values() {
        if service.spec.paused {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let stateful_set = match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => return Err(error).context("get perp ledger StatefulSet for rollout"),
        };
        let update_revision = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.update_revision.clone());
        let Some(update_revision) = update_revision else {
            continue;
        };
        let pods = Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!(
                "app.kubernetes.io/name=match-perp-ledger,app.kubernetes.io/instance={},apps.kubernetes.io/pod-index",
                service.name
            )))
            .await
            .context("list perp ledger pods for rollout")?;
        let voter_pods = ledger_voter_pods(pods.items, &name);
        if voter_pods.is_empty()
            || voter_pods
                .iter()
                .any(|pod| pod.metadata.deletion_timestamp.is_some())
        {
            continue;
        }
        let desired_resources = normalize_ledger_voter_resources(service.spec.resources.as_ref());
        let desired_memory = parse_memory_bytes(&desired_resources.limits.memory).ok();
        let desired_image = Some(service.spec.image.as_str());
        if let Some(pod) =
            failed_voter_for_recovery(&voter_pods, &update_revision, desired_image, desired_memory)
        {
            let failure = pod_failure(pod);
            let Some(pod_name) = pod.metadata.name.clone() else {
                continue;
            };
            ensure_leader()?;
            Api::<Pod>::namespaced(client.clone(), namespace)
                .delete(&pod_name, &DeleteParams::default())
                .await
                .with_context(|| format!("recover failed perp voter {namespace}/{pod_name}"))?;
            info!(
                namespace,
                name = %pod_name,
                ?failure,
                "recovering failed perp voter by recreating its pod"
            );
            actions += 1;
            continue;
        }
        let replicas = service.spec.replicas as usize;
        let ready = voter_pods.iter().filter(|pod| pod_ready(pod)).count();
        if ready < replicas {
            if let Some(pod) = stale_unready_voter_for_rollout(
                &voter_pods,
                &update_revision,
                desired_image,
                desired_memory,
                replicas,
            ) && let Some(pod_name) = pod.metadata.name.clone()
            {
                ensure_leader()?;
                Api::<Pod>::namespaced(client.clone(), namespace)
                    .delete(&pod_name, &DeleteParams::default())
                    .await
                    .with_context(|| {
                        format!(
                            "delete unready stale perp voter {namespace}/{pod_name} for rollout"
                        )
                    })?;
                info!(
                    namespace,
                    name = %pod_name,
                    "deleted unready stale perp voter for one-at-a-time rollout"
                );
                actions += 1;
            }
            continue;
        }
        let stale = voter_pods.iter().find(|pod| {
            pod_stale_for_rollout(pod, &update_revision, desired_image, desired_memory)
        });
        let Some(pod) = stale else { continue };
        let Some(pod_name) = pod.metadata.name.clone() else {
            continue;
        };
        ensure_leader()?;
        Api::<Pod>::namespaced(client.clone(), namespace)
            .delete(&pod_name, &DeleteParams::default())
            .await
            .with_context(|| format!("delete perp voter {namespace}/{pod_name} for rollout"))?;
        info!(namespace, name = %pod_name, "deleted stale perp voter for one-at-a-time rollout");
        actions += 1;
    }
    Ok(actions)
}

#[derive(Debug, Clone, Default)]
pub struct PerpLedgerObservation {
    replicas: u16,
    ready_replicas: u16,
    error: Option<String>,
    /// Replicated contract statuses from the ledger console summary. Delivery
    /// cells use these for the LiveContract lifecycle projection; perpetual
    /// cells leave the map empty.
    pub(crate) ledger_contracts: BTreeMap<u32, String>,
}

async fn observe_perp_ledger_services(
    client: &Client,
    catalog: &Catalog,
) -> BTreeMap<String, PerpLedgerObservation> {
    let mut observations = BTreeMap::new();
    for service in catalog.perp_ledger_services.values() {
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let mut observation = PerpLedgerObservation::default();
        match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => {
                let status = stateful_set.status.clone().unwrap_or_default();
                observation.replicas = status.replicas.max(0) as u16;
                observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => observation.error = Some(format!("{name}: {error}")),
        }
        observations.insert(service.name.clone(), observation);
    }
    observations
}

fn perp_ledger_service_status(
    service: &crate::model::PerpLedgerService,
    observation: &PerpLedgerObservation,
    failed: bool,
) -> PerpLedgerServiceStatus {
    let replicas = observation.replicas;
    let ready = observation.ready_replicas.min(replicas);
    let phase = if failed {
        Phase::Failed
    } else if service.spec.paused {
        Phase::Disabled
    } else if replicas == 0 {
        Phase::Pending
    } else if observation.error.is_some() {
        Phase::Degraded
    } else if ready == replicas {
        Phase::Ready
    } else if ready > 0 {
        Phase::Progressing
    } else {
        Phase::Degraded
    };
    PerpLedgerServiceStatus {
        phase,
        conditions: vec![Condition {
            kind: "Available".to_string(),
            status: if phase == Phase::Ready {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: (phase != Phase::Ready).then(|| "VotersNotReady".to_string()),
            message: Some(format!("{ready}/{replicas} voters ready")),
        }],
        replicas,
        ready_replicas: ready,
        markets: service.spec.markets.len() as u32,
        message: if failed {
            "render rejected; see operator logs for the validation error".to_string()
        } else if let Some(error) = &observation.error {
            error.clone()
        } else if service.spec.paused {
            "paused by spec".to_string()
        } else {
            format!(
                "{ready}/{replicas} voters ready; {} market(s)",
                service.spec.markets.len()
            )
        },
        previous_image: service.status.previous_image.clone(),
    }
}

async fn write_perp_ledger_service_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, PerpLedgerObservation>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for service in view.catalog.perp_ledger_services.values() {
        let observation = observations.get(&service.name).cloned().unwrap_or_default();
        let status =
            perp_ledger_service_status(service, &observation, failed.contains(&service.name));
        writes += write_status(
            client,
            view,
            CrdKind::PerpLedgerService,
            &service.namespace,
            &service.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

/// Roll one stale delivery-ledger voter at a time. Multi-voter cells are only
/// rolled while a quorum remains ready; failed/OOMKilled voters are always
/// recreated so recovery does not deadlock. Worker supervisor pods share the
/// app labels but are filtered out by owner reference.
async fn rollout_delivery_ledger_services(client: &Client, catalog: &Catalog) -> Result<usize> {
    let mut actions = 0;
    for service in catalog.delivery_ledger_services.values() {
        if service.spec.paused {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let stateful_set = match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => {
                return Err(error).context("get delivery ledger StatefulSet for rollout");
            }
        };
        let update_revision = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.update_revision.clone());
        let Some(update_revision) = update_revision else {
            continue;
        };
        let pods = Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!(
                "app.kubernetes.io/name=match-delivery-ledger,app.kubernetes.io/instance={},apps.kubernetes.io/pod-index",
                service.name
            )))
            .await
            .context("list delivery ledger pods for rollout")?;
        let voter_pods = ledger_voter_pods(pods.items, &name);
        if voter_pods.is_empty()
            || voter_pods
                .iter()
                .any(|pod| pod.metadata.deletion_timestamp.is_some())
        {
            continue;
        }
        let desired_resources = normalize_ledger_voter_resources(service.spec.resources.as_ref());
        let desired_memory = parse_memory_bytes(&desired_resources.limits.memory).ok();
        let desired_image = Some(service.spec.image.as_str());
        if let Some(pod) =
            failed_voter_for_recovery(&voter_pods, &update_revision, desired_image, desired_memory)
        {
            let failure = pod_failure(pod);
            let Some(pod_name) = pod.metadata.name.clone() else {
                continue;
            };
            ensure_leader()?;
            Api::<Pod>::namespaced(client.clone(), namespace)
                .delete(&pod_name, &DeleteParams::default())
                .await
                .with_context(|| format!("recover failed delivery voter {namespace}/{pod_name}"))?;
            info!(
                namespace,
                name = %pod_name,
                ?failure,
                "recovering failed delivery voter by recreating its pod"
            );
            actions += 1;
            continue;
        }
        let replicas = service.spec.replicas as usize;
        let ready = voter_pods.iter().filter(|pod| pod_ready(pod)).count();
        if ready < replicas {
            if let Some(pod) = stale_unready_voter_for_rollout(
                &voter_pods,
                &update_revision,
                desired_image,
                desired_memory,
                replicas,
            ) && let Some(pod_name) = pod.metadata.name.clone()
            {
                ensure_leader()?;
                Api::<Pod>::namespaced(client.clone(), namespace)
                    .delete(&pod_name, &DeleteParams::default())
                    .await
                    .with_context(|| {
                        format!(
                            "delete unready stale delivery voter {namespace}/{pod_name} for rollout"
                        )
                    })?;
                info!(
                    namespace,
                    name = %pod_name,
                    "deleted unready stale delivery voter for one-at-a-time rollout"
                );
                actions += 1;
            }
            continue;
        }
        let stale = voter_pods.iter().find(|pod| {
            pod_stale_for_rollout(pod, &update_revision, desired_image, desired_memory)
        });
        let Some(pod) = stale else { continue };
        let Some(pod_name) = pod.metadata.name.clone() else {
            continue;
        };
        ensure_leader()?;
        Api::<Pod>::namespaced(client.clone(), namespace)
            .delete(&pod_name, &DeleteParams::default())
            .await
            .with_context(|| format!("delete delivery voter {namespace}/{pod_name} for rollout"))?;
        info!(
            namespace,
            name = %pod_name,
            "deleted stale delivery voter for one-at-a-time rollout"
        );
        actions += 1;
    }
    Ok(actions)
}

async fn observe_delivery_ledger_services(
    client: &Client,
    catalog: &Catalog,
    http: &reqwest::Client,
) -> BTreeMap<String, PerpLedgerObservation> {
    let mut observations = BTreeMap::new();
    for service in catalog.delivery_ledger_services.values() {
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let mut observation = PerpLedgerObservation::default();
        match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => {
                let status = stateful_set.status.clone().unwrap_or_default();
                observation.replicas = status.replicas.max(0) as u16;
                observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => observation.error = Some(format!("{name}: {error}")),
        }
        observation.ledger_contracts = fetch_delivery_ledger_statuses(http, service, namespace)
            .await
            .unwrap_or_default();
        observations.insert(service.name.clone(), observation);
    }
    observations
}

fn delivery_ledger_service_status(
    service: &crate::model::DeliveryLedgerService,
    observation: &PerpLedgerObservation,
    failed: bool,
) -> DeliveryLedgerServiceStatus {
    let replicas = observation.replicas;
    let ready = observation.ready_replicas.min(replicas);
    let phase = if failed {
        Phase::Failed
    } else if service.spec.paused {
        Phase::Disabled
    } else if replicas == 0 {
        Phase::Pending
    } else if observation.error.is_some() {
        Phase::Degraded
    } else if ready == replicas {
        Phase::Ready
    } else if ready > 0 {
        Phase::Progressing
    } else {
        Phase::Degraded
    };
    let contracts = service.spec.contracts.len() as u32;
    DeliveryLedgerServiceStatus {
        phase,
        conditions: vec![Condition {
            kind: "Available".to_string(),
            status: if phase == Phase::Ready {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: (phase != Phase::Ready).then(|| "VotersNotReady".to_string()),
            message: Some(format!("{ready}/{replicas} voters ready")),
        }],
        replicas,
        ready_replicas: ready,
        contracts,
        message: if failed {
            "render rejected; see operator logs for the validation error".to_string()
        } else if let Some(error) = &observation.error {
            error.clone()
        } else if service.spec.paused {
            "paused by spec".to_string()
        } else {
            format!("{ready}/{replicas} voters ready; {contracts} contract(s)")
        },
        previous_image: service.status.previous_image.clone(),
    }
}

async fn write_delivery_ledger_service_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, PerpLedgerObservation>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for service in view.catalog.delivery_ledger_services.values() {
        let observation = observations.get(&service.name).cloned().unwrap_or_default();
        let status =
            delivery_ledger_service_status(service, &observation, failed.contains(&service.name));
        writes += write_status(
            client,
            view,
            CrdKind::DeliveryLedgerService,
            &service.namespace,
            &service.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

async fn rollout_option_ledger_services(client: &Client, catalog: &Catalog) -> Result<usize> {
    let mut actions = 0;
    for service in catalog.option_ledger_services.values() {
        if service.spec.paused {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let stateful_set = match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => return Err(error).context("get option ledger StatefulSet for rollout"),
        };
        let update_revision = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.update_revision.clone());
        let Some(update_revision) = update_revision else {
            continue;
        };
        let pods = Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!(
                "app.kubernetes.io/name=match-options-ledger,app.kubernetes.io/instance={}",
                service.name
            )))
            .await
            .context("list option ledger pods for rollout")?;
        // Option ledger workers share the service labels. A one-voter rollout
        // must only inspect pods owned by the StatefulSet, or it will delete a
        // healthy bridge/dispatcher pod as if it were a stale voter.
        let voter_pods = ledger_voter_pods(pods.items, &name);
        if voter_pods.is_empty()
            || voter_pods
                .iter()
                .any(|pod| pod.metadata.deletion_timestamp.is_some())
        {
            continue;
        }
        let desired_resources = normalize_ledger_voter_resources(service.spec.resources.as_ref());
        let desired_memory = parse_memory_bytes(&desired_resources.limits.memory).ok();
        let desired_image = Some(service.spec.image.as_str());
        if let Some(pod) =
            failed_voter_for_recovery(&voter_pods, &update_revision, desired_image, desired_memory)
        {
            let failure = pod_failure(pod);
            let Some(pod_name) = pod.metadata.name.clone() else {
                continue;
            };
            ensure_leader()?;
            Api::<Pod>::namespaced(client.clone(), namespace)
                .delete(&pod_name, &DeleteParams::default())
                .await
                .with_context(|| format!("recover failed option voter {namespace}/{pod_name}"))?;
            info!(
                namespace,
                name = %pod_name,
                ?failure,
                "recovering failed option voter by recreating its pod"
            );
            actions += 1;
            continue;
        }
        let replicas = service.spec.replicas as usize;
        let ready = voter_pods.iter().filter(|pod| pod_ready(pod)).count();
        if ready < replicas {
            if let Some(pod) = stale_unready_voter_for_rollout(
                &voter_pods,
                &update_revision,
                desired_image,
                desired_memory,
                replicas,
            ) && let Some(pod_name) = pod.metadata.name.clone()
            {
                ensure_leader()?;
                Api::<Pod>::namespaced(client.clone(), namespace)
                    .delete(&pod_name, &DeleteParams::default())
                    .await
                    .with_context(|| {
                        format!(
                            "delete unready stale option voter {namespace}/{pod_name} for rollout"
                        )
                    })?;
                info!(
                    namespace,
                    name = %pod_name,
                    "deleted unready stale option voter for one-at-a-time rollout"
                );
                actions += 1;
            }
            continue;
        }
        let stale = voter_pods.iter().find(|pod| {
            pod_stale_for_rollout(pod, &update_revision, desired_image, desired_memory)
        });
        let Some(pod) = stale else { continue };
        let Some(pod_name) = pod.metadata.name.clone() else {
            continue;
        };
        ensure_leader()?;
        Api::<Pod>::namespaced(client.clone(), namespace)
            .delete(&pod_name, &DeleteParams::default())
            .await
            .with_context(|| format!("delete option voter {namespace}/{pod_name} for rollout"))?;
        info!(namespace, name = %pod_name, "deleted stale option voter for one-at-a-time rollout");
        actions += 1;
    }
    Ok(actions)
}

/// One console summary request per ledger cell. Returns `None` when the
/// status listener is unreachable or the payload is malformed.
struct OptionLedgerSummary {
    contracts: std::collections::BTreeMap<u32, String>,
    /// Ledger contract and target ids keyed by the engine `symbol_id`
    /// reported in each contract spec. Manifest-owned static chains use a
    /// different symbol-id range from their ledger contract ids.
    contracts_by_symbol_id: std::collections::BTreeMap<u32, OptionLedgerContractRef>,
    settlements: std::collections::BTreeMap<u32, LiveContractSettlement>,
}

#[derive(Clone, Copy, Debug)]
struct OptionLedgerContractRef {
    contract: u32,
    target: u64,
}

async fn fetch_option_ledger_summary(
    http: &reqwest::Client,
    service: &crate::model::OptionLedgerService,
    namespace: &str,
) -> Option<OptionLedgerSummary> {
    let console_url = format!(
        "http://{}-console.{namespace}.svc.cluster.local:{}/console/api/summary",
        dns_label(&service.name),
        service.spec.api_port.saturating_add(2)
    );
    let response = http
        .get(&console_url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    parse_option_ledger_summary(&value)
}

fn parse_option_ledger_summary(value: &Value) -> Option<OptionLedgerSummary> {
    let contracts = value.get("contracts")?.as_array()?;
    let mut statuses = std::collections::BTreeMap::new();
    let mut contracts_by_symbol_id = std::collections::BTreeMap::new();
    for contract in contracts {
        let id = contract
            .get("contract_id")
            .or_else(|| contract.get("contractId"))
            .and_then(Value::as_u64);
        let status = contract.get("status").and_then(Value::as_str);
        if let (Some(id), Some(status)) = (id, status)
            && let Ok(id) = u32::try_from(id)
        {
            statuses.insert(id, status.to_string());
            if let Some(symbol_id) = contract
                .get("symbol_id")
                .or_else(|| contract.get("symbolId"))
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
            {
                let target = contract
                    .get("target")
                    .or_else(|| contract.get("targetId"))
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(id));
                contracts_by_symbol_id.insert(
                    symbol_id,
                    OptionLedgerContractRef {
                        contract: id,
                        target,
                    },
                );
            }
        }
    }
    let mut settlements = std::collections::BTreeMap::new();
    for record in value
        .get("settlements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(contract) = record
            .get("contract")
            .or_else(|| record.get("contract_id"))
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
        else {
            continue;
        };
        let price = json_decimal(
            record
                .get("settlement_price")
                .or_else(|| record.get("price")),
        );
        if price.is_empty() {
            continue;
        }
        let evidence = record
            .get("evidence")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (sources, quorum_bps) = parse_settlement_evidence(&evidence);
        settlements.insert(
            contract,
            LiveContractSettlement {
                price,
                ts_ms: record
                    .get("settlement_ts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                epoch: record.get("epoch").and_then(Value::as_u64).unwrap_or(0),
                sources,
                quorum_bps,
                evidence,
                ledger_seq: record
                    .get("created_seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
        );
    }
    Some(OptionLedgerSummary {
        contracts: statuses,
        contracts_by_symbol_id,
        settlements,
    })
}

fn json_decimal(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// The expiry worker encodes the accepted-source count/quorum and source
/// labels in `evidence`; the ledger record itself stays compact.
fn parse_settlement_evidence(evidence: &str) -> (Vec<String>, u32) {
    let mut sources = Vec::new();
    let mut quorum_bps = 0;
    for part in evidence.split(';') {
        if let Some(value) = part.strip_prefix("sources=") {
            sources = value
                .split('|')
                .map(str::trim)
                .filter(|source| !source.is_empty())
                .map(str::to_string)
                .collect();
        } else if let Some(value) = part.strip_prefix("quorum_bps=") {
            quorum_bps = value.trim().parse::<u32>().unwrap_or(0);
        }
    }
    (sources, quorum_bps)
}

#[derive(Debug, Clone, Default)]
pub struct OptionLedgerObservation {
    pub replicas: u16,
    pub ready_replicas: u16,
    pub registered_contracts: u16,
    pub discovery_ready: bool,
    pub discovery_message: String,
    /// Per-symbol market-data readiness from `/ready` (or the registration
    /// fallback when the cell has no active market-data service).
    pub symbol_ready: std::collections::BTreeMap<String, bool>,
    /// Replicated contract status from the ledger console summary.
    pub ledger_contracts: std::collections::BTreeMap<u32, String>,
    /// Immutable expiry settlement records keyed by contract (#53d).
    pub settlements: std::collections::BTreeMap<u32, LiveContractSettlement>,
    /// Running worker supervisor process names (`expiry-<shard>-<revision>`,
    /// `risk-<shard>`, dispatcher/ingestor/bridge).
    pub worker_processes: std::collections::BTreeSet<String>,
    /// Contracts carried by the running batched risk children (`--contract`).
    /// A batched child covers many contracts, so readiness checks membership
    /// here instead of expecting one `risk-<id>` process per contract.
    pub risk_contracts: std::collections::BTreeSet<u32>,
    /// True when at least one worker supervisor answered; false means the
    /// worker readiness check is skipped (no supervisors rendered).
    pub workers_observed: bool,
    pub error: Option<String>,
}

/// Contracts carried by one running risk child (`--contract <id>` pairs).
fn risk_contract_args(worker: &Value) -> Vec<u32> {
    let Some(args) = worker.get("args").and_then(Value::as_array) else {
        return Vec::new();
    };
    args.windows(2)
        .filter(|pair| pair[0].as_str() == Some("--contract"))
        .filter_map(|pair| pair[1].as_str().and_then(|value| value.parse::<u32>().ok()))
        .collect()
}

#[derive(Debug, Default)]
struct MarketDataProbe {
    replicas: usize,
    ready: BTreeMap<String, usize>,
    history: BTreeMap<String, usize>,
    errors: Vec<String>,
}

fn required_market_data_quorum(policy: &str, total: usize) -> usize {
    if total == 0 {
        return 0;
    }
    let policy = policy.trim().to_ascii_lowercase();
    let required = match policy.as_str() {
        "" | "all" => total,
        "majority" => total / 2 + 1,
        "any" => 1,
        other => other.parse::<usize>().unwrap_or(total),
    };
    required.clamp(1, total)
}

/// Probe every pod, not the Service ClusterIP: a Service URL load-balances
/// to one replica and cannot prove a multi-replica quorum.
async fn probe_market_data_service(
    client: &Client,
    service: &crate::model::MarketDataService,
    namespace: &str,
    http: &reqwest::Client,
) -> MarketDataProbe {
    let mut probe = MarketDataProbe::default();
    let selector = format!("{MARKET_DATA_LABEL}={}", service.name);
    let pods = Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&selector))
        .await;
    let pods = match pods {
        Ok(list) => list.items,
        Err(error) => {
            probe
                .errors
                .push(format!("list pods {}: {error}", service.name));
            probe.replicas = service.spec.replicas as usize;
            return probe;
        }
    };
    let pod_count = pods
        .iter()
        .filter(|pod| {
            pod.status
                .as_ref()
                .and_then(|status| status.pod_ip.as_ref())
                .is_some()
        })
        .count();
    probe.replicas = (service.spec.replicas as usize).max(pod_count);
    for pod in pods {
        let Some(ip) = pod
            .status
            .as_ref()
            .and_then(|status| status.pod_ip.as_deref())
        else {
            continue;
        };
        let url = format!(
            "http://{ip}:{}/discovery/status",
            service.spec.websocket.port
        );
        let response = match http.get(&url).timeout(Duration::from_secs(2)).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                probe
                    .errors
                    .push(format!("{ip}: HTTP {}", response.status()));
                continue;
            }
            Err(error) => {
                probe.errors.push(format!("{ip}: {error}"));
                continue;
            }
        };
        let status = match response.json::<Value>().await {
            Ok(status) => status,
            Err(error) => {
                probe
                    .errors
                    .push(format!("{ip}: invalid discovery status: {error}"));
                continue;
            }
        };
        let Some(symbols) = status.get("symbols").and_then(Value::as_object) else {
            continue;
        };
        for (symbol, entry) in symbols {
            if entry.get("state").and_then(Value::as_str) == Some("ready") {
                *probe.ready.entry(symbol.clone()).or_insert(0) += 1;
            }
            if entry.get("history_ready").and_then(Value::as_bool) == Some(true) {
                *probe.history.entry(symbol.clone()).or_insert(0) += 1;
            }
        }
    }
    probe
}

async fn observe_option_ledger_services(
    client: &Client,
    catalog: &Catalog,
    http: &reqwest::Client,
) -> BTreeMap<String, OptionLedgerObservation> {
    let mut observations = BTreeMap::new();
    for service in catalog.option_ledger_services.values() {
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let mut observation = OptionLedgerObservation::default();
        match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => {
                let status = stateful_set.status.clone().unwrap_or_default();
                observation.replicas = status.replicas.max(0) as u16;
                observation.ready_replicas = status.ready_replicas.unwrap_or(0).max(0) as u16;
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => observation.error = Some(format!("{name}: {error}")),
        }
        let api = Api::<DynamicObject>::namespaced_with(
            client.clone(),
            namespace,
            &WorkloadKind::MarketDataRegistration.api_resource(),
        );
        let selector = format!("{OPTION_LEDGER_SERVICE_LABEL}={}", service.name);
        let registrations = match api.list(&ListParams::default().labels(&selector)).await {
            Ok(list) => list.items.len() as u16,
            Err(error) => {
                observation.discovery_message =
                    format!("cannot list MarketDataRegistration objects: {error}");
                0
            }
        };
        observation.registered_contracts = registrations;
        // One summary request per ledger cell gives the replicated contract
        // statuses; the compact chain projection uses them to gate `Settled`
        // and readiness (#56/D1b).
        if let Some(summary) = fetch_option_ledger_summary(http, service, namespace).await {
            observation.ledger_contracts = summary.contracts;
            observation.settlements = summary.settlements;
        }
        // Worker supervisors expose `/processes` on :9090 from their pod IPs.
        // The operator reaches them over the pod network; no Service is added.
        let pod_api = Api::<Pod>::namespaced(client.clone(), namespace);
        let worker_selector = format!(
            "app.kubernetes.io/instance={},matching.io/option-role in (expiry,risk,workers)",
            service.name
        );
        if let Ok(list) = pod_api
            .list(&ListParams::default().labels(&worker_selector))
            .await
        {
            for pod in list.items {
                let Some(ip) = pod.status.as_ref().and_then(|status| status.pod_ip.clone()) else {
                    continue;
                };
                let url = format!("http://{ip}:9090/processes");
                if let Ok(response) = http.get(&url).timeout(Duration::from_secs(2)).send().await
                    && response.status().is_success()
                    && let Ok(value) = response.json::<Value>().await
                {
                    observation.workers_observed = true;
                    // `running`, not `desired`: a crash-looping worker must
                    // keep the date out of ChainReady.
                    if let Some(running) = value.get("running").and_then(Value::as_array) {
                        for worker in running {
                            let Some(name) = worker.get("name").and_then(Value::as_str) else {
                                continue;
                            };
                            observation.worker_processes.insert(name.to_string());
                            if name.starts_with("risk-") {
                                observation
                                    .risk_contracts
                                    .extend(risk_contract_args(worker));
                            }
                        }
                    }
                }
            }
        }
        let expected = service.spec.contracts.len() as u16;
        let mut services = 0usize;
        let mut ready = 0usize;
        let mut messages = Vec::new();
        let mut probes: BTreeMap<String, MarketDataProbe> = BTreeMap::new();
        for binding in &service.spec.contracts {
            let Some(series) = catalog.option_series.get(&binding.series) else {
                messages.push(format!("series {} missing", binding.series));
                continue;
            };
            let symbol = series.spec.symbol.as_str();
            let market_data = catalog
                .market_data_services
                .values()
                .filter(|candidate| {
                    !candidate.spec.paused
                        && candidate.spec.cell == service.spec.cell
                        && (catalog
                            .market_data_symbols(candidate)
                            .iter()
                            .any(|name| name == symbol)
                            || candidate.spec.discovery.k8s)
                })
                .min_by_key(|candidate| {
                    (
                        catalog.market_data_symbols(candidate).len(),
                        candidate.name.as_str(),
                    )
                });
            let Some(market_data) = market_data else {
                messages.push(format!("{symbol}: no market-data service"));
                continue;
            };
            services += 1;
            let md_namespace = if market_data.namespace.is_empty() {
                namespace
            } else {
                market_data.namespace.as_str()
            };
            let probe_key = format!("{md_namespace}/{}", market_data.name);
            if !probes.contains_key(&probe_key) {
                let probe =
                    probe_market_data_service(client, market_data, md_namespace, http).await;
                probes.insert(probe_key.clone(), probe);
            }
            let probe = &probes[&probe_key];
            let required = required_market_data_quorum(
                &market_data.spec.discovery.ready_quorum,
                probe.replicas,
            );
            let ready_count = probe.ready.get(symbol).copied().unwrap_or(0);
            let history_count = probe.history.get(symbol).copied().unwrap_or(0);
            // A read-only history replica correctly reports false; only require
            // a writer when this service is configured to own bars.
            let require_history = market_data
                .spec
                .history
                .as_ref()
                .is_some_and(|history| !history.read_only);
            let symbol_ready = probe.replicas > 0
                && ready_count >= required
                && (!require_history || history_count >= 1);
            observation
                .symbol_ready
                .insert(symbol.to_string(), symbol_ready);
            if symbol_ready {
                ready += 1;
            } else {
                messages.push(format!(
                    "{symbol}: {ready_count}/{required} replicas ready ({} total), {history_count} history writer(s)",
                    probe.replicas
                ));
            }
        }
        if expected == 0 {
            observation.discovery_ready = true;
            observation.discovery_message = "no contracts".to_string();
        } else if services == 0 {
            // A cell without a market-data service keeps the static feed; do
            // not block ledger readiness, but still require the registration
            // objects when the renderer produced them.
            observation.discovery_ready = registrations >= expected;
            for binding in &service.spec.contracts {
                if let Some(series) = catalog.option_series.get(&binding.series) {
                    observation
                        .symbol_ready
                        .insert(series.spec.symbol.clone(), registrations >= expected);
                }
            }
            observation.discovery_message =
                "no active market-data service; registration only".to_string();
        } else {
            observation.discovery_ready = registrations >= expected && ready == services;
            observation.discovery_message = if messages.is_empty() {
                format!(
                    "{registrations}/{expected} registrations; {ready}/{services} contracts at quorum"
                )
            } else {
                messages.join("; ")
            };
        }
        observations.insert(service.name.clone(), observation);
    }
    observations
}

fn phase_rank(phase: Phase) -> u8 {
    match phase {
        Phase::Listed => 1,
        Phase::Trading => 2,
        Phase::CloseOnly => 3,
        Phase::Expired => 4,
        Phase::Settling => 5,
        Phase::Settled => 6,
        Phase::Delisted => 7,
        _ => 0,
    }
}

fn ledger_contract_phase(status: &str) -> Option<Phase> {
    match status.trim().to_ascii_lowercase().as_str() {
        "draft" => Some(Phase::Pending),
        "listed" => Some(Phase::Listed),
        "trading" => Some(Phase::Trading),
        "closeonly" | "close_only" => Some(Phase::CloseOnly),
        "expiryhalt" | "expiry_halt" | "expired" => Some(Phase::Expired),
        "settling" => Some(Phase::Settling),
        "settled" => Some(Phase::Settled),
        "delisted" => Some(Phase::Delisted),
        _ => None,
    }
}

/// Ledger-aware phase projection (#56/D3): the calendar drives listing and
/// close-only, but `Settling`/`Settled`/`Delisted` are only projected when the
/// replicated ledger agrees. A calendar `Settled` without a ledger settlement
/// becomes `Settling` (and the operator raises `SettlementPending`); a ledger
/// phase further along than the calendar is never regressed. A missing ledger
/// contract for a CR that is already `Delisted` means the terminal ring
/// archived it, so `Delisted` stays.
fn ledger_aware_phase(
    calendar: Phase,
    ledger: Option<Phase>,
    calendar_message: String,
) -> (Phase, String) {
    let Some(ledger) = ledger else {
        return match calendar {
            Phase::Delisted => (Phase::Delisted, calendar_message),
            Phase::Settled => (
                Phase::Settling,
                "calendar settled but the ledger contract is missing".to_string(),
            ),
            _ => (calendar, calendar_message),
        };
    };
    match calendar {
        Phase::Settled => match ledger {
            Phase::Settled | Phase::Delisted => (ledger, format!("ledger reports {ledger:?}")),
            _ => (
                Phase::Settling,
                format!("calendar settled but ledger reports {ledger:?}"),
            ),
        },
        Phase::Delisted => match ledger {
            Phase::Delisted => (Phase::Delisted, format!("ledger reports {ledger:?}")),
            Phase::Settled => (
                Phase::Settled,
                "settled; delist pending in the ledger".to_string(),
            ),
            _ => (
                ledger,
                format!("calendar delisted but ledger reports {ledger:?}"),
            ),
        },
        _ if phase_rank(ledger) > phase_rank(calendar) => {
            (ledger, format!("ledger reports {ledger:?}"))
        }
        _ => (calendar, calendar_message),
    }
}

/// Aggregate the replicated ledger phases for every contract on one expiry
/// date. `None` means a contract is missing from the ledger summary (or the
/// ledger is unreachable), in which case a calendar `Settled` must not be
/// projected as final.
fn option_expiry_ledger_phase(
    catalog: &Catalog,
    observations: &BTreeMap<String, OptionLedgerObservation>,
    expiry_name: &str,
) -> Option<Phase> {
    let mut found = false;
    let mut phase: Option<Phase> = None;
    for service in catalog.option_ledger_services.values() {
        for binding in &service.spec.contracts {
            let Some(series) = catalog.option_series.get(&binding.series) else {
                continue;
            };
            if series.spec.expiry != expiry_name {
                continue;
            }
            found = true;
            let observation = observations.get(&service.name)?;
            let next = observation
                .ledger_contracts
                .get(&binding.contract)
                .and_then(|status| ledger_contract_phase(status))?;
            phase = Some(match phase {
                Some(current) if phase_rank(current) <= phase_rank(next) => current,
                _ => next,
            });
        }
    }
    if found { phase } else { None }
}

fn option_series_ledger_phase(
    catalog: &Catalog,
    observations: &BTreeMap<String, OptionLedgerObservation>,
    series_name: &str,
) -> Option<Phase> {
    for service in catalog.option_ledger_services.values() {
        for binding in &service.spec.contracts {
            if binding.series == series_name {
                let observation = observations.get(&service.name)?;
                return observation
                    .ledger_contracts
                    .get(&binding.contract)
                    .and_then(|status| ledger_contract_phase(status));
            }
        }
    }
    None
}

fn option_listing_statuses(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    observation: &OptionLedgerObservation,
    now_ms: u64,
) -> Vec<OptionListingStatus> {
    service
        .spec
        .contracts
        .iter()
        .filter_map(|binding| {
            let series = catalog.option_series.get(&binding.series)?;
            let expiry = catalog.option_expiry(&series.spec.expiry)?;
            let (calendar, calendar_message) = option_expiry_phase(&expiry.spec, now_ms);
            let ledger = observation
                .ledger_contracts
                .get(&binding.contract)
                .and_then(|status| ledger_contract_phase(status));
            let (phase, message) = ledger_aware_phase(calendar, ledger, calendar_message);
            Some(OptionListingStatus {
                contract: binding.contract,
                target: binding.target,
                series: binding.series.clone(),
                phase,
                expiry_ts: expiry.spec.expiry_ts,
                message,
            })
        })
        .collect()
}

/// One contract is ready only when the engine is configured and ready, the
/// market-data symbol is ready, the replicated contract is `Listed`/`Trading`,
/// and (in supervisor mode) its expiry/risk workers are running. A single
/// failed contract keeps the whole date `Listed` with `ListingPartial`.
fn option_contract_ready(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    binding: &crate::model::OptionContractBinding,
    observation: &OptionLedgerObservation,
    deployments: &Observations,
) -> bool {
    let Some(series) = catalog.option_series.get(&binding.series) else {
        return false;
    };
    if catalog.option_expiry(&series.spec.expiry).is_none() {
        return false;
    }
    let deployment = catalog.deployments.values().find(|deployment| {
        deployment.spec.symbol_ref == series.spec.symbol
            && deployment.spec.desired_state != DeploymentState::Disabled
    });
    let Some(deployment) = deployment else {
        return false;
    };
    let engine_ready = deployments
        .get(&deployment.name)
        .is_some_and(|observation| observation.ready && observation.configured);
    let feed_ready = observation
        .symbol_ready
        .get(&series.spec.symbol)
        .copied()
        .unwrap_or(false);
    let ledger_ready = observation
        .ledger_contracts
        .get(&binding.contract)
        .is_some_and(|status| status == "Listed" || status == "Trading");
    let workers_ready = if service.spec.workers.mode == crate::model::OptionWorkerMode::Supervisor
        && (service.spec.workers.expiry || service.spec.workers.risk)
    {
        // One batched risk child carries `--contract` for every contract it
        // drives; one batched expiry child reads the rendered per-contract
        // terms. A running expiry child therefore covers the whole cell.
        let risk_ready =
            !service.spec.workers.risk || observation.risk_contracts.contains(&binding.contract);
        let expiry_ready = !service.spec.workers.expiry
            || observation
                .worker_processes
                .iter()
                .any(|name| name.starts_with("expiry-"));
        observation.workers_observed && risk_ready && expiry_ready
    } else {
        true
    };
    engine_ready && feed_ready && ledger_ready && workers_ready
}

/// Compact `status.chain` projection. The cell `revision` increments only
/// when the generated set or the ready/phase state changes, and each expiry
/// carries its own revision (#53c) so a terminal can refresh one family.
fn option_chain_status(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    observation: &OptionLedgerObservation,
    deployments: &Observations,
    now_ms: u64,
) -> Option<OptionChainStatus> {
    let mut expiries: std::collections::BTreeMap<String, OptionChainExpiry> =
        std::collections::BTreeMap::new();
    let mut ready_contracts = 0u32;
    for binding in &service.spec.contracts {
        let Some(series) = catalog.option_series.get(&binding.series) else {
            continue;
        };
        let Some(expiry) = catalog.option_expiry(&series.spec.expiry) else {
            continue;
        };
        let ready = option_contract_ready(catalog, service, binding, observation, deployments);
        if ready {
            ready_contracts += 1;
        }
        let (phase, _) = option_expiry_phase(&expiry.spec, now_ms);
        let entry = expiries
            .entry(expiry.name.clone())
            .or_insert_with(|| OptionChainExpiry {
                expiry: expiry.name.clone(),
                expiry_ts: expiry.spec.expiry_ts,
                contracts: 0,
                ready: 0,
                phase,
                revision: 0,
            });
        entry.contracts += 1;
        if ready {
            entry.ready += 1;
        }
    }
    if expiries.is_empty() {
        return None;
    }
    let previous = service.status.chain.as_ref();
    let mut expiries: Vec<OptionChainExpiry> = expiries.into_values().collect();
    for entry in &mut expiries {
        let prior = previous.and_then(|chain| {
            chain
                .expiries
                .iter()
                .find(|candidate| candidate.expiry == entry.expiry)
        });
        let changed = prior.is_none_or(|prior| {
            prior.expiry_ts != entry.expiry_ts
                || prior.contracts != entry.contracts
                || prior.ready != entry.ready
                || prior.phase != entry.phase
        });
        entry.revision = if changed {
            prior.map_or(1, |prior| prior.revision.saturating_add(1))
        } else {
            prior.map_or(0, |prior| prior.revision)
        };
    }
    expiries.sort_by_key(|expiry| expiry.expiry_ts);
    let next_listing_at_ms = service
        .spec
        .listing
        .as_ref()
        .map(|listing| crate::options_plan::next_listing_at_for(listing, now_ms))
        .unwrap_or(0);
    Some(OptionChainStatus {
        revision: 0,
        next_listing_at_ms,
        expiries,
        ready_contracts,
        total_contracts: service.spec.contracts.len() as u32,
    })
}

fn option_ledger_service_status(
    catalog: &Catalog,
    service: &crate::model::OptionLedgerService,
    observation: &OptionLedgerObservation,
    deployments: &Observations,
    failed: bool,
) -> OptionLedgerServiceStatus {
    let replicas = observation.replicas;
    let ready = observation.ready_replicas.min(replicas);
    let expected = service.spec.contracts.len() as u16;
    let registered = observation.registered_contracts;
    let discovery_registered = expected == 0 || registered >= expected;
    let discovery_ok = expected == 0 || observation.discovery_ready;
    let phase = if failed {
        Phase::Failed
    } else if service.spec.paused {
        Phase::Disabled
    } else if replicas == 0 {
        Phase::Pending
    } else if observation.error.is_some() {
        Phase::Degraded
    } else if ready == replicas && discovery_ok {
        Phase::Ready
    } else if ready > 0 || discovery_registered {
        Phase::Progressing
    } else {
        Phase::Degraded
    };
    let available = phase == Phase::Ready;
    let discovery_message = if expected == 0 {
        "no contracts declared".to_string()
    } else if !discovery_registered {
        format!("{registered}/{expected} market-data registrations")
    } else {
        observation.discovery_message.clone()
    };
    let now = now_ms();
    let listings = option_listing_statuses(catalog, service, observation, now);
    let mut chain = option_chain_status(catalog, service, observation, deployments, now);
    if let Some(chain) = &mut chain {
        let previous = service.status.chain.as_ref();
        let changed = previous.is_none_or(|previous| {
            previous.next_listing_at_ms != chain.next_listing_at_ms
                || previous.expiries != chain.expiries
                || previous.ready_contracts != chain.ready_contracts
                || previous.total_contracts != chain.total_contracts
        });
        chain.revision = if changed {
            previous.map_or(1, |previous| previous.revision.saturating_add(1))
        } else {
            previous.map_or(1, |previous| previous.revision)
        };
    }
    let mut conditions = vec![
        Condition {
            kind: "Available".to_string(),
            status: if available { "True" } else { "False" }.to_string(),
            reason: (!available).then(|| {
                if ready < replicas {
                    "VotersNotReady".to_string()
                } else {
                    "DiscoveryNotReady".to_string()
                }
            }),
            message: Some(format!("{ready}/{replicas} voters ready")),
        },
        Condition {
            kind: "DiscoveryRegistered".to_string(),
            status: if discovery_registered {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: (!discovery_registered).then(|| "RegistrationPending".to_string()),
            message: Some(format!("{registered}/{expected} registered")),
        },
        Condition {
            kind: "DiscoveryReady".to_string(),
            status: if discovery_ok { "True" } else { "False" }.to_string(),
            reason: (!discovery_ok).then(|| "SymbolNotReady".to_string()),
            message: Some(discovery_message.clone()),
        },
    ];
    if let Some(chain) = &chain {
        // Settled/delisted dates stay in `status.chain` for history and never
        // gate the active successor chain's readiness.
        let partial = option_chain_listing_partial(chain);
        conditions.push(if partial {
            Condition::false_("ChainReady", "ContractsNotReady")
        } else {
            Condition::true_("ChainReady")
        });
        conditions.push(if partial {
            Condition::true_("ListingPartial")
        } else {
            Condition::false_("ListingPartial", "AllContractsReady")
        });
        let settling = chain
            .expiries
            .iter()
            .any(|expiry| matches!(expiry.phase, Phase::Expired | Phase::Settling));
        conditions.push(if settling {
            Condition::true_("SettlementPending")
        } else {
            Condition::false_("SettlementPending", "None")
        });
    }
    OptionLedgerServiceStatus {
        chain,
        template_shard: option_template_shard(catalog, service),
        phase,
        conditions,
        replicas,
        ready_replicas: ready,
        contracts: service.spec.contracts.len() as u32,
        registered_contracts: registered as u32,
        discovery_ready: discovery_ok,
        listings,
        message: if failed {
            "render rejected; see operator logs for the validation error".to_string()
        } else if let Some(error) = &observation.error {
            error.clone()
        } else if service.spec.paused {
            "paused by spec".to_string()
        } else if phase == Phase::Ready {
            format!(
                "{ready}/{replicas} voters ready; {registered}/{expected} registered; {} contract(s)",
                service.spec.contracts.len()
            )
        } else {
            format!(
                "{ready}/{replicas} voters; {discovery_message}; {} contract(s)",
                service.spec.contracts.len()
            )
        },
        previous_image: service.status.previous_image.clone(),
        previous_release: service.status.previous_release,
    }
}

async fn write_option_ledger_service_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, OptionLedgerObservation>,
    deployments: &Observations,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for service in view.catalog.option_ledger_services.values() {
        let observation = observations.get(&service.name).cloned().unwrap_or_default();
        let status = option_ledger_service_status(
            &view.catalog,
            service,
            &observation,
            deployments,
            failed.contains(&service.name),
        );
        writes += write_status(
            client,
            view,
            CrdKind::OptionLedgerService,
            &service.namespace,
            &service.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

/// Write the listing/expiry calendar statuses for the option reference-data
/// CRDs. The ledger remains authoritative for risk; these statuses drive the
/// manager calendar, alerts and the terminal contract header. A calendar
/// `Settled` is only published after the replicated ledger agrees.
async fn write_option_reference_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, OptionLedgerObservation>,
) -> Result<usize> {
    let catalog = &view.catalog;
    let now = now_ms();
    let mut writes = 0;
    for expiry in catalog.option_expiries.values() {
        let (calendar, message) = option_expiry_phase(&expiry.spec, now);
        let ledger = option_expiry_ledger_phase(catalog, observations, &expiry.name);
        let (phase, message) = ledger_aware_phase(calendar, ledger, message);
        writes += write_status(
            client,
            view,
            CrdKind::OptionExpiry,
            &expiry.namespace,
            &expiry.name,
            &PhaseStatus { phase, message },
        )
        .await?;
    }
    for series in catalog.option_series.values() {
        let (calendar, message) = match catalog.option_expiry(&series.spec.expiry) {
            Some(expiry) => option_expiry_phase(&expiry.spec, now),
            None => (
                Phase::Pending,
                format!("expiry {} is not in the catalog", series.spec.expiry),
            ),
        };
        let ledger = option_series_ledger_phase(catalog, observations, &series.name);
        let (phase, message) = ledger_aware_phase(calendar, ledger, message);
        writes += write_status(
            client,
            view,
            CrdKind::OptionSeries,
            &series.namespace,
            &series.name,
            &PhaseStatus { phase, message },
        )
        .await?;
    }
    for underlying in catalog.option_underlyings.values() {
        let series = catalog
            .option_series
            .values()
            .filter(|series| series.spec.underlying == underlying.name)
            .count();
        let status = if series == 0 {
            PhaseStatus {
                phase: Phase::Pending,
                message: "no series reference this underlying".to_string(),
            }
        } else {
            PhaseStatus {
                phase: Phase::Ready,
                message: format!("{series} series"),
            }
        };
        writes += write_status(
            client,
            view,
            CrdKind::OptionUnderlying,
            &underlying.namespace,
            &underlying.name,
            &status,
        )
        .await?;
    }
    for policy in catalog.options_risk_policies.values() {
        let services = catalog
            .option_ledger_services
            .values()
            .filter(|service| service.spec.risk_policy == policy.name)
            .count();
        let status = if services == 0 {
            PhaseStatus {
                phase: Phase::Pending,
                message: "not referenced by an OptionLedgerService".to_string(),
            }
        } else {
            PhaseStatus {
                phase: Phase::Ready,
                message: format!("used by {services} ledger cell(s)"),
            }
        };
        writes += write_status(
            client,
            view,
            CrdKind::OptionsRiskPolicy,
            &policy.namespace,
            &policy.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

/// Roll one stale voter at a time. Non-leaders go first; the leader is only
/// replaced after every follower is on the desired template.
async fn rollout_ledger_services(
    client: &Client,
    catalog: &Catalog,
    observations: &BTreeMap<String, LedgerObservation>,
) -> Result<usize> {
    let mut actions = 0;
    for service in catalog.ledger_services.values() {
        if service.spec.paused {
            continue;
        }
        let namespace = namespace_or_default(&service.namespace);
        let name = dns_label(&service.name);
        let stateful_set = match Api::<StatefulSet>::namespaced(client.clone(), namespace)
            .get(&name)
            .await
        {
            Ok(stateful_set) => stateful_set,
            Err(kube::Error::Api(error)) if error.code == 404 => continue,
            Err(error) => return Err(error).context("get ledger StatefulSet for rollout"),
        };
        let update_revision = stateful_set
            .status
            .as_ref()
            .and_then(|status| status.update_revision.clone());
        let Some(update_revision) = update_revision else {
            continue;
        };
        let pods = Api::<Pod>::namespaced(client.clone(), namespace)
            .list(&ListParams::default().labels(&format!(
                "app.kubernetes.io/name=match-ledger,app.kubernetes.io/instance={}",
                service.name
            )))
            .await
            .with_context(|| format!("list pods for ledger rollout {name}"))?;
        let voters = ledger_voter_pods(pods.items, &name);
        if voters.is_empty() {
            continue;
        }
        if voters
            .iter()
            .any(|pod| pod.metadata.deletion_timestamp.is_some())
        {
            continue;
        }
        let desired_resources = normalize_ledger_voter_resources(service.spec.resources.as_ref());
        let desired_memory = parse_memory_bytes(&desired_resources.limits.memory).ok();
        let desired_image = Some(service.spec.image.as_str());
        if let Some(pod) =
            failed_voter_for_recovery(&voters, &update_revision, desired_image, desired_memory)
        {
            let failure = pod_failure(pod);
            let Some(pod_name) = pod.metadata.name.clone() else {
                continue;
            };
            ensure_leader()?;
            Api::<Pod>::namespaced(client.clone(), namespace)
                .delete(&pod_name, &DeleteParams::default())
                .await
                .with_context(|| format!("recover failed ledger voter {namespace}/{pod_name}"))?;
            info!(
                namespace,
                service = %service.name,
                pod = %pod_name,
                ?failure,
                "recovering failed ledger voter by recreating its pod"
            );
            actions += 1;
            continue;
        }
        if voters.iter().any(|pod| !pod_ready(pod)) {
            continue;
        }
        let mut stale: Vec<&Pod> = voters
            .iter()
            .filter(|pod| {
                pod_stale_for_rollout(pod, &update_revision, desired_image, desired_memory)
            })
            .collect();
        if stale.is_empty() {
            continue;
        }
        let leader = observations
            .get(&service.name)
            .and_then(|observation| observation.leader_pod.as_deref());
        stale.sort_by_key(|pod| {
            let is_leader = pod.metadata.name.as_deref() == leader;
            (is_leader, std::cmp::Reverse(pod_index(pod).unwrap_or(0)))
        });
        let Some(candidate) = stale.first().and_then(|pod| pod.metadata.name.clone()) else {
            continue;
        };
        ensure_leader()?;
        match Api::<Pod>::namespaced(client.clone(), namespace)
            .delete(&candidate, &DeleteParams::default())
            .await
        {
            Ok(_) => {
                actions += 1;
                info!(
                    service = %service.name,
                    pod = %candidate,
                    revision = %update_revision,
                    "deleted one outdated ledger voter"
                );
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("delete outdated ledger pod {namespace}/{candidate}")
                });
            }
        }
    }
    Ok(actions)
}

async fn observe_order_systems(
    client: &Client,
    catalog: &Catalog,
) -> BTreeMap<String, OrderSystemStatus> {
    let mut statuses = BTreeMap::new();
    for system in catalog.order_systems.values() {
        let namespace = namespace_or_default(&system.namespace);
        let mut status = OrderSystemStatus {
            phase: if system.spec.paused {
                Phase::Disabled
            } else {
                Phase::Pending
            },
            message: String::new(),
            ..OrderSystemStatus::default()
        };
        let mut desired = 0u16;
        let mut ready = 0u16;
        let mut pending = false;
        let mut errors = Vec::new();
        // One stateless Deployment serves every user; shard ranges are capacity
        // metadata only, so there is exactly one observation per system.
        let name = dns_label(&system.name);
        let api = Api::<Deployment>::namespaced(client.clone(), namespace);
        let observation = match api.get(&name).await {
            Ok(deployment) => {
                let shard_status = deployment.status.unwrap_or_default();
                desired = shard_status.replicas.unwrap_or(0).max(0) as u16;
                ready = shard_status.ready_replicas.unwrap_or(0).max(0) as u16;
                OrderSystemShardStatus {
                    name: system.name.clone(),
                    replicas: desired,
                    ready_replicas: ready,
                }
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {
                pending = true;
                OrderSystemShardStatus {
                    name: system.name.clone(),
                    replicas: 0,
                    ready_replicas: 0,
                }
            }
            Err(error) => {
                errors.push(format!("{name}: {error}"));
                OrderSystemShardStatus {
                    name: system.name.clone(),
                    replicas: 0,
                    ready_replicas: 0,
                }
            }
        };
        status.shards.push(observation);
        status.replicas = desired;
        status.ready_replicas = ready;
        status.phase = if system.spec.paused {
            Phase::Disabled
        } else if !errors.is_empty() {
            Phase::Degraded
        } else if pending || desired == 0 {
            Phase::Pending
        } else if ready == desired {
            Phase::Ready
        } else if ready > 0 {
            Phase::Progressing
        } else {
            Phase::Degraded
        };
        // HPA/PDB observations are additive: an older cluster or a policy not
        // rendered yet simply omits the block instead of failing the status write.
        let hpa_api = Api::<HorizontalPodAutoscaler>::namespaced(client.clone(), namespace);
        match hpa_api.get(&name).await {
            Ok(hpa) => {
                status.hpa = Some(order_system_hpa_status(
                    &hpa,
                    system.spec.autoscaling.target_cpu_utilization,
                ));
            }
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => errors.push(format!("hpa {name}: {error}")),
        }
        let pdb_api = Api::<PodDisruptionBudget>::namespaced(client.clone(), namespace);
        match pdb_api.get(&name).await {
            Ok(pdb) => status.pdb = Some(order_system_pdb_status(&pdb)),
            Err(kube::Error::Api(error)) if error.code == 404 => {}
            Err(error) => errors.push(format!("pdb {name}: {error}")),
        }
        status.conditions = vec![Condition {
            kind: "Available".to_string(),
            status: if status.phase == Phase::Ready {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: (status.phase != Phase::Ready).then(|| "ReplicasNotReady".to_string()),
            message: Some(format!("{ready}/{desired} shard replicas ready")),
        }];
        status.message = if system.spec.paused {
            "paused by spec".to_string()
        } else if !errors.is_empty() {
            errors.join("; ")
        } else {
            format!("{ready}/{desired} shard replicas ready")
        };
        statuses.insert(system.name.clone(), status);
    }
    statuses
}

fn order_system_disruption_value(value: &IntOrString) -> OrderSystemDisruptionValue {
    match value {
        IntOrString::Int(count) => {
            OrderSystemDisruptionValue::Count(u16::try_from((*count).max(0)).unwrap_or(u16::MAX))
        }
        IntOrString::String(text) => OrderSystemDisruptionValue::Percent(text.clone()),
    }
}

fn order_system_hpa_status(
    hpa: &HorizontalPodAutoscaler,
    fallback_target: u16,
) -> OrderSystemHpaStatus {
    let spec = Some(&hpa.spec);
    let status = hpa.status.as_ref();
    let min_replicas = spec.and_then(|spec| spec.min_replicas).unwrap_or(1).max(0) as u16;
    let max_replicas = spec.map(|spec| spec.max_replicas).unwrap_or(0).max(0) as u16;
    let target_cpu_utilization = spec
        .and_then(|spec| spec.metrics.as_ref())
        .and_then(|metrics| {
            metrics.iter().find_map(|metric| {
                let resource = metric.resource.as_ref()?;
                (resource.name == "cpu")
                    .then_some(resource.target.average_utilization)
                    .flatten()
            })
        })
        .and_then(|value| u16::try_from(value.max(0)).ok())
        .unwrap_or(fallback_target);
    let current_cpu_utilization = status
        .and_then(|status| status.current_metrics.as_ref())
        .and_then(|metrics| {
            metrics.iter().find_map(|metric| {
                let resource = metric.resource.as_ref()?;
                (resource.name == "cpu")
                    .then_some(resource.current.average_utilization)
                    .flatten()
            })
        });
    let conditions = status
        .and_then(|status| status.conditions.as_ref())
        .map(|conditions| {
            conditions
                .iter()
                .map(|condition| Condition {
                    kind: condition.type_.clone(),
                    status: condition.status.clone(),
                    reason: condition.reason.clone(),
                    message: condition.message.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let last_scale_time = status
        .and_then(|status| status.last_scale_time.as_ref())
        .map(|time| time.0.to_string());
    let current_replicas = status
        .and_then(|status| status.current_replicas)
        .unwrap_or(0)
        .max(0) as u16;
    let desired_replicas = status
        .map(|status| status.desired_replicas)
        .unwrap_or(0)
        .max(0) as u16;
    let cpu = current_cpu_utilization
        .map(|value| format!("{value}%"))
        .unwrap_or_else(|| "—".to_string());
    let message = format!(
        "{current_replicas}/{desired_replicas} replicas, CPU {cpu} (target {target_cpu_utilization}%)"
    );
    OrderSystemHpaStatus {
        min_replicas,
        max_replicas,
        current_replicas,
        desired_replicas,
        current_cpu_utilization,
        target_cpu_utilization,
        conditions,
        last_scale_time,
        message,
    }
}

fn order_system_pdb_status(pdb: &PodDisruptionBudget) -> OrderSystemPdbStatus {
    let spec = pdb.spec.as_ref();
    let status = pdb.status.as_ref();
    let min_available = spec
        .and_then(|spec| spec.min_available.as_ref())
        .map(order_system_disruption_value);
    let max_unavailable = spec
        .and_then(|spec| spec.max_unavailable.as_ref())
        .map(order_system_disruption_value);
    let current_healthy = status
        .and_then(|status| status.current_healthy)
        .unwrap_or(0)
        .max(0) as u16;
    let desired_healthy = status
        .and_then(|status| status.desired_healthy)
        .unwrap_or(0)
        .max(0) as u16;
    let expected_pods = status
        .and_then(|status| status.expected_pods)
        .unwrap_or(0)
        .max(0) as u16;
    let disruptions_allowed = status
        .and_then(|status| status.disruptions_allowed)
        .unwrap_or(0)
        .max(0) as u16;
    let conditions = status
        .and_then(|status| status.conditions.as_ref())
        .map(|conditions| {
            conditions
                .iter()
                .map(|condition| Condition {
                    kind: condition.type_.clone(),
                    status: condition.status.clone(),
                    reason: Some(condition.reason.clone()),
                    message: Some(condition.message.clone()),
                })
                .collect()
        })
        .unwrap_or_default();
    let message = format!(
        "{disruptions_allowed} disruption(s) allowed ({current_healthy} healthy, {desired_healthy} required)"
    );
    OrderSystemPdbStatus {
        min_available,
        max_unavailable,
        current_healthy,
        desired_healthy,
        expected_pods,
        disruptions_allowed,
        conditions,
        message,
    }
}

async fn write_order_system_statuses(
    client: &Client,
    view: &CrdView,
    statuses: &BTreeMap<String, OrderSystemStatus>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for system in view.catalog.order_systems.values() {
        let mut status = statuses.get(&system.name).cloned().unwrap_or_default();
        if failed.contains(&system.name) {
            status.phase = Phase::Failed;
            status.message =
                "render rejected; see operator logs for the validation error".to_string();
        }
        writes += write_status(
            client,
            view,
            CrdKind::OrderSystem,
            &system.namespace,
            &system.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

/// Deployment-level observation of a stateless trading terminal.
#[derive(Debug, Clone, Default)]
pub struct TradingTerminalObservation {
    pub replicas: u16,
    pub ready_replicas: u16,
    pub error: Option<String>,
}

fn trading_terminal_url(terminal: &TradingTerminal) -> String {
    let configured = terminal.spec.ingress.trim().trim_end_matches('.');
    let host = if configured.is_empty() {
        format!("terminal.{}", terminal.spec.cell)
    } else {
        configured.to_string()
    };
    let scheme = if terminal.spec.tls_secret.trim().is_empty() {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{host}/")
}

/// Pure status derivation shared by the Kubernetes observation and the unit tests.
fn trading_terminal_status(
    terminal: &TradingTerminal,
    observation: Option<&TradingTerminalObservation>,
    failed: bool,
) -> TradingTerminalStatus {
    let missing = observation.is_none();
    let observation = observation.cloned().unwrap_or_default();
    let message = if failed {
        "render rejected; see operator logs for the validation error".to_string()
    } else if terminal.spec.paused {
        "paused by spec".to_string()
    } else if let Some(error) = observation.error.as_deref() {
        error.to_string()
    } else if missing {
        "Deployment has not been created yet".to_string()
    } else {
        format!(
            "{}/{} replicas ready",
            observation.ready_replicas, observation.replicas
        )
    };
    let phase = if failed {
        Phase::Failed
    } else if terminal.spec.paused {
        Phase::Disabled
    } else if missing {
        Phase::Pending
    } else if observation.error.is_some() {
        Phase::Degraded
    } else if observation.replicas == 0 {
        Phase::Pending
    } else if observation.ready_replicas == observation.replicas {
        Phase::Ready
    } else if observation.ready_replicas > 0 {
        Phase::Progressing
    } else {
        Phase::Degraded
    };
    TradingTerminalStatus {
        phase,
        conditions: vec![Condition {
            kind: "Available".to_string(),
            status: if phase == Phase::Ready {
                "True"
            } else {
                "False"
            }
            .to_string(),
            reason: if failed {
                Some("RenderRejected".to_string())
            } else {
                (phase != Phase::Ready).then(|| "ReplicasNotReady".to_string())
            },
            message: Some(message.clone()),
        }],
        replicas: observation.replicas,
        ready_replicas: observation.ready_replicas,
        url: trading_terminal_url(terminal),
        message,
    }
}

async fn observe_trading_terminals(
    client: &Client,
    catalog: &Catalog,
) -> BTreeMap<String, TradingTerminalStatus> {
    let mut statuses = BTreeMap::new();
    for terminal in catalog.trading_terminals.values() {
        let namespace = namespace_or_default(&terminal.namespace);
        let name = dns_label(&terminal.name);
        let api = Api::<Deployment>::namespaced(client.clone(), namespace);
        let mut observation = TradingTerminalObservation::default();
        let observed = match api.get(&name).await {
            Ok(deployment) => {
                let state = deployment.status.unwrap_or_default();
                observation.replicas = state.replicas.unwrap_or(0).max(0) as u16;
                observation.ready_replicas = state.ready_replicas.unwrap_or(0).max(0) as u16;
                Some(&observation)
            }
            Err(kube::Error::Api(error)) if error.code == 404 => None,
            Err(error) => {
                observation.error = Some(format!("{name}: {error}"));
                Some(&observation)
            }
        };
        statuses.insert(
            terminal.name.clone(),
            trading_terminal_status(terminal, observed, false),
        );
    }
    statuses
}

async fn write_trading_terminal_statuses(
    client: &Client,
    view: &CrdView,
    statuses: &BTreeMap<String, TradingTerminalStatus>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for terminal in view.catalog.trading_terminals.values() {
        let mut status = statuses.get(&terminal.name).cloned().unwrap_or_default();
        if failed.contains(&terminal.name) {
            status.phase = Phase::Failed;
            status.message =
                "render rejected; see operator logs for the validation error".to_string();
            if let Some(condition) = status.conditions.first_mut() {
                condition.status = "False".to_string();
                condition.reason = Some("RenderRejected".to_string());
                condition.message = Some(status.message.clone());
            }
        }
        // Status writes replace only `/status`; `spec.previous_image` (the
        // rollback history written by the image update) is never touched.
        writes += write_status(
            client,
            view,
            CrdKind::TradingTerminal,
            &terminal.namespace,
            &terminal.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

async fn write_market_data_statuses(
    client: &Client,
    view: &CrdView,
    observations: &BTreeMap<String, MarketDataObservation>,
    failed: &BTreeSet<String>,
) -> Result<usize> {
    let mut writes = 0;
    for service in view.catalog.market_data_services.values() {
        let status = market_data_status(
            service,
            &view.catalog,
            observations.get(&service.name),
            failed.contains(&service.name),
        );
        writes += write_status(
            client,
            view,
            CrdKind::MarketData,
            &service.namespace,
            &service.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

async fn write_statuses(
    client: &Client,
    view: &CrdView,
    observations: &Observations,
    release_blocks: &BTreeMap<String, ReleaseBlock>,
    capacity_blocks: &BTreeMap<String, CapacityBlock>,
) -> Result<usize> {
    let catalog = &view.catalog;
    let rollouts = rollout_statuses(client, catalog).await?;
    let mut writes = 0;
    for shard in catalog.shards.values() {
        let generation = view
            .object(CrdKind::Shard, &shard.namespace, &shard.name)
            .and_then(|object| object.metadata.generation)
            .unwrap_or(0) as u64;
        let status = shard_status(
            shard,
            catalog,
            observations,
            generation,
            rollouts.get(&shard.name),
            release_blocks.get(&shard.name),
            capacity_blocks.get(&shard.name),
        );
        writes += write_status(
            client,
            view,
            CrdKind::Shard,
            &shard.namespace,
            &shard.name,
            &status,
        )
        .await?;

        for deployment in catalog.shard_deployments(&shard.name) {
            let dstatus = deployment_status(&deployment.status, observations.get(&deployment.name));
            writes += write_status(
                client,
                view,
                CrdKind::Deployment,
                &deployment.namespace,
                &deployment.name,
                &dstatus,
            )
            .await?;
        }
    }

    for route in catalog.routes.values() {
        let deployment = catalog.deployments.get(&route.spec.active_deployment_ref);
        let Some(deployment) = deployment else {
            continue;
        };
        let dstatus = deployment_status(&deployment.status, observations.get(&deployment.name));
        let status = route_status(&route.status, route, deployment, &dstatus);
        writes += write_status(
            client,
            view,
            CrdKind::Route,
            &route.namespace,
            &route.name,
            &status,
        )
        .await?;
    }

    for symbol in catalog.symbols.values() {
        let deployment = catalog
            .deployments
            .values()
            .find(|deployment| deployment.spec.symbol_ref == symbol.name);
        let dstatus = deployment.map(|deployment| {
            deployment_status(&deployment.status, observations.get(&deployment.name))
        });
        let status = symbol_status(&symbol.status, deployment, dstatus.as_ref());
        writes += write_status(
            client,
            view,
            CrdKind::Symbol,
            &symbol.namespace,
            &symbol.name,
            &status,
        )
        .await?;
    }
    Ok(writes)
}

async fn write_status<T: serde::Serialize>(
    client: &Client,
    view: &CrdView,
    kind: CrdKind,
    namespace: &str,
    name: &str,
    status: &T,
) -> Result<usize> {
    let namespace = namespace_or_default(namespace);
    let Some(object) = view.object(kind, namespace, name) else {
        return Ok(0);
    };
    let value = serde_json::to_value(status).context("encode status")?;
    if object.data.get("status") == Some(&value) {
        return Ok(0);
    }
    let mut updated = object.clone();
    updated.data["status"] = value;
    let api =
        Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &kind.api_resource());
    ensure_leader()?;
    match api
        .replace_status(name, &PostParams::default(), &updated)
        .await
    {
        Ok(_) => Ok(1),
        Err(kube::Error::Api(error)) if error.code == 409 => {
            // A spec patch in this reconcile changed the resourceVersion; the next
            // reconcile writes the status against the fresh object.
            debug!(
                ?kind,
                namespace,
                name,
                "status update conflicts with a spec change; retrying next reconcile"
            );
            Ok(0)
        }
        Err(error) => {
            warn!(?kind, namespace, name, %error, "status update failed");
            Ok(0)
        }
    }
}

fn leader_label(leader_pod: Option<&str>, pod_name: &str) -> Option<&'static str> {
    if leader_pod == Some(pod_name) {
        Some("leader")
    } else {
        None
    }
}

async fn label_leaders(
    client: &Client,
    catalog: &Catalog,
    observations: &Observations,
) -> Result<()> {
    for shard in catalog.shards.values() {
        if shard.spec.class != ShardClass::Dedicated {
            continue;
        }
        let deployments = catalog.shard_deployments(&shard.name);
        let workload = shard.workload_name();
        let leader_pod = deployments
            .first()
            .and_then(|deployment| observations.get(&deployment.name))
            .and_then(|observation| observation.leader_pod)
            .map(|pod| format!("{workload}-{pod}"));
        let namespace = namespace_or_default(&shard.namespace);
        let api = Api::<Pod>::namespaced(client.clone(), namespace);
        let pods = api
            .list(&ListParams::default().labels(&format!("matching.io/cluster={workload}")))
            .await
            .with_context(|| format!("list pods for shard {}", shard.name))?;
        for pod in pods.items {
            let Some(name) = pod.metadata.name.clone() else {
                continue;
            };
            let desired = leader_label(leader_pod.as_deref(), &name);
            let current = pod
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(LEADER_LABEL))
                .map(String::as_str);
            if current == desired {
                continue;
            }
            let patch = json!({
                "metadata": {
                    "labels": {
                        "matching.io/role": desired
                    }
                }
            });
            ensure_leader()?;
            api.patch(&name, &PatchParams::default(), &Patch::Merge(patch))
                .await
                .with_context(|| format!("patch leader label on pod {namespace}/{name}"))?;
            debug!(namespace, name, ?desired, "updated leader label");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn batched_risk_child_reports_every_contract() {
        let worker = serde_json::json!({
            "name": "risk-0",
            "args": ["--ledger-addr", "ledger:7400", "--contract", "11", "--contract", "12", "--interval-ms", "2000"]
        });
        assert_eq!(risk_contract_args(&worker), vec![11, 12]);
        assert!(risk_contract_args(&serde_json::json!({"name": "risk-0"})).is_empty());
    }
    use super::*;
    use crate::model::{ShardNodeStatus, SymbolDeployment};

    fn active_test_lease() -> (watch::Sender<bool>, LeaseFence) {
        let (tx, rx) = watch::channel(false);
        (tx, LeaseFence { lost: rx })
    }

    #[test]
    fn market_data_quorum_policy_counts_distinct_replicas() {
        assert_eq!(3, required_market_data_quorum("all", 3));
        assert_eq!(3, required_market_data_quorum("", 3));
        assert_eq!(2, required_market_data_quorum("majority", 3));
        assert_eq!(1, required_market_data_quorum("any", 3));
        assert_eq!(2, required_market_data_quorum("2", 3));
        assert_eq!(3, required_market_data_quorum("9", 3));
        assert_eq!(0, required_market_data_quorum("all", 0));
    }
    fn market_data_probe(ready: Value, metrics: Value) -> MarketDataPodProbe {
        MarketDataPodProbe {
            ready: Some(ready),
            metrics: Some(metrics),
        }
    }

    #[test]
    fn feed_gate_counts_ready_and_metrics_across_every_pod() {
        let names = vec!["eurusd".to_string()];
        let probes = vec![
            market_data_probe(
                serde_json::json!({"symbols": {"eurusd": {"ready": true, "last_ts_ms": 1_000}}}),
                serde_json::json!({"symbols": {"eurusd": {"subscribers": 2}}, "gaps": 1}),
            ),
            market_data_probe(
                serde_json::json!({"symbols": {"eurusd": {"ready": false, "last_ts_ms": 500}}}),
                serde_json::json!({"symbols": {"eurusd": {"subscribers": 3}}, "gaps": 2}),
            ),
            market_data_probe(
                serde_json::json!({"symbols": {"eurusd": {"ready": true, "last_ts_ms": 900}}}),
                serde_json::json!({"symbols": {"eurusd": {"subscribers": 4}}, "gaps": 4}),
            ),
        ];
        let (symbols, not_ready) = aggregate_market_data_symbols(&names, &probes, 2, 2_000);
        assert!(not_ready.is_empty(), "{not_ready:?}");
        assert_eq!(1, symbols.len());
        assert!(symbols[0].ready);
        assert_eq!(1_000, symbols[0].last_frame_age_ms);
        assert_eq!(9, symbols[0].subscribers);
        assert_eq!(7, symbols[0].drops);

        let (symbols, not_ready) = aggregate_market_data_symbols(&names, &probes, 3, 2_000);
        assert!(!symbols[0].ready);
        assert_eq!(vec!["eurusd (2/3)"], not_ready);
    }

    #[test]
    fn feed_gate_uses_discovery_state_not_the_strict_heartbeat_flag() {
        let names = vec!["qqq-261225-600-c".to_string()];
        let ready = serde_json::json!({"symbols": {
            "qqq-261225-600-c": {
                "discovered": true,
                "state": "ready",
                "ready": false
            }
        }});
        let subscribed = serde_json::json!({"symbols": {
            "qqq-261225-600-c": {
                "discovered": true,
                "state": "subscribed",
                "ready": true
            }
        }});
        let probes = vec![
            market_data_probe(ready, serde_json::json!({})),
            market_data_probe(subscribed, serde_json::json!({})),
        ];
        let (symbols, _) = aggregate_market_data_symbols(&names, &probes, 1, 2_000);
        assert!(symbols[0].ready);
        let (symbols, not_ready) = aggregate_market_data_symbols(&names, &probes, 2, 2_000);
        assert!(!symbols[0].ready);
        assert_eq!(vec!["qqq-261225-600-c (1/2)"], not_ready);

        let quarantined = market_data_probe(
            serde_json::json!({"symbols": {
                "qqq-261225-600-c": {
                    "discovered": true,
                    "state": "quarantined",
                    "quarantined": true,
                    "semantic_error": "feed semantic identity violated; symbol quarantined"
                }
            }}),
            serde_json::json!({}),
        );
        let (symbols, not_ready) = aggregate_market_data_symbols(&names, &[quarantined], 1, 2_000);
        assert!(!symbols[0].ready);
        assert_eq!(vec!["qqq-261225-600-c (0/1)"], not_ready);
    }

    use crate::store::demo_catalog;

    fn observation(ready: bool, leader_pod: Option<u8>) -> DeploymentObservation {
        DeploymentObservation {
            pods: Vec::new(),
            leader_pod,
            leader_pod_name: leader_pod.map(|pod| format!("eurusd-{pod}")),
            leader_addr: leader_pod.map(|pod| format!("eurusd-{pod}:21001")),
            ready,
            phase: if ready { Phase::Ready } else { Phase::Pending },
            applied_index: Some(10),
            lag: Some(0),
            voters: vec![0, 1, 2, 3],
            learners: Vec::new(),
            configured: true,
            config_locked: false,
        }
    }

    #[test]
    fn apply_cache_skips_unchanged_objects_and_prunes_removed_keys() {
        let key = WorkloadKey {
            kind: WorkloadKind::ConfigMap,
            namespace: "match-quickstart".to_string(),
            name: "quick-options".to_string(),
        };
        let first = json!({
            "kind": "ConfigMap",
            "metadata": { "name": "quick-options", "namespace": "match-quickstart" },
            "data": { "processes.json": "{\"processes\":[]}" }
        });
        let changed = json!({
            "kind": "ConfigMap",
            "metadata": { "name": "quick-options", "namespace": "match-quickstart" },
            "data": { "processes.json": "{\"processes\":[1]}" }
        });
        let mut cache = ApplyCache::default();
        assert!(cache.full_due());
        cache.record(&key, object_hash(&first));
        cache.last_full = Some(Instant::now());
        assert!(!cache.full_due());
        assert!(cache.matches(&key, &object_hash(&first)));
        assert!(!cache.matches(&key, &object_hash(&changed)));

        let mut desired = BTreeMap::new();
        desired.insert(key.clone(), first);
        cache.retain_desired(&desired);
        assert!(cache.matches(&key, &object_hash(&desired[&key])));
        desired.remove(&key);
        cache.retain_desired(&desired);
        assert!(!cache.hashes.contains_key(&key));
    }

    #[test]
    fn watcher_generations_ignore_status_updates() {
        let mut shard: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "matching.io/v1",
            "kind": "SymbolShard",
            "metadata": {
                "name": "quick-options",
                "namespace": "match-quickstart",
                "generation": 3
            }
        }))
        .unwrap();
        let mut generations = WatchGenerations::default();

        assert!(generations.observe(&shard));
        // A status update changes resourceVersion but not generation.
        shard.metadata.labels = Some(BTreeMap::from([(
            "example".to_string(),
            "status-only".to_string(),
        )]));
        assert!(!generations.observe(&shard));
        // A spec update bumps generation and must wake the reconciler.
        shard.metadata.generation = Some(4);
        assert!(generations.observe(&shard));
        // A recreated object with a lower generation must not stay suppressed.
        generations.forget(&shard);
        assert!(generations.observe(&shard));
    }

    #[test]
    fn deployment_status_ready_and_route_publish() {
        let catalog = demo_catalog();
        let deployment = catalog.deployments["eurusd-g1"].clone();
        let route = catalog.routes["eurusd"].clone();
        let status = deployment_status(&deployment.status, Some(&observation(true, Some(0))));
        assert_eq!(status.phase, Phase::Ready);
        assert!(status.ready);
        assert_eq!(status.leader_pod.as_deref(), Some("eurusd-0"));
        let route_status = route_status(&route.status, &route, &deployment, &status);
        assert_eq!(route_status.phase, Phase::Ready);
        assert_eq!(route_status.leader_addr.as_deref(), Some("eurusd-0:21001"));
        assert_eq!(route_status.observed_generation, 1);
    }

    #[test]
    fn deployment_status_is_degraded_when_some_pods_report() {
        let catalog = demo_catalog();
        let deployment = catalog.deployments["eurusd-g1"].clone();
        let mut observation = observation(false, None);
        observation.phase = Phase::Degraded;
        observation.pods = vec![PodObservation {
            pod: 0,
            ready: true,
            healthy: true,
            ..PodObservation::default()
        }];
        let status = deployment_status(&deployment.status, Some(&observation));
        assert_eq!(status.phase, Phase::Degraded);
        assert!(!status.ready);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "Ready")
        );
    }

    #[test]
    fn disabled_deployment_has_no_leader_route() {
        let catalog = demo_catalog();
        let mut deployment = catalog.deployments["eurusd-g1"].clone();
        deployment.spec.desired_state = DeploymentState::Disabled;
        let route = catalog.routes["eurusd"].clone();
        let observation = DeploymentObservation {
            phase: Phase::Disabled,
            ..DeploymentObservation::default()
        };
        let dstatus = deployment_status(&deployment.status, Some(&observation));
        assert_eq!(dstatus.phase, Phase::Disabled);
        assert!(dstatus.leader_addr.is_none());
        let rstatus = route_status(&route.status, &route, &deployment, &dstatus);
        assert_eq!(rstatus.phase, Phase::Disabled);
        assert!(rstatus.leader_addr.is_none());
    }

    #[test]
    fn shard_status_lists_symbols_and_nodes() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let observations = Observations::from([
            ("eurusd-g1".to_string(), observation(true, Some(0))),
            ("gbpusd-g1".to_string(), observation(true, Some(1))),
        ]);
        let status = shard_status(&shard, &catalog, &observations, 3, None, None, None);
        assert_eq!(status.observed_generation, 3);
        assert_eq!(status.phase, Phase::Ready);
        assert_eq!(status.members_per_process, 4);
        assert_eq!(status.symbols.len(), 2);
        assert_eq!(status.capacity.processes, 2);
        assert_eq!(
            status.nodes.iter().filter(|node| node.ready).count(),
            0,
            "no per-pod rows in the synthetic observation"
        );
        assert_eq!(status.nodes.len(), 4);
    }

    #[test]
    fn reserved_shard_settles_instead_of_reporting_a_perpetual_rollout() {
        // Every symbol stopped: the shard is reserved and there is nothing left to roll.
        let mut catalog = demo_catalog();
        for deployment in catalog.deployments.values_mut() {
            if deployment.spec.shard_ref == "fx-eu-01" {
                deployment.spec.desired_state = DeploymentState::Disabled;
            }
        }
        let shard = catalog.shards["fx-eu-01"].clone();
        let observations = Observations::default();
        let status = shard_status(&shard, &catalog, &observations, 1, None, None, None);
        assert_eq!(status.phase, Phase::Reserved);
        let progressing = status
            .conditions
            .iter()
            .find(|condition| condition.kind == "Progressing")
            .expect("Progressing condition");
        assert_eq!(progressing.status, "False");
        assert_eq!(progressing.reason.as_deref(), Some("Reserved"));

        // A stop rollout that is still replacing pods keeps `Progressing=True` until it is done.
        let rolling = shard_rollout_status(4, 2, 2);
        let status = shard_status(
            &shard,
            &catalog,
            &observations,
            1,
            Some(&rolling),
            None,
            None,
        );
        assert_eq!(status.phase, Phase::Reserved);
        let progressing = status
            .conditions
            .iter()
            .find(|condition| condition.kind == "Progressing")
            .expect("Progressing condition");
        assert_eq!(progressing.status, "True");

        // A freshly reserved, never-used shard has the same settled status.
        let reserved = catalog.shards["fx-eu-02"].clone();
        let status = shard_status(&reserved, &catalog, &observations, 1, None, None, None);
        assert_eq!(status.phase, Phase::Reserved);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "Progressing"
                    && condition.status == "False"
                    && condition.reason.as_deref() == Some("Reserved"))
        );
    }

    #[test]
    fn rollout_percentage_tracks_updated_pods_and_readiness() {
        let half = shard_rollout_status(4, 2, 2);
        assert_eq!(half.percent, 50);
        assert_eq!(half.updated_replicas, 2);
        assert!(!half.complete);

        let finalizing = shard_rollout_status(4, 4, 3);
        assert_eq!(finalizing.percent, 100);
        assert_eq!(finalizing.ready_replicas, 3);
        assert!(!finalizing.complete);

        let done = shard_rollout_status(4, 4, 4);
        assert_eq!(done.percent, 100);
        assert!(done.complete);

        let reserved = shard_rollout_status(0, 0, 0);
        assert_eq!(reserved.percent, 100);
        assert!(reserved.complete);
    }

    #[test]
    fn leader_label_only_marks_the_leader_pod() {
        assert_eq!(
            leader_label(Some("me-btcusdt-2"), "me-btcusdt-2"),
            Some("leader")
        );
        assert_eq!(leader_label(Some("me-btcusdt-2"), "me-btcusdt-1"), None);
        assert_eq!(leader_label(None, "me-btcusdt-2"), None);
    }

    #[test]
    fn shard_rollout_reports_progressing_while_not_all_pods_are_ready() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let mut observations = Observations::new();
        for name in ["eurusd-g1", "gbpusd-g1"] {
            let deployment = catalog.deployments[name].clone();
            let symbol = catalog.symbols[&deployment.spec.symbol_ref].clone();
            let desired = desired_symbol_config(&symbol);
            let pods = (0..shard.spec.replicas)
                .map(|pod| {
                    let up = pod != 3;
                    PodObservation {
                        pod,
                        healthy: up,
                        ready: up,
                        is_leader: pod == 0,
                        leader_id: Some(0),
                        applied_index: Some(10),
                        last_log_index: Some(10),
                        symbol_config: Some(desired.clone()),
                        error: None,
                        ..PodObservation::default()
                    }
                })
                .collect();
            observations.insert(
                name.to_string(),
                deployment_observation(&shard, &deployment, pods, Some(&desired)),
            );
        }

        let rolling = shard_rollout_status(4, 2, 2);
        let status = shard_status(
            &shard,
            &catalog,
            &observations,
            1,
            Some(&rolling),
            None,
            None,
        );
        assert_eq!(status.phase, Phase::Progressing);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| { condition.kind == "Progressing" && condition.status == "True" })
        );

        let status = shard_status(&shard, &catalog, &observations, 1, None, None, None);
        assert_eq!(status.phase, Phase::Degraded);
    }

    #[test]
    fn shard_nodes_are_ready_when_every_process_reports() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let mut observations = Observations::new();
        for name in ["eurusd-g1", "gbpusd-g1"] {
            let deployment = catalog.deployments[name].clone();
            let symbol = catalog.symbols[&deployment.spec.symbol_ref].clone();
            let desired = desired_symbol_config(&symbol);
            let pods = (0..shard.spec.replicas)
                .map(|pod| PodObservation {
                    pod,
                    healthy: true,
                    ready: true,
                    is_leader: pod == 0,
                    leader_id: Some(0),
                    applied_index: Some(10),
                    last_log_index: Some(10),
                    symbol_config: Some(desired.clone()),
                    error: None,
                    ..PodObservation::default()
                })
                .collect();
            observations.insert(
                name.to_string(),
                deployment_observation(&shard, &deployment, pods, Some(&desired)),
            );
        }
        let status = shard_status(&shard, &catalog, &observations, 1, None, None, None);
        assert_eq!(status.phase, Phase::Ready);
        assert_eq!(status.nodes.len(), 4);
        assert!(status.nodes.iter().all(|node| node.ready));
        assert_eq!(status.nodes[0].processes, 2);

        let rolling = shard_rollout_status(4, 2, 2);
        let status = shard_status(
            &shard,
            &catalog,
            &observations,
            1,
            Some(&rolling),
            None,
            None,
        );
        assert_eq!(status.phase, Phase::Ready);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "Progressing" && condition.status == "True"),
            "an active engines-ready shard is still progressing while pods update"
        );

        let done = shard_rollout_status(4, 4, 4);
        let status = shard_status(&shard, &catalog, &observations, 1, Some(&done), None, None);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "Progressing" && condition.status == "False"),
            "the rollout settles only when every pod is updated and ready"
        );
    }

    #[test]
    fn migration_ids_and_catch_up_use_raft_ids() {
        let catalog = demo_catalog();
        let mut deployment = catalog.deployments["eurusd-g1"].clone();
        deployment.spec.raft_id_offset = 4;
        assert_eq!(deployment_ids(&deployment, 4), vec![4, 5, 6, 7]);

        let observation = DeploymentObservation {
            pods: (0..4)
                .map(|pod| PodObservation {
                    pod,
                    raft_id: Some(4 + u64::from(pod)),
                    applied_index: Some(10),
                    last_log_index: Some(10),
                    ..PodObservation::default()
                })
                .collect(),
            ..DeploymentObservation::default()
        };
        assert_eq!(
            observed_indices(&observation, &[4, 5, 6, 7]),
            Some((10, 10))
        );
        let mut lagging = observation.clone();
        lagging.pods[0].applied_index = Some(1);
        assert_eq!(observed_indices(&lagging, &[4, 5, 6, 7]), Some((1, 10)));
        assert_eq!(observed_indices(&observation, &[4, 5, 8]), None);
    }

    #[test]
    fn retention_window_marks_then_deletes() {
        assert_eq!(retention_action(None, 100, 0), RetentionAction::MarkManual);
        assert_eq!(
            retention_action(None, 100, 60),
            RetentionAction::MarkAt(160)
        );
        assert_eq!(retention_action(Some("160"), 100, 0), RetentionAction::Keep);
        assert_eq!(
            retention_action(Some("100"), 100, 0),
            RetentionAction::Delete
        );
        assert_eq!(
            retention_action(Some("manual"), 100, 60),
            RetentionAction::Keep
        );
        assert_eq!(
            retention_action(Some("bad"), 100, 60),
            RetentionAction::Keep
        );
    }

    #[test]
    fn operator_options_reject_bad_lease_intervals() {
        let base = OperatorOptions {
            profile: Profile::Local,
            resync: Duration::from_secs(10),
            observe_timeout: Duration::from_millis(500),
            lease_namespace: "match-control".to_string(),
            lease_name: "operator".to_string(),
            identity: "test".to_string(),
            lease_duration: Duration::from_secs(15),
            lease_renew: Duration::from_secs(5),
            namespace: None,
            retention_seconds: 0,
            dry_run: false,
        };
        assert!(base.validate().is_ok());
        let bad = OperatorOptions {
            lease_renew: base.lease_duration,
            ..base
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn operator_renewal_retries_transient_errors_until_duration() {
        let duration = Duration::from_secs(45);
        assert_eq!(
            classify_operator_renewal(Ok(true), Duration::from_secs(50), duration),
            OperatorRenewalAction::Renewed
        );
        assert_eq!(
            classify_operator_renewal(Ok(false), Duration::from_secs(1), duration),
            OperatorRenewalAction::LostOtherHolder
        );
        assert_eq!(
            classify_operator_renewal(Err(()), Duration::from_secs(44), duration),
            OperatorRenewalAction::RetryTransient
        );
        assert_eq!(
            classify_operator_renewal(Err(()), Duration::from_secs(45), duration),
            OperatorRenewalAction::LostExpired
        );
    }

    #[test]
    fn lease_expiry_uses_renew_time_and_duration() {
        let spec = LeaseSpec {
            renew_time: Some(MicroTime(Timestamp::now())),
            lease_duration_seconds: Some(15),
            ..LeaseSpec::default()
        };
        let now = Timestamp::now().as_second();
        assert!(!lease_expired(&spec, now));
        assert!(lease_expired(&spec, now + 16));
        assert!(lease_expired(&LeaseSpec::default(), now));
    }

    #[test]
    fn concurrent_operator_lease_contention_is_exclusive_until_expiry() {
        let now = 1_000;
        let mut spec = LeaseSpec {
            holder_identity: Some("operator-a".to_string()),
            renew_time: Some(MicroTime(Timestamp::from_second(now).unwrap())),
            lease_duration_seconds: Some(15),
            lease_transitions: Some(1),
            ..LeaseSpec::default()
        };
        // The current holder may renew, a second replica must wait, and a
        // takeover is only allowed once the lease has expired.
        assert!(lease_acquisition_allowed(&spec, "operator-a", now + 5));
        assert!(!lease_acquisition_allowed(&spec, "operator-b", now + 5));
        assert!(!lease_acquisition_allowed(&spec, "operator-b", now + 14));
        assert!(lease_acquisition_allowed(&spec, "operator-b", now + 15));
        // A missing renewTime is immediately expired and reclaimable.
        spec.renew_time = None;
        assert!(lease_acquisition_allowed(&spec, "operator-b", now));
    }

    #[test]
    fn workload_key_reads_rendered_metadata() {
        let catalog = demo_catalog();
        let objects = render_shard(
            &catalog,
            "fx-eu-01",
            &RenderOptions {
                profile: Profile::Local,
                namespace: Some("match-eu-1".to_string()),
                non_root: Some(true),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        let keys: Vec<WorkloadKey> = objects
            .iter()
            .map(workload_key)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert!(keys.iter().any(|key| key.kind == WorkloadKind::StatefulSet));
        assert!(keys.iter().any(|key| key.kind == WorkloadKind::ConfigMap));
    }

    #[tokio::test]
    async fn history_writer_spool_pvc_is_applicable_and_pruning_is_market_data_scoped() {
        use crate::model::MarketDataHistory;
        use std::io::Read;
        use std::io::Write;
        use tokio::sync::mpsc;

        let mut catalog = demo_catalog();
        let mut service = market_data_service();
        service.spec.history = Some(MarketDataHistory {
            url: "http://tdengine.match-eu-1.svc.cluster.local:6041".to_string(),
            read_only: false,
            database: "market_bars".to_string(),
            seal_lag_ms: 1_500,
            lease_prefix: None,
            ..Default::default()
        });
        catalog
            .market_data_services
            .insert(service.name.clone(), service.clone());
        let objects = render_market_data_service(&catalog, &service.name, None).unwrap();
        let keys: Vec<WorkloadKey> = objects
            .iter()
            .map(workload_key)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let pvc = objects
            .iter()
            .find(|object| object["kind"] == "PersistentVolumeClaim")
            .expect("history writer renders a spool PVC")
            .clone();
        let key = keys
            .iter()
            .find(|key| key.kind == WorkloadKind::PersistentVolumeClaim)
            .expect("PVC has a supported workload key")
            .clone();
        assert_eq!(key.name, "btc-marketdata-history-spool");
        assert_eq!(key.namespace, "match-eu-1");
        assert!(WorkloadKind::ALL.contains(&WorkloadKind::PersistentVolumeClaim));
        let resource = key.kind.api_resource();
        assert_eq!(resource.api_version, "v1");
        assert_eq!(resource.plural, "persistentvolumeclaims");
        assert_eq!(pvc["metadata"]["labels"][MARKET_DATA_LABEL], service.name);
        let shard_pvc = serde_json::json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {
                "name": "fx-eu-01-data",
                "namespace": "match-eu-1",
                "labels": {
                    "app.kubernetes.io/managed-by": MANAGED_BY,
                    "matching.io/shard": "fx-eu-01",
                },
            },
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (requests_tx, mut requests_rx) = mpsc::unbounded_channel();
        let response_pvc = pvc.clone();
        let response_shard = shard_pvc.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let requests_tx = requests_tx.clone();
                let response_pvc = response_pvc.clone();
                let response_shard = response_shard.clone();
                tokio::task::spawn_blocking(move || {
                    let Ok(mut stream) = stream.into_std() else {
                        return;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 16_384];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk) else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break position + 4;
                        }
                    };
                    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let request_line = header.lines().next().unwrap_or_default().to_string();
                    let length = header.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    if let Some(length) = length {
                        while buffer.len() < header_end + length {
                            let Ok(size) = stream.read(&mut chunk) else {
                                return;
                            };
                            if size == 0 {
                                return;
                            }
                            buffer.extend_from_slice(&chunk[..size]);
                        }
                    }
                    let body = String::from_utf8_lossy(&buffer[header_end..]).to_string();
                    let _ = requests_tx.send((request_line.clone(), body));
                    let method = request_line.split_whitespace().next().unwrap_or_default();
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .split('?')
                        .next()
                        .unwrap_or_default();
                    let response = if method == "PATCH" && path.contains("/persistentvolumeclaims/")
                    {
                        response_pvc
                    } else if method == "GET" && path.contains("/persistentvolumeclaims") {
                        // Model Kubernetes label filtering: an unscoped managed-by
                        // query would expose the shard PVC and recreate the bug.
                        let item = if request_line.contains("market-data") {
                            response_pvc
                        } else {
                            response_shard
                        };
                        serde_json::json!({
                            "apiVersion": "v1",
                            "kind": "PersistentVolumeClaimList",
                            "metadata": {},
                            "items": [item],
                        })
                    } else if method == "GET" {
                        serde_json::json!({"apiVersion": "v1", "kind": "List", "metadata": {}, "items": []})
                    } else {
                        serde_json::json!({"apiVersion": "v1", "kind": "Status", "status": "Success"})
                    };
                    let body = response.to_string();
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                });
            }
        });

        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let (_lease_tx, fence) = active_test_lease();
        with_leadership_fence(&fence, apply_object(&client, &key, &pvc))
            .await
            .unwrap();
        let patch = requests_rx.recv().await.unwrap();
        assert!(patch.0.starts_with("PATCH "), "{patch:?}");
        assert!(patch.0.contains(
            "/api/v1/namespaces/match-eu-1/persistentvolumeclaims/btc-marketdata-history-spool"
        ));
        assert!(patch.1.contains("PersistentVolumeClaim"), "{patch:?}");

        // A failed market-data render removes the PVC from `desired`. Its
        // managed market-data label must make the existing prune guard skip it.
        let failed_market_data = BTreeSet::from([service.name]);
        let pruned = with_leadership_fence(
            &fence,
            prune_objects(
                &client,
                &BTreeMap::new(),
                &BTreeSet::new(),
                &failed_market_data,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(pruned, 0);
        let mut failed_render_requests = Vec::new();
        while let Ok(request) = requests_rx.try_recv() {
            failed_render_requests.push(request);
        }
        for (request, _) in &failed_render_requests {
            assert!(
                !request.starts_with("DELETE "),
                "failed render must not prune the spool PVC: {request}"
            );
            if request.starts_with("GET ") && request.contains("/persistentvolumeclaims") {
                assert!(request.contains("managed-by"), "{request}");
                assert!(request.contains("market-data"), "{request}");
            }
        }

        // Once the service is actually removed, the spool PVC is pruned. The
        // managed shard data PVC must never be selected or deleted.
        let pruned = with_leadership_fence(
            &fence,
            prune_objects(
                &client,
                &BTreeMap::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(pruned, 1);
        let mut spool_deleted = false;
        while let Ok((request, _)) = requests_rx.try_recv() {
            if request.starts_with("GET ") && request.contains("/persistentvolumeclaims") {
                assert!(request.contains("managed-by"), "{request}");
                assert!(request.contains("market-data"), "{request}");
            }
            if request.starts_with("DELETE ") {
                assert!(
                    request.contains("btc-marketdata-history-spool"),
                    "only the market-data spool PVC may be pruned: {request}"
                );
                assert!(
                    !request.contains("fx-eu-01-data"),
                    "managed shard PVC must never be pruned: {request}"
                );
                spool_deleted = true;
            }
        }
        assert!(spool_deleted, "removed service must prune its spool PVC");
        server.abort();
    }

    #[test]
    fn dedicated_shard_leader_name_matches_pod_ordinal() {
        let pod = ShardNodeStatus {
            name: "me-btcusdt-2".to_string(),
            id: 2,
            ready: true,
            processes: 1,
        };
        assert_eq!(pod.name, format!("me-btcusdt-{}", pod.id));
    }

    #[test]
    fn only_validation_errors_trigger_the_statefulset_merge_patch_fallback() {
        let invalid = kube::Error::Api(Box::new(kube::core::Status {
            message: "StatefulSet.apps \"fx-eu-01\" is invalid".to_string(),
            reason: "Invalid".to_string(),
            code: 422,
            ..Default::default()
        }));
        assert!(is_validation_error(&invalid));
        let conflict = kube::Error::Api(Box::new(kube::core::Status {
            message: "conflict".to_string(),
            reason: "Conflict".to_string(),
            code: 409,
            ..Default::default()
        }));
        assert!(!is_validation_error(&conflict));
    }

    #[test]
    fn deployed_shard_has_one_active_deployment() {
        let catalog = demo_catalog();
        let deployments: Vec<&SymbolDeployment> = catalog.shard_deployments("me-btcusdt");
        assert_eq!(deployments.len(), 1);
    }

    fn release_stateful_set(image: &str) -> StatefulSet {
        StatefulSet {
            spec: k8s_openapi::api::apps::v1::StatefulSetSpec {
                selector: k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector::default(),
                service_name: Some("fx-eu-01-headless".to_string()),
                template: k8s_openapi::api::core::v1::PodTemplateSpec {
                    spec: Some(k8s_openapi::api::core::v1::PodSpec {
                        containers: vec![k8s_openapi::api::core::v1::Container {
                            name: "eurusd".to_string(),
                            image: Some(image.to_string()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn release_pod(name: &str, image: &str, wire: Option<u16>, snapshot: Option<u16>) -> Pod {
        let mut annotations = std::collections::BTreeMap::new();
        if let Some(wire) = wire {
            annotations.insert(RELEASE_WIRE_ANNOTATION.to_string(), wire.to_string());
        }
        if let Some(snapshot) = snapshot {
            annotations.insert(
                RELEASE_SNAPSHOT_ANNOTATION.to_string(),
                snapshot.to_string(),
            );
        }
        Pod {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                annotations: (!annotations.is_empty()).then_some(annotations),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::core::v1::PodSpec {
                containers: vec![k8s_openapi::api::core::v1::Container {
                    name: "eurusd".to_string(),
                    image: Some(image.to_string()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn release_gate_blocks_incompatible_image_rolls() {
        let mut shard = demo_catalog().shards["fx-eu-01"].clone();
        let old_image = "matchengine-raft:old";
        let new_image = "matchengine-raft:new";
        let set = release_stateful_set(new_image);

        assert!(
            release_block_for_pods(
                &shard,
                &release_stateful_set(old_image),
                &[release_pod("fx-eu-01-0", old_image, None, None)]
            )
            .is_none(),
            "a metadata-only template change does not need a release gate"
        );
        assert!(
            release_block_for_pods(
                &shard,
                &set,
                &[release_pod("fx-eu-01-0", old_image, Some(7), Some(11))]
            )
            .is_none(),
            "same-version image rolls are allowed"
        );

        shard.spec.release.wire_version = 8;
        let block = release_block_for_pods(
            &shard,
            &set,
            &[release_pod("fx-eu-01-0", old_image, Some(7), Some(11))],
        )
        .expect("incompatible wire versions must block");
        assert_eq!(block.reason, "stop_the_world_required");
        assert_eq!(block.current_wire_version, Some(7));
        assert_eq!(block.target_wire_version, 8);

        shard.spec.release.mixed_version_safe = true;
        assert!(
            release_block_for_pods(
                &shard,
                &set,
                &[release_pod("fx-eu-01-0", old_image, Some(7), Some(11))]
            )
            .is_none(),
            "a target that declares mixed-version support may roll"
        );
    }

    #[test]
    fn release_gate_requires_metadata_for_image_changes() {
        let mut shard = demo_catalog().shards["fx-eu-01"].clone();
        shard.spec.release.wire_version = 8;
        let set = release_stateful_set("matchengine-raft:new");
        let block = release_block_for_pods(
            &shard,
            &set,
            &[release_pod(
                "fx-eu-01-0",
                "matchengine-raft:old",
                None,
                None,
            )],
        )
        .expect("missing release annotations must block an image change");
        assert_eq!(block.reason, "release_metadata_missing");

        let mixed = release_block_for_pods(
            &shard,
            &set,
            &[
                release_pod("fx-eu-01-0", "matchengine-raft:old", Some(7), Some(11)),
                release_pod("fx-eu-01-1", "matchengine-raft:old", Some(6), Some(11)),
            ],
        )
        .expect("mixed current releases must block");
        assert_eq!(mixed.reason, "mixed_release");
    }

    #[test]
    fn shard_status_surfaces_the_release_block() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let block = ReleaseBlock {
            reason: "stop_the_world_required".to_string(),
            message: "cannot mix wire versions".to_string(),
            current_wire_version: Some(7),
            current_snapshot_version: Some(11),
            target_wire_version: 8,
            target_snapshot_version: 12,
        };
        let status = shard_status(
            &shard,
            &catalog,
            &Observations::new(),
            1,
            None,
            Some(&block),
            None,
        );
        assert_eq!(status.release_block, Some(block));
        assert!(status.conditions.iter().any(|condition| {
            condition.kind == "ReleaseCompatible"
                && condition.status == "False"
                && condition.reason.as_deref() == Some("stop_the_world_required")
        }));
        assert!(status.conditions.iter().any(|condition| {
            condition.kind == "Progressing"
                && condition.status == "False"
                && condition.reason.as_deref() == Some("ReleaseBlocked")
        }));
    }

    #[test]
    fn shard_status_surfaces_the_capacity_block() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let block = CapacityBlock {
            reason: "pod_does_not_fit".to_string(),
            message: "one rendered pod requests 1 CPU / 2Gi".to_string(),
            per_pod_cpu_millis: 1000,
            per_pod_memory_bytes: 2 * 1024 * 1024 * 1024,
            cluster_cpu_millis: 4000,
            cluster_memory_bytes: 8 * 1024 * 1024 * 1024,
            free_cpu_millis: 500,
            free_memory_bytes: 1024 * 1024 * 1024,
        };
        let status = shard_status(
            &shard,
            &catalog,
            &Observations::new(),
            1,
            None,
            None,
            Some(&block),
        );
        assert_eq!(status.capacity_block, Some(block));
        assert!(status.conditions.iter().any(|condition| {
            condition.kind == "CapacityAvailable"
                && condition.status == "False"
                && condition.reason.as_deref() == Some("pod_does_not_fit")
        }));
        assert!(status.conditions.iter().any(|condition| {
            condition.kind == "Progressing"
                && condition.status == "False"
                && condition.reason.as_deref() == Some("CapacityBlocked")
        }));
    }

    fn decision_pod(
        name: &str,
        ordinal: u8,
        revision: &str,
        running: bool,
        ready: bool,
        leader: bool,
        removal_safe: bool,
    ) -> RolloutPod {
        RolloutPod {
            name: name.to_string(),
            ordinal,
            revision: Some(revision.to_string()),
            terminating: false,
            ready,
            running,
            new_containers_starting: false,
            leader,
            removal_safe,
            failed: false,
        }
    }

    #[test]
    fn rollout_waits_for_terminating_then_for_the_replacement() {
        let old = "old";
        let new = "new";
        let mut pods = vec![
            decision_pod("fx-eu-01-3", 3, new, true, true, false, true),
            decision_pod("fx-eu-01-2", 2, old, true, true, false, true),
        ];
        pods[1].terminating = true;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::WaitForTerminating
        );

        pods[1].terminating = false;
        pods[0].ready = false;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::WaitForReplacement,
            "a not-ready target-revision pod must hold the next deletion"
        );

        // A newly added process is allowed to finish forming its quorum while
        // the roll continues; a crash loop still holds it.
        pods[0].new_containers_starting = true;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-2".to_string()
            }
        );
    }

    #[test]
    fn rollout_replaces_non_running_then_non_leaders_then_the_leader() {
        let old = "old";
        let new = "new";
        let mut pods = vec![
            decision_pod("fx-eu-01-3", 3, old, true, true, true, true),
            decision_pod("fx-eu-01-2", 2, old, true, true, false, true),
            decision_pod("fx-eu-01-1", 1, old, false, false, false, true),
        ];
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-1".to_string()
            },
            "a non-running stale pod must be replaced before a running one"
        );

        pods.remove(2);
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-2".to_string()
            },
            "non-leaders must be replaced before the leader"
        );

        pods.remove(1);
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::TransferLeader {
                pod: "fx-eu-01-3".to_string()
            }
        );

        // The next reconcile sees the leader flag gone and deletes the pod.
        pods[0].leader = false;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-3".to_string()
            }
        );
    }

    #[test]
    fn rollout_recovers_failed_target_and_stale_pods() {
        let old = "old";
        let new = "new";
        // A failed target-revision replacement must be recreated instead of
        // making WaitForReplacement wait forever.
        let mut pods = vec![
            decision_pod("fx-eu-01-0", 0, new, true, false, false, false),
            decision_pod("fx-eu-01-1", 1, new, true, true, false, true),
        ];
        pods[0].failed = true;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-0".to_string()
            }
        );

        // A failed stale pod is replaced even when its removal is not
        // quorum-safe: it is not a healthy voter and blocks recovery otherwise.
        let mut pods = vec![decision_pod(
            "fx-eu-01-0",
            0,
            old,
            true,
            false,
            false,
            false,
        )];
        pods[0].failed = true;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-0".to_string()
            }
        );
    }

    #[test]
    fn rollout_skips_an_unsafe_pod_without_skipping_the_roll() {
        let old = "old";
        let new = "new";
        let mut pods = vec![
            decision_pod("fx-eu-01-2", 2, old, true, true, false, false),
            decision_pod("fx-eu-01-1", 1, old, true, true, false, true),
            decision_pod("fx-eu-01-0", 0, old, true, true, true, true),
        ];
        // Ordinal 2 is considered first but its removal would break quorum;
        // ordinal 1 is the next safe non-leader.
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::Delete {
                pod: "fx-eu-01-1".to_string()
            }
        );

        pods.remove(1);
        // The unsafe follower is still skipped, so the safe leader is handed
        // off instead of silently ending the roll.
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::TransferLeader {
                pod: "fx-eu-01-0".to_string()
            }
        );

        pods[1].removal_safe = false;
        assert_eq!(
            decide_shard_rollout(new, &pods, false),
            ShardRolloutDecision::None,
            "no safe candidate is a hold, not a deletion"
        );
    }

    #[test]
    fn rollout_blocks_on_release_incompatibility_only_with_stale_pods() {
        let old = "old";
        let new = "new";
        let pods = vec![decision_pod("fx-eu-01-0", 0, old, true, true, false, true)];
        assert_eq!(
            decide_shard_rollout(new, &pods, true),
            ShardRolloutDecision::Blocked
        );
        assert_eq!(
            decide_shard_rollout(new, &[], true),
            ShardRolloutDecision::None
        );
    }

    #[test]
    fn rollout_serializes_shards_and_prefers_an_in_flight_shard() {
        let candidate = |name: &str, started: bool, done: bool, blocked: bool| {
            (name.to_string(), started, done, blocked)
        };
        assert_eq!(select_rollout_shard(&[]), None);
        assert_eq!(
            select_rollout_shard(&[
                candidate("a", false, true, false),
                candidate("b", false, false, false),
                candidate("c", false, false, false),
            ]),
            Some("b"),
            "only one shard may begin rolling at a time"
        );
        assert_eq!(
            select_rollout_shard(&[
                candidate("a", false, false, false),
                candidate("b", true, false, false),
                candidate("c", false, false, false),
            ]),
            Some("b"),
            "a shard already rolling keeps the rollout until it completes"
        );
        assert_eq!(
            select_rollout_shard(&[
                candidate("a", false, false, true),
                candidate("b", false, true, false),
            ]),
            None,
            "a release-blocked shard must not block other shards forever"
        );
    }

    #[test]
    fn supervisor_rollout_waits_for_every_child_quorum() {
        let catalog = demo_catalog();
        let mut shard = catalog.shards["fx-eu-01"].clone();
        shard.spec.packing.mode = PackingMode::Supervisor;
        let eurgbp = catalog.deployments["eurusd-g1"].clone();
        let nzdusd = catalog.deployments["gbpusd-g1"].clone();
        let active = vec![&eurgbp, &nzdusd];
        let pod = rollout_pod("fx-eu-01-0", "supervisor");

        let healthy: Observations = rollout_observations(&eurgbp, [true; 4])
            .into_iter()
            .chain(rollout_observations(&nzdusd, [true; 4]))
            .collect();
        assert!(processes_tolerate_removal(&shard, &active, &healthy, &pod));

        let one_child_unready: Observations =
            rollout_observations(&eurgbp, [true, true, true, false])
                .into_iter()
                .chain(rollout_observations(&nzdusd, [true; 4]))
                .collect();
        assert!(
            !processes_tolerate_removal(&shard, &active, &one_child_unready, &pod),
            "a supervisor pod must not be replaced while any child would lose quorum"
        );
    }

    #[test]
    fn capacity_preflight_blocks_aggregate_and_per_pod_overcommit() {
        let catalog = demo_catalog();
        let objects = render_shard(&catalog, "fx-eu-01", &RenderOptions::default()).unwrap();
        let stateful_set = objects
            .into_iter()
            .find(|object| object["kind"] == "StatefulSet")
            .expect("rendered StatefulSet");
        let key = workload_key(&stateful_set).expect("workload key");
        let desired = BTreeMap::from([(key, stateful_set.clone())]);
        let (cpu, memory) = desired_pod_requests(&stateful_set);
        assert!(cpu > 0 && memory > 0);
        let node = "node".to_string();
        let full = BTreeMap::from([(node.clone(), (cpu * 4, memory * 4))]);

        let existing = BTreeMap::from([(node.clone(), (cpu * 4, memory * 4))]);
        let shard_existing = BTreeMap::from([("fx-eu-01".to_string(), existing.clone())]);
        assert!(
            capacity_blocks_for(&desired, &catalog, &full, &existing, &shard_existing).is_empty(),
            "the shard's own current pods must not count against its replacement capacity"
        );

        let other = BTreeMap::from([(node.clone(), (cpu * 3, memory * 3 + 1))]);
        let block = capacity_blocks_for(&desired, &catalog, &full, &other, &BTreeMap::new())
            .remove("fx-eu-01")
            .expect("per-pod overcommit must block");
        assert_eq!(block.reason, "pod_does_not_fit");
        assert_eq!(block.per_pod_memory_bytes, memory);

        let other = BTreeMap::from([(node, (cpu * 3, memory * 3))]);
        let block = capacity_blocks_for(&desired, &catalog, &full, &other, &BTreeMap::new())
            .remove("fx-eu-01")
            .expect("aggregate overcommit must block");
        assert_eq!(block.reason, "aggregate_capacity");
        assert_eq!(block.cluster_memory_bytes, memory * 4);
    }

    fn rollout_pod(name: &str, container: &str) -> Pod {
        Pod {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name.to_string()),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::core::v1::PodSpec {
                containers: vec![k8s_openapi::api::core::v1::Container {
                    name: container.to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn rollout_pod_status(name: &str, containers: &[(&str, bool, bool)]) -> Pod {
        use k8s_openapi::api::core::v1::{
            Container, ContainerState, ContainerStateRunning, ContainerStatus, PodSpec, PodStatus,
        };
        Pod {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name.to_string()),
                ..Default::default()
            },
            spec: Some(PodSpec {
                containers: containers
                    .iter()
                    .map(|(name, _, _)| Container {
                        name: name.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }),
            status: Some(PodStatus {
                container_statuses: Some(
                    containers
                        .iter()
                        .map(|(name, ready, running)| ContainerStatus {
                            name: name.to_string(),
                            ready: *ready,
                            state: Some(ContainerState {
                                running: running.then(ContainerStateRunning::default),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn new_symbol_containers_do_not_block_the_rollout() {
        let unformed = BTreeSet::from(["eurusd"]);
        let starting = rollout_pod_status(
            "fx-eu-01-3",
            &[("eurusd", false, true), ("gbpusd", true, true)],
        );
        assert!(new_containers_are_starting(&starting, &unformed, false));

        let waiting = rollout_pod_status(
            "fx-eu-01-3",
            &[("eurusd", false, false), ("gbpusd", true, true)],
        );
        assert!(!new_containers_are_starting(&waiting, &unformed, false));

        let formed_not_ready = rollout_pod_status("fx-eu-01-3", &[("gbpusd", false, true)]);
        assert!(!new_containers_are_starting(
            &formed_not_ready,
            &unformed,
            false
        ));
    }

    fn rollout_observations(deployment: &SymbolDeployment, ready: [bool; 4]) -> Observations {
        Observations::from([(
            deployment.name.clone(),
            DeploymentObservation {
                pods: ready
                    .into_iter()
                    .enumerate()
                    .map(|(pod, ready)| PodObservation {
                        pod: pod as u8,
                        ready,
                        healthy: ready,
                        ..PodObservation::default()
                    })
                    .collect(),
                ..DeploymentObservation::default()
            },
        )])
    }

    #[test]
    fn rollout_removal_requires_a_healthy_quorum() {
        let catalog = demo_catalog();
        let shard = catalog.shards["fx-eu-01"].clone();
        let deployment = catalog.deployments["eurusd-g1"].clone();
        let active = vec![&deployment];
        let pod = rollout_pod("fx-eu-01-2", "eurusd");

        let observations = rollout_observations(&deployment, [true, true, true, true]);
        assert!(processes_tolerate_removal(
            &shard,
            &active,
            &observations,
            &pod
        ));

        let observations = rollout_observations(&deployment, [true, true, true, false]);
        assert!(!processes_tolerate_removal(
            &shard,
            &active,
            &observations,
            &pod
        ));

        let pending = rollout_pod("fx-eu-01-3", "eurusd");
        assert!(processes_tolerate_removal(
            &shard,
            &active,
            &observations,
            &pending
        ));

        let unrelated = rollout_pod("fx-eu-01-2", "gbpusd");
        assert!(processes_tolerate_removal(
            &shard,
            &active,
            &observations,
            &unrelated
        ));

        // A newly added symbol has no ready replica and no leader yet. It has
        // no quorum to protect, so its presence must not hold the roll.
        let unformed = rollout_observations(&deployment, [false, false, false, false]);
        assert!(processes_tolerate_removal(&shard, &active, &unformed, &pod));
    }

    #[test]
    fn pod_index_prefers_the_statefulset_label() {
        let mut pod = rollout_pod("fx-eu-01-9", "eurusd");
        assert_eq!(pod_index(&pod), Some(9));
        pod.metadata.labels = Some(std::collections::BTreeMap::from([(
            "apps.kubernetes.io/pod-index".to_string(),
            "2".to_string(),
        )]));
        assert_eq!(pod_index(&pod), Some(2));
        assert!(!pod_running(&pod));
    }

    #[test]
    fn failed_voter_detection_selects_oom_and_crashloop_pods_for_recovery() {
        use k8s_openapi::api::core::v1::{
            Container, ContainerState, ContainerStateTerminated, ContainerStateWaiting,
            ContainerStatus, PodSpec, PodStatus, ResourceRequirements,
        };
        use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

        let make_pod = |name: &str,
                        revision: &str,
                        memory: &str,
                        status: Option<ContainerState>,
                        last_state: Option<ContainerState>,
                        restart_count: i32| {
            Pod {
                metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                    name: Some(name.to_string()),
                    labels: Some(std::collections::BTreeMap::from([(
                        "controller-revision-hash".to_string(),
                        revision.to_string(),
                    )])),
                    ..Default::default()
                },
                spec: Some(PodSpec {
                    containers: vec![Container {
                        name: "perp-ledger".to_string(),
                        image: Some("matchengine-perp-ledger:0.0.37".to_string()),
                        resources: Some(ResourceRequirements {
                            limits: Some(std::collections::BTreeMap::from([(
                                "memory".to_string(),
                                Quantity(memory.to_string()),
                            )])),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                status: Some(PodStatus {
                    container_statuses: Some(vec![ContainerStatus {
                        name: "perp-ledger".to_string(),
                        restart_count,
                        state: status,
                        last_state,
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
            }
        };
        let oom_last = Some(ContainerState {
            terminated: Some(ContainerStateTerminated {
                reason: Some("OOMKilled".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let crashloop = Some(ContainerState {
            waiting: Some(ContainerStateWaiting {
                reason: Some("CrashLoopBackOff".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        });

        let oom = make_pod(
            "quick-perp-ledger-0",
            "old-rev",
            "384Mi",
            None,
            oom_last.clone(),
            1,
        );
        assert_eq!(pod_failure(&oom), Some(PodFailure::OomKilled));
        assert!(
            pod_needs_recovery(&oom, false).is_none(),
            "one restart on the current template waits for kubelet before churn"
        );
        assert!(
            pod_needs_recovery(&oom, true).is_some(),
            "an OOM-killed stale pod is recovered immediately"
        );
        assert!(pod_stale_for_rollout(
            &oom,
            "new-rev",
            Some("matchengine-perp-ledger:0.0.37"),
            Some(1024 * 1024 * 1024),
        ));
        assert_eq!(
            failed_voter_for_recovery(
                std::slice::from_ref(&oom),
                "new-rev",
                Some("matchengine-perp-ledger:0.0.37"),
                Some(1024 * 1024 * 1024),
            )
            .and_then(|pod| pod.metadata.name.as_deref()),
            Some("quick-perp-ledger-0")
        );

        let crash = make_pod(
            "quick-perp-ledger-0",
            "new-rev",
            "2Gi",
            crashloop.clone(),
            None,
            2,
        );
        assert_eq!(pod_failure(&crash), Some(PodFailure::CrashLoopBackOff));
        assert!(pod_needs_recovery(&crash, false).is_some());
        assert_eq!(
            failed_voter_for_recovery(&[crash], "new-rev", None, None)
                .and_then(|pod| pod.metadata.name.as_deref()),
            Some("quick-perp-ledger-0")
        );

        let waiting_once = make_pod("quick-perp-ledger-0", "new-rev", "2Gi", crashloop, None, 1);
        assert!(
            pod_needs_recovery(&waiting_once, false).is_none(),
            "one transient restart is left to kubelet"
        );
    }

    #[test]
    fn stale_unready_voter_is_replaced_only_when_quorum_safe() {
        use k8s_openapi::api::core::v1::{PodCondition, PodStatus};

        let make_pod = |name: &str, revision: &str, ready: bool| Pod {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name.to_string()),
                labels: Some(std::collections::BTreeMap::from([(
                    "controller-revision-hash".to_string(),
                    revision.to_string(),
                )])),
                ..Default::default()
            },
            status: Some(PodStatus {
                conditions: Some(vec![PodCondition {
                    type_: "Ready".to_string(),
                    status: if ready { "True" } else { "False" }.to_string(),
                    ..PodCondition::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };

        // A single-voter cell has no quorum to preserve: replace its stale
        // unready pod instead of waiting forever for it to become Ready.
        let single = [make_pod("quick-perp-ledger-0", "old-rev", false)];
        assert_eq!(
            stale_unready_voter_for_rollout(&single, "new-rev", None, None, 1)
                .and_then(|pod| pod.metadata.name.as_deref()),
            Some("quick-perp-ledger-0")
        );

        // Three voters with two Ready: replacing the unready stale third keeps
        // quorum (2/3).
        let two_ready = [
            make_pod("quick-perp-ledger-0", "old-rev", true),
            make_pod("quick-perp-ledger-1", "old-rev", true),
            make_pod("quick-perp-ledger-2", "old-rev", false),
        ];
        assert_eq!(
            stale_unready_voter_for_rollout(&two_ready, "new-rev", None, None, 3)
                .and_then(|pod| pod.metadata.name.as_deref()),
            Some("quick-perp-ledger-2")
        );

        // Only one Ready voter left: deleting the unready stale pod would take
        // the cell below quorum, so the rollout must wait.
        let one_ready = [
            make_pod("quick-perp-ledger-0", "old-rev", true),
            make_pod("quick-perp-ledger-1", "old-rev", false),
            make_pod("quick-perp-ledger-2", "old-rev", false),
        ];
        assert!(stale_unready_voter_for_rollout(&one_ready, "new-rev", None, None, 3).is_none());

        // A target-revision replacement that is still unready blocks deleting
        // another voter in the same window, even when the rest are quorate.
        let replacement_starting = [
            make_pod("quick-perp-ledger-0", "new-rev", true),
            make_pod("quick-perp-ledger-1", "new-rev", true),
            make_pod("quick-perp-ledger-2", "new-rev", true),
            make_pod("quick-perp-ledger-3", "old-rev", false),
            make_pod("quick-perp-ledger-4", "new-rev", false),
        ];
        assert!(
            stale_unready_voter_for_rollout(&replacement_starting, "new-rev", None, None, 5)
                .is_none()
        );

        let all_ready = [
            make_pod("quick-perp-ledger-0", "old-rev", true),
            make_pod("quick-perp-ledger-1", "old-rev", true),
            make_pod("quick-perp-ledger-2", "old-rev", true),
        ];
        assert!(stale_unready_voter_for_rollout(&all_ready, "new-rev", None, None, 3).is_none());
    }

    #[test]
    fn pod_ready_reads_the_ready_condition() {
        use k8s_openapi::api::core::v1::{PodCondition, PodStatus};

        let mut pod = rollout_pod("fx-eu-01-0", "eurusd");
        assert!(!pod_ready(&pod));
        pod.status = Some(PodStatus {
            conditions: Some(vec![PodCondition {
                type_: "Ready".to_string(),
                status: "True".to_string(),
                ..PodCondition::default()
            }]),
            ..PodStatus::default()
        });
        assert!(pod_ready(&pod));
        if let Some(conditions) = pod
            .status
            .as_mut()
            .and_then(|status| status.conditions.as_mut())
        {
            conditions[0].status = "False".to_string();
        }
        assert!(!pod_ready(&pod));
    }

    fn market_data_service() -> MarketDataService {
        use crate::model::{
            MarketDataFeedGroup, MarketDataServiceSpec, MarketDataTransport, MarketDataWebSocket,
        };
        MarketDataService {
            name: "btc-marketdata".to_string(),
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
                websocket: MarketDataWebSocket::default(),
                autoscaling: Default::default(),
                resources: None,
                paused: false,
            },
            status: Default::default(),
        }
    }

    fn market_data_observation(ready_replicas: u16, feed_ready: bool) -> MarketDataObservation {
        MarketDataObservation {
            replicas: 2,
            ready_replicas,
            updated_replicas: ready_replicas,
            available: ready_replicas > 0,
            feed_ready,
            symbols: vec![MarketDataSymbolStatus {
                name: "btcusdt".to_string(),
                ready: feed_ready,
                ..MarketDataSymbolStatus::default()
            }],
            ..MarketDataObservation::default()
        }
    }

    #[test]
    fn cutover_waits_for_the_market_data_feed() {
        let mut catalog = demo_catalog();
        let service = market_data_service();
        catalog
            .market_data_services
            .insert(service.name.clone(), service);
        let view = CrdView {
            catalog,
            objects: BTreeMap::new(),
            live_contracts: BTreeMap::new(),
        };

        // No service observes a ready feed yet: cutover must wait.
        let mut observations = BTreeMap::new();
        observations.insert(
            "btc-marketdata".to_string(),
            market_data_observation(2, false),
        );
        assert!(!market_data_feed_ready(&view, &observations, "btcusdt"));

        // The declaring service reports the symbol ready: cutover may finish.
        observations.insert(
            "btc-marketdata".to_string(),
            market_data_observation(2, true),
        );
        assert!(market_data_feed_ready(&view, &observations, "btcusdt"));

        // A symbol nobody declares has no feed to wait for.
        assert!(market_data_feed_ready(
            &view,
            &observations,
            "unknown-symbol"
        ));
    }

    #[test]
    fn market_data_status_is_disabled_without_active_symbols() {
        let mut catalog = demo_catalog();
        for deployment in catalog.deployments.values_mut() {
            deployment.spec.desired_state = DeploymentState::Disabled;
        }
        let service = market_data_service();
        let status = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(0, false)),
            false,
        );
        assert_eq!(status.phase, Phase::Disabled);
        assert_eq!(status.replicas, 0);
        assert!(status.symbols.is_empty());
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "FeedReady"
                    && condition.status == "False"
                    && condition.reason.as_deref() == Some("NoActiveSymbols")),
            "{:?}",
            status.conditions
        );
    }

    #[test]
    fn market_data_status_keeps_rollback_history() {
        let catalog = demo_catalog();
        let mut service = market_data_service();
        service.status.previous_image =
            Some("registry.example.com/matchengine-marketdata@sha256:abc".to_string());
        service.status.previous_release = Some(Release {
            wire_version: 6,
            snapshot_version: 11,
            mixed_version_safe: false,
        });
        let status = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(2, true)),
            false,
        );
        assert_eq!(
            status.previous_image.as_deref(),
            Some("registry.example.com/matchengine-marketdata@sha256:abc")
        );
        assert_eq!(status.previous_release.unwrap().wire_version, 6);

        let mut stopped = catalog.clone();
        for deployment in stopped.deployments.values_mut() {
            deployment.spec.desired_state = DeploymentState::Disabled;
        }
        let status = market_data_status(&service, &stopped, None, false);
        assert_eq!(
            status.previous_image.as_deref(),
            Some("registry.example.com/matchengine-marketdata@sha256:abc")
        );
        assert_eq!(status.previous_release.unwrap().wire_version, 6);
    }

    #[test]
    fn market_data_status_tracks_replicas_and_feed_readiness() {
        let catalog = demo_catalog();
        let service = market_data_service();
        let ready = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(2, true)),
            false,
        );
        assert_eq!(ready.phase, Phase::Ready);
        assert_eq!(ready.ready_replicas, 2);
        assert!(
            ready
                .conditions
                .iter()
                .any(|condition| { condition.kind == "FeedReady" && condition.status == "True" })
        );

        let warming = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(1, false)),
            false,
        );
        assert_eq!(warming.phase, Phase::Progressing);

        let degraded = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(2, false)),
            false,
        );
        assert_eq!(degraded.phase, Phase::Degraded);

        let mut no_pods = market_data_observation(0, false);
        no_pods.replicas = 0;
        let pending = market_data_status(&service, &catalog, Some(&no_pods), false);
        assert_eq!(pending.phase, Phase::Pending);

        let degraded = market_data_status(
            &service,
            &catalog,
            Some(&market_data_observation(0, false)),
            false,
        );
        assert_eq!(degraded.phase, Phase::Degraded);

        let failed = market_data_status(&service, &catalog, None, true);
        assert_eq!(failed.phase, Phase::Failed);

        let mut paused = service.clone();
        paused.spec.paused = true;
        let disabled = market_data_status(&paused, &catalog, None, false);
        assert_eq!(disabled.phase, Phase::Disabled);

        let mut tagged = service;
        tagged.spec.image = "matchengine-marketdata:aeron-lab".to_string();
        let tagged = market_data_status(&tagged, &catalog, None, false);
        assert!(tagged.conditions.iter().any(|condition| {
            condition.kind == "MutableImageTag" && condition.status == "False"
        }));
    }

    fn trading_terminal() -> TradingTerminal {
        use crate::model::TradingTerminalSpec;
        TradingTerminal {
            name: "match-terminal".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: TradingTerminalSpec {
                cell: "eu-1".to_string(),
                image: "matchengine-trading-terminal:arm64-v5".to_string(),
                replicas: 2,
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
            status: Default::default(),
        }
    }

    #[test]
    fn trading_terminal_status_tracks_deployment_observations() {
        let terminal = trading_terminal();
        let ready = TradingTerminalObservation {
            replicas: 2,
            ready_replicas: 2,
            error: None,
        };
        let status = trading_terminal_status(&terminal, Some(&ready), false);
        assert_eq!(status.phase, Phase::Ready);
        assert_eq!(status.replicas, 2);
        assert_eq!(status.ready_replicas, 2);
        assert_eq!(status.url, "http://terminal.eu-1/");
        assert_eq!(status.message, "2/2 replicas ready");
        assert_eq!(status.conditions.len(), 1);
        assert_eq!(status.conditions[0].kind, "Available");
        assert_eq!(status.conditions[0].status, "True");
        assert!(status.conditions[0].reason.is_none());

        let warming = TradingTerminalObservation {
            ready_replicas: 1,
            ..ready.clone()
        };
        assert_eq!(
            trading_terminal_status(&terminal, Some(&warming), false).phase,
            Phase::Progressing
        );
        let stopped = TradingTerminalObservation {
            ready_replicas: 0,
            ..ready.clone()
        };
        assert_eq!(
            trading_terminal_status(&terminal, Some(&stopped), false).phase,
            Phase::Degraded
        );
        let scaled_down = TradingTerminalObservation {
            replicas: 0,
            ready_replicas: 0,
            error: None,
        };
        assert_eq!(
            trading_terminal_status(&terminal, Some(&scaled_down), false).phase,
            Phase::Pending
        );
        let pending = trading_terminal_status(&terminal, None, false);
        assert_eq!(pending.phase, Phase::Pending);
        assert_eq!(pending.message, "Deployment has not been created yet");
    }

    #[test]
    fn trading_terminal_status_reports_render_failure_pause_and_tls_url() {
        let terminal = trading_terminal();
        let failed = trading_terminal_status(&terminal, None, true);
        assert_eq!(failed.phase, Phase::Failed);
        assert!(failed.message.contains("render rejected"));
        assert_eq!(
            failed.conditions[0].reason.as_deref(),
            Some("RenderRejected")
        );

        let observation = TradingTerminalObservation {
            replicas: 2,
            ready_replicas: 2,
            error: Some("deployment: forbidden".to_string()),
        };
        let degraded = trading_terminal_status(&terminal, Some(&observation), false);
        assert_eq!(degraded.phase, Phase::Degraded);
        assert_eq!(degraded.message, "deployment: forbidden");

        let mut paused = terminal.clone();
        paused.spec.paused = true;
        let disabled = trading_terminal_status(&paused, None, false);
        assert_eq!(disabled.phase, Phase::Disabled);
        assert_eq!(disabled.message, "paused by spec");

        let mut tls = terminal.clone();
        tls.spec.ingress = "terminal.example.com.".to_string();
        tls.spec.tls_secret = "terminal-tls".to_string();
        assert_eq!(
            trading_terminal_status(&tls, None, false).url,
            "https://terminal.example.com/"
        );
    }

    #[test]
    fn option_listing_statuses_follow_the_expiry_calendar() {
        use crate::model::{OptionExpiry, OptionLedgerService, OptionSeries};
        let mut catalog = demo_catalog();
        let expiry: OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-expiry",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 1_000_000u64,
                "lastTradeTs": 900_000u64,
                "settlementTs": 1_100_000u64,
                "cutoffMs": 50_000u64,
                "settlementDelayMs": 20_000u64,
                "delistAfterMs": 100_000u64,
                "settlementPrice": "500",
                "minSources": 1
            }
        }))
        .unwrap();
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-series",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-expiry",
                "symbol": "qqq-options",
                "strike": "500",
                "right": "call",
                "priceTick": "0.01"
            }
        }))
        .unwrap();
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "ledger-ha",
                "contracts": [{"contract": 1, "target": 31, "series": "qqq-series", "engineId": 1}]
            }
        }))
        .unwrap();
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        catalog.option_series.insert(series.name.clone(), series);
        let phases: Vec<Phase> = [849_999, 850_000, 900_000, 1_000_000, 1_120_000, 1_220_000]
            .into_iter()
            .map(|now| {
                let listings = option_listing_statuses(
                    &catalog,
                    &service,
                    &OptionLedgerObservation::default(),
                    now,
                );
                assert_eq!(1, listings.len(), "{now}");
                listings[0].phase
            })
            .collect();
        assert_eq!(
            phases,
            vec![
                Phase::Trading,
                Phase::CloseOnly,
                Phase::Expired,
                Phase::Settling,
                // A calendar `Settled` without a ledger settlement record is
                // `Settling`: the operator never invents a settlement.
                Phase::Settling,
                Phase::Delisted
            ]
        );
        let mut settled = OptionLedgerObservation::default();
        settled.ledger_contracts.insert(1, "Settled".to_string());
        let listings = option_listing_statuses(&catalog, &service, &settled, 1_120_000);
        assert_eq!(listings[0].phase, Phase::Settled);
        let mut delisted = OptionLedgerObservation::default();
        delisted.ledger_contracts.insert(1, "Delisted".to_string());
        let listings = option_listing_statuses(&catalog, &service, &delisted, 1_220_000);
        assert_eq!(listings[0].phase, Phase::Delisted);

        let mut observations = BTreeMap::new();
        let mut halted = OptionLedgerObservation::default();
        halted.ledger_contracts.insert(1, "ExpiryHalt".to_string());
        observations.insert("options-qqq".to_string(), halted);
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service.clone());
        assert_eq!(
            option_expiry_ledger_phase(&catalog, &observations, "qqq-expiry"),
            Some(Phase::Expired)
        );
        assert_eq!(
            option_series_ledger_phase(&catalog, &observations, "qqq-series"),
            Some(Phase::Expired)
        );
        assert_eq!(
            ledger_aware_phase(Phase::Settled, Some(Phase::Expired), String::new()).0,
            Phase::Settling
        );
    }

    #[test]
    fn paused_option_ledger_service_skips_listing_materialization() {
        use crate::model::OptionLedgerService;
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "ledger-ha",
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "underlying": "qqq",
                    "placement": {
                        "shard": "qqq-options",
                        "templateShard": "qqq-options-template",
                        "firstContractId": 600000000
                    }
                }
            }
        }))
        .unwrap();
        assert!(option_listing_enabled_for_operator(&service));
        let mut paused = service.clone();
        paused.spec.paused = true;
        assert!(!option_listing_enabled_for_operator(&paused));
        let mut disabled = service;
        disabled.spec.listing.as_mut().unwrap().enabled = false;
        assert!(!option_listing_enabled_for_operator(&disabled));
    }

    #[test]
    fn delivery_listing_respects_pause_and_dry_run() {
        use crate::model::DeliveryLedgerService;
        let service: DeliveryLedgerService = serde_json::from_value(json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:test",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "placement": {
                        "shard": "quick-delivery",
                        "firstContractId": 1,
                        "firstSymbolId": 101,
                        "epochYear": 2026
                    }
                }
            }
        }))
        .unwrap();
        assert!(delivery_listing_enabled_for_operator(&service));
        let mut dry_run = service.clone();
        dry_run.spec.listing.as_mut().unwrap().dry_run = true;
        assert!(!delivery_listing_enabled_for_operator(&dry_run));
        let mut paused = service.clone();
        paused.spec.paused = true;
        assert!(!delivery_listing_enabled_for_operator(&paused));
        let mut disabled = service;
        disabled.spec.listing.as_mut().unwrap().enabled = false;
        assert!(!delivery_listing_enabled_for_operator(&disabled));
    }

    #[test]
    fn paused_shard_is_not_actuated() {
        let mut catalog = demo_catalog();
        assert!(shard_actuation_allowed(&catalog.shards["fx-eu-01"]));
        catalog.shards.get_mut("fx-eu-01").unwrap().spec.paused = true;
        assert!(!shard_actuation_allowed(&catalog.shards["fx-eu-01"]));
    }

    #[test]
    fn option_status_reports_discovery_and_listing_phase() {
        use crate::model::{OptionExpiry, OptionLedgerService, OptionSeries};
        let mut catalog = demo_catalog();
        let expiry: OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-expiry",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 4102444800000u64,
                "lastTradeTs": 4102358400000u64,
                "settlementTs": 4102531200000u64,
                "settlementPrice": "500",
                "minSources": 1
            }
        }))
        .unwrap();
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-series",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-expiry",
                "symbol": "qqq-options",
                "strike": "500",
                "right": "call",
                "priceTick": "0.01"
            }
        }))
        .unwrap();
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "ledger-ha",
                "contracts": [{"contract": 1, "target": 31, "series": "qqq-series", "engineId": 1}]
            }
        }))
        .unwrap();
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        catalog.option_series.insert(series.name.clone(), series);
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service.clone());
        let observation = OptionLedgerObservation {
            replicas: 3,
            ready_replicas: 3,
            registered_contracts: 1,
            discovery_ready: true,
            discovery_message: "1/1 registered".to_string(),
            error: None,
            ..OptionLedgerObservation::default()
        };
        let status = option_ledger_service_status(
            &catalog,
            &service,
            &observation,
            &Observations::new(),
            false,
        );
        assert_eq!(status.phase, Phase::Ready);
        assert!(status.discovery_ready);
        assert_eq!(status.registered_contracts, 1);
        assert_eq!(status.listings.len(), 1);
        assert_eq!(status.listings[0].phase, Phase::Trading);
        assert_eq!(status.listings[0].series, "qqq-series");

        let mut not_registered = observation.clone();
        not_registered.registered_contracts = 0;
        not_registered.discovery_ready = false;
        let status = option_ledger_service_status(
            &catalog,
            &service,
            &not_registered,
            &Observations::new(),
            false,
        );
        assert_eq!(status.phase, Phase::Progressing);
        assert!(!status.discovery_ready);
    }

    #[test]
    fn option_chain_status_gates_readiness_and_revisions() {
        use crate::model::{OptionExpiry, OptionLedgerService, OptionSeries, SymbolShard};
        let mut catalog = demo_catalog();
        let shard: SymbolShard = serde_json::from_value(json!({
            "name": "qqq-options-shard",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "replicas": 3,
                "network": { "httpBasePort": 21201 },
                "packing": { "mode": "supervisor", "maxProcessesPerPod": 20 }
            }
        }))
        .unwrap();
        catalog.shards.insert(shard.name.clone(), shard);
        let expiry: OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-261214",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 2_000_000_000_000u64,
                "lastTradeTs": 1_999_999_950_000u64,
                "settlementTs": 2_000_000_020_000u64,
                "cutoffMs": 50_000u64,
                "settlementDelayMs": 20_000u64,
                "delistAfterMs": 100_000u64,
                "settlementPrice": "500",
                "minSources": 1
            }
        }))
        .unwrap();
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-261214-500-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-261214",
                "symbol": "qqq-261214-500-c",
                "strike": "500",
                "right": "call",
                "priceTick": "0.01"
            }
        }))
        .unwrap();
        let underlying: crate::model::OptionUnderlying = serde_json::from_value(json!({
            "name": "qqq",
            "namespace": "match-eu-1",
            "spec": { "code": "QQQ", "quote": "USD", "settlement": "USD" }
        }))
        .unwrap();
        let symbol: crate::model::TradingSymbol = serde_json::from_value(json!({
            "name": "qqq-261214-500-c",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 31,
                "base": { "code": "QQQ", "class": "etf", "decimals": 2 },
                "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                "priceDecimals": 2,
                "priceTick": "0.01",
                "baseLot": "1"
            }
        }))
        .unwrap();
        let deployment: SymbolDeployment = serde_json::from_value(json!({
            "name": "qqq-261214-500-c-q1",
            "namespace": "match-eu-1",
            "spec": {
                "symbolRef": "qqq-261214-500-c",
                "generation": 1,
                "shardRef": "qqq-options-shard",
                "placement": { "slot": 0, "httpPort": 21201 },
                "desiredState": "Active"
            }
        }))
        .unwrap();
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "options-qqq",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "ledger-ha",
                "listing": {
                    "enabled": true,
                    "underlying": "qqq",
                    "session": { "liveExpiries": 1 },
                    "strike": { "anchor": "fixed", "fixedAnchor": "500" },
                    "placement": { "shard": "qqq-options-shard", "firstContractId": 300000000 }
                },
                "contracts": [{"contract": 1, "target": 31, "series": "qqq-261214-500-c", "engineId": 1}]
            }
        }))
        .unwrap();
        catalog
            .option_underlyings
            .insert(underlying.name.clone(), underlying);
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        catalog.option_series.insert(series.name.clone(), series);
        catalog.symbols.insert(symbol.name.clone(), symbol);
        catalog
            .deployments
            .insert(deployment.name.clone(), deployment.clone());
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service.clone());

        let mut deployments = Observations::new();
        deployments.insert(
            deployment.name.clone(),
            DeploymentObservation {
                ready: true,
                configured: true,
                ..DeploymentObservation::default()
            },
        );
        let mut observation = OptionLedgerObservation {
            replicas: 3,
            ready_replicas: 3,
            registered_contracts: 1,
            discovery_ready: true,
            discovery_message: "1/1 registered".to_string(),
            ..OptionLedgerObservation::default()
        };
        observation
            .symbol_ready
            .insert("qqq-261214-500-c".to_string(), true);
        observation
            .ledger_contracts
            .insert(1, "Trading".to_string());
        let now = 950_000;
        let chain = option_chain_status(&catalog, &service, &observation, &deployments, now)
            .expect("chain block");
        assert_eq!(chain.total_contracts, 1);
        assert_eq!(chain.ready_contracts, 1);
        assert_eq!(chain.expiries.len(), 1);
        assert_eq!(chain.expiries[0].revision, 1);
        assert!(chain.next_listing_at_ms > now);
        // The status must be byte-identical across reconciles while the phase
        // is unchanged; otherwise the operator's own status write re-triggers
        // its CRD watch.
        let later = option_chain_status(&catalog, &service, &observation, &deployments, now + 1)
            .expect("chain block");
        assert_eq!(chain, later);
        let status =
            option_ledger_service_status(&catalog, &service, &observation, &deployments, false);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "ChainReady" && condition.status == "True")
        );

        // An unchanged family keeps both the cell and per-family revisions.
        let mut stable = service.clone();
        stable.status.chain = status.chain.clone();
        let stable =
            option_ledger_service_status(&catalog, &stable, &observation, &deployments, false)
                .chain
                .expect("stable chain");
        assert_eq!(stable.revision, 1);
        assert_eq!(stable.expiries[0].revision, 1);

        // A missing feed symbol keeps the date partial and bumps the revision.
        let mut partial = observation.clone();
        partial
            .symbol_ready
            .insert("qqq-261214-500-c".to_string(), false);
        let mut with_previous = service.clone();
        with_previous.status.chain = status.chain.clone();
        let status =
            option_ledger_service_status(&catalog, &with_previous, &partial, &deployments, false);
        assert!(
            status
                .conditions
                .iter()
                .any(|condition| condition.kind == "ListingPartial" && condition.status == "True")
        );
        let chain = status.chain.unwrap();
        assert_eq!(chain.ready_contracts, 0);
        assert_eq!(chain.revision, 2);
        assert_eq!(chain.expiries[0].revision, 2);
    }

    #[test]
    fn terminal_expiries_do_not_block_the_active_chain_ready_condition() {
        let chain = OptionChainStatus {
            expiries: vec![
                OptionChainExpiry {
                    expiry: "qqq-261225".to_string(),
                    contracts: 20,
                    ready: 0,
                    phase: Phase::Settled,
                    ..Default::default()
                },
                OptionChainExpiry {
                    expiry: "qqq-270212".to_string(),
                    contracts: 18,
                    ready: 18,
                    phase: Phase::Trading,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(!option_chain_listing_partial(&chain));
        let mut active_partial = chain.clone();
        active_partial.expiries[1].ready = 17;
        assert!(option_chain_listing_partial(&active_partial));
        let mut settled = chain;
        settled.expiries.truncate(1);
        assert!(!option_chain_listing_partial(&settled));
    }

    #[test]
    fn per_expiry_rotation_waits_for_the_expired_generated_date_to_retire() {
        use crate::model::{OptionExpiry, OptionLedgerService, OptionSeries};
        let service: OptionLedgerService = serde_json::from_value(json!({
            "name": "quick-options-ledger",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "ledger-ha",
                "listing": {
                    "enabled": true,
                    "underlying": "qqq",
                    "placement": {
                        "shard": "quick-options",
                        "shardPerExpiry": true,
                        "firstContractId": 600000000
                    }
                }
            }
        }))
        .unwrap();
        let expiry: OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-270212",
            "namespace": "match-eu-1",
            "spec": {
                "expiryTs": 1_000u64,
                "lastTradeTs": 1_000u64,
                "settlementTs": 2_000u64
            }
        }))
        .unwrap();
        let series: OptionSeries = serde_json::from_value(json!({
            "name": "qqq-270212-680-c",
            "namespace": "match-eu-1",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-270212",
                "symbol": "qqq-270212-680-c",
                "strike": "680",
                "right": "call",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        let symbol: TradingSymbol = serde_json::from_value(json!({
            "name": "qqq-270212-680-c",
            "namespace": "match-eu-1",
            "spec": {
                "symbolId": 31u32,
                "base": { "code": "QQQ", "class": "etf", "decimals": 2 },
                "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
                "priceDecimals": 2,
                "priceTick": "0.01",
                "baseLot": "1",
                "owner": "quick-options-ledger"
            }
        }))
        .unwrap();
        let mut catalog = Catalog::default();
        catalog.option_expiries.insert(expiry.name.clone(), expiry);
        catalog.option_series.insert(series.name.clone(), series);
        catalog.symbols.insert(symbol.name.clone(), symbol);

        // Expired generated date still present: wait for retirement.
        assert!(generated_expired_chain_pending(&catalog, &service, 2_000));
        // Before last trade the date is still the live chain.
        assert!(!generated_expired_chain_pending(&catalog, &service, 500));
        // A manifest-owned static chain (owner != service) never blocks the
        // next generated date.
        catalog
            .symbols
            .get_mut("qqq-270212-680-c")
            .unwrap()
            .spec
            .owner = "quickstart".to_string();
        assert!(!generated_expired_chain_pending(&catalog, &service, 2_000));
    }

    #[test]
    fn retirement_requires_ledger_delist_and_retention() {
        let expiry: crate::model::OptionExpirySpec = serde_json::from_value(json!({
            "expiryTs": 1_000_000u64,
            "lastTradeTs": 1_000_000u64,
            "settlementTs": 1_100_000u64,
            "settlementDelayMs": 0u64,
            "keepExpiredDays": 1u32
        }))
        .unwrap();
        let after_retention = 1_100_000 + 86_400_000;
        assert!(should_retire_option(
            Phase::Delisted,
            None,
            &expiry,
            1,
            after_retention
        ));
        assert!(!should_retire_option(
            Phase::Settled,
            None,
            &expiry,
            1,
            after_retention
        ));
        assert!(should_retire_option(
            Phase::Delisted,
            Some("Delisted"),
            &expiry,
            1,
            after_retention
        ));
        assert!(should_retire_option(
            Phase::Settled,
            Some("Delisted"),
            &expiry,
            1,
            after_retention
        ));
        assert!(should_retire_option(
            Phase::Delisted,
            Some("Settled"),
            &expiry,
            1,
            after_retention
        ));
        assert!(should_retire_option(
            Phase::Settled,
            Some("Settled"),
            &expiry,
            1,
            after_retention
        ));
        assert!(!should_retire_option(
            Phase::Delisted,
            Some("Listed"),
            &expiry,
            1,
            after_retention
        ));
        assert!(!should_retire_option(
            Phase::Delisted,
            Some("Delisted"),
            &expiry,
            1,
            1_100_000
        ));
        assert!(!should_retire_option(
            Phase::Settled,
            Some("Settled"),
            &expiry,
            1,
            1_100_000
        ));
        // A configured delist delay still applies to a ledger-Settled date.
        let mut delayed = expiry.clone();
        delayed.delist_after_ms = 10_000;
        assert!(!should_retire_option(
            Phase::Settled,
            Some("Settled"),
            &delayed,
            0,
            1_109_999
        ));
        assert!(should_retire_option(
            Phase::Settled,
            Some("Settled"),
            &delayed,
            0,
            1_110_000
        ));
        assert!(should_retire_option(
            Phase::Delisted,
            None,
            &expiry,
            1,
            after_retention
        ));
    }

    fn labeled_option_object(mut object: DynamicObject, chain: &str, date: &str) -> DynamicObject {
        object
            .metadata
            .labels
            .get_or_insert_with(BTreeMap::new)
            .extend([
                (OPTION_CHAIN_LABEL.to_string(), chain.to_string()),
                (OPTION_CHAIN_DATE_LABEL.to_string(), date.to_string()),
            ]);
        object
    }

    fn option_chain_test_fixture() -> (Catalog, CrdView, crate::model::OptionLedgerService, String)
    {
        let mut catalog = Catalog::default();
        let service: crate::model::OptionLedgerService = serde_json::from_value(json!({
            "name": "quick-options-ledger",
            "namespace": "match-quickstart",
            "spec": {
                "cell": "quickstart",
                "image": "matchengine-options-ledger:test",
                "spotLedger": "quick-spot-ledger",
                "listing": {
                    "enabled": true,
                    "dryRun": false,
                    "underlying": "qqq",
                    "placement": {
                        "shard": "quick-options",
                        "templateShard": "quick-options-261225",
                        "shardPerExpiry": true
                    },
                    "retention": {
                        "keepExpiredDays": 0,
                        "keepDataDays": 7
                    }
                }
            }
        }))
        .unwrap();
        let expiry: crate::model::OptionExpiry = serde_json::from_value(json!({
            "name": "qqq-261221",
            "namespace": "match-quickstart",
            "spec": {
                "expiryTs": 1_000_000u64,
                "lastTradeTs": 1_000_000u64,
                "settlementTs": 1_100_000u64,
                "settlementDelayMs": 0u64,
                "delistAfterMs": 1_000u64
            }
        }))
        .unwrap();
        let series: crate::model::OptionSeries = serde_json::from_value(json!({
            "name": "qqq-261221-650-c",
            "namespace": "match-quickstart",
            "spec": {
                "underlying": "qqq",
                "expiry": "qqq-261221",
                "symbol": "qqq-261221-650-c",
                "strike": "650",
                "right": "call",
                "priceTick": "0.01",
                "qtyStep": "1"
            }
        }))
        .unwrap();
        let symbol: crate::model::TradingSymbol = serde_json::from_value(json!({
            "name": "qqq-261221-650-c",
            "namespace": "match-quickstart",
            "spec": {
                "symbolId": 42u32,
                "base": {"code": "QQQ", "class": "etf", "decimals": 2},
                "quote": {"code": "USD", "class": "fiat", "decimals": 2},
                "priceDecimals": 2,
                "priceTick": "0.01",
                "baseLot": "1",
                "owner": "quick-options-ledger"
            }
        }))
        .unwrap();
        catalog
            .option_ledger_services
            .insert(service.name.clone(), service.clone());
        catalog
            .option_expiries
            .insert(expiry.name.clone(), expiry.clone());
        catalog
            .option_series
            .insert(series.name.clone(), series.clone());
        catalog.symbols.insert(symbol.name.clone(), symbol.clone());
        let mut objects = BTreeMap::new();
        let mut push = |kind: CrdKind, object: DynamicObject| {
            let key = ObjectKey::from_object(kind, &object, DEFAULT_NAMESPACE).unwrap();
            objects.insert(key, object);
        };
        push(
            CrdKind::OptionExpiry,
            labeled_option_object(
                crd::option_expiry_object(&expiry, "match-quickstart"),
                "quick-options-ledger",
                "261221",
            ),
        );
        push(
            CrdKind::OptionSeries,
            labeled_option_object(
                crd::option_series_object(&series, "match-quickstart"),
                "quick-options-ledger",
                "261221",
            ),
        );
        push(
            CrdKind::Symbol,
            labeled_option_object(
                crd::symbol_object(&symbol, "match-quickstart"),
                "quick-options-ledger",
                "261221",
            ),
        );
        let view = CrdView {
            catalog: catalog.clone(),
            objects,
            live_contracts: BTreeMap::new(),
        };
        (catalog, view, service, "261221".to_string())
    }

    #[test]
    fn orphaned_option_date_is_discovered_and_retired_without_bindings() {
        let (mut catalog, mut view, service, _) = option_chain_test_fixture();
        assert!(service.spec.contracts.is_empty());
        let chains = discover_option_chain_dates(&catalog, &view, &service);
        assert_eq!(1, chains.len());
        let chain = &chains[0];
        assert_eq!("qqq-261221", chain.expiries.iter().next().unwrap());
        assert_eq!("qqq-261221-650-c", chain.series.iter().next().unwrap());
        assert_eq!("qqq-261221-650-c", chain.symbols.iter().next().unwrap());
        assert!(chain.contracts.contains(&42));
        assert!(chain.targets.contains(&42));
        assert!(chain.deployments.is_empty());

        let statuses = BTreeMap::from([(42u32, "Delisted".to_string())]);
        let now_ms = 10_000_000;
        assert!(option_chain_should_retire(
            &catalog, &service, chain, &statuses, now_ms
        ));
        let traded = BTreeMap::from([(42u32, "Trading".to_string())]);
        assert!(!option_chain_should_retire(
            &catalog, &service, chain, &traded, now_ms
        ));
        let mut mixed_chain = chain.clone();
        mixed_chain.contracts.insert(43);
        let partial = BTreeMap::from([
            (42u32, "Delisted".to_string()),
            (43u32, "Trading".to_string()),
        ]);
        assert!(!option_chain_should_retire(
            &catalog,
            &service,
            &mixed_chain,
            &partial,
            now_ms
        ));
        assert!(!option_chain_should_retire(
            &catalog,
            &service,
            &mixed_chain,
            &BTreeMap::from([(42u32, "Delisted".to_string())]),
            1_100_000,
        ));
        // Not yet past the configured retention window.
        let statuses_early = BTreeMap::from([(42u32, "Delisted".to_string())]);
        assert!(!option_chain_should_retire(
            &catalog,
            &service,
            chain,
            &statuses_early,
            1_099_999
        ));

        // The archived path keeps working for a partially deleted chain: a
        // labelled expiry/series with its TradingSymbol gone is eligible once
        // the calendar is Delisted and retention elapsed.
        catalog.symbols.remove("qqq-261221-650-c");
        view.catalog = catalog.clone();
        view.objects.retain(|key, _| key.kind != CrdKind::Symbol);
        let archived = discover_option_chain_dates(&catalog, &view, &service);
        assert_eq!(1, archived.len());
        assert!(archived[0].unresolved_series.contains("qqq-261221-650-c"));
        assert!(
            option_chain_should_retire(&catalog, &service, &archived[0], &BTreeMap::new(), now_ms),
            "calendar Delisted + retention should retire an archived orphan"
        );
    }

    #[test]
    fn unlabeled_manifest_chain_is_discovered_and_retirable_when_settled() {
        let (mut catalog, mut view, service, _) = option_chain_test_fixture();
        for object in view.objects.values_mut() {
            object.metadata.labels = None;
        }
        catalog
            .symbols
            .get_mut("qqq-261221-650-c")
            .unwrap()
            .spec
            .owner = "quickstart".to_string();
        catalog
            .option_expiries
            .get_mut("qqq-261221")
            .unwrap()
            .spec
            .delist_after_ms = 0;
        view.catalog = catalog.clone();

        let chains = discover_option_chain_dates(&catalog, &view, &service);
        assert_eq!(1, chains.len());
        let chain = &chains[0];
        assert_eq!("261221", chain.date);
        assert!(chain.expiries.contains("qqq-261221"));
        assert!(chain.series.contains("qqq-261221-650-c"));
        assert!(chain.symbols.contains("qqq-261221-650-c"));
        assert!(chain.contracts.contains(&42));

        let settled = BTreeMap::from([(42u32, "Settled".to_string())]);
        assert!(option_chain_should_retire(
            &catalog, &service, chain, &settled, 10_000_000
        ));
        let trading = BTreeMap::from([(42u32, "Trading".to_string())]);
        assert!(!option_chain_should_retire(
            &catalog, &service, chain, &trading, 10_000_000
        ));
    }

    #[test]
    fn chain_discovery_uses_ledger_binding_ids_not_engine_symbol_ids() {
        let (catalog, view, mut service, _) = option_chain_test_fixture();
        service
            .spec
            .contracts
            .push(crate::model::OptionContractBinding {
                contract: 7,
                target: 7,
                series: "qqq-261221-650-c".to_string(),
                engine_id: 1,
            });
        let chains = discover_option_chain_dates(&catalog, &view, &service);
        assert_eq!(1, chains.len());
        assert_eq!(BTreeSet::from([7u32]), chains[0].contracts);
        assert_eq!(BTreeSet::from([7u64]), chains[0].targets);
        let statuses = BTreeMap::from([(7u32, "Settled".to_string())]);
        assert!(option_chain_should_retire(
            &catalog, &service, &chains[0], &statuses, 10_000_000
        ));
    }

    #[test]
    fn unbound_static_chain_resolves_symbol_ids_through_the_ledger_summary() {
        let (catalog, view, mut service, _) = option_chain_test_fixture();
        service.spec.contracts.clear();
        let mut chains = discover_option_chain_dates(&catalog, &view, &service);
        assert_eq!(1, chains.len());
        assert_eq!(BTreeSet::from([42u32]), chains[0].contracts);
        assert_eq!(BTreeSet::from([42u32]), chains[0].unbound_symbol_ids);

        let summary = OptionLedgerSummary {
            contracts: BTreeMap::from([(7u32, "Settled".to_string())]),
            contracts_by_symbol_id: BTreeMap::from([(
                42u32,
                OptionLedgerContractRef {
                    contract: 7,
                    target: 7,
                },
            )]),
            settlements: BTreeMap::new(),
        };
        resolve_option_chain_contracts(&mut chains[0], &summary);
        assert_eq!(BTreeSet::from([7u32]), chains[0].contracts);
        assert_eq!(BTreeSet::from([7u64]), chains[0].targets);
        assert!(option_chain_should_retire(
            &catalog,
            &service,
            &chains[0],
            &summary.contracts,
            10_000_000
        ));
    }

    #[test]
    fn option_template_shard_is_snapshotted_then_reapable() {
        let (mut catalog, _view, mut service, _) = option_chain_test_fixture();
        let template: crate::model::SymbolShard = serde_json::from_value(json!({
            "name": "quick-options-261225",
            "namespace": "match-quickstart",
            "spec": {
                "cell": "quickstart",
                "class": "Packed",
                "image": "matchengine-raft:test",
                "replicas": 3,
                "network": { "httpBasePort": 21201 },
                "packing": { "mode": "supervisor", "maxProcessesPerPod": 64 }
            }
        }))
        .unwrap();
        catalog
            .shards
            .insert(template.name.clone(), template.clone());
        assert!(service.status.template_shard.is_none());
        assert!(option_template_shard_reapable(&catalog, &service).is_none());

        let status = option_ledger_service_status(
            &catalog,
            &service,
            &OptionLedgerObservation::default(),
            &Observations::new(),
            false,
        );
        assert_eq!(status.template_shard.as_ref().unwrap().name, template.name);
        assert_eq!(status.template_shard.as_ref().unwrap().spec, template.spec);
        service.status.template_shard = status.template_shard.clone();
        assert_eq!(
            Some(template.name.as_str()),
            option_template_shard_reapable(&catalog, &service)
        );

        let deployment: SymbolDeployment = serde_json::from_value(json!({
            "name": "qqq-261225-650-c-q1",
            "namespace": "match-quickstart",
            "spec": {
                "symbolRef": "qqq-261225-650-c",
                "shardRef": "quick-options-261225",
                "placement": { "slot": 0, "httpPort": 21201 },
                "desiredState": "Active"
            }
        }))
        .unwrap();
        catalog
            .deployments
            .insert(deployment.name.clone(), deployment.clone());
        assert!(option_template_shard_reapable(&catalog, &service).is_none());
        catalog.deployments.remove(&deployment.name);
        assert_eq!(
            Some(template.name.as_str()),
            option_template_shard_reapable(&catalog, &service)
        );

        catalog.shards.remove(&template.name);
        assert!(option_template_shard_reapable(&catalog, &service).is_none());
        let after = option_ledger_service_status(
            &catalog,
            &service,
            &OptionLedgerObservation::default(),
            &Observations::new(),
            false,
        );
        assert_eq!(after.template_shard, service.status.template_shard);
    }

    #[test]
    fn retired_dates_come_from_the_listing_spec() {
        let (_catalog, _view, mut service, _) = option_chain_test_fixture();
        assert!(option_service_retired_dates(&service).is_empty());
        service.spec.listing.as_mut().unwrap().retired_dates =
            vec!["261222".to_string(), "261223".to_string()];
        assert_eq!(
            BTreeSet::from(["261222".to_string(), "261223".to_string()]),
            option_service_retired_dates(&service)
        );
    }

    #[test]
    fn admin_close_waits_for_ledger_delisted_and_accepts_archived_contracts() {
        let contracts = BTreeSet::from([685_209_088u32, 685_209_089]);
        assert!(!option_admin_close_settled(None, &contracts));
        let mut statuses = BTreeMap::from([(685_209_088, "Trading".to_string())]);
        assert!(!option_admin_close_settled(Some(&statuses), &contracts));
        statuses.insert(685_209_088, "Delisted".to_string());
        // A contract absent from the summary was archived by the terminal ring.
        assert!(option_admin_close_settled(Some(&statuses), &contracts));
        statuses.insert(685_209_089, "Settling".to_string());
        assert!(!option_admin_close_settled(Some(&statuses), &contracts));
        statuses.insert(685_209_089, "Delisted".to_string());
        assert!(option_admin_close_settled(Some(&statuses), &contracts));
    }

    #[test]
    fn administratively_closed_dates_retire_without_planner_or_ledger_eligibility() {
        let (catalog, _view, mut service, _) = option_chain_test_fixture();
        let chain = OptionChainDate {
            date: "261231".to_string(),
            expiries: BTreeSet::new(),
            series: BTreeSet::new(),
            symbols: BTreeSet::new(),
            deployments: BTreeSet::new(),
            routes: BTreeSet::new(),
            shards: BTreeSet::new(),
            contracts: BTreeSet::from([600_000_000]),
            targets: BTreeSet::from([600_000_000]),
            bound_contracts: BTreeSet::new(),
            unbound_symbol_ids: BTreeSet::new(),
            unresolved_series: BTreeSet::new(),
            retire_since_ms: None,
            admin_close: false,
        };
        let admin_dates = BTreeSet::from(["261231".to_string()]);
        assert!(option_chain_retire_eligible(
            &catalog,
            &service,
            &chain,
            false,
            &admin_dates,
            None,
            123,
        ));
        assert!(!option_chain_retire_eligible(
            &catalog,
            &service,
            &chain,
            false,
            &BTreeSet::new(),
            None,
            123,
        ));
        // A normal expiry date with a disabled planner stays frozen.
        service.spec.listing.as_mut().unwrap().enabled = false;
        let active = OptionChainDate {
            date: "261221".to_string(),
            ..chain
        };
        assert!(!option_chain_retire_eligible(
            &catalog,
            &service,
            &active,
            option_listing_enabled_for_operator(&service),
            &BTreeSet::new(),
            Some(&BTreeMap::from([(42, "Delisted".to_string())])),
            10_000_000,
        ));
    }

    #[test]
    fn retirement_drain_checks_cover_targets_workers_and_engine_processes() {
        let contracts = BTreeSet::from([10u32]);
        let targets = BTreeSet::from([10u64]);
        assert!(json_targets_have_retired(
            &json!({"targets":[{"contract":10,"target":10}]}),
            &contracts,
            &targets
        ));
        assert!(json_targets_have_retired(
            &json!({"targets":[{"optionsContract":10,"optionsTarget":10}]}),
            &contracts,
            &targets
        ));
        assert!(!json_targets_have_retired(
            &json!({"targets":[{"contract":11,"target":11}]}),
            &contracts,
            &targets
        ));

        let worker_config = BTreeMap::from([
            (
                "workers.json".to_string(),
                json!({"workers":[{"name":"risk-0","args":["--contract","10"]}]}).to_string(),
            ),
            (
                "expiry-0.json".to_string(),
                json!({"contracts":[{"contract":10}]}).to_string(),
            ),
        ]);
        assert!(worker_config_has_retired(&worker_config, &contracts));
        let active_config = BTreeMap::from([(
            "expiry-0.json".to_string(),
            json!({"contracts":[{"contract":11}]}).to_string(),
        )]);
        assert!(!worker_config_has_retired(&active_config, &contracts));

        let desired = json!([{
            "name":"risk-0",
            "args":["--contract","11"]
        },{
            "name":"expiry-0-new",
            "args":["--contracts-file","/etc/options/expiry-0.json"]
        }]);
        let running_clean = json!({
            "desired": desired,
            "running": [
                {"name":"risk-0","args":["--contract","11"]},
                {"name":"expiry-0-new","args":[]}
            ]
        });
        assert!(worker_processes_drained(&running_clean, &contracts));
        let running_retired = json!({
            "desired": desired,
            "running": [
                {"name":"risk-0","args":["--contract","10"]},
                {"name":"expiry-0-new","args":[]}
            ]
        });
        assert!(!worker_processes_drained(&running_retired, &contracts));
        let running_stale = json!({
            "desired": desired,
            "running": [
                {"name":"risk-0","args":["--contract","11"]},
                {"name":"expiry-0-old","args":[]}
            ]
        });
        assert!(!worker_processes_drained(&running_stale, &contracts));

        let symbols = BTreeSet::from(["qqq-261221-650-c".to_string()]);
        assert!(!engine_processes_drained(
            &json!({"running":[{"name":"qqq-261221-650-c"}]}),
            &symbols
        ));
        assert!(engine_processes_drained(
            &json!({"running":[{"name":"qqq-261224-650-c"}]}),
            &symbols
        ));
        assert!(!engine_processes_drained(
            &json!({"running":null}),
            &symbols
        ));
    }

    #[test]
    fn option_ledger_summary_projects_the_immutable_settlement_block() {
        let value = json!({
            "contracts": [{"contract_id": 1, "status": "Settled"}],
            "settlements": [{
                "contract": 1,
                "epoch": 2,
                "settlement_price": "600.5",
                "settlement_ts": 1_798_243_200_000u64,
                "evidence": "accepted=2;quorum_bps=50;ts=1798243200000;sources=venue-a|venue-b",
                "created_seq": 77
            }]
        });
        let summary = parse_option_ledger_summary(&value).expect("summary");
        assert_eq!(
            Some("Settled"),
            summary.contracts.get(&1).map(String::as_str)
        );
        let settlement = summary.settlements.get(&1).expect("settlement");
        assert_eq!("600.5", settlement.price);
        assert_eq!(2, settlement.epoch);
        assert_eq!(1_798_243_200_000, settlement.ts_ms);
        assert_eq!(50, settlement.quorum_bps);
        assert_eq!(77, settlement.ledger_seq);
        assert_eq!(
            vec!["venue-a".to_string(), "venue-b".to_string()],
            settlement.sources
        );
    }

    #[test]
    fn orphaned_live_contract_tombstones_are_kept_then_deleted() {
        use crate::model::LiveContractStatus;
        use crate::model::LiveContractTombstone;

        assert_eq!(
            TombstoneAction::Mark,
            tombstone_action(&LiveContractStatus::default(), 1_000)
        );
        let mut status = LiveContractStatus {
            tombstone: Some(LiveContractTombstone {
                retired_at_ms: 500,
                retention_until_ms: 2_000,
                reason: "delisted".to_string(),
            }),
            ..LiveContractStatus::default()
        };
        assert_eq!(TombstoneAction::Keep, tombstone_action(&status, 1_999));
        assert_eq!(TombstoneAction::Delete, tombstone_action(&status, 2_000));
        // A zero retention means the caller has not set a window; keep it.
        status.tombstone.as_mut().unwrap().retention_until_ms = 0;
        assert_eq!(TombstoneAction::Keep, tombstone_action(&status, u64::MAX));
    }

    #[test]
    fn ledger_status_tracks_voters_leader_and_pause() {
        use crate::model::{
            LedgerRelease, LedgerService, LedgerServiceSpec, LedgerWorkers, StorageSpec,
        };
        let service = LedgerService {
            name: "ledger-ha".to_string(),
            namespace: "match-eu-1".to_string(),
            spec: LedgerServiceSpec {
                cell: "eu-1".to_string(),
                image: "matchengine-ledger:arm64-v10".to_string(),
                release: LedgerRelease::default(),
                replicas: 3,
                storage: StorageSpec {
                    class_name: "local-path".to_string(),
                    size: "1Gi".to_string(),
                },
                api_port: 7100,
                console_host: String::new(),
                instance_prefix: "ledger".to_string(),
                targets: Vec::new(),
                workers: LedgerWorkers::default(),
                wal_fsync_ms: None,
                resources: None,
                paused: false,

                user_ranges: Vec::new(),
            },
            status: Default::default(),
        };
        let mut observation = LedgerObservation {
            replicas: 3,
            ready_replicas: 2,
            pods: vec![Pod::default()],
            leader_pod: Some("ledger-ha-0".to_string()),
            leader_id: Some(0),
            term: Some(4),
            seq: Some(90),
            close_only_targets: None,
            error: None,
        };
        let status = ledger_service_status(&service, &observation, false);
        assert_eq!(status.phase, Phase::Progressing);
        assert_eq!(status.leader_pod.as_deref(), Some("ledger-ha-0"));
        assert_eq!(status.seq, Some(90));

        observation.ready_replicas = 3;
        let status = ledger_service_status(&service, &observation, false);
        assert_eq!(status.phase, Phase::Ready);

        observation.close_only_targets = Some(1);
        let status = ledger_service_status(&service, &observation, false);
        assert_eq!(status.phase, Phase::Degraded);
        assert!(status.message.contains("latched close-only"));
        let targets = status
            .conditions
            .iter()
            .find(|condition| condition.kind == "TargetsOpen")
            .expect("close-only target condition");
        assert_eq!(targets.status, "False");
        assert_eq!(targets.reason.as_deref(), Some("CloseOnlyTargets"));
        assert!(
            targets
                .message
                .as_deref()
                .is_some_and(|message| message.contains("ledger-cli open-target"))
        );

        observation.close_only_targets = Some(0);
        let status = ledger_service_status(&service, &observation, false);
        assert_eq!(status.phase, Phase::Ready);
        let targets = status
            .conditions
            .iter()
            .find(|condition| condition.kind == "TargetsOpen")
            .expect("target condition");
        assert_eq!(targets.status, "True");

        let mut paused = service.clone();
        paused.spec.paused = true;
        let status = ledger_service_status(&paused, &observation, false);
        assert_eq!(status.phase, Phase::Disabled);

        let status = ledger_service_status(&service, &observation, true);
        assert_eq!(status.phase, Phase::Failed);
    }

    #[test]
    fn order_system_status_projects_hpa_and_pdb_observations() {
        let hpa: HorizontalPodAutoscaler = serde_json::from_value(json!({
            "apiVersion": "autoscaling/v2",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "orders", "namespace": "match-eu-1"},
            "spec": {
                "scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "orders"},
                "minReplicas": 1,
                "maxReplicas": 3,
                "metrics": [{
                    "type": "Resource",
                    "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 70}}
                }]
            },
            "status": {
                "currentReplicas": 2,
                "desiredReplicas": 2,
                "currentMetrics": [{
                    "type": "Resource",
                    "resource": {"name": "cpu", "current": {"averageUtilization": 39}}
                }],
                "conditions": [{
                    "type": "AbleToScale",
                    "status": "True",
                    "reason": "ReadyForNewScale",
                    "message": "recommendation 2",
                    "lastTransitionTime": "2026-12-18T02:02:08Z"
                }],
                "lastScaleTime": "2026-12-18T02:02:08Z"
            }
        }))
        .expect("decode HPA");
        let status = order_system_hpa_status(&hpa, 55);
        assert_eq!(1, status.min_replicas);
        assert_eq!(3, status.max_replicas);
        assert_eq!(2, status.current_replicas);
        assert_eq!(2, status.desired_replicas);
        assert_eq!(Some(39), status.current_cpu_utilization);
        assert_eq!(70, status.target_cpu_utilization);
        assert_eq!(
            Some("2026-12-18T02:02:08Z"),
            status.last_scale_time.as_deref()
        );
        assert_eq!("AbleToScale", status.conditions[0].kind);
        assert_eq!("True", status.conditions[0].status);
        assert_eq!(
            Some("ReadyForNewScale"),
            status.conditions[0].reason.as_deref()
        );
        assert_eq!("2/2 replicas, CPU 39% (target 70%)", status.message);
        // A fallback target applies when the spec has no CPU resource row.
        let empty = HorizontalPodAutoscaler::default();
        assert_eq!(
            55,
            order_system_hpa_status(&empty, 55).target_cpu_utilization
        );

        let pdb: PodDisruptionBudget = serde_json::from_value(json!({
            "apiVersion": "policy/v1",
            "kind": "PodDisruptionBudget",
            "metadata": {"name": "orders", "namespace": "match-eu-1"},
            "spec": {
                "maxUnavailable": 1,
                "selector": {"matchLabels": {"app.kubernetes.io/name": "match-order-system"}}
            },
            "status": {
                "currentHealthy": 2,
                "desiredHealthy": 1,
                "expectedPods": 2,
                "disruptionsAllowed": 1,
                "conditions": [{
                    "type": "DisruptionAllowed",
                    "status": "True",
                    "reason": "SufficientPods",
                    "message": "1 disruption allowed",
                    "lastTransitionTime": "2026-12-18T02:02:08Z"
                }]
            }
        }))
        .expect("decode PDB");
        let status = order_system_pdb_status(&pdb);
        assert_eq!(None, status.min_available);
        assert_eq!(
            Some(OrderSystemDisruptionValue::Count(1)),
            status.max_unavailable
        );
        assert_eq!(2, status.current_healthy);
        assert_eq!(1, status.desired_healthy);
        assert_eq!(2, status.expected_pods);
        assert_eq!(1, status.disruptions_allowed);
        assert_eq!("DisruptionAllowed", status.conditions[0].kind);
        assert_eq!(
            "1 disruption(s) allowed (2 healthy, 1 required)",
            status.message
        );

        let percent: PodDisruptionBudget = serde_json::from_value(json!({
            "apiVersion": "policy/v1",
            "kind": "PodDisruptionBudget",
            "metadata": {"name": "orders"},
            "spec": {"minAvailable": "50%"}
        }))
        .expect("decode PDB percent");
        let status = order_system_pdb_status(&percent);
        assert_eq!(
            Some(OrderSystemDisruptionValue::Percent("50%".to_string())),
            status.min_available
        );
        assert_eq!(status.max_unavailable, None);
    }

    #[test]
    fn delivery_ledger_status_tracks_ready_paused_and_render_failure() {
        let service: crate::model::DeliveryLedgerService = serde_json::from_value(json!({
            "name": "delivery-btc",
            "namespace": "match-eu-1",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:v1",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "contracts": [{
                    "symbol": "btcusdt",
                    "target": 1,
                    "contract": 1,
                    "expiryTs": 1798185600000_u64
                }]
            },
            "status": { "previousImage": "matchengine-delivery-ledger:v0" }
        }))
        .unwrap();
        let ready = PerpLedgerObservation {
            replicas: 3,
            ready_replicas: 3,
            error: None,
            ..Default::default()
        };
        let status = delivery_ledger_service_status(&service, &ready, false);
        assert_eq!(status.phase, Phase::Ready);
        assert_eq!(status.replicas, 3);
        assert_eq!(status.ready_replicas, 3);
        assert_eq!(status.contracts, 1);
        assert_eq!(
            status.previous_image.as_deref(),
            Some("matchengine-delivery-ledger:v0")
        );
        assert_eq!(status.conditions[0].kind, "Available");
        assert_eq!(status.conditions[0].status, "True");
        assert_eq!(status.message, "3/3 voters ready; 1 contract(s)");

        let partial = PerpLedgerObservation {
            replicas: 3,
            ready_replicas: 1,
            error: None,
            ..Default::default()
        };
        let status = delivery_ledger_service_status(&service, &partial, false);
        assert_eq!(status.phase, Phase::Progressing);
        assert_eq!(status.conditions[0].status, "False");

        let status = delivery_ledger_service_status(&service, &ready, true);
        assert_eq!(status.phase, Phase::Failed);
        assert!(status.message.contains("render rejected"));

        let mut paused = service.clone();
        paused.spec.paused = true;
        let status = delivery_ledger_service_status(
            &paused,
            &PerpLedgerObservation {
                replicas: 0,
                ready_replicas: 0,
                error: None,
                ..Default::default()
            },
            false,
        );
        assert_eq!(status.phase, Phase::Disabled);
        assert_eq!(status.message, "paused by spec");
    }

    struct MockHttpRequest {
        line: String,
        headers: String,
        body: String,
    }

    type MockServer = (
        u16,
        mpsc::UnboundedReceiver<MockHttpRequest>,
        tokio::task::JoinHandle<()>,
    );

    async fn spawn_mock_http<F>(handler: F) -> MockServer
    where
        F: Fn(&str) -> String + Send + Sync + 'static,
    {
        use std::io::{Read, Write};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (requests_tx, requests_rx) = mpsc::unbounded_channel();
        let handler = Arc::new(handler);
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let requests_tx = requests_tx.clone();
                let handler = handler.clone();
                tokio::task::spawn_blocking(move || {
                    let Ok(mut stream) = stream.into_std() else {
                        return;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 16_384];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk) else {
                            return;
                        };
                        if size == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break position + 4;
                        }
                    };
                    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let request_line = header.lines().next().unwrap_or_default().to_string();
                    let length = header.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    if let Some(length) = length {
                        while buffer.len() < header_end + length {
                            let Ok(size) = stream.read(&mut chunk) else {
                                return;
                            };
                            if size == 0 {
                                return;
                            }
                            buffer.extend_from_slice(&chunk[..size]);
                        }
                    }
                    let body = String::from_utf8_lossy(&buffer[header_end..]).to_string();
                    let response = handler(&request_line);
                    let _ = requests_tx.send(MockHttpRequest {
                        line: request_line,
                        headers: header,
                        body,
                    });
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                            response.len()
                        )
                        .as_bytes(),
                    );
                });
            }
        });
        (port, requests_rx, server)
    }

    #[tokio::test]
    async fn leadership_loss_blocks_mutation_before_the_api_call() {
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let fence = LeaseFence { lost: rx };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (connections_tx, mut connections_rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            if let Ok((_stream, _)) = listener.accept().await {
                let _ = connections_tx.send(());
            }
        });
        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let key = WorkloadKey {
            kind: WorkloadKind::ConfigMap,
            namespace: "match-eu-1".to_string(),
            name: "fenced".to_string(),
        };
        let error = LEADERSHIP_FENCE
            .scope(
                fence,
                apply_object(
                    &client,
                    &key,
                    &serde_json::json!({"apiVersion": "v1", "kind": "ConfigMap"}),
                ),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("leader lease lost"), "{error:#}");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), connections_rx.recv())
                .await
                .is_err(),
            "a lost lease must fence the PATCH before it reaches the API server"
        );
        server.abort();
    }

    #[tokio::test]
    async fn lease_loss_cancels_an_inflight_reconcile_without_later_mutations() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::oneshot;

        let (tx, rx) = watch::channel(false);
        let fence = LeaseFence { lost: rx };
        let (started_tx, started_rx) = oneshot::channel();
        let mutations = Arc::new(AtomicUsize::new(0));
        let task_fence = fence.clone();
        let task_mutations = mutations.clone();
        let task = tokio::spawn(async move {
            with_leadership_fence(&task_fence, async move {
                ensure_leader()?;
                let _ = started_tx.send(());
                tokio::time::sleep(Duration::from_secs(5)).await;
                ensure_leader()?;
                task_mutations.fetch_add(1, Ordering::SeqCst);
                Ok::<(), anyhow::Error>(())
            })
            .await
        });
        started_rx.await.unwrap();
        tx.send(true).unwrap();
        let result = task.await.unwrap();
        assert!(result.is_err());
        assert_eq!(mutations.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn catalog_probe_concurrency_is_bounded_across_deployments() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let probes = (0..16_usize)
            .map(|_| {
                let active = active.clone();
                let peak = peak.clone();
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .collect::<Vec<_>>();
        let (results, timed_out) = collect_probes(probes, 4, Duration::from_secs(2)).await;
        assert!(!timed_out);
        assert_eq!(results.len(), 16);
        assert!(
            peak.load(Ordering::SeqCst) <= 4,
            "probe concurrency exceeded the bound"
        );
        assert!(
            peak.load(Ordering::SeqCst) > 1,
            "probes from different deployments should run concurrently"
        );
    }

    #[tokio::test]
    async fn catalog_probe_budget_returns_partial_results() {
        let probes = [
            (Duration::from_millis(10), 7_u32),
            (Duration::from_secs(30), 9),
        ]
        .into_iter()
        .map(|(delay, value)| async move {
            tokio::time::sleep(delay).await;
            value
        })
        .collect::<Vec<_>>();
        let started = Instant::now();
        let (mut results, timed_out) = collect_probes(probes, 2, Duration::from_millis(80)).await;
        assert!(timed_out);
        results.sort_unstable();
        assert_eq!(results, vec![7]);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn pod_probe_uses_the_supplied_shared_http_client() {
        let (port, mut requests, server) = spawn_mock_http(|line| {
            if line.contains("/health") {
                serde_json::json!({
                    "healthy": true,
                    "ready": true,
                    "node_id": 2,
                    "leadership": {"leader_id": 2, "is_leader": true},
                    "storage": {
                        "wal": {"last_log_id": {"index": 12}},
                        "state_machine": {"last_applied": {"index": 11}}
                    }
                })
                .to_string()
            } else if line.contains("/metrics") {
                "{}".to_string()
            } else {
                serde_json::json!({
                    "symbol_config": {"symbol_id": 1},
                    "symbol_locked": false
                })
                .to_string()
            }
        })
        .await;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::HeaderName::from_static("x-operator-shared-client"),
            "probe".parse().unwrap(),
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .build()
            .unwrap();
        let observation = observe_pod_base(
            &http,
            &format!("http://127.0.0.1:{port}"),
            2,
            Duration::from_secs(1),
        )
        .await;
        assert!(observation.ready);
        assert!(observation.is_leader);
        assert_eq!(observation.last_log_index, Some(12));
        assert_eq!(observation.applied_index, Some(11));
        let mut paths = BTreeSet::new();
        for _ in 0..3 {
            let request = tokio::time::timeout(Duration::from_secs(1), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(request.line.starts_with("GET "));
            assert!(
                request
                    .headers
                    .to_ascii_lowercase()
                    .contains("x-operator-shared-client: probe")
            );
            paths.insert(
                request
                    .line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string(),
            );
        }
        assert_eq!(
            paths,
            BTreeSet::from([
                "/health".to_string(),
                "/metrics".to_string(),
                "/pretrade/status".to_string(),
            ])
        );
        server.abort();
    }

    #[tokio::test]
    async fn actuation_reuses_the_shared_http_client() {
        let (port, mut requests, server) = spawn_mock_http(|_| "{}".to_string()).await;
        let mut catalog = demo_catalog();
        let shard = catalog.shards.get_mut("fx-eu-01").unwrap();
        shard.spec.replicas = 1;
        let host = format!(
            "{}-0.{}-headless.{}.svc.cluster.local",
            shard.workload_name(),
            shard.workload_name(),
            namespace_or_default(&shard.namespace)
        );
        let shard = shard.clone();
        let deployment = catalog.deployments.get_mut("eurusd-g1").unwrap();
        deployment.spec.desired_state = DeploymentState::Active;
        deployment.spec.placement.http_port = port;
        let deployment = deployment.clone();
        let observation = deployment_observation(
            &shard,
            &deployment,
            vec![PodObservation {
                pod: 0,
                healthy: true,
                ready: true,
                ..PodObservation::default()
            }],
            None,
        );
        let observations = Observations::from([(deployment.name.clone(), observation)]);
        let options = OperatorOptions {
            profile: Profile::Local,
            resync: Duration::from_secs(30),
            observe_timeout: Duration::from_secs(1),
            lease_namespace: "match-control".to_string(),
            lease_name: "operator".to_string(),
            identity: "test".to_string(),
            lease_duration: Duration::from_secs(15),
            lease_renew: Duration::from_secs(5),
            namespace: None,
            retention_seconds: 0,
            dry_run: false,
        };
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::HeaderName::from_static("x-operator-shared-client"),
            "actuation".parse().unwrap(),
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .resolve(&host, format!("127.0.0.1:{port}").parse().unwrap())
            .build()
            .unwrap();
        let (_lease_tx, fence) = active_test_lease();
        let stats = LEADERSHIP_FENCE
            .scope(
                fence,
                actuate_catalog(&catalog, &observations, &options, &http),
            )
            .await;
        assert_eq!(stats.bootstraps, 1);
        let request = tokio::time::timeout(Duration::from_secs(1), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(request.line.starts_with("POST /init "), "{}", request.line);
        assert!(
            request
                .headers
                .to_ascii_lowercase()
                .contains("x-operator-shared-client: actuation")
        );
        assert!(!request.body.is_empty());
        server.abort();
    }
}
