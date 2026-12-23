//! Runtime symbol discovery (`docs/MARKET_DATA_DISCOVERY.md`).
//!
//! The service usually learns its symbol set from `--symbol` at startup. Options
//! and contract families add engines while the service runs, so this module
//! accepts a versioned registration document over NATS or a watched JSON file
//! and drives a single reconcile loop that adds, refreshes, stales and retires
//! live symbols.
//!
//! Discovery is additive and fail-closed per document: it never mutates a
//! static symbol and never takes the process down for one bad registration.
//! Dynamic TDengine history (`HistoryControl::AddSymbol`) is a later phase; a
//! writer deployment rejects dynamic adds until that path exists so a symbol
//! can never trade without bars.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use matchengine_raft::market_data::wire;
use matchengine_raft::order_book::Fixed;

use crate::config::NatsSpec;
use crate::config::SymbolSpec;
use crate::config::history_table_name;
use crate::source::BoxedSource;
use crate::source::SnapshotRequester;
use crate::task::TaskHealth;

/// Registration document schema accepted by this build.
pub const REGISTRATION_SCHEMA: u32 = 1;
/// Hard cap on one registration document. Larger documents are quarantined.
pub const MAX_REGISTRATION_BYTES: usize = 64 * 1024;
/// How long a retired symbol keeps its identity-reservation tombstone. This
/// only has to outlast stale in-flight documents and retries; retired option
/// chains must not accumulate in memory for the lifetime of the process.
const RETIRED_TOMBSTONE_TTL_MS: Duration = Duration::from_secs(10 * 60);
/// Upper bound on retained retirement tombstones even under a registration
/// storm, so discovery memory stays bounded by active symbols plus this cap.
const MAX_RETIRED_RECORDS: usize = 1024;

/// One registration document kind. Heartbeats carry the same document so a
/// missed update refreshes the complete registration instead of only a lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationKind {
    Register,
    Heartbeat,
    Retire,
}

/// Product family carried by the registration (display/grouping only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Product {
    Spot,
    Perp,
    Option,
    Delivery,
}

impl Product {
    pub fn label(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Perp => "perp",
            Self::Option => "option",
            Self::Delivery => "delivery",
        }
    }
}

/// Feed transport used by a discovered symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedTransport {
    Nats,
    Aeron,
}

impl FeedTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nats => "nats",
            Self::Aeron => "aeron",
        }
    }
}

/// Feed coordinates for one discovered symbol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedRegistration {
    pub transport: FeedTransport,
    /// NATS subject prefix including cell and feed group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_prefix: Option<String>,
    /// First engine stream id; the source subscribes to `base..base+7`.
    pub stream_base: u16,
    /// Aeron channel or IPC path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Compiled market-data wire version expected on the feed.
    pub wire_version: u8,
    /// Expected reset cadence; readiness uses it as a fallback bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_every_ms: Option<u64>,
}

/// Optional admin endpoints for the engine behind a registration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EngineRegistration {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engine_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub http_addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub grpc_addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release: String,
}

/// Display/chain metadata for an option contract.
///
/// The options ledger remains authoritative for contract terms; this block
/// only lets the chain read model group and label a discovered symbol.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractRegistration {
    pub underlying: String,
    pub expiry_ts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strike: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_style: Option<String>,
    /// `listed`, `trading`, `close_only`, `expired`, `settling`, `settled` or
    /// `delisted`. Additive; older registrations omit it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
    /// Per-family LiveContract chain revision (#53c). Additive; older
    /// registrations omit it and default to 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub chain_revision: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// The immutable registration document. The same shape is used by the NATS
/// announcement, the watched file and a future Kubernetes adapter.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistrationDoc {
    pub schema: u32,
    pub kind: RegistrationKind,
    pub registration_id: String,
    pub generation: u64,
    pub cell: String,
    pub family: String,
    pub product: Product,
    pub symbol: String,
    pub symbol_id: u32,
    pub base_asset: String,
    pub quote_asset: String,
    /// Canonical BFF target id (`qqq-261225-600-c`) when it differs from the
    /// feed symbol. Additive (#63g); older registrations omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Options-ledger contract id. Additive (#63g); `/md/info.symbol_id` stays
    /// opaque and is never used as the contract id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_id: Option<u32>,
    /// Explicit feed/topic symbol alias (`/md/info` `marketDataSymbol`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_symbol: Option<String>,
    /// Canonical public API symbol (the exchangeInfo `symbol`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_symbol: Option<String>,
    /// Display precision advertised to charting clients; additive and mutable
    /// on the same registration identity. Older registrations omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_decimals: Option<u8>,
    /// Minimum price increment (the order book's tick), e.g. `0.00001`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_tick: Option<String>,
    /// Display precision for base/contract quantity; additive and mutable on
    /// the same registration identity like the price fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity_decimals: Option<u8>,
    /// Minimum base quantity increment (the order book's size step), e.g.
    /// `0.01` for GBP or `1` for an option contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity_step: Option<String>,
    /// Quote/notional display precision. Additive (#63g).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_decimals: Option<u8>,
    pub feed: FeedRegistration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<ContractRegistration>,
    pub heartbeat_ms: u64,
    #[serde(default)]
    pub started_at_ms: u64,
}

impl RegistrationDoc {
    fn symbol_spec(&self) -> SymbolSpec {
        SymbolSpec {
            symbol: self.symbol.clone(),
            symbol_id: self.symbol_id,
            base_asset: self.base_asset.clone(),
            quote_asset: self.quote_asset.clone(),
        }
    }
}

/// Lifecycle state of a discovered symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolState {
    /// Feed task started, waiting for the first reset snapshot/BBO.
    Subscribed,
    /// First snapshot accepted; the cache is usable.
    Ready,
    /// Heartbeat lapsed; the last cache is retained.
    Stale,
    /// The feed reported a semantic identity violation; it is not ready until
    /// the runtime is restarted (for example a generation bump or retire).
    Quarantined,
    /// Explicitly retired or stale beyond the grace window.
    Retired,
}

impl SymbolState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Subscribed => "subscribed",
            Self::Ready => "ready",
            Self::Stale => "stale",
            Self::Quarantined => "quarantined",
            Self::Retired => "retired",
        }
    }
}

/// Minimal registration metadata attached to a live symbol runtime.
#[derive(Clone, Debug, Serialize)]
pub struct RegistrationMeta {
    pub registration_id: String,
    pub generation: u64,
    pub cell: String,
    pub family: String,
    pub product: Product,
    pub transport: FeedTransport,
    pub target_id: Option<String>,
    pub contract_id: Option<u32>,
    pub market_data_symbol: Option<String>,
    pub api_symbol: Option<String>,
    pub price_decimals: Option<u8>,
    pub price_tick: Option<String>,
    pub quantity_decimals: Option<u8>,
    pub quantity_step: Option<String>,
    pub quote_decimals: Option<u8>,
    pub contract: Option<ContractRegistration>,
    pub started_at_ms: u64,
}

impl From<&RegistrationDoc> for RegistrationMeta {
    fn from(doc: &RegistrationDoc) -> Self {
        Self {
            registration_id: doc.registration_id.clone(),
            generation: doc.generation,
            cell: doc.cell.clone(),
            family: doc.family.clone(),
            product: doc.product,
            transport: doc.feed.transport,
            target_id: doc.target_id.clone(),
            contract_id: doc.contract_id,
            market_data_symbol: doc.market_data_symbol.clone(),
            api_symbol: doc.api_symbol.clone(),
            price_decimals: doc.price_decimals,
            price_tick: doc.price_tick.clone(),
            quantity_decimals: doc.quantity_decimals,
            quantity_step: doc.quantity_step.clone(),
            quote_decimals: doc.quote_decimals,
            contract: doc.contract.clone(),
            started_at_ms: doc.started_at_ms,
        }
    }
}

/// The source factory result for one discovered symbol.
pub struct DiscoveredSource {
    pub frames: BoxedSource,
    pub requester: Option<SnapshotRequester>,
}

/// Builds a live feed source for one registration. The default factory builds
/// NATS/Aeron sources from the document; tests and alternate transports can
/// inject their own.
pub trait DiscoverySourceFactory: Send + Sync {
    fn create(&self, doc: RegistrationDoc) -> BoxFuture<'static, io::Result<DiscoveredSource>>;
}

/// Operations the reconcile loop needs from the live symbol owner.
pub trait SymbolAdmin: Send + Sync {
    fn add(
        &self,
        spec: SymbolSpec,
        source: DiscoveredSource,
        meta: RegistrationMeta,
    ) -> BoxFuture<'static, io::Result<()>>;

    fn remove(&self, symbol: String) -> BoxFuture<'static, io::Result<()>>;

    /// True when the symbol has accepted its first reset snapshot/BBO.
    fn is_ready(&self, symbol: &str) -> bool;

    /// Whether the symbol's bars are materialized. `None` means no opinion
    /// (history disabled); `false` makes a supervisor wait for a writer.
    fn history_ready(&self, symbol: &str) -> Option<bool>;

    /// Sticky semantic identity violation reported by the feed runtime, if
    /// any. Discovery mirrors this into `/discovery/status` so readiness views
    /// agree on the quarantined symbol.
    fn semantic_error(&self, _symbol: &str) -> Option<String> {
        None
    }

    /// True while the first authoritative registration set is being applied
    /// after process start. Symbols added in this window resume durable
    /// history instead of recording a downtime discovery gap.
    fn bootstrap_active(&self) -> bool {
        false
    }

    /// Ends the initial discovery window (first full set or grace deadline).
    fn bootstrap_complete(&self) {}
}

/// Kubernetes-backed discovery (`MarketDataRegistration` CRs in etcd).
#[derive(Clone, Debug)]
pub struct K8sDiscoveryConfig {
    /// Kubernetes API base URL. In-cluster defaults to the service endpoint.
    pub api_url: String,
    /// Namespace to list registrations from.
    pub namespace: String,
    /// ServiceAccount bearer token file.
    pub token_file: String,
    /// Optional CA bundle for the API server certificate.
    pub ca_file: Option<String>,
    /// Poll cadence for the registration list.
    pub poll_ms: u64,
    /// Optional label selector, e.g. `matching.io/cell=match-eu-1`.
    pub label_selector: Option<String>,
}

impl K8sDiscoveryConfig {
    /// In-cluster defaults from the mounted service-account and environment.
    pub fn in_cluster() -> Self {
        let host = std::env::var("KUBERNETES_SERVICE_HOST")
            .unwrap_or_else(|_| "kubernetes.default.svc".to_string());
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".to_string());
        let api_url = if host.contains(':') {
            format!("https://{host}")
        } else {
            format!("https://{host}:{port}")
        };
        Self {
            api_url,
            namespace: std::env::var("POD_NAMESPACE").unwrap_or_else(|_| "default".to_string()),
            token_file: "/var/run/secrets/kubernetes.io/serviceaccount/token".to_string(),
            ca_file: Some("/var/run/secrets/kubernetes.io/serviceaccount/ca.crt".to_string()),
            poll_ms: 2_000,
            label_selector: None,
        }
    }
}

/// Discovery runtime configuration.
#[derive(Clone)]
pub struct DiscoveryConfig {
    pub enabled: bool,
    /// Registration scope; documents for another cell are quarantined.
    pub cell: String,
    /// Watched JSON registration file (bare metal and tests).
    pub file: Option<PathBuf>,
    /// Last accepted registration snapshot. Loaded before transports connect
    /// and rewritten atomically after changes; this shortens the window where
    /// a restarted replica knows no symbols (D4).
    pub state_file: Option<PathBuf>,
    /// Kubernetes `MarketDataRegistration` CRs stored in etcd (in-cluster).
    pub k8s: Option<K8sDiscoveryConfig>,
    /// NATS server for the `md.discovery.<cell>.*` announce/probe bus.
    pub nats_url: Option<String>,
    /// Durable JetStream KV registry URL. Defaults to `nats_url`.
    pub nats_kv_url: Option<String>,
    /// JetStream KV bucket holding the registration set. When set, this is the
    /// durable registry and the announce/probe bus is not started.
    pub nats_kv_bucket: Option<String>,
    /// Replica count used when this process creates the registry bucket.
    pub nats_kv_replicas: usize,
    /// NATS server the discovered feeds read from. Defaults to `nats_url`.
    pub nats_feed_url: Option<String>,
    /// Aeron media-driver base directory for discovered feeds.
    pub aeron_dir: Option<String>,
    /// Start an embedded media driver for discovered Aeron feeds.
    pub aeron_embedded: bool,
    /// Heartbeat freshness window. Defaults to three heartbeat intervals.
    pub ttl_ms: u64,
    /// Grace retained after a stale symbol before its feed is stopped.
    pub grace_ms: u64,
    /// How often the service asks announcers to republish.
    pub probe_ms: u64,
    /// Watched-file poll cadence.
    pub file_poll_ms: u64,
    /// Maximum live discovered symbols.
    pub max_symbols: usize,
    /// Initial delay before retrying a transient feed-start failure.
    pub retry_ms: u64,
    /// Maximum exponential backoff delay for transient feed-start retries.
    pub retry_max_ms: u64,
    /// Transport adapter; `None` uses the built-in NATS/Aeron factory.
    pub source_factory: Option<Arc<dyn DiscoverySourceFactory>>,
}

impl fmt::Debug for DiscoveryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscoveryConfig")
            .field("enabled", &self.enabled)
            .field("cell", &self.cell)
            .field("file", &self.file)
            .field("state_file", &self.state_file)
            .field("nats_url", &self.nats_url)
            .field("nats_kv_url", &self.nats_kv_url)
            .field("nats_kv_bucket", &self.nats_kv_bucket)
            .field("nats_kv_replicas", &self.nats_kv_replicas)
            .field("ttl_ms", &self.ttl_ms)
            .field("grace_ms", &self.grace_ms)
            .field("probe_ms", &self.probe_ms)
            .field("max_symbols", &self.max_symbols)
            .field("retry_ms", &self.retry_ms)
            .field("retry_max_ms", &self.retry_max_ms)
            .finish_non_exhaustive()
    }
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cell: "local".to_string(),
            file: None,
            state_file: None,
            k8s: None,
            nats_url: None,
            nats_kv_url: None,
            nats_kv_bucket: None,
            nats_kv_replicas: 1,
            nats_feed_url: None,
            aeron_dir: None,
            aeron_embedded: true,
            ttl_ms: 3_000,
            grace_ms: 30_000,
            probe_ms: 5_000,
            file_poll_ms: 250,
            max_symbols: 256,
            retry_ms: 500,
            retry_max_ms: 30_000,
            source_factory: None,
        }
    }
}

impl DiscoveryConfig {
    /// True when at least one discovery transport is configured.
    pub fn configured(&self) -> bool {
        self.file.is_some()
            || self.k8s.is_some()
            || self.nats_url.is_some()
            || self.nats_kv_bucket.is_some()
    }

    /// True when a configured transport delivers a complete registration set
    /// (file, Kubernetes CRs or NATS KV), not just individual announcements.
    fn has_full_set_transport(&self) -> bool {
        self.file.is_some() || self.k8s.is_some() || self.nats_kv_bucket.is_some()
    }

    /// Feed NATS URL for discovered symbols.
    pub fn feed_nats_url(&self) -> Option<&str> {
        self.nats_feed_url.as_deref().or(self.nats_url.as_deref())
    }
}

/// The built-in NATS/Aeron source factory.
pub fn builtin_source_factory(config: &DiscoveryConfig) -> Arc<dyn DiscoverySourceFactory> {
    Arc::new(BuiltinFactory {
        nats_url: config.feed_nats_url().map(str::to_string),
        aeron_dir: config.aeron_dir.clone(),
        aeron_embedded: config.aeron_embedded,
    })
}

struct BuiltinFactory {
    nats_url: Option<String>,
    #[cfg_attr(not(feature = "aeron"), allow(dead_code))]
    aeron_dir: Option<String>,
    #[cfg_attr(not(feature = "aeron"), allow(dead_code))]
    aeron_embedded: bool,
}

impl DiscoverySourceFactory for BuiltinFactory {
    fn create(&self, doc: RegistrationDoc) -> BoxFuture<'static, io::Result<DiscoveredSource>> {
        match doc.feed.transport {
            FeedTransport::Nats => {
                let Some(url) = self.nats_url.clone() else {
                    return Box::pin(async {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "discovery feed has transport nats but no NATS feed URL is configured",
                        ))
                    });
                };
                let Some(prefix) = doc.feed.subject_prefix.clone() else {
                    return Box::pin(async {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "nats registration is missing subject_prefix",
                        ))
                    });
                };
                let spec = NatsSpec {
                    url,
                    subject_prefix: prefix,
                    stream_base: doc.feed.stream_base,
                };
                let source = crate::nats_source::nats_source(&spec, doc.symbol_id);
                Box::pin(async move {
                    Ok(DiscoveredSource {
                        frames: source.frames,
                        requester: Some(source.requester),
                    })
                })
            }
            FeedTransport::Aeron => {
                #[cfg(feature = "aeron")]
                {
                    let dir = Some(format!(
                        "{}-{}",
                        self.aeron_dir
                            .clone()
                            .unwrap_or_else(|| "/dev/shm/aeron".to_string()),
                        doc.symbol
                    ));
                    let spec = crate::config::AeronSpec {
                        channel: doc.feed.channel.clone().unwrap_or_default(),
                        stream_base: doc.feed.stream_base,
                        dir,
                        embedded: self.aeron_embedded,
                    };
                    let symbol_id = doc.symbol_id;
                    Box::pin(async move {
                        let source =
                            crate::aeron_source::aeron_source_with_requester(&spec, symbol_id)
                                .await?;
                        Ok(DiscoveredSource {
                            frames: source.frames,
                            requester: Some(source.requester),
                        })
                    })
                }
                #[cfg(not(feature = "aeron"))]
                {
                    Box::pin(async {
                        Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "aeron discovery requires building with --features aeron",
                        ))
                    })
                }
            }
        }
    }
}

/// One live registration.
#[derive(Clone)]
struct LiveRegistration {
    doc: RegistrationDoc,
    state: SymbolState,
    last_seen: Instant,
    last_seen_ms: u64,
    /// File-adapter documents live until removed from the file, not by TTL.
    persistent: bool,
    history_ready: bool,
    ready_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QuarantineRecord {
    pub ts_ms: u64,
    pub first_seen_ms: u64,
    pub registration_id: String,
    pub symbol: String,
    pub symbol_id: u32,
    pub family: String,
    pub product: Product,
    pub reason: String,
    pub retryable: bool,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_ms: Option<u64>,
}

#[derive(Clone)]
struct QuarantineEntry {
    record: QuarantineRecord,
    doc: RegistrationDoc,
    ingress: Ingress,
    next_retry: Option<Instant>,
    last_seen: Instant,
}

#[derive(Clone, Debug, Serialize)]
struct RetiredRecord {
    registration_id: String,
    generation: u64,
    retired_ms: u64,
    reason: String,
}

#[derive(Default)]
struct Inner {
    live: HashMap<String, LiveRegistration>,
    retired: HashMap<String, RetiredRecord>,
    quarantined: BTreeMap<String, QuarantineEntry>,
    /// Sticky feed-level semantic quarantine reasons (runtime stays live but
    /// its discovery state is `quarantined` and readiness is false).
    feed_quarantines: BTreeMap<String, String>,
    counters: DiscoveryCounters,
    connected: bool,
}

fn prune_retired(inner: &mut Inner) {
    let now = now_ms();
    let ttl_ms = RETIRED_TOMBSTONE_TTL_MS.as_millis() as u64;
    inner
        .retired
        .retain(|_, record| now.saturating_sub(record.retired_ms) <= ttl_ms);
    while inner.retired.len() > MAX_RETIRED_RECORDS {
        let oldest = inner
            .retired
            .iter()
            .min_by(|left, right| {
                left.1
                    .retired_ms
                    .cmp(&right.1.retired_ms)
                    .then_with(|| left.0.cmp(right.0))
            })
            .map(|(symbol, _)| symbol.clone());
        let Some(oldest) = oldest else {
            break;
        };
        inner.retired.remove(&oldest);
    }
}

#[derive(Default, Clone, Debug, Serialize)]
struct DiscoveryCounters {
    registered_total: u64,
    heartbeat_total: u64,
    retired_total: u64,
    rejected_total: u64,
    stale_total: u64,
    parse_errors_total: u64,
    retry_attempts_total: u64,
    quarantine_recovered_total: u64,
}

/// Shared discovery registry read by the HTTP endpoints.
pub struct DiscoveryState {
    config: DiscoveryConfig,
    instance: String,
    inner: RwLock<Inner>,
}

impl DiscoveryState {
    fn new(config: DiscoveryConfig, instance: String) -> Self {
        Self {
            config,
            instance,
            inner: RwLock::new(Inner::default()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn cell(&self) -> &str {
        &self.config.cell
    }

    /// Number of live registrations (ready, subscribed or stale).
    pub fn live_count(&self) -> usize {
        self.inner.read().expect("discovery lock").live.len()
    }

    /// True when a discovery transport is configured and connected.
    pub fn transport_ready(&self) -> bool {
        let inner = self.inner.read().expect("discovery lock");
        inner.connected
    }

    /// State and metadata for one live symbol.
    pub fn symbol_state(&self, symbol: &str) -> Option<(SymbolState, RegistrationMeta)> {
        let inner = self.inner.read().expect("discovery lock");
        inner
            .live
            .get(symbol)
            .map(|live| (live.state, RegistrationMeta::from(&live.doc)))
    }

    /// The live registration document, used to reject metadata changes that
    /// require an explicit retire + re-register.
    fn registration_doc(&self, symbol: &str) -> Option<RegistrationDoc> {
        self.inner
            .read()
            .expect("discovery lock")
            .live
            .get(symbol)
            .map(|live| live.doc.clone())
    }

    /// Whether the symbol's bars are materialized (or history is disabled).
    pub fn history_ready(&self, symbol: &str) -> Option<bool> {
        self.inner
            .read()
            .expect("discovery lock")
            .live
            .get(symbol)
            .map(|live| live.history_ready)
    }

    /// Active quarantined registration documents, newest first.
    pub fn quarantine_records(&self) -> Vec<QuarantineRecord> {
        let inner = self.inner.read().expect("discovery lock");
        let mut records: Vec<QuarantineRecord> = inner
            .quarantined
            .values()
            .map(|entry| entry.record.clone())
            .collect();
        records.sort_by(|left, right| {
            right
                .ts_ms
                .cmp(&left.ts_ms)
                .then_with(|| right.registration_id.cmp(&left.registration_id))
        });
        records
    }

    /// Number of active quarantined registrations.
    pub fn quarantine_count(&self) -> usize {
        self.inner.read().expect("discovery lock").quarantined.len()
    }

    /// Total transient quarantines that recovered into live runtimes.
    pub fn quarantine_recovered_total(&self) -> u64 {
        self.inner
            .read()
            .expect("discovery lock")
            .counters
            .quarantine_recovered_total
    }

    /// Sticky feed-level semantic quarantine reason for a live runtime.
    pub fn feed_quarantine_reason(&self, symbol: &str) -> Option<String> {
        self.inner
            .read()
            .expect("discovery lock")
            .feed_quarantines
            .get(symbol)
            .cloned()
    }

    /// Refreshes a live symbol's history-writer acknowledgement.
    fn set_history_ready(&self, symbol: &str, ready: bool) -> bool {
        let mut inner = self.inner.write().expect("discovery lock");
        let Some(live) = inner.live.get_mut(symbol) else {
            return false;
        };
        if live.history_ready == ready {
            return false;
        }
        live.history_ready = ready;
        true
    }

    /// JSON snapshot for `GET /discovery/status`.
    pub fn status_json(&self) -> serde_json::Value {
        let inner = self.inner.read().expect("discovery lock");
        let mut symbols = serde_json::Map::new();
        for (symbol, live) in &inner.live {
            symbols.insert(
                symbol.clone(),
                json!({
                    "registration_id": live.doc.registration_id,
                    "generation": live.doc.generation,
                    "state": live.state,
                    "ready": live.state == SymbolState::Ready,
                    "quarantined": live.state == SymbolState::Quarantined,
                    "quarantine_reason": inner.feed_quarantines.get(symbol),
                    "history_ready": live.history_ready,
                    "last_seen_ms": live.last_seen_ms,
                    "age_ms": live.last_seen.elapsed().as_millis() as u64,
                    "persistent": live.persistent,
                    "cell": live.doc.cell,
                    "family": live.doc.family,
                    "product": live.doc.product,
                    "symbol_id": live.doc.symbol_id,
                    "target_id": live.doc.target_id.clone().unwrap_or_else(|| live.doc.symbol.clone()),
                    "contract_id": live.doc.contract_id,
                    "market_data_symbol": live.doc.market_data_symbol.clone().unwrap_or_else(|| live.doc.symbol.clone()),
                    "api_symbol": live.doc.api_symbol,
                    "base_asset": live.doc.base_asset,
                    "quote_asset": live.doc.quote_asset,
                    "price_decimals": live.doc.price_decimals,
                    "price_tick": live.doc.price_tick,
                    "quantity_decimals": live.doc.quantity_decimals,
                    "quantity_step": live.doc.quantity_step,
                    "quote_decimals": live.doc.quote_decimals,
                    "feed": live.doc.feed,
                    "engine": live.doc.engine,
                    "contract": live.doc.contract,
                    "started_at_ms": live.doc.started_at_ms,
                }),
            );
        }
        let mut groups = serde_json::Map::new();
        for live in inner.live.values() {
            let Some(contract) = live.doc.contract.as_ref() else {
                continue;
            };
            let entry = groups.entry(live.doc.family.clone()).or_insert_with(|| {
                json!({
                    "family": live.doc.family.clone(),
                    "underlying": contract.underlying.clone(),
                    "expiry_ts": contract.expiry_ts,
                    "phase": contract.phase.clone(),
                    "chain_revision": contract.chain_revision,
                    "contracts": 0,
                    "ready": 0,
                })
            });
            if let Some(entry) = entry.as_object_mut() {
                let contracts = entry
                    .get("contracts")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                entry.insert("contracts".to_string(), json!(contracts));
                let ready = entry
                    .get("ready")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0)
                    + u64::from(live.state == SymbolState::Ready);
                entry.insert("ready".to_string(), json!(ready));
                if contract.chain_revision
                    > entry
                        .get("chain_revision")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0)
                {
                    entry.insert("chain_revision".to_string(), json!(contract.chain_revision));
                }
                let current = entry
                    .get("phase")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if phase_severity(&contract.phase) > phase_severity(current) {
                    entry.insert("phase".to_string(), json!(contract.phase.clone()));
                }
            }
        }
        let mut retired = serde_json::Map::new();
        let now = now_ms();
        let ttl_ms = RETIRED_TOMBSTONE_TTL_MS.as_millis() as u64;
        for (symbol, value) in &inner.retired {
            if now.saturating_sub(value.retired_ms) > ttl_ms {
                continue;
            }
            retired.insert(symbol.clone(), json!(value));
        }
        let mut quarantined: Vec<&QuarantineRecord> = inner
            .quarantined
            .values()
            .map(|entry| &entry.record)
            .collect();
        quarantined.sort_by(|left, right| {
            right
                .ts_ms
                .cmp(&left.ts_ms)
                .then_with(|| right.registration_id.cmp(&left.registration_id))
        });
        json!({
            "enabled": self.config.enabled,
            "cell": self.config.cell,
            "instance": self.instance,
            "connected": inner.connected,
            "transports": {
                "file": self.config.file.as_ref().map(|path| path.display().to_string()),
                "k8s": self.config.k8s.as_ref().map(|k8s| json!({
                    "api_url": k8s.api_url,
                    "namespace": k8s.namespace,
                    "resource": "marketdataregistrations.matching.io",
                })),
                "nats": self.config.nats_url.is_some(),
            },
            "limits": {
                "ttl_ms": self.config.ttl_ms,
                "grace_ms": self.config.grace_ms,
                "max_symbols": self.config.max_symbols,
            },
            "live": inner.live.len(),
            "symbols": symbols,
            "groups": groups,
            "retired": retired,
            "quarantined": quarantined,
            "quarantined_count": inner.quarantined.len(),
            "feed_quarantined_count": inner.feed_quarantines.len(),
            "counters": inner.counters,
        })
    }

    /// Discovery counters for `/metrics`.
    pub fn metrics_json(&self) -> serde_json::Value {
        let inner = self.inner.read().expect("discovery lock");
        let mut states = HashMap::<&'static str, u64>::new();
        for live in inner.live.values() {
            *states.entry(live.state.label()).or_default() += 1;
        }
        json!({
            "enabled": self.config.enabled,
            "connected": inner.connected,
            "live": inner.live.len(),
            "states": states,
            "registered_total": inner.counters.registered_total,
            "heartbeat_total": inner.counters.heartbeat_total,
            "retired_total": inner.counters.retired_total,
            "rejected_total": inner.counters.rejected_total,
            "stale_total": inner.counters.stale_total,
            "parse_errors_total": inner.counters.parse_errors_total,
            "quarantined": inner.quarantined.len(),
            "feed_quarantined": inner.feed_quarantines.len(),
            "retry_attempts_total": inner.counters.retry_attempts_total,
            "quarantine_recovered_total": inner.counters.quarantine_recovered_total,
        })
    }

    fn retry_delay_ms(&self, attempts: u32) -> u64 {
        let initial = self.config.retry_ms.max(10);
        let cap = self.config.retry_max_ms.max(initial);
        let shift = attempts.saturating_sub(1).min(20);
        initial.saturating_mul(1u64 << shift).min(cap)
    }

    fn quarantine(&self, doc: &RegistrationDoc, ingress: Ingress, reason: impl Into<String>) {
        self.record_quarantine(doc, reason.into(), false, ingress);
    }

    fn quarantine_retryable(
        &self,
        doc: &RegistrationDoc,
        ingress: Ingress,
        reason: impl Into<String>,
    ) {
        self.record_quarantine(doc, reason.into(), true, ingress);
    }

    fn record_quarantine(
        &self,
        doc: &RegistrationDoc,
        reason: String,
        retryable: bool,
        ingress: Ingress,
    ) {
        let ts_ms = now_ms();
        let now = Instant::now();
        let mut inner = self.inner.write().expect("discovery lock");
        inner.counters.rejected_total += 1;
        let (new_entry, reason_changed, attempts, first_seen_ms) = {
            if let Some(entry) = inner.quarantined.get_mut(&doc.registration_id) {
                let changed = entry.record.reason != reason;
                entry.record.ts_ms = ts_ms;
                entry.record.reason = reason.clone();
                entry.record.retryable = retryable;
                entry.record.attempts = entry.record.attempts.saturating_add(1);
                entry.record.family = doc.family.clone();
                entry.record.product = doc.product;
                entry.doc = doc.clone();
                entry.ingress = ingress;
                entry.last_seen = now;
                (
                    false,
                    changed,
                    entry.record.attempts,
                    entry.record.first_seen_ms,
                )
            } else {
                let record = QuarantineRecord {
                    ts_ms,
                    first_seen_ms: ts_ms,
                    registration_id: doc.registration_id.clone(),
                    symbol: doc.symbol.clone(),
                    symbol_id: doc.symbol_id,
                    family: doc.family.clone(),
                    product: doc.product,
                    reason: reason.clone(),
                    retryable,
                    attempts: 1,
                    next_retry_ms: None,
                };
                inner.quarantined.insert(
                    doc.registration_id.clone(),
                    QuarantineEntry {
                        record,
                        doc: doc.clone(),
                        ingress,
                        next_retry: None,
                        last_seen: now,
                    },
                );
                (true, true, 1, ts_ms)
            }
        };
        let next_retry_ms = if retryable {
            let delay = self.retry_delay_ms(attempts);
            let delay = Duration::from_millis(delay);
            if let Some(entry) = inner.quarantined.get_mut(&doc.registration_id) {
                entry.next_retry = Some(now + delay);
                entry.record.next_retry_ms = Some(ts_ms.saturating_add(delay.as_millis() as u64));
                entry.record.next_retry_ms
            } else {
                None
            }
        } else {
            if let Some(entry) = inner.quarantined.get_mut(&doc.registration_id) {
                entry.next_retry = None;
                entry.record.next_retry_ms = None;
            }
            None
        };
        while inner.quarantined.len() > 128 {
            let Some(oldest) = inner
                .quarantined
                .values()
                .min_by_key(|entry| entry.record.first_seen_ms)
                .map(|entry| entry.record.registration_id.clone())
            else {
                break;
            };
            inner.quarantined.remove(&oldest);
        }
        drop(inner);
        if new_entry || reason_changed {
            tracing::warn!(
                registration_id = %doc.registration_id,
                symbol = %doc.symbol,
                symbol_id = doc.symbol_id,
                %reason,
                retryable,
                attempts,
                first_seen_ms,
                ?next_retry_ms,
                "market-data registration quarantined"
            );
        } else {
            tracing::debug!(
                registration_id = %doc.registration_id,
                symbol = %doc.symbol,
                %reason,
                retryable,
                attempts,
                ?next_retry_ms,
                "market-data registration quarantine attempt failed"
            );
        }
    }

    /// Returns a deterministic quarantine entry that should be retried now and
    /// marks its next retry as in-flight. A concurrent reconcile sees the
    /// deferral until `handle_document` records the new outcome.
    fn take_due_retries(&self, now: Instant) -> Vec<(String, RegistrationDoc, Ingress)> {
        let mut inner = self.inner.write().expect("discovery lock");
        let mut due = Vec::new();
        for entry in inner.quarantined.values_mut() {
            if entry.record.retryable && entry.next_retry.is_some_and(|at| at <= now) {
                entry.next_retry = None;
                due.push((
                    entry.record.registration_id.clone(),
                    entry.doc.clone(),
                    entry.ingress,
                ));
            }
        }
        inner.counters.retry_attempts_total += due.len() as u64;
        due
    }

    /// True when a retryable quarantine is waiting for its backoff deadline.
    fn retry_deferred(&self, registration_id: &str) -> bool {
        let inner = self.inner.read().expect("discovery lock");
        inner.quarantined.get(registration_id).is_some_and(|entry| {
            entry.record.retryable && entry.next_retry.is_some_and(|at| at > Instant::now())
        })
    }

    fn touch_quarantine(&self, doc: &RegistrationDoc, ingress: Ingress) {
        let mut inner = self.inner.write().expect("discovery lock");
        if let Some(entry) = inner.quarantined.get_mut(&doc.registration_id) {
            entry.last_seen = Instant::now();
            entry.record.family = doc.family.clone();
            entry.record.product = doc.product;
            entry.doc = doc.clone();
            if persistent_ingress(ingress) {
                entry.ingress = ingress;
            }
        }
    }

    fn clear_quarantine(&self, doc: &RegistrationDoc) {
        let removed = {
            let mut inner = self.inner.write().expect("discovery lock");
            let removed = inner.quarantined.remove(&doc.registration_id);
            if let Some(entry) = &removed {
                inner.counters.quarantine_recovered_total += 1;
                if entry.record.retryable {
                    tracing::info!(
                        registration_id = %entry.record.registration_id,
                        symbol = %entry.record.symbol,
                        attempts = entry.record.attempts,
                        recovered_total = inner.counters.quarantine_recovered_total,
                        "market-data registration recovered from quarantine"
                    );
                }
            }
            removed
        };
        drop(removed);
    }

    /// Drop quarantined registrations that disappeared from an authoritative
    /// full-set transport (file, Kubernetes CRs or NATS KV).
    fn retain_quarantines(&self, ingress: Ingress, desired: &HashSet<String>) {
        if !persistent_ingress(ingress) {
            return;
        }
        let mut inner = self.inner.write().expect("discovery lock");
        inner.quarantined.retain(|_, entry| {
            entry.ingress != ingress || desired.contains(&entry.record.registration_id)
        });
    }

    fn prune_expired_quarantines(&self, max_age: Duration) {
        let mut inner = self.inner.write().expect("discovery lock");
        inner.quarantined.retain(|_, entry| {
            persistent_ingress(entry.ingress) || entry.last_seen.elapsed() <= max_age
        });
    }

    fn mark_feed_quarantined(&self, symbol: &str, reason: String) -> bool {
        let mut inner = self.inner.write().expect("discovery lock");
        match inner.live.get(symbol) {
            None => return false,
            Some(live) if live.state == SymbolState::Retired => return false,
            Some(live)
                if live.state == SymbolState::Quarantined
                    && inner.feed_quarantines.get(symbol) == Some(&reason) =>
            {
                return false;
            }
            Some(_) => {}
        }
        if let Some(live) = inner.live.get_mut(symbol) {
            live.state = SymbolState::Quarantined;
        }
        inner
            .feed_quarantines
            .insert(symbol.to_string(), reason.clone());
        drop(inner);
        tracing::warn!(
            %symbol,
            %reason,
            "feed semantic quarantine; discovery state is quarantined and readiness is false"
        );
        true
    }

    pub(crate) fn note_parse_error(&self) {
        self.inner
            .write()
            .expect("discovery lock")
            .counters
            .parse_errors_total += 1;
    }

    fn mark_ready(&self, symbol: &str, history_ready: bool) -> bool {
        let mut inner = self.inner.write().expect("discovery lock");
        let Some(live) = inner.live.get_mut(symbol) else {
            return false;
        };
        if live.state != SymbolState::Subscribed {
            return false;
        }
        live.state = SymbolState::Ready;
        live.history_ready = history_ready;
        live.ready_at_ms = Some(now_ms());
        true
    }

    /// Registration documents currently accepted, for the durable local
    /// snapshot. Retired/quarantined identities are intentionally omitted.
    fn documents(&self) -> Vec<RegistrationDoc> {
        let inner = self.inner.read().expect("discovery lock");
        let mut docs: Vec<RegistrationDoc> = inner
            .live
            .values()
            .filter(|live| live.state != SymbolState::Retired)
            .map(|live| live.doc.clone())
            .collect();
        docs.sort_by(|left, right| left.registration_id.cmp(&right.registration_id));
        docs
    }

    fn insert(&self, doc: RegistrationDoc, persistent: bool) {
        let symbol = doc.symbol.clone();
        let now = Instant::now();
        let mut inner = self.inner.write().expect("discovery lock");
        inner.feed_quarantines.remove(&symbol);
        inner.counters.registered_total += 1;
        // Re-registering the same identity after a stale/retire transition is
        // allowed; the reservation is only released by a new registration.
        if inner
            .retired
            .get(&symbol)
            .is_some_and(|record| record.registration_id == doc.registration_id)
        {
            inner.retired.remove(&symbol);
        }
        inner.live.insert(
            symbol,
            LiveRegistration {
                doc,
                state: SymbolState::Subscribed,
                last_seen: now,
                last_seen_ms: now_ms(),
                persistent,
                history_ready: false,
                ready_at_ms: None,
            },
        );
    }

    /// Promotes a live registration to a durable-registry entry. A symbol may
    /// first arrive over the soft-state announcement bus and later appear in
    /// the file/K8s/NATS-KV set; the durable source must win so a later
    /// heartbeat cannot make it expire on TTL.
    fn mark_persistent(&self, symbol: &str) -> bool {
        let mut inner = self.inner.write().expect("discovery lock");
        let Some(live) = inner.live.get_mut(symbol) else {
            return false;
        };
        let changed = !live.persistent;
        live.persistent = true;
        changed
    }

    /// Refreshes liveness and mutable lifecycle status. A delayed/stale
    /// registration (lower chain revision, or a phase regression at the same
    /// revision) cannot move the live document backwards; a newer family
    /// revision is authoritative (#53d).
    fn refresh(&self, doc: &RegistrationDoc, heartbeat: bool) {
        let mut inner = self.inner.write().expect("discovery lock");
        if let Some(live) = inner.live.get_mut(&doc.symbol) {
            let stale = match (&live.doc.contract, &doc.contract) {
                (Some(current), Some(incoming)) => {
                    incoming.chain_revision < current.chain_revision
                        || (incoming.chain_revision <= current.chain_revision
                            && phase_severity(&incoming.phase) < phase_severity(&current.phase))
                }
                _ => false,
            };
            live.last_seen = Instant::now();
            live.last_seen_ms = now_ms();
            if !stale {
                live.doc = doc.clone();
            }
            if heartbeat {
                inner.counters.heartbeat_total += 1;
            }
        }
    }

    fn mark_stale(&self, symbol: &str) -> bool {
        let mut inner = self.inner.write().expect("discovery lock");
        let Some(live) = inner.live.get_mut(symbol) else {
            return false;
        };
        if matches!(
            live.state,
            SymbolState::Stale | SymbolState::Quarantined | SymbolState::Retired
        ) {
            return false;
        }
        live.state = SymbolState::Stale;
        inner.counters.stale_total += 1;
        true
    }

    fn remove(&self, symbol: &str, reason: &str) -> Option<RegistrationDoc> {
        let mut inner = self.inner.write().expect("discovery lock");
        let live = inner.live.remove(symbol)?;
        inner.feed_quarantines.remove(symbol);
        inner
            .quarantined
            .retain(|_, entry| entry.record.symbol != symbol);
        // Keep the id and registration reserved briefly so a stale document
        // cannot rebind it to a different symbol; the tombstone is bounded by
        // TTL and count so rotating option chains cannot grow memory forever.
        inner.retired.insert(
            symbol.to_string(),
            RetiredRecord {
                registration_id: live.doc.registration_id.clone(),
                generation: live.doc.generation,
                retired_ms: now_ms(),
                reason: reason.to_string(),
            },
        );
        prune_retired(&mut inner);
        inner.counters.retired_total += 1;
        Some(live.doc)
    }

    fn prune_retired(&self) {
        if self
            .inner
            .read()
            .expect("discovery lock")
            .retired
            .is_empty()
        {
            return;
        }
        let mut inner = self.inner.write().expect("discovery lock");
        prune_retired(&mut inner);
    }

    pub(crate) fn set_connected(&self, connected: bool) {
        self.inner.write().expect("discovery lock").connected = connected;
    }

    /// Validates a document against the current registry.
    fn validate(&self, doc: &RegistrationDoc) -> Result<(), String> {
        self.prune_retired();
        let inner = self.inner.read().expect("discovery lock");
        validate_registration(&self.config, doc, &inner.live, &inner.retired)
    }

    /// Rejects a heartbeat/retire whose identity no longer matches a live
    /// registration.
    fn live_matches(&self, doc: &RegistrationDoc) -> bool {
        let inner = self.inner.read().expect("discovery lock");
        inner
            .live
            .get(&doc.symbol)
            .is_some_and(|live| live.doc.registration_id == doc.registration_id)
    }
}

/// Validation shared by the live registry and unit tests.
fn validate_registration(
    config: &DiscoveryConfig,
    doc: &RegistrationDoc,
    live: &HashMap<String, LiveRegistration>,
    retired: &HashMap<String, RetiredRecord>,
) -> Result<(), String> {
    if doc.schema != REGISTRATION_SCHEMA {
        return Err(format!("unsupported schema {}", doc.schema));
    }
    if doc.kind == RegistrationKind::Retire {
        // A retire only needs identity; feed/user metadata is not revalidated.
        return Ok(());
    }
    if doc.cell != config.cell {
        return Err(format!(
            "registration cell {:?} does not match this service cell {:?}",
            doc.cell, config.cell
        ));
    }
    if !valid_symbol_name(&doc.symbol) {
        return Err(format!("invalid symbol name {:?}", doc.symbol));
    }
    if doc.symbol_id == 0 {
        return Err("symbol_id must be greater than zero".to_string());
    }
    if doc.registration_id.trim().is_empty() {
        return Err("registration_id must not be empty".to_string());
    }
    if doc.generation == 0 {
        return Err("generation must be greater than zero".to_string());
    }
    if doc.base_asset.trim().is_empty() || doc.quote_asset.trim().is_empty() {
        return Err("base_asset and quote_asset must not be empty".to_string());
    }
    if let Some(decimals) = doc.price_decimals
        && decimals > 18
    {
        return Err("price_decimals must be between 0 and 18".to_string());
    }
    if let Some(tick) = doc.price_tick.as_deref().map(str::trim)
        && !tick.is_empty()
    {
        let parsed = tick
            .parse::<Fixed>()
            .map_err(|_| "price_tick must be an exact decimal".to_string())?;
        if parsed <= Fixed::ZERO {
            return Err("price_tick must be positive".to_string());
        }
    }
    if let Some(decimals) = doc.quantity_decimals
        && decimals > 18
    {
        return Err("quantity_decimals must be between 0 and 18".to_string());
    }
    if let Some(step) = doc.quantity_step.as_deref().map(str::trim)
        && !step.is_empty()
    {
        let parsed = step
            .parse::<Fixed>()
            .map_err(|_| "quantity_step must be an exact decimal".to_string())?;
        if parsed <= Fixed::ZERO {
            return Err("quantity_step must be positive".to_string());
        }
    }
    if let Some(decimals) = doc.quote_decimals
        && decimals > 18
    {
        return Err("quote_decimals must be between 0 and 18".to_string());
    }
    if !(100..=60_000).contains(&doc.heartbeat_ms) {
        return Err("heartbeat_ms must be between 100 and 60000".to_string());
    }
    if doc.feed.wire_version != wire::VERSION {
        return Err(format!(
            "wire version {} does not match this service ({})",
            doc.feed.wire_version,
            wire::VERSION
        ));
    }
    if doc.feed.stream_base == 0 {
        return Err("stream_base must be greater than zero".to_string());
    }
    let sanitized = history_table_name(&doc.symbol);
    for (symbol, existing) in live {
        if symbol == &doc.symbol {
            if existing.doc.registration_id != doc.registration_id {
                return Err(format!(
                    "symbol {} is already owned by registration {}",
                    doc.symbol, existing.doc.registration_id
                ));
            }
            if doc.generation < existing.doc.generation {
                return Err(format!(
                    "generation {} is older than the live generation {}",
                    doc.generation, existing.doc.generation
                ));
            }
            return Ok(());
        }
        if existing.doc.symbol_id == doc.symbol_id {
            return Err(format!(
                "symbol_id {} is already owned by {}",
                doc.symbol_id, existing.doc.symbol
            ));
        }
        if existing.doc.registration_id == doc.registration_id {
            return Err(format!(
                "registration {} is already owned by symbol {}",
                doc.registration_id, existing.doc.symbol
            ));
        }
        if history_table_name(&existing.doc.symbol) == sanitized {
            return Err(format!(
                "symbol {} collides with {} after TDengine sanitization",
                doc.symbol, existing.doc.symbol
            ));
        }
        if doc.feed.transport == FeedTransport::Nats
            && existing.doc.feed.transport == FeedTransport::Nats
            && doc.feed.subject_prefix == existing.doc.feed.subject_prefix
            && ranges_overlap(doc.feed.stream_base, existing.doc.feed.stream_base)
        {
            return Err(format!(
                "stream range {}..{} overlaps {} on subject prefix {:?}",
                doc.feed.stream_base,
                doc.feed.stream_base.saturating_add(6),
                existing.doc.symbol,
                doc.feed.subject_prefix
            ));
        }
    }
    for (symbol, record) in retired {
        let same_identity = record.registration_id == doc.registration_id && symbol == &doc.symbol;
        if !same_identity
            && (record.registration_id == doc.registration_id || symbol == &doc.symbol)
        {
            return Err(format!(
                "identity was retired as {}; register a new symbol/registration",
                record.registration_id
            ));
        }
    }
    match doc.feed.transport {
        FeedTransport::Nats => {
            let Some(prefix) = doc.feed.subject_prefix.as_deref() else {
                return Err("nats registration requires subject_prefix".to_string());
            };
            if !valid_subject_prefix(prefix) {
                return Err(format!("invalid NATS subject prefix {prefix:?}"));
            }
        }
        FeedTransport::Aeron => {
            if doc
                .feed
                .channel
                .as_deref()
                .is_none_or(|channel| channel.trim().is_empty())
            {
                return Err("aeron registration requires a channel".to_string());
            }
        }
    }
    if doc.product == Product::Option {
        let Some(contract) = doc.contract.as_ref() else {
            return Err("option registration requires contract metadata".to_string());
        };
        if contract.underlying.trim().is_empty() || contract.expiry_ts == 0 {
            return Err("option contract requires underlying and expiry_ts".to_string());
        }
        let strike = contract
            .strike
            .as_deref()
            .ok_or("option contract requires strike")?
            .parse::<Fixed>()
            .map_err(|_| "option contract strike must be an exact decimal".to_string())?;
        if strike <= Fixed::ZERO {
            return Err("option contract strike must be positive".to_string());
        }
        let multiplier = contract
            .multiplier
            .as_deref()
            .ok_or("option contract requires multiplier")?
            .parse::<Fixed>()
            .map_err(|_| "option contract multiplier must be an exact decimal".to_string())?;
        if multiplier <= Fixed::ZERO {
            return Err("option contract multiplier must be positive".to_string());
        }
        match contract.right.as_deref() {
            Some("call" | "put") => {}
            Some(other) => return Err(format!("unsupported option right {other:?}")),
            None => return Err("option contract requires right".to_string()),
        }
    }
    Ok(())
}

fn same_registration_identity(left: &RegistrationDoc, right: &RegistrationDoc) -> bool {
    left.registration_id == right.registration_id
        && left.generation == right.generation
        && left.cell == right.cell
        && left.family == right.family
        && left.product == right.product
        && left.symbol == right.symbol
        && left.symbol_id == right.symbol_id
        && left.base_asset == right.base_asset
        && left.quote_asset == right.quote_asset
        // price/quantity precision fields are display metadata and may be
        // filled in on a heartbeat/refresh without retiring the registration.
        && left.feed == right.feed
        && match (&left.contract, &right.contract) {
            (None, None) => true,
            (Some(left), Some(right)) => same_contract_terms(left, right),
            _ => false,
        }
}

/// Contract *terms* are immutable for one registration generation. `phase`
/// and `chain_revision` are mutable lifecycle status: the operator re-announces
/// them on a ledger transition without a retire/re-register or a feed restart
/// (#53c).
fn same_contract_terms(left: &ContractRegistration, right: &ContractRegistration) -> bool {
    left.underlying == right.underlying
        && left.expiry_ts == right.expiry_ts
        && left.strike == right.strike
        && left.right == right.right
        && left.multiplier == right.multiplier
        && left.settlement_style == right.settlement_style
}

fn phase_severity(phase: &str) -> u8 {
    match phase.trim().to_ascii_lowercase().as_str() {
        "announced" => 0,
        "initializing" => 1,
        "feed_pending" => 2,
        "listed" | "ready" => 3,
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

fn valid_symbol_name(symbol: &str) -> bool {
    let bytes = symbol.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
        })
}

fn valid_subject_prefix(prefix: &str) -> bool {
    !prefix.is_empty()
        && prefix.split('.').all(|token| {
            !token.is_empty()
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
}

/// Six stream ids plus the snapshot-request stream occupy `base..=base+7`. Two
/// symbols on one prefix must not share any of them.
fn ranges_overlap(left: u16, right: u16) -> bool {
    let left_end = left.saturating_add(7);
    let right_end = right.saturating_add(7);
    left <= right_end && right <= left_end
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

/// One message from a discovery transport.
pub(crate) enum DiscoveryCommand {
    Document(Box<RegistrationDoc>, Ingress),
    FileSet(Vec<RegistrationDoc>),
    FileError(String),
    K8sSet(Vec<RegistrationDoc>),
    K8sError(String),
    NatsKvSet(Vec<RegistrationDoc>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ingress {
    File,
    K8s,
    Nats,
    /// Durable JetStream KV registry entry; authoritative until deleted.
    NatsKv,
    /// Last accepted snapshot loaded at startup; the real transport refreshes
    /// or retires it on the normal TTL/grace schedule.
    Snapshot,
}

#[derive(Clone, Serialize)]
struct StatusMessage {
    schema: u32,
    kind: &'static str,
    symbol: String,
    registration_id: String,
    instance: String,
    state: SymbolState,
    history_ready: bool,
    ts_ms: u64,
}

/// A running discovery controller.
pub struct DiscoveryRuntime {
    state: Arc<DiscoveryState>,
    stop: watch::Sender<bool>,
    controller: tokio::task::JoinHandle<()>,
    file: Option<tokio::task::JoinHandle<()>>,
    k8s: Option<tokio::task::JoinHandle<()>>,
    nats: Option<tokio::task::JoinHandle<()>>,
    persist: Option<tokio::task::JoinHandle<()>>,
}

impl DiscoveryRuntime {
    pub fn state(&self) -> Arc<DiscoveryState> {
        self.state.clone()
    }

    /// Stops the transports and the reconcile loop. Dynamic feeds are owned by
    /// the [`SymbolAdmin`] and stopped separately.
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        if let Some(file) = self.file {
            let _ = file.await;
        }
        if let Some(k8s) = self.k8s {
            let _ = k8s.await;
        }
        if let Some(nats) = self.nats {
            let _ = nats.await;
        }
        if let Some(persist) = self.persist {
            let _ = persist.await;
        }
        let _ = self.controller.await;
    }
}

/// Starts the discovery controller. Returns `None` when discovery is disabled
/// or no transport is configured.
pub async fn start(
    config: DiscoveryConfig,
    admin: Arc<dyn SymbolAdmin>,
    instance: String,
    global_stop: watch::Receiver<bool>,
    task_health: Arc<TaskHealth>,
) -> io::Result<Option<DiscoveryRuntime>> {
    if !config.enabled {
        return Ok(None);
    }
    if !config.configured() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "discovery enabled but no --discovery-file, --discovery-k8s,              --discovery-nats-url or --discovery-nats-kv-bucket is configured",
        ));
    }
    if config.nats_kv_bucket.is_some() && (config.file.is_some() || config.k8s.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the NATS KV registry is authoritative; do not combine it with the file or Kubernetes registry",
        ));
    }
    let state = Arc::new(DiscoveryState::new(config.clone(), instance.clone()));
    let (command_tx, command_rx) = mpsc::channel::<DiscoveryCommand>(1_024);
    let (status_tx, status_rx) = mpsc::channel::<StatusMessage>(1_024);
    let (stop_tx, stop_rx) = watch::channel(false);

    let controller = tokio::spawn(run_controller(
        config.clone(),
        state.clone(),
        admin,
        command_rx,
        status_tx.clone(),
        stop_rx.clone(),
        task_health.clone(),
    ));

    // Preload the last accepted snapshot before the transports connect. The
    // snapshot is not authoritative: the file/K8s/NATS source refreshes it,
    // and the normal TTL/grace retires anything that is not re-announced.
    if let Some(path) = config.state_file.clone() {
        match tokio::fs::read(&path).await {
            Ok(bytes) => match serde_json::from_slice::<Vec<RegistrationDoc>>(&bytes) {
                Ok(docs) => {
                    for doc in docs {
                        if command_tx
                            .send(DiscoveryCommand::Document(Box::new(doc), Ingress::Snapshot))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                Err(error) => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "ignoring invalid discovery state snapshot"
                ),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "cannot read discovery state snapshot"
            ),
        }
    }

    let file = config.file.clone().map(|path| {
        let interval = Duration::from_millis(config.file_poll_ms.max(50));
        tokio::spawn(run_file(
            path,
            command_tx.clone(),
            stop_rx.clone(),
            state.clone(),
            interval,
        ))
    });

    let k8s = config.k8s.clone().map(|k8s| {
        tokio::spawn(crate::discovery_k8s::run(
            k8s,
            command_tx.clone(),
            stop_rx.clone(),
            state.clone(),
        ))
    });

    let nats = if let Some(bucket) = config.nats_kv_bucket.clone() {
        let url = config
            .nats_kv_url
            .clone()
            .or_else(|| config.nats_url.clone())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--discovery-nats-kv-bucket requires --discovery-nats-kv-url or --discovery-nats-url",
                )
            })?;
        Some(tokio::spawn(run_nats_kv(
            url,
            config.cell.clone(),
            bucket,
            config.nats_kv_replicas.max(1),
            command_tx.clone(),
            status_rx,
            stop_rx.clone(),
            state.clone(),
        )))
    } else {
        config.nats_url.clone().map(|url| {
            tokio::spawn(run_nats(
                url,
                config.cell.clone(),
                instance,
                command_tx.clone(),
                status_rx,
                stop_rx.clone(),
                state.clone(),
                Duration::from_millis(config.probe_ms.max(250)),
            ))
        })
    };

    let persist = config
        .state_file
        .clone()
        .map(|path| tokio::spawn(run_persist(path, state.clone(), stop_rx.clone())));

    // Bridge the service-wide stop signal into the discovery stop channel.
    {
        let mut global = global_stop;
        let stop = stop_tx.clone();
        tokio::spawn(async move {
            if *global.borrow() {
                let _ = stop.send(true);
                return;
            }
            let _ = global.changed().await;
            let _ = stop.send(true);
        });
    }

    Ok(Some(DiscoveryRuntime {
        state,
        stop: stop_tx,
        controller,
        file,
        k8s,
        nats,
        persist,
    }))
}

/// Persists the accepted registration set every second while it changes.
/// A restart can preload the last set before the transport reconnects.
async fn run_persist(path: PathBuf, state: Arc<DiscoveryState>, mut stop: watch::Receiver<bool>) {
    let mut last: Option<Vec<u8>> = None;
    loop {
        if *stop.borrow() {
            break;
        }
        let docs = state.documents();
        match serde_json::to_vec_pretty(&docs) {
            Ok(bytes) => {
                if last.as_deref() != Some(bytes.as_slice()) {
                    match write_atomic(&path, &bytes) {
                        Ok(()) => last = Some(bytes),
                        Err(error) => tracing::warn!(
                            path = %path.display(),
                            %error,
                            "cannot write discovery state snapshot"
                        ),
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "cannot encode discovery state snapshot"),
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(1_000)) => {}
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
        }
    }
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

async fn run_controller(
    config: DiscoveryConfig,
    state: Arc<DiscoveryState>,
    admin: Arc<dyn SymbolAdmin>,
    mut commands: mpsc::Receiver<DiscoveryCommand>,
    status_tx: mpsc::Sender<StatusMessage>,
    mut stop: watch::Receiver<bool>,
    task_health: Arc<TaskHealth>,
) {
    let _guard = task_health.guard("discovery");
    let mut file_ids: HashSet<String> = HashSet::new();
    let mut k8s_ids: HashSet<String> = HashSet::new();
    let mut nats_kv_ids: HashSet<String> = HashSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let ttl = Duration::from_millis(config.ttl_ms.max(100));
    let grace = Duration::from_millis(config.grace_ms.max(ttl.as_millis() as u64));
    // A full-set transport ends the bootstrap window as soon as its first
    // set is applied. Only announcement-only transports fall back to the 60 s
    // grace deadline: a slow or failed full-set list at startup must keep
    // bootstrap active so late initial symbols resume durable history instead
    // of recording a self-inflicted discovery gap.
    let bootstrap_deadline = (!config.has_full_set_transport())
        .then(|| tokio::time::Instant::now() + Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tick.tick() => {
                if bootstrap_deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
                    && admin.bootstrap_active()
                {
                    admin.bootstrap_complete();
                }
                retry_quarantined(
                    &config,
                    &state,
                    &admin,
                    &status_tx,
                    &mut file_ids,
                    &mut k8s_ids,
                    &mut nats_kv_ids,
                )
                .await;
                check_liveness(&state, &admin, ttl, grace, &status_tx).await;
            }
            command = commands.recv() => {
                let Some(command) = command else { break };
                match command {
                    DiscoveryCommand::Document(doc, ingress) => {
                        handle_document(&config, &state, &admin, *doc, ingress, &mut file_ids, &status_tx).await;
                    }
                    DiscoveryCommand::FileSet(docs) => {
                        reconcile_set(&config, &state, &admin, docs, Ingress::File, &mut file_ids, &status_tx).await;
                        admin.bootstrap_complete();
                    }
                    DiscoveryCommand::FileError(reason) => {
                        state.note_parse_error();
                        tracing::warn!(%reason, "discovery file could not be applied");
                    }
                    DiscoveryCommand::K8sSet(docs) => {
                        reconcile_set(&config, &state, &admin, docs, Ingress::K8s, &mut k8s_ids, &status_tx).await;
                        admin.bootstrap_complete();
                    }
                    DiscoveryCommand::K8sError(reason) => {
                        state.note_parse_error();
                        tracing::warn!(%reason, "Kubernetes registrations could not be listed");
                    }
                    DiscoveryCommand::NatsKvSet(docs) => {
                        reconcile_set(&config, &state, &admin, docs, Ingress::NatsKv, &mut nats_kv_ids, &status_tx).await;
                        admin.bootstrap_complete();
                    }
                }
            }
        }
    }
    state.set_connected(false);
}

fn persistent_ingress(ingress: Ingress) -> bool {
    matches!(ingress, Ingress::File | Ingress::K8s | Ingress::NatsKv)
}

async fn handle_document(
    config: &DiscoveryConfig,
    state: &Arc<DiscoveryState>,
    admin: &Arc<dyn SymbolAdmin>,
    doc: RegistrationDoc,
    ingress: Ingress,
    persistent_ids: &mut HashSet<String>,
    status_tx: &mpsc::Sender<StatusMessage>,
) {
    let kind = doc.kind;
    if kind == RegistrationKind::Retire {
        if state.live_matches(&doc) {
            let _ = admin.remove(doc.symbol.clone()).await;
            state.remove(&doc.symbol, "retired");
            publish_status(state, status_tx, &doc, SymbolState::Retired, false);
        } else {
            state.quarantine(&doc, ingress, "retire does not match a live registration");
        }
        return;
    }
    if let Err(reason) = state.validate(&doc) {
        state.quarantine(&doc, ingress, reason);
        return;
    }
    let symbol = doc.symbol.clone();
    let existing = state.symbol_state(&symbol);
    if let Some((_, meta)) = &existing
        && meta.registration_id == doc.registration_id
        && meta.generation == doc.generation
    {
        let unchanged = state
            .registration_doc(&symbol)
            .is_some_and(|previous| same_registration_identity(&previous, &doc));
        if !unchanged {
            state.quarantine(
                &doc,
                ingress,
                "identity/feed changes require retire + a new registration",
            );
            return;
        }
        // Heartbeat or duplicate register for the same live generation.
        state.refresh(&doc, kind == RegistrationKind::Heartbeat);
        state.clear_quarantine(&doc);
        if persistent_ingress(ingress) {
            state.mark_persistent(&symbol);
            persistent_ids.insert(doc.registration_id.clone());
        }
        return;
    }
    if state.retry_deferred(&doc.registration_id) {
        state.touch_quarantine(&doc, ingress);
        return;
    }
    let replacing = existing
        .as_ref()
        .is_some_and(|(_, meta)| meta.registration_id == doc.registration_id);
    if replacing {
        // A newer generation resets the sequence space. Drain the old source
        // before the new runtime appears so frames cannot interleave.
        let _ = admin.remove(symbol.clone()).await;
        state.remove(&symbol, "generation reset");
    }
    let live = state.live_count();
    if live >= config.max_symbols {
        state.quarantine(
            &doc,
            ingress,
            format!("discovered symbol limit {} reached", config.max_symbols),
        );
        return;
    }
    let Some(factory) = config.source_factory.clone() else {
        state.quarantine(&doc, ingress, "no discovery source factory configured");
        return;
    };
    let spec = doc.symbol_spec();
    let source = match factory.create(doc.clone()).await {
        Ok(source) => source,
        Err(error) => {
            state.quarantine_retryable(&doc, ingress, format!("source start failed: {error}"));
            return;
        }
    };
    if let Err(error) = admin.add(spec, source, RegistrationMeta::from(&doc)).await {
        state.quarantine_retryable(&doc, ingress, format!("feed start failed: {error}"));
        return;
    }
    // File/K8s/NATS-KV sets are authoritative and survive TTL; announcements
    // and the startup snapshot are refreshed or age out through liveness.
    let persistent = persistent_ingress(ingress);
    state.insert(doc.clone(), persistent);
    state.clear_quarantine(&doc);
    if persistent {
        persistent_ids.insert(doc.registration_id.clone());
    }
    publish_status(state, status_tx, &doc, SymbolState::Subscribed, false);
}

async fn reconcile_set(
    config: &DiscoveryConfig,
    state: &Arc<DiscoveryState>,
    admin: &Arc<dyn SymbolAdmin>,
    docs: Vec<RegistrationDoc>,
    ingress: Ingress,
    persistent_ids: &mut HashSet<String>,
    status_tx: &mpsc::Sender<StatusMessage>,
) {
    let desired: HashSet<String> = docs
        .iter()
        .filter(|doc| doc.kind != RegistrationKind::Retire)
        .map(|doc| doc.registration_id.clone())
        .collect();
    let removed: Vec<String> = persistent_ids.difference(&desired).cloned().collect();
    let mut seen = HashSet::new();
    for doc in docs {
        if doc.kind == RegistrationKind::Retire {
            if state.live_matches(&doc) {
                let _ = admin.remove(doc.symbol.clone()).await;
                state.remove(&doc.symbol, "retired");
                publish_status(state, status_tx, &doc, SymbolState::Retired, false);
            } else {
                state.quarantine(&doc, ingress, "retire does not match a live registration");
            }
            continue;
        }
        if !seen.insert(doc.registration_id.clone()) {
            state.quarantine(&doc, ingress, "duplicate registration in discovery set");
            continue;
        }
        handle_document(
            config,
            state,
            admin,
            doc,
            ingress,
            persistent_ids,
            status_tx,
        )
        .await;
    }
    for registration_id in removed {
        let symbols: Vec<String> = {
            let status = state.status_json();
            status["symbols"]
                .as_object()
                .map(|symbols| {
                    symbols
                        .iter()
                        .filter(|(_, value)| {
                            value["registration_id"].as_str() == Some(registration_id.as_str())
                        })
                        .map(|(symbol, _)| symbol.clone())
                        .collect()
                })
                .unwrap_or_default()
        };
        for symbol in symbols {
            let _ = admin.remove(symbol.clone()).await;
            state.remove(&symbol, "removed from discovery set");
        }
    }
    state.retain_quarantines(ingress, &desired);
    *persistent_ids = desired;
}

/// Retry quarantined feed-start failures whose exponential backoff elapsed.
/// Each retry reuses the normal document handler so validation, source
/// creation and history materialization stay identical to a fresh
/// registration.
async fn retry_quarantined(
    config: &DiscoveryConfig,
    state: &Arc<DiscoveryState>,
    admin: &Arc<dyn SymbolAdmin>,
    status_tx: &mpsc::Sender<StatusMessage>,
    file_ids: &mut HashSet<String>,
    k8s_ids: &mut HashSet<String>,
    nats_kv_ids: &mut HashSet<String>,
) {
    let due = state.take_due_retries(Instant::now());
    for (_, doc, ingress) in due {
        let mut local_ids = HashSet::new();
        let persistent_ids = match ingress {
            Ingress::File => &mut *file_ids,
            Ingress::K8s => &mut *k8s_ids,
            Ingress::NatsKv => &mut *nats_kv_ids,
            _ => &mut local_ids,
        };
        handle_document(
            config,
            state,
            admin,
            doc,
            ingress,
            persistent_ids,
            status_tx,
        )
        .await;
    }
}

async fn check_liveness(
    state: &Arc<DiscoveryState>,
    admin: &Arc<dyn SymbolAdmin>,
    ttl: Duration,
    grace: Duration,
    status_tx: &mpsc::Sender<StatusMessage>,
) {
    state.prune_retired();
    state.prune_expired_quarantines(ttl + grace);
    let (states, ready_symbols) = {
        let inner = state.inner.read().expect("discovery lock");
        let states: Vec<(String, RegistrationDoc, SymbolState, Instant, bool)> = inner
            .live
            .iter()
            .map(|(symbol, live)| {
                (
                    symbol.clone(),
                    live.doc.clone(),
                    live.state,
                    live.last_seen,
                    live.persistent,
                )
            })
            .collect();
        let ready: Vec<String> = inner
            .live
            .iter()
            .filter(|(_, live)| live.state == SymbolState::Subscribed)
            .map(|(symbol, _)| symbol.clone())
            .collect();
        (states, ready)
    };
    // Mirror sticky feed semantic violations into the discovery state before
    // computing ready transitions, so `/discovery/status`, `/ready`, metrics
    // and manager views all report the same quarantined symbol.
    for (symbol, doc, current, _, _) in &states {
        if *current == SymbolState::Retired {
            continue;
        }
        if let Some(reason) = admin.semantic_error(symbol)
            && state.mark_feed_quarantined(symbol, reason)
        {
            publish_status(state, status_tx, doc, SymbolState::Quarantined, false);
        }
    }
    for symbol in ready_symbols {
        let history_ready = admin.history_ready(&symbol).unwrap_or(true);
        if admin.is_ready(&symbol)
            && state.mark_ready(&symbol, history_ready)
            && let Some((_, doc, _, _, _)) =
                states.iter().find(|(name, _, _, _, _)| name == &symbol)
        {
            publish_status(state, status_tx, doc, SymbolState::Ready, history_ready);
        }
    }
    // A writer Lease can move after `ready` (loss, failover, a delayed
    // acquisition); keep the acknowledgement current so a supervisor gate
    // never enables a contract without a bar writer.
    for (symbol, doc, current, _, _) in &states {
        if !matches!(current, SymbolState::Subscribed | SymbolState::Ready) {
            continue;
        }
        if state.feed_quarantine_reason(symbol).is_some() {
            continue;
        }
        let history_ready = admin.history_ready(symbol).unwrap_or(true);
        if state.set_history_ready(symbol, history_ready) && *current == SymbolState::Ready {
            publish_status(state, status_tx, doc, SymbolState::Ready, history_ready);
        }
    }
    for (symbol, doc, current, last_seen, persistent) in states {
        if persistent || matches!(current, SymbolState::Retired) {
            continue;
        }
        let age = last_seen.elapsed();
        if age > ttl + grace {
            let _ = admin.remove(symbol.clone()).await;
            state.remove(&symbol, "heartbeat expired");
            publish_status(state, status_tx, &doc, SymbolState::Retired, false);
        } else if age > ttl
            && matches!(current, SymbolState::Subscribed | SymbolState::Ready)
            && state.mark_stale(&symbol)
        {
            publish_status(state, status_tx, &doc, SymbolState::Stale, false);
        }
    }
}

fn publish_status(
    state: &DiscoveryState,
    status_tx: &mpsc::Sender<StatusMessage>,
    doc: &RegistrationDoc,
    symbol_state: SymbolState,
    history_ready: bool,
) {
    let message = StatusMessage {
        schema: REGISTRATION_SCHEMA,
        kind: "status",
        symbol: doc.symbol.clone(),
        registration_id: doc.registration_id.clone(),
        instance: state.instance.clone(),
        state: symbol_state,
        history_ready,
        ts_ms: now_ms(),
    };
    let _ = status_tx.try_send(message);
}

/// Polls the watched registration file. A content change sends the complete
/// document set so the controller can diff registrations that disappeared.
async fn run_file(
    path: PathBuf,
    commands: mpsc::Sender<DiscoveryCommand>,
    mut stop: watch::Receiver<bool>,
    state: Arc<DiscoveryState>,
    interval: Duration,
) {
    let mut last_digest = None;
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    state.set_connected(true);
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = tick.tick() => {
                let bytes = match tokio::fs::read(&path).await {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "discovery file read failed");
                        continue;
                    }
                };
                if bytes.len() > MAX_REGISTRATION_BYTES * 16 {
                    state.note_parse_error();
                    tracing::warn!(path = %path.display(), len = bytes.len(), "discovery file is too large; keeping the last registration set");
                    continue;
                }
                let digest = digest_bytes(&bytes);
                if last_digest == Some(digest) {
                    continue;
                }
                last_digest = Some(digest);
                match parse_registration_file(&bytes) {
                    Ok(docs) => {
                        if commands.send(DiscoveryCommand::FileSet(docs)).await.is_err() {
                            break;
                        }
                    }
                    Err(reason) => {
                        state.note_parse_error();
                        let _ = commands
                            .send(DiscoveryCommand::FileError(reason))
                            .await;
                    }
                }
            }
        }
    }
}

fn parse_registration_file(bytes: &[u8]) -> Result<Vec<RegistrationDoc>, String> {
    if bytes.len() > MAX_REGISTRATION_BYTES * 16 {
        return Err("discovery file exceeds the registration size limit".to_string());
    }
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("discovery file is not valid JSON: {error}"))?;
    match value {
        serde_json::Value::Array(_) => serde_json::from_value(value)
            .map_err(|error| format!("discovery file entries are invalid: {error}")),
        serde_json::Value::Object(_) => serde_json::from_value(value)
            .map(|doc| vec![doc])
            .map_err(|error| format!("discovery document is invalid: {error}")),
        _ => Err("discovery file must be an object or an array of objects".to_string()),
    }
}

fn digest_bytes(bytes: &[u8]) -> u64 {
    // FNV-1a is sufficient to detect a rewritten registration file; this is a
    // change detector, not a security hash.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

async fn nats_kv_store(
    jetstream: &async_nats::jetstream::Context,
    bucket: &str,
    replicas: usize,
) -> Result<async_nats::jetstream::kv::Store, String> {
    match jetstream.get_key_value(bucket).await {
        Ok(store) => Ok(store),
        Err(get_error) => {
            let config = async_nats::jetstream::kv::Config {
                bucket: bucket.to_string(),
                description: "market-data discovery registry".to_string(),
                history: 1,
                max_value_size: MAX_REGISTRATION_BYTES as i32,
                storage: async_nats::jetstream::stream::StorageType::File,
                num_replicas: replicas.max(1),
                ..Default::default()
            };
            match jetstream.create_key_value(config).await {
                Ok(store) => Ok(store),
                Err(create_error) => match jetstream.get_key_value(bucket).await {
                    Ok(store) => Ok(store),
                    Err(_) => Err(format!(
                        "get bucket {bucket}: {get_error}; create: {create_error}"
                    )),
                },
            }
        }
    }
}

/// Watches the durable JetStream KV registration set.
///
/// The bucket is authoritative while this transport is configured. A reconnect
/// reloads every key and then watches from the stream revision captured before
/// the reload, so a delete during a short outage cannot leave a ghost symbol.
/// A full-set reconcile is coalesced for 100 ms, which keeps a 1,000-symbol
/// batch to one controller update instead of one update per key.
#[allow(clippy::too_many_arguments)]
async fn run_nats_kv(
    url: String,
    cell: String,
    bucket: String,
    replicas: usize,
    commands: mpsc::Sender<DiscoveryCommand>,
    mut status_rx: mpsc::Receiver<StatusMessage>,
    mut stop: watch::Receiver<bool>,
    state: Arc<DiscoveryState>,
) {
    let status_prefix = format!("md.discovery.{cell}.status");
    let key_prefix = format!("{cell}.");
    let mut backoff = Duration::from_secs(1);
    while !*stop.borrow() {
        let client = match async_nats::connect(url.as_str()).await {
            Ok(client) => client,
            Err(error) => {
                state.set_connected(false);
                tracing::warn!(%url, %error, "discovery NATS KV connect failed; retrying");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        state.set_connected(true);
        tracing::info!(%url, %bucket, %cell, "discovery NATS KV connected");
        let jetstream = async_nats::jetstream::new(client.clone());
        let store = match nats_kv_store(&jetstream, &bucket, replicas).await {
            Ok(store) => store,
            Err(error) => {
                state.set_connected(false);
                tracing::warn!(%url, %bucket, %error, "discovery NATS KV bucket unavailable; retrying");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        let revision = {
            let mut stream = store.stream.clone();
            stream
                .info()
                .await
                .map(|info| info.state.last_sequence)
                .unwrap_or(0)
        };
        let mut docs: BTreeMap<String, RegistrationDoc> = BTreeMap::new();
        let mut keys = match store.keys().await {
            Ok(keys) => keys,
            Err(error) => {
                state.set_connected(false);
                tracing::warn!(%bucket, %error, "discovery NATS KV key list failed; retrying");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        while let Some(key) = keys.next().await {
            let Ok(key) = key else {
                state.note_parse_error();
                continue;
            };
            if !key.starts_with(&key_prefix) {
                continue;
            }
            let Ok(Some(bytes)) = store.get(&key).await else {
                state.note_parse_error();
                continue;
            };
            match serde_json::from_slice::<RegistrationDoc>(&bytes) {
                Ok(doc) if doc.cell == cell => {
                    docs.insert(key, doc);
                }
                Ok(_) => {}
                Err(error) => {
                    state.note_parse_error();
                    tracing::warn!(%bucket, %key, %error, "discovery KV registration is invalid");
                }
            }
        }
        if commands
            .send(DiscoveryCommand::NatsKvSet(
                docs.values().cloned().collect(),
            ))
            .await
            .is_err()
        {
            return;
        }
        let mut watch = match store
            .watch_all_from_revision(revision.saturating_add(1))
            .await
        {
            Ok(watch) => watch,
            Err(error) => {
                state.set_connected(false);
                tracing::warn!(%bucket, %error, "discovery NATS KV watch failed; retrying");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
        };
        backoff = Duration::from_secs(1);
        let mut dirty = false;
        let mut flush = tokio::time::interval(Duration::from_millis(100));
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    state.set_connected(false);
                    return;
                }
                _ = flush.tick(), if dirty => {
                    dirty = false;
                    if commands
                        .send(DiscoveryCommand::NatsKvSet(docs.values().cloned().collect()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                status = status_rx.recv() => {
                    let Some(status) = status else { break };
                    let subject = format!("{status_prefix}.{}", status.symbol);
                    if let Err(error) = client
                        .publish(subject.clone(), serde_json::to_vec(&status).unwrap_or_default().into())
                        .await
                    {
                        tracing::warn!(%error, %subject, "discovery status publish failed");
                        break;
                    }
                }
                entry = watch.next() => {
                    match entry {
                        Some(Ok(entry)) => match entry.operation {
                            async_nats::jetstream::kv::Operation::Put => {
                                if !entry.key.starts_with(&key_prefix) {
                                    continue;
                                }
                                match serde_json::from_slice::<RegistrationDoc>(&entry.value) {
                                    Ok(doc) if doc.cell == cell => {
                                        docs.insert(entry.key, doc);
                                        dirty = true;
                                    }
                                    Ok(_) => {}
                                    Err(error) => {
                                        state.note_parse_error();
                                        tracing::warn!(%bucket, key = %entry.key, %error, "discovery KV registration is invalid");
                                    }
                                }
                            }
                            async_nats::jetstream::kv::Operation::Delete
                            | async_nats::jetstream::kv::Operation::Purge => {
                                if docs.remove(&entry.key).is_some() {
                                    dirty = true;
                                }
                            }
                        },
                        Some(Err(error)) => {
                            state.set_connected(false);
                            tracing::warn!(%bucket, %error, "discovery NATS KV watch ended; reconnecting");
                            break;
                        }
                        None => {
                            state.set_connected(false);
                            break;
                        }
                    }
                }
            }
        }
        state.set_connected(false);
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

/// Subscribes to `md.discovery.<cell>.announce`, asks announcers to republish
/// on a timer and publishes per-instance status acknowledgements.
#[allow(clippy::too_many_arguments)]
async fn run_nats(
    url: String,
    cell: String,
    instance: String,
    commands: mpsc::Sender<DiscoveryCommand>,
    mut status_rx: mpsc::Receiver<StatusMessage>,
    mut stop: watch::Receiver<bool>,
    state: Arc<DiscoveryState>,
    probe_interval: Duration,
) {
    let announce = format!("md.discovery.{cell}.announce");
    let probe = format!("md.discovery.{cell}.probe");
    let status_prefix = format!("md.discovery.{cell}.status");
    let mut backoff = Duration::from_secs(1);
    while !*stop.borrow() {
        match async_nats::connect(url.as_str()).await {
            Ok(client) => {
                state.set_connected(true);
                tracing::info!(%url, subject = %announce, "discovery NATS connected");
                match client.subscribe(announce.clone()).await {
                    Ok(mut subscription) => {
                        backoff = Duration::from_secs(1);
                        let mut probe_tick = tokio::time::interval(probe_interval);
                        probe_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
                        loop {
                            tokio::select! {
                                _ = stop.changed() => {
                                    state.set_connected(false);
                                    return;
                                }
                                _ = probe_tick.tick() => {
                                    let payload = json!({
                                        "schema": REGISTRATION_SCHEMA,
                                        "kind": "probe",
                                        "cell": cell,
                                        "instance": instance,
                                        "ts_ms": now_ms(),
                                    });
                                    if let Err(error) = client
                                        .publish(probe.clone(), payload.to_string().into())
                                        .await
                                    {
                                        tracing::warn!(%error, "discovery probe publish failed");
                                        break;
                                    }
                                }
                                status = status_rx.recv() => {
                                    let Some(status) = status else { break };
                                    let subject = format!("{status_prefix}.{}", status.symbol);
                                    if let Err(error) = client
                                        .publish(subject.clone(), serde_json::to_vec(&status).unwrap_or_default().into())
                                        .await
                                    {
                                        tracing::warn!(%error, %subject, "discovery status publish failed");
                                        break;
                                    }
                                }
                                message = subscription.next() => {
                                    match message {
                                        Some(message) => match serde_json::from_slice::<RegistrationDoc>(&message.payload) {
                                            Ok(doc) => {
                                                if commands
                                                    .send(DiscoveryCommand::Document(Box::new(doc), Ingress::Nats))
                                                    .await
                                                    .is_err()
                                                {
                                                    state.set_connected(false);
                                                    return;
                                                }
                                            }
                                            Err(error) => {
                                                state.note_parse_error();
                                                tracing::warn!(%error, "discovery announcement is invalid");
                                            }
                                        },
                                        None => break,
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "discovery NATS subscribe failed");
                    }
                }
            }
            Err(error) => {
                state.set_connected(false);
                tracing::warn!(%url, %error, "discovery NATS connect failed; retrying");
            }
        }
        state.set_connected(false);
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
    state.set_connected(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;

    struct MockAdmin {
        ready: AtomicBool,
        history: AtomicBool,
        removed: Arc<Mutex<Vec<String>>>,
        fail_adds: std::sync::atomic::AtomicUsize,
        add_calls: std::sync::atomic::AtomicUsize,
        semantic: Mutex<Option<String>>,
    }

    impl Default for MockAdmin {
        fn default() -> Self {
            Self {
                ready: AtomicBool::new(false),
                history: AtomicBool::new(true),
                removed: Arc::new(Mutex::new(Vec::new())),
                fail_adds: std::sync::atomic::AtomicUsize::new(0),
                add_calls: std::sync::atomic::AtomicUsize::new(0),
                semantic: Mutex::new(None),
            }
        }
    }

    impl SymbolAdmin for MockAdmin {
        fn add(
            &self,
            _spec: SymbolSpec,
            _source: DiscoveredSource,
            _meta: RegistrationMeta,
        ) -> BoxFuture<'static, io::Result<()>> {
            self.add_calls.fetch_add(1, Ordering::AcqRel);
            let remaining = self.fail_adds.load(Ordering::Acquire);
            if remaining > 0 {
                self.fail_adds.fetch_sub(1, Ordering::AcqRel);
                return Box::pin(async { Err(io::Error::other("TDengine unavailable")) });
            }
            Box::pin(async { Ok(()) })
        }

        fn remove(&self, symbol: String) -> BoxFuture<'static, io::Result<()>> {
            let removed = self.removed.clone();
            Box::pin(async move {
                removed.lock().expect("removed lock").push(symbol);
                Ok(())
            })
        }

        fn is_ready(&self, _symbol: &str) -> bool {
            self.ready.load(Ordering::Acquire)
        }

        fn history_ready(&self, _symbol: &str) -> Option<bool> {
            Some(self.history.load(Ordering::Acquire))
        }

        fn semantic_error(&self, _symbol: &str) -> Option<String> {
            self.semantic.lock().expect("semantic lock").clone()
        }
    }

    struct MockFactory;

    impl DiscoverySourceFactory for MockFactory {
        fn create(
            &self,
            _doc: RegistrationDoc,
        ) -> BoxFuture<'static, io::Result<DiscoveredSource>> {
            Box::pin(async {
                let (_tx, frames) = crate::channel_source(1);
                Ok(DiscoveredSource {
                    frames,
                    requester: None,
                })
            })
        }
    }

    fn doc() -> RegistrationDoc {
        RegistrationDoc {
            schema: REGISTRATION_SCHEMA,
            kind: RegistrationKind::Register,
            registration_id: "me-btcusdt-261225-100000-c".to_string(),
            generation: 1,
            cell: "match-eu-1".to_string(),
            family: "btcusdt-261225".to_string(),
            product: Product::Option,
            symbol: "btcusdt-261225-100000-c".to_string(),
            symbol_id: 101,
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            target_id: Some("btcusdt-261225-100000-c".to_string()),
            contract_id: Some(185200908),
            market_data_symbol: Some("btcusdt-261225-100000-c".to_string()),
            api_symbol: Some("BTC-261225-100000-C".to_string()),
            price_decimals: Some(2),
            price_tick: Some("0.01".to_string()),
            quantity_decimals: Some(1),
            quantity_step: Some("0.1".to_string()),
            quote_decimals: Some(6),
            feed: FeedRegistration {
                transport: FeedTransport::Nats,
                subject_prefix: Some("md.match-eu-1.btc".to_string()),
                stream_base: 2011,
                channel: None,
                wire_version: wire::VERSION,
                snapshot_every_ms: Some(1_000),
            },
            engine: None,
            contract: Some(ContractRegistration {
                underlying: "BTC".to_string(),
                expiry_ts: 1_798_761_600_000,
                strike: Some("100000".to_string()),
                right: Some("call".to_string()),
                multiplier: Some("1".to_string()),
                settlement_style: Some("cash".to_string()),
                phase: "trading".to_string(),
                chain_revision: 7,
            }),
            heartbeat_ms: 1_000,
            started_at_ms: 0,
        }
    }

    fn config() -> DiscoveryConfig {
        DiscoveryConfig {
            enabled: true,
            cell: "match-eu-1".to_string(),
            ..DiscoveryConfig::default()
        }
    }

    fn validate(doc: &RegistrationDoc) -> Result<(), String> {
        validate_registration(&config(), doc, &HashMap::new(), &HashMap::new())
    }

    #[test]
    fn a_valid_option_registration_is_accepted() {
        validate(&doc()).unwrap();
    }

    #[test]
    fn registration_metadata_changes_are_detected() {
        let first = doc();
        let mut second = doc();
        assert!(same_registration_identity(&first, &second));
        second.feed.stream_base += 1;
        assert!(!same_registration_identity(&first, &second));

        // Phase/revision are mutable lifecycle status on the same generation;
        // a ledger close-only/settling transition re-announces them without a
        // retire or feed restart.
        let mut lifecycle = doc();
        lifecycle.contract.as_mut().unwrap().phase = "close_only".to_string();
        lifecycle.contract.as_mut().unwrap().chain_revision = 12;
        assert!(same_registration_identity(&first, &lifecycle));

        let mut terms = doc();
        terms.contract.as_mut().unwrap().strike = Some("101000".to_string());
        assert!(!same_registration_identity(&first, &terms));

        // Display precision is additive metadata and can be filled in on a
        // same-generation refresh without a retire/register.
        let mut precision = doc();
        precision.price_decimals = Some(5);
        precision.price_tick = Some("0.00001".to_string());
        precision.quantity_decimals = Some(2);
        precision.quantity_step = Some("0.01".to_string());
        assert!(same_registration_identity(&first, &precision));
    }

    #[test]
    fn registration_precision_metadata_is_validated() {
        let mut bad = doc();
        bad.price_decimals = Some(19);
        assert!(validate(&bad).unwrap_err().contains("price_decimals"));

        let mut bad = doc();
        bad.price_tick = Some("0".to_string());
        assert!(validate(&bad).unwrap_err().contains("price_tick"));

        let mut bad = doc();
        bad.price_tick = Some("not-a-tick".to_string());
        assert!(validate(&bad).unwrap_err().contains("price_tick"));

        let mut bad = doc();
        bad.quantity_decimals = Some(19);
        assert!(validate(&bad).unwrap_err().contains("quantity_decimals"));

        let mut bad = doc();
        bad.quantity_step = Some("0".to_string());
        assert!(validate(&bad).unwrap_err().contains("quantity_step"));

        let mut bad = doc();
        bad.quantity_step = Some("not-a-step".to_string());
        assert!(validate(&bad).unwrap_err().contains("quantity_step"));

        let mut bad = doc();
        bad.quote_decimals = Some(19);
        assert!(validate(&bad).unwrap_err().contains("quote_decimals"));

        let mut good = doc();
        good.price_decimals = Some(5);
        good.price_tick = Some("0.00001".to_string());
        good.quantity_decimals = Some(2);
        good.quantity_step = Some("0.01".to_string());
        validate(&good).unwrap();
        let meta = RegistrationMeta::from(&good);
        assert_eq!(meta.price_decimals, Some(5));
        assert_eq!(meta.price_tick.as_deref(), Some("0.00001"));
        assert_eq!(meta.quantity_decimals, Some(2));
        assert_eq!(meta.quantity_step.as_deref(), Some("0.01"));
        assert_eq!(meta.target_id.as_deref(), Some("btcusdt-261225-100000-c"));
        assert_eq!(meta.contract_id, Some(185200908));
        assert_eq!(
            meta.market_data_symbol.as_deref(),
            Some("btcusdt-261225-100000-c")
        );
        assert_eq!(meta.api_symbol.as_deref(), Some("BTC-261225-100000-C"));
        assert_eq!(meta.quote_decimals, Some(6));

        // Feed identity fields are additive metadata like precision: a
        // heartbeat can fill them on the same generation without a restart.
        let mut identity = doc();
        identity.target_id = Some("new-target".to_string());
        identity.contract_id = Some(999);
        identity.api_symbol = Some("BTC-261225-100000-C".to_string());
        assert!(same_registration_identity(&good, &identity));
        assert_eq!(identity.target_id.as_deref(), Some("new-target"));
    }

    #[test]
    fn status_json_carries_canonical_feed_identity() {
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let status = state.status_json();
        let entry = &status["symbols"]["btcusdt-261225-100000-c"];
        assert_eq!(entry["target_id"], "btcusdt-261225-100000-c");
        assert_eq!(entry["contract_id"], 185200908);
        assert_eq!(entry["market_data_symbol"], "btcusdt-261225-100000-c");
        assert_eq!(entry["api_symbol"], "BTC-261225-100000-C");
        assert_eq!(entry["quote_decimals"], 6);
    }

    #[test]
    fn invalid_documents_are_rejected_with_specific_reasons() {
        let mut bad = doc();
        bad.schema = 2;
        assert!(validate(&bad).unwrap_err().contains("schema"));

        let mut bad = doc();
        bad.cell = "other".to_string();
        assert!(validate(&bad).unwrap_err().contains("cell"));

        let mut bad = doc();
        bad.symbol = "BTC/USDT".to_string();
        assert!(validate(&bad).unwrap_err().contains("symbol"));

        let mut bad = doc();
        bad.symbol_id = 0;
        assert!(validate(&bad).unwrap_err().contains("symbol_id"));

        let mut bad = doc();
        bad.feed.wire_version = wire::VERSION.saturating_add(1);
        assert!(validate(&bad).unwrap_err().contains("wire version"));

        let mut bad = doc();
        bad.feed.subject_prefix = Some("md.*".to_string());
        assert!(validate(&bad).unwrap_err().contains("subject prefix"));

        let mut bad = doc();
        bad.contract = None;
        assert!(validate(&bad).unwrap_err().contains("contract"));
    }

    #[test]
    fn duplicate_identity_and_sanitized_collisions_are_rejected() {
        let mut live = HashMap::new();
        live.insert(
            "btc-usdt".to_string(),
            LiveRegistration {
                doc: {
                    let mut existing = doc();
                    existing.symbol = "btc-usdt".to_string();
                    existing.registration_id = "spot-btc-usdt".to_string();
                    existing.symbol_id = 7;
                    existing.product = Product::Spot;
                    existing.contract = None;
                    existing.feed.subject_prefix = Some("md.match-eu-1.spot".to_string());
                    existing
                },
                state: SymbolState::Ready,
                last_seen: Instant::now(),
                last_seen_ms: now_ms(),
                persistent: false,
                history_ready: false,
                ready_at_ms: None,
            },
        );
        let mut collision = doc();
        collision.symbol = "btc_usdt".to_string();
        collision.symbol_id = 8;
        collision.registration_id = "other".to_string();
        let error =
            validate_registration(&config(), &collision, &live, &HashMap::new()).unwrap_err();
        assert!(error.contains("sanitization"), "{error}");

        let mut same_id = doc();
        same_id.symbol = "other".to_string();
        same_id.symbol_id = 7;
        same_id.registration_id = "third".to_string();
        let error = validate_registration(&config(), &same_id, &live, &HashMap::new()).unwrap_err();
        assert!(error.contains("symbol_id"), "{error}");
    }

    #[test]
    fn stream_ranges_must_not_overlap_on_one_prefix() {
        let mut live = HashMap::new();
        live.insert(
            "first".to_string(),
            LiveRegistration {
                doc: {
                    let mut existing = doc();
                    existing.symbol = "first".to_string();
                    existing.registration_id = "first-registration".to_string();
                    existing.symbol_id = 11;
                    existing.feed.stream_base = 2011;
                    existing.contract = None;
                    existing
                },
                state: SymbolState::Ready,
                last_seen: Instant::now(),
                last_seen_ms: now_ms(),
                persistent: false,
                history_ready: false,
                ready_at_ms: None,
            },
        );
        let mut other = doc();
        other.symbol = "second".to_string();
        other.symbol_id = 12;
        other.registration_id = "second-registration".to_string();
        other.feed.stream_base = 2015;
        let error = validate_registration(&config(), &other, &live, &HashMap::new()).unwrap_err();
        assert!(error.contains("overlap"), "{error}");

        other.feed.stream_base = 2021;
        validate_registration(&config(), &other, &live, &HashMap::new()).unwrap();
    }

    #[test]
    fn file_supports_a_single_document_and_an_array() {
        let single = serde_json::to_vec(&doc()).unwrap();
        assert_eq!(1, parse_registration_file(&single).unwrap().len());
        let array = serde_json::to_vec(&vec![doc()]).unwrap();
        assert_eq!(1, parse_registration_file(&array).unwrap().len());
        assert!(parse_registration_file(b"{").is_err());
        assert!(parse_registration_file(b"42").is_err());
    }

    #[test]
    fn retired_identity_may_return_but_cannot_be_rebound() {
        let mut retired = HashMap::new();
        retired.insert(
            "old".to_string(),
            RetiredRecord {
                registration_id: "retired-registration".to_string(),
                generation: 1,
                retired_ms: now_ms(),
                reason: "retired".to_string(),
            },
        );
        let mut returning = doc();
        returning.symbol = "old".to_string();
        returning.registration_id = "retired-registration".to_string();
        // Same identity may re-register after a stale/retire transition.
        validate_registration(&config(), &returning, &HashMap::new(), &retired).unwrap();

        let mut rebind = doc();
        rebind.symbol = "old".to_string();
        rebind.registration_id = "different-registration".to_string();
        let error =
            validate_registration(&config(), &rebind, &HashMap::new(), &retired).unwrap_err();
        assert!(error.contains("retired"), "{error}");
    }

    #[tokio::test]
    async fn liveness_marks_stale_then_retires_after_grace() {
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let mock = Arc::new(MockAdmin::default());
        let admin: Arc<dyn SymbolAdmin> = mock.clone();
        let (status_tx, _status_rx) = mpsc::channel(16);

        {
            let mut inner = state.inner.write().expect("discovery lock");
            let live = inner.live.get_mut("btcusdt-261225-100000-c").unwrap();
            live.last_seen = Instant::now() - Duration::from_millis(250);
        }
        check_liveness(
            &state,
            &admin,
            Duration::from_millis(200),
            Duration::from_millis(200),
            &status_tx,
        )
        .await;
        assert_eq!(
            SymbolState::Stale,
            state
                .symbol_state("btcusdt-261225-100000-c")
                .expect("live")
                .0
        );

        {
            let mut inner = state.inner.write().expect("discovery lock");
            let live = inner.live.get_mut("btcusdt-261225-100000-c").unwrap();
            live.last_seen = Instant::now() - Duration::from_millis(900);
        }
        check_liveness(
            &state,
            &admin,
            Duration::from_millis(200),
            Duration::from_millis(200),
            &status_tx,
        )
        .await;
        assert!(state.symbol_state("btcusdt-261225-100000-c").is_none());
        assert_eq!(
            vec!["btcusdt-261225-100000-c".to_string()],
            mock.removed.lock().expect("removed").clone()
        );
        assert!(
            state
                .status_json()
                .get("retired")
                .and_then(|retired| retired.get("btcusdt-261225-100000-c"))
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_same_generation_phase_change_updates_the_live_document() {
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let mock = Arc::new(MockAdmin::default());
        let admin: Arc<dyn SymbolAdmin> = mock;
        let (status_tx, _status_rx) = mpsc::channel(16);
        let mut update = doc();
        update.contract.as_mut().unwrap().phase = "close_only".to_string();
        update.contract.as_mut().unwrap().chain_revision = 12;
        let mut persistent = HashSet::new();
        handle_document(
            &config(),
            &state,
            &admin,
            update,
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;

        let (_, meta) = state
            .symbol_state("btcusdt-261225-100000-c")
            .expect("live registration");
        let contract = meta.contract.expect("contract metadata");
        assert_eq!("close_only", contract.phase);
        assert_eq!(12, contract.chain_revision);
        let status = state.status_json();
        assert_eq!(
            "close_only",
            status["symbols"]["btcusdt-261225-100000-c"]["contract"]["phase"]
        );
        assert_eq!(
            12,
            status["symbols"]["btcusdt-261225-100000-c"]["contract"]["chain_revision"]
        );
        assert_eq!(1, status["groups"]["btcusdt-261225"]["contracts"]);
        assert_eq!(12, status["groups"]["btcusdt-261225"]["chain_revision"]);
    }

    #[tokio::test]
    async fn stale_revisions_cannot_regress_the_live_phase() {
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let mock = Arc::new(MockAdmin::default());
        let admin: Arc<dyn SymbolAdmin> = mock;
        let (status_tx, _status_rx) = mpsc::channel(16);
        let mut persistent = HashSet::new();
        fn send(phase: &str, revision: u64) -> RegistrationDoc {
            let mut update = doc();
            update.contract.as_mut().unwrap().phase = phase.to_string();
            update.contract.as_mut().unwrap().chain_revision = revision;
            update
        }

        let update = send("close_only", 12);
        handle_document(
            &config(),
            &state,
            &admin,
            update,
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        let current = state.symbol_state("btcusdt-261225-100000-c").unwrap().1;
        assert_eq!("close_only", current.contract.as_ref().unwrap().phase);

        // Same revision: a phase regression is ignored.
        let update = send("trading", 12);
        handle_document(
            &config(),
            &state,
            &admin,
            update,
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        let current = state.symbol_state("btcusdt-261225-100000-c").unwrap().1;
        assert_eq!("close_only", current.contract.as_ref().unwrap().phase);

        // A lower revision cannot move it either.
        let update = send("trading", 11);
        handle_document(
            &config(),
            &state,
            &admin,
            update,
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        let current = state.symbol_state("btcusdt-261225-100000-c").unwrap().1;
        assert_eq!("close_only", current.contract.as_ref().unwrap().phase);
        assert_eq!(12, current.contract.unwrap().chain_revision);

        // A newer family revision is authoritative even with a less severe
        // phase (a fresh projection after re-list/recovery).
        let update = send("trading", 13);
        handle_document(
            &config(),
            &state,
            &admin,
            update,
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        let current = state.symbol_state("btcusdt-261225-100000-c").unwrap().1;
        assert_eq!("trading", current.contract.as_ref().unwrap().phase);
        assert_eq!(13, current.contract.unwrap().chain_revision);
    }

    #[tokio::test]
    async fn ready_refreshes_the_history_writer_acknowledgement() {
        let admin = Arc::new(MockAdmin::default());
        admin.ready.store(true, Ordering::Release);
        admin.history.store(false, Ordering::Release);
        let admin_ref: Arc<dyn SymbolAdmin> = admin.clone();
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let (status_tx, _status_rx) = mpsc::channel(16);

        check_liveness(
            &state,
            &admin_ref,
            Duration::from_secs(3),
            Duration::from_secs(30),
            &status_tx,
        )
        .await;
        let (symbol_state, _) = state.symbol_state("btcusdt-261225-100000-c").expect("live");
        assert_eq!(SymbolState::Ready, symbol_state);
        assert_eq!(Some(false), state.history_ready("btcusdt-261225-100000-c"));

        admin.history.store(true, Ordering::Release);
        check_liveness(
            &state,
            &admin_ref,
            Duration::from_secs(3),
            Duration::from_secs(30),
            &status_tx,
        )
        .await;
        assert_eq!(Some(true), state.history_ready("btcusdt-261225-100000-c"));
    }
    #[tokio::test]
    async fn transient_feed_start_failure_retries_and_recovers() {
        let admin = Arc::new(MockAdmin::default());
        admin.fail_adds.store(1, Ordering::Release);
        let admin_ref: Arc<dyn SymbolAdmin> = admin.clone();
        let config = DiscoveryConfig {
            source_factory: Some(Arc::new(MockFactory)),
            retry_ms: 20,
            retry_max_ms: 80,
            ..config()
        };
        let state = Arc::new(DiscoveryState::new(config.clone(), "test".to_string()));
        let (status_tx, _status_rx) = mpsc::channel(16);

        let mut persistent = HashSet::new();
        handle_document(
            &config,
            &state,
            &admin_ref,
            doc(),
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        let status = state.status_json();
        assert_eq!(1, status["quarantined_count"]);
        let record = &status["quarantined"][0];
        assert_eq!("btcusdt-261225-100000-c", record["symbol"]);
        assert_eq!(true, record["retryable"]);
        assert_eq!(1, record["attempts"]);
        assert!(record["next_retry_ms"].is_u64());
        assert!(
            record["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("feed start failed: TDengine unavailable"))
        );
        assert_eq!(1, admin.add_calls.load(Ordering::Acquire));

        // A reconcile pass before the backoff deadline must not hammer the
        // failing dependency again.
        handle_document(
            &config,
            &state,
            &admin_ref,
            doc(),
            Ingress::File,
            &mut persistent,
            &status_tx,
        )
        .await;
        assert_eq!(1, admin.add_calls.load(Ordering::Acquire));

        tokio::time::sleep(Duration::from_millis(35)).await;
        let mut file_ids = HashSet::new();
        let mut k8s_ids = HashSet::new();
        let mut nats_kv_ids = HashSet::new();
        retry_quarantined(
            &config,
            &state,
            &admin_ref,
            &status_tx,
            &mut file_ids,
            &mut k8s_ids,
            &mut nats_kv_ids,
        )
        .await;
        assert!(k8s_ids.is_empty() && nats_kv_ids.is_empty());
        assert!(file_ids.contains("me-btcusdt-261225-100000-c"));
        assert_eq!(2, admin.add_calls.load(Ordering::Acquire));
        assert_eq!(0, state.quarantine_count());
        assert!(state.symbol_state("btcusdt-261225-100000-c").is_some());
        assert_eq!(1, state.quarantine_recovered_total());
        let status = state.status_json();
        assert_eq!(0, status["quarantined_count"]);
        assert_eq!(1, status["counters"]["retry_attempts_total"]);
        assert_eq!(1, status["counters"]["quarantine_recovered_total"]);
        assert_eq!(
            false,
            status["symbols"]["btcusdt-261225-100000-c"]["quarantined"]
        );
    }

    #[test]
    fn full_set_transports_keep_bootstrap_open_until_first_set() {
        let config = DiscoveryConfig::default();
        assert!(!config.has_full_set_transport());
        let k8s_config = DiscoveryConfig {
            k8s: Some(K8sDiscoveryConfig::in_cluster()),
            ..DiscoveryConfig::default()
        };
        assert!(k8s_config.has_full_set_transport());
        let file_config = DiscoveryConfig {
            file: Some(std::path::PathBuf::from("/tmp/registrations.json")),
            ..DiscoveryConfig::default()
        };
        assert!(file_config.has_full_set_transport());
        let nats_config = DiscoveryConfig {
            nats_kv_bucket: Some("registry".to_string()),
            ..DiscoveryConfig::default()
        };
        assert!(nats_config.has_full_set_transport());
    }

    #[tokio::test]
    async fn feed_semantic_quarantine_is_visible_in_discovery_status_and_metrics() {
        let admin = Arc::new(MockAdmin::default());
        admin.ready.store(true, Ordering::Release);
        *admin.semantic.lock().expect("semantic lock") = Some("unmapped symbol_id 9".to_string());
        let admin_ref: Arc<dyn SymbolAdmin> = admin;
        let state = Arc::new(DiscoveryState::new(config(), "test".to_string()));
        state.insert(doc(), false);
        let (status_tx, _status_rx) = mpsc::channel(16);

        check_liveness(
            &state,
            &admin_ref,
            Duration::from_secs(3),
            Duration::from_secs(30),
            &status_tx,
        )
        .await;
        assert_eq!(
            SymbolState::Quarantined,
            state
                .symbol_state("btcusdt-261225-100000-c")
                .expect("live")
                .0
        );
        let status = state.status_json();
        let entry = &status["symbols"]["btcusdt-261225-100000-c"];
        assert_eq!("quarantined", entry["state"]);
        assert_eq!(false, entry["ready"]);
        assert_eq!(true, entry["quarantined"]);
        assert_eq!("unmapped symbol_id 9", entry["quarantine_reason"]);
        let metrics = state.metrics_json();
        assert_eq!(1, metrics["states"]["quarantined"]);
        assert_eq!(1, metrics["feed_quarantined"]);

        state.remove("btcusdt-261225-100000-c", "restart");
        state.insert(doc(), false);
        assert_eq!(
            None,
            state.feed_quarantine_reason("btcusdt-261225-100000-c")
        );
        assert_eq!(
            SymbolState::Subscribed,
            state
                .symbol_state("btcusdt-261225-100000-c")
                .expect("live")
                .0
        );
    }

    #[test]
    fn retired_tombstones_expire_and_stay_bounded() {
        let state = DiscoveryState::new(config(), "test".to_string());
        let now = now_ms();
        let ttl_ms = RETIRED_TOMBSTONE_TTL_MS.as_millis() as u64;
        {
            let mut inner = state.inner.write().expect("discovery lock");
            inner.retired.insert(
                "expired".to_string(),
                RetiredRecord {
                    registration_id: "expired-id".to_string(),
                    generation: 1,
                    retired_ms: now.saturating_sub(ttl_ms + 1),
                    reason: "test".to_string(),
                },
            );
            inner.retired.insert(
                "fresh".to_string(),
                RetiredRecord {
                    registration_id: "fresh-id".to_string(),
                    generation: 1,
                    retired_ms: now,
                    reason: "test".to_string(),
                },
            );
        }
        let status = state.status_json();
        assert!(status["retired"].get("expired").is_none());
        assert!(status["retired"].get("fresh").is_some());
        state.prune_retired();
        assert!(
            !state
                .inner
                .read()
                .expect("discovery lock")
                .retired
                .contains_key("expired")
        );

        {
            let mut inner = state.inner.write().expect("discovery lock");
            inner.retired.clear();
            for index in 0..(MAX_RETIRED_RECORDS + 8) {
                inner.retired.insert(
                    format!("retired-{index:04}"),
                    RetiredRecord {
                        registration_id: format!("registration-{index}"),
                        generation: 1,
                        retired_ms: now,
                        reason: "test".to_string(),
                    },
                );
            }
            prune_retired(&mut inner);
            assert_eq!(MAX_RETIRED_RECORDS, inner.retired.len());
            assert!(inner.retired.contains_key("retired-1031"));
        }
    }
}
