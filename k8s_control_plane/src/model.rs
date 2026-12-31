//! CRD-shaped data model.
//!
//! Field names follow the JSON/YAML contract in `docs/KUBERNETES_CONTROL_PLANE.md` §6
//! (camelCase). The manager is the writer of desired state; the operator writes status.
//! Everything here is plain data so it can be persisted as JSON, validated, and rendered.

use serde::de::{self, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Shared enums and small types
// ---------------------------------------------------------------------------

/// Asset class carried by a symbol's base/quote metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    Fiat,
    Stablecoin,
    Crypto,
    Equity,
    Etf,
    #[default]
    Unknown,
}

impl AssetClass {
    /// Brokerage-style assets are billed in the quote currency.
    pub fn is_equity_like(self) -> bool {
        matches!(self, Self::Equity | Self::Etf)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fiat => "fiat",
            Self::Stablecoin => "stablecoin",
            Self::Crypto => "crypto",
            Self::Equity => "equity",
            Self::Etf => "etf",
            Self::Unknown => "unknown",
        }
    }
}

/// Which asset a fill fee is charged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FeeAssetPolicy {
    /// Buyer pays in the received base, seller in the received quote.
    #[default]
    Received,
    /// Both sides pay in the quote asset.
    Quote,
    /// Both sides pay in the base asset.
    Base,
}

impl FeeAssetPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Quote => "quote",
            Self::Base => "base",
        }
    }
}

/// Self-trade prevention mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StpMode {
    #[default]
    Off,
    CancelResting,
    CancelAggressor,
    CancelBoth,
}

impl StpMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CancelResting => "cancel_resting",
            Self::CancelAggressor => "cancel_aggressor",
            Self::CancelBoth => "cancel_both",
        }
    }
}

/// Base or quote asset identity and precision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetId {
    pub code: String,
    pub class: AssetClass,
    pub decimals: u8,
}

/// Node-local status phase. Kept deliberately small; conditions carry the detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum Phase {
    #[default]
    Pending,
    Bootstrapped,
    Ready,
    /// A planned one-pod-at-a-time rollout is replacing pods while the shard stays quorate.
    Progressing,
    Degraded,
    Failed,
    Running,
    Succeeded,
    Cancelled,
    /// An empty shard reservation: capacity is allocated, but no SymbolDeployment is bound.
    Reserved,
    /// The deployment has been shut down; its data and slot are retained.
    Disabled,
    /// An option expiry/series is listed but has not reached its trading window.
    Listed,
    /// The option contract accepts new risk.
    Trading,
    /// The option contract accepts cancels and reductions only.
    CloseOnly,
    /// The last trade time passed; settlement is pending.
    Expired,
    /// Expiry reached; the settlement worker is running.
    Settling,
    /// The expiry settlement record is final.
    Settled,
    /// The contract has been delisted after settlement.
    Delisted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Condition {
    pub fn true_(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            status: "True".to_string(),
            reason: None,
            message: None,
        }
    }

    pub fn false_(kind: &str, reason: &str) -> Self {
        Self {
            kind: kind.to_string(),
            status: "False".to_string(),
            reason: Some(reason.to_string()),
            message: None,
        }
    }
}

/// Container/pod resource quantities as Kubernetes strings (`250m`, `512Mi`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResourceList {
    #[serde(default)]
    pub cpu: String,
    #[serde(default)]
    pub memory: String,
}

impl ResourceList {
    pub fn new(cpu: &str, memory: &str) -> Self {
        Self {
            cpu: cpu.to_string(),
            memory: memory.to_string(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.cpu.is_empty() && self.memory.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    #[serde(default)]
    pub requests: ResourceList,
    #[serde(default)]
    pub limits: ResourceList,
}

impl Resources {
    pub fn new(cpu_request: &str, mem_request: &str, cpu_limit: &str, mem_limit: &str) -> Self {
        Self {
            requests: ResourceList::new(cpu_request, mem_request),
            limits: ResourceList::new(cpu_limit, mem_limit),
        }
    }
}

// ---------------------------------------------------------------------------
// TradingSymbol
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingSymbol {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: TradingSymbolSpec,
    #[serde(default)]
    pub status: TradingSymbolStatus,
}

impl TradingSymbolSpec {
    /// Engine-visible configuration only; market hours are enforced upstream
    /// by the order system.
    pub fn engine_config(&self) -> Self {
        let mut spec = self.clone();
        spec.market_hours = None;
        spec
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingSymbolSpec {
    pub symbol_id: u32,
    pub base: AssetId,
    pub quote: AssetId,
    pub price_decimals: u8,
    /// Minimum price increment, e.g. `"0.00001"`.
    pub price_tick: String,
    /// Minimum base quantity increment, e.g. `"0.01"`.
    pub base_lot: String,
    #[serde(default)]
    pub fee_asset_policy: FeeAssetPolicy,
    #[serde(default)]
    pub stp: StpMode,
    #[serde(default)]
    pub owner: String,
    #[serde(default = "default_generation")]
    pub generation: u32,
    /// Optional exchange calendar and regular-session hours. Equity/ETF spot
    /// symbols use this to close outside market hours; the order system owns
    /// the admission gate and the engine never reads a clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_hours: Option<MarketHoursSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketHoursSpec {
    /// Session timezone. `UTC`/`Etc/UTC` and `America/New_York`/`US/Eastern`
    /// are supported.
    #[serde(default = "default_market_timezone")]
    pub timezone: String,
    /// Trading weekdays (`Mon`..`Sun`).
    #[serde(default = "default_market_weekdays")]
    pub weekdays: Vec<String>,
    /// Regular-session open in local time (`HH:MM`).
    #[serde(default = "default_market_open_time")]
    pub open_time: String,
    /// Regular-session close in local time (`HH:MM`; `24:00` allowed).
    #[serde(default = "default_market_close_time")]
    pub close_time: String,
    /// Full-day market holidays as local `YYYY-MM-DD` dates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holidays: Vec<String>,
    /// Early-close dates as local `YYYY-MM-DD` plus the local close time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub early_closes: Vec<MarketEarlyClose>,
}

fn default_market_timezone() -> String {
    "UTC".to_string()
}

fn default_market_weekdays() -> Vec<String> {
    ["Mon", "Tue", "Wed", "Thu", "Fri"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn default_market_open_time() -> String {
    "09:30".to_string()
}

fn default_market_close_time() -> String {
    "16:00".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketEarlyClose {
    pub date: String,
    pub close_time: String,
}

fn default_generation() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TradingSymbolStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub config_locked: bool,
    #[serde(default)]
    pub config_hash: String,
    #[serde(default)]
    pub applied_by: String,
}

// ---------------------------------------------------------------------------
// SymbolShard
// ---------------------------------------------------------------------------

/// A shard is one StatefulSet with four (or more) pods. A dedicated shard hosts one symbol;
/// a packed shard hosts many. The shard declares capacity and pod template inputs only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolShard {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: ShardSpec,
    #[serde(default)]
    pub status: ShardStatus,
}

impl SymbolShard {
    /// Kubernetes workload name for this shard. A catalog rename can pin the
    /// previous workload name so pods, Services and PVCs are adopted in place
    /// instead of recreated.
    pub fn workload_name(&self) -> &str {
        let pinned = self.spec.workload_name.trim();
        if pinned.is_empty() {
            &self.name
        } else {
            pinned
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardSpec {
    pub cell: String,
    #[serde(default = "default_environment")]
    pub environment: String,
    #[serde(default)]
    pub class: ShardClass,
    #[serde(default = "default_replicas")]
    pub replicas: u8,
    #[serde(default)]
    pub packing: Packing,
    pub image: String,
    #[serde(default)]
    pub release: Release,
    #[serde(default)]
    pub storage: StorageSpec,
    #[serde(default)]
    pub default_process_resources: Resources,
    #[serde(default)]
    pub raft: RaftSettings,
    /// Enable the engine's JSON `/write` and `/write_batch` routes. Production
    /// and ledger-only lab profiles set this false so the order BFF, dispatcher
    /// and ingestor can only mutate through the gRPC application API.
    #[serde(default = "default_true")]
    pub http_writes: bool,
    #[serde(default)]
    pub quotas: Quotas,
    #[serde(default)]
    pub network: NetworkSettings,
    #[serde(default)]
    pub upgrade: UpgradeSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupSchedule>,
    /// Explicit NATS publisher endpoint for a family whose symbol is added by
    /// market-data runtime discovery instead of a static feed group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_nats_url: Option<String>,
    /// Canonical NATS subject prefix for the dynamic symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_nats_subject_prefix: Option<String>,
    /// First stream id for the dynamic symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_stream_base: Option<u16>,
    #[serde(default)]
    pub paused: bool,
    /// Optional Kubernetes workload name. Renaming a catalog shard (for example
    /// adding an expiry date) keeps the existing StatefulSet, PVC and pod DNS
    /// names by pinning the old name here. Empty uses the catalog name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workload_name: String,
}

fn default_environment() -> String {
    "prod".to_string()
}

fn default_replicas() -> u8 {
    4
}

impl Default for ShardSpec {
    fn default() -> Self {
        Self {
            cell: String::new(),
            environment: default_environment(),
            class: ShardClass::default(),
            replicas: default_replicas(),
            packing: Packing::default(),
            image: crate::DEFAULT_IMAGE.to_string(),
            release: Release::default(),
            storage: StorageSpec::default(),
            default_process_resources: Resources::default(),
            raft: RaftSettings::default(),
            http_writes: true,
            quotas: Quotas::default(),
            network: NetworkSettings::default(),
            upgrade: UpgradeSettings::default(),
            backup: None,
            market_data_nats_url: None,
            market_data_nats_subject_prefix: None,
            market_data_stream_base: None,
            paused: false,
            workload_name: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum ShardClass {
    Dedicated,
    #[default]
    Packed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PackingMode {
    #[default]
    Containers,
    Supervisor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Packing {
    #[serde(default)]
    pub mode: PackingMode,
    #[serde(default = "default_max_processes")]
    pub max_processes_per_pod: u16,
    /// Optional cgroup v2 root for per-child isolation in supervisor mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_root: Option<String>,
    /// Optional child `memory.max` value (bytes or `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_memory_max: Option<String>,
    /// Optional child `cpu.max` value, for example `50000 100000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_cpu_max: Option<String>,
    /// Optional per-child log directory. Kubelet still receives the mirrored output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_dir: Option<String>,
    #[serde(default = "default_log_max_bytes")]
    pub log_max_bytes: u64,
    #[serde(default = "default_log_max_files")]
    pub log_max_files: usize,
    /// Confirms that `defaultProcessResources` is sized for the aggregate of all
    /// supervisor children, not one child. Set after reviewing the container limits.
    #[serde(default)]
    pub resources_sized_for_aggregate: bool,
}

fn default_max_processes() -> u16 {
    20
}

fn default_log_max_bytes() -> u64 {
    64 * 1024 * 1024
}

fn default_log_max_files() -> usize {
    4
}

impl Default for Packing {
    fn default() -> Self {
        Self {
            mode: PackingMode::Containers,
            max_processes_per_pod: default_max_processes(),
            cgroup_root: None,
            child_memory_max: None,
            child_cpu_max: None,
            log_dir: None,
            log_max_bytes: default_log_max_bytes(),
            log_max_files: default_log_max_files(),
            resources_sized_for_aggregate: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub wire_version: u16,
    pub snapshot_version: u16,
    /// Reserved for a future release that can tolerate mixed-version peers. Same-version
    /// rolling is always allowed and does not depend on this flag.
    #[serde(default)]
    pub mixed_version_safe: bool,
}

impl Default for Release {
    fn default() -> Self {
        Self {
            wire_version: 7,
            snapshot_version: 11,
            mixed_version_safe: false,
        }
    }
}

impl Release {
    /// Whether `target` can roll one pod at a time from this release.
    pub fn can_roll_to(&self, target: &Release) -> bool {
        (self.wire_version == target.wire_version
            && self.snapshot_version == target.snapshot_version)
            || target.mixed_version_safe
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseBlock {
    pub reason: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_wire_version: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_snapshot_version: Option<u16>,
    pub target_wire_version: u16,
    pub target_snapshot_version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityBlock {
    pub reason: String,
    pub message: String,
    pub per_pod_cpu_millis: u64,
    pub per_pod_memory_bytes: u64,
    pub cluster_cpu_millis: u64,
    pub cluster_memory_bytes: u64,
    pub free_cpu_millis: u64,
    pub free_memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageSpec {
    #[serde(default = "default_storage_class")]
    pub class_name: String,
    #[serde(default = "default_storage_size")]
    pub size: String,
}

fn default_storage_class() -> String {
    "fast-ssd".to_string()
}

fn default_storage_size() -> String {
    "50Gi".to_string()
}

impl Default for StorageSpec {
    fn default() -> Self {
        Self {
            class_name: default_storage_class(),
            size: default_storage_size(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RaftSettings {
    #[serde(default)]
    pub wal_fsync: WalFsync,
    /// Overlap the local every-append WAL fsync with leader replication.
    /// Requires the `async-wal` engine build and `walFsync.mode: every`.
    #[serde(default)]
    pub async_wal: bool,
    /// Dedicated OpenRaft core/state-machine runtime workers (`RAFT_CORE_WORKERS`).
    /// Zero keeps Raft on the shared node runtime.
    #[serde(default)]
    pub core_workers: u8,
    #[serde(default)]
    pub read_policy: ReadPolicy,
    #[serde(default)]
    pub snapshot: SnapshotSettings,
}

/// WAL fsync policy. `none` means the env var is left unset (fastest, but the binary then
/// requires four voters); `every` maps to `RAFT_WAL_FSYNC_MS=0`; `interval` maps to `N`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalFsync {
    #[serde(default)]
    pub mode: FsyncMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FsyncMode {
    #[default]
    Every,
    None,
    Interval,
}

impl Default for WalFsync {
    fn default() -> Self {
        Self {
            mode: FsyncMode::Every,
            interval_ms: None,
        }
    }
}

impl WalFsync {
    pub fn every() -> Self {
        Self::default()
    }

    pub fn none() -> Self {
        Self {
            mode: FsyncMode::None,
            interval_ms: None,
        }
    }

    pub fn interval(ms: u64) -> Self {
        Self {
            mode: FsyncMode::Interval,
            interval_ms: Some(ms),
        }
    }

    /// Value for `RAFT_WAL_FSYNC_MS`, or `None` to leave the variable unset.
    pub fn env_value(&self) -> Option<String> {
        match self.mode {
            FsyncMode::Every => Some("0".to_string()),
            FsyncMode::None => None,
            FsyncMode::Interval => Some(self.interval_ms.unwrap_or(100).to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadPolicy {
    #[default]
    LocalLease,
    Lease,
    ReadIndex,
}

impl ReadPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalLease => "local_lease",
            Self::Lease => "lease",
            Self::ReadIndex => "read_index",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSettings {
    /// Maps to `--snapshot-interval-ms`. The log-count policy is fixed at 100_000 today.
    #[serde(default = "default_snapshot_minutes")]
    pub every_minutes: u32,
}

fn default_snapshot_minutes() -> u32 {
    30
}

impl Default for SnapshotSettings {
    fn default() -> Self {
        Self {
            every_minutes: default_snapshot_minutes(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Quotas {
    #[serde(default)]
    pub per_process: ProcessQuota,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessQuota {
    #[serde(default = "default_max_events")]
    pub max_events: u64,
    #[serde(default = "default_max_inflight")]
    pub max_inflight_writes: u32,
}

fn default_max_events() -> u64 {
    262_144
}

fn default_max_inflight() -> u32 {
    1024
}

impl Default for ProcessQuota {
    fn default() -> Self {
        Self {
            max_events: default_max_events(),
            max_inflight_writes: default_max_inflight(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkSettings {
    #[serde(default = "default_http_base_port")]
    pub http_base_port: u16,
}

fn default_http_base_port() -> u16 {
    21001
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            http_base_port: default_http_base_port(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UpgradeStrategy {
    #[default]
    Auto,
    Rolling,
    StopTheWorld,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeSettings {
    #[serde(default)]
    pub strategy: UpgradeStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_window: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSchedule {
    pub schedule: String,
    pub destination: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShardStatus {
    #[serde(default)]
    pub observed_generation: u64,
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub members_per_process: u8,
    #[serde(default)]
    pub capacity: ShardCapacity,
    #[serde(default)]
    pub symbols: Vec<ShardSymbolStatus>,
    #[serde(default)]
    pub nodes: Vec<ShardNodeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout: Option<ShardRolloutStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_block: Option<ReleaseBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_block: Option<CapacityBlock>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// StatefulSet rollout progress for a containers-mode shard.
///
/// `percent` is the fraction of pods that have the new pod template. `complete` also requires
/// every pod to be ready, so 100% can briefly mean "updated, waiting for readiness".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShardRolloutStatus {
    pub updated_replicas: u32,
    pub ready_replicas: u32,
    pub replicas: u32,
    pub percent: u8,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShardCapacity {
    pub processes: u16,
    pub cpu_request: String,
    pub memory_request: String,
    pub storage_request: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardSymbolStatus {
    pub name: String,
    pub deployment_ref: String,
    pub generation: u32,
    pub slot: u16,
    pub http_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_pod: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag: Option<u64>,
    #[serde(default)]
    pub config_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardNodeStatus {
    pub name: String,
    pub id: u8,
    pub ready: bool,
    pub processes: u16,
}

// ---------------------------------------------------------------------------
// SymbolDeployment and SymbolRoute
// ---------------------------------------------------------------------------

/// One symbol generation's placement. This object is the single owner of slot/HTTP port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolDeployment {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: DeploymentSpec,
    #[serde(default)]
    pub status: DeploymentStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentSpec {
    pub symbol_ref: String,
    #[serde(default = "default_generation")]
    pub generation: u32,
    pub shard_ref: String,
    pub placement: Placement,
    /// Offset added to the pod ordinal to derive this generation's Raft node IDs.
    ///
    /// Migration shadows use a non-overlapping range so they can join the source group
    /// as learners before cutover.
    #[serde(default)]
    pub raft_id_offset: u64,
    /// Optional per-generation image override. Empty inherits `SymbolShard.spec.image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Optional per-process resources override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub config_hash: String,
    #[serde(default)]
    pub desired_state: DeploymentState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub slot: u16,
    pub http_port: u16,
}

impl Placement {
    /// Raft is always the HTTP port plus the fixed engine offset.
    pub fn raft_port(&self) -> u16 {
        self.http_port.saturating_add(RAFT_PORT_OFFSET)
    }
}

/// The engine hardcodes `raft = http + 1000` (`RAFT_PORT_OFFSET`).
pub const RAFT_PORT_OFFSET: u16 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum DeploymentState {
    #[default]
    Active,
    Shadow,
    Draining,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_pod: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
    #[serde(default)]
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrapped_at: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// Gateway routing intent: which deployment generation receives traffic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolRoute {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: RouteSpec,
    #[serde(default)]
    pub status: RouteStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSpec {
    pub symbol_ref: String,
    pub cell_ref: String,
    pub active_deployment_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_deployment_ref: Option<String>,
    #[serde(default)]
    pub state: RouteState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum RouteState {
    #[default]
    Active,
    Shadow,
    Cutover,
    Draining,
    Rollback,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouteStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub observed_generation: u64,
    #[serde(default)]
    pub active_deployment_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cutover_at: Option<String>,
}

// ---------------------------------------------------------------------------
// Cell
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: CellSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellSpec {
    /// Unique; stamped on every object, metric and log line.
    pub cluster_id: String,
    pub region: String,
    pub kube_context: String,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub storage_classes: Vec<String>,
    #[serde(default)]
    pub capacity: CellCapacity,
    #[serde(default)]
    pub gateway: GatewayRef,
    #[serde(default)]
    pub observability: Observability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellCapacity {
    pub max_shards: u32,
    pub max_processes: u32,
}

impl Default for CellCapacity {
    fn default() -> Self {
        Self {
            max_shards: 120,
            max_processes: 9600,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GatewayRef {
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Observability {
    #[serde(default)]
    pub prometheus: String,
}

// ---------------------------------------------------------------------------
// Market data service
// ---------------------------------------------------------------------------

/// One standalone market-data/WebSocket deployment, managed independently of a `SymbolShard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataService {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: MarketDataServiceSpec,
    #[serde(default)]
    pub status: MarketDataServiceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataServiceSpec {
    pub cell: String,
    /// Explicit symbol names when feed groups are not used.
    #[serde(default)]
    pub symbols: Vec<String>,
    /// Bounded symbol sets with their own Aeron stream base and bus subject prefix.
    #[serde(default)]
    pub feed_groups: Vec<MarketDataFeedGroup>,
    /// Digest-pinned market-data service image.
    pub image: String,
    #[serde(default)]
    pub release: Release,
    #[serde(default = "default_market_data_replicas")]
    pub replicas: u16,
    #[serde(default)]
    pub transport: MarketDataTransport,
    #[serde(default)]
    pub websocket: MarketDataWebSocket,
    /// Horizontal Pod Autoscaler policy. Enabled by default with a minimum of one replica.
    #[serde(default)]
    pub autoscaling: MarketDataAutoscaling,
    /// Container resources for the fan-out tier. Defaults are sized for the WebSocket
    /// service only and never share the match-engine pod budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
    /// Optional TDengine historical bar tier, rendered into the service args.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<MarketDataHistory>,
    /// Optional index/mark sources (perpetual, delivery or external spot
    /// references) served as `<symbol>@markPrice`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mark_sources: Vec<MarketDataMarkSource>,
    /// Optional options mark/index projection served as
    /// `<underlying>@optionMarkPrice` and `!index@arr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_mark: Option<MarketDataOptionsMark>,
    /// Optional runtime symbol discovery (`MarketDataRegistration` CRs in etcd).
    #[serde(default)]
    pub discovery: MarketDataDiscovery,
}

/// Runtime symbol discovery for a market-data service.
///
/// The controller writes `MarketDataRegistration` CRs; this service reads them
/// through the Kubernetes API server (etcd is never contacted directly).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataDiscovery {
    /// Enable registration-CR discovery.
    #[serde(default)]
    pub k8s: bool,
    /// Namespace holding the registration CRs; empty uses the service namespace.
    #[serde(default)]
    pub namespace: String,
    /// API-server CIDR for the NetworkPolicy egress rule. Empty falls back to
    /// `0.0.0.0/0` because a service ClusterIP is DNATed before policy
    /// evaluation on this lab CNI; production sets the API endpoint CIDR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_cidr: Option<String>,
    /// API-server ports for the NetworkPolicy egress rule (default 443).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_ports: Option<Vec<u16>>,
    /// Distinct replicas that must report `ready` before the supervisor
    /// enables a discovered contract. `all` (default), `majority`, `any` or a
    /// positive count. A Service URL cannot prove this; the operator probes
    /// every pod.
    #[serde(default = "default_discovery_quorum")]
    pub ready_quorum: String,
}

fn default_discovery_quorum() -> String {
    "all".to_string()
}

/// One mark/index source polled by the market-data service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataMarkSource {
    /// Local stream symbol, e.g. `btcusdt-perp` or `spyiusd`.
    pub symbol: String,
    /// Source instrument id used by `/v1/mark/<instrument>`.
    pub instrument: u32,
    /// Base URL of the mark service, e.g. `http://perp-mark:7300`.
    /// Empty when the source is NATS-only.
    #[serde(default)]
    pub url: String,
    /// Exact NATS subject carrying the latest `MarkView` from `perp-mark`,
    /// e.g. `md.eu-1.perp.mark.1`. The primary fan-out path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nats_subject: Option<String>,
    /// Poll cadence in milliseconds (HTTP fallback and stale watchdog).
    #[serde(default = "default_mark_poll_ms")]
    pub poll_ms: u64,
}

fn default_mark_poll_ms() -> u64 {
    1_000
}

/// One options mark/index source. The pricer publishes a per-underlying
/// `MarkView`; the market-data service maps each entry to its discovered
/// contract symbol and merges the live BBO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataOptionsMark {
    /// Underlying display code, e.g. `QQQ`.
    pub underlying: String,
    /// Options-ledger underlying id used by `/v1/mark/<id>`.
    pub underlying_id: u32,
    /// Pricer base URL, e.g. `http://quick-options-pricer:24810`.
    #[serde(default)]
    pub pricer_url: String,
    /// Exact NATS subject carrying the pricer `MarkView`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nats_subject: Option<String>,
    /// Optional BFF `/eapi/v1/openInterest` URL for the public OI stream.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub oi_url: String,
    /// Poll/watchdog cadence in milliseconds.
    #[serde(default = "default_mark_poll_ms")]
    pub poll_ms: u64,
}

/// Historical bar writer/query configuration shared by market-data replicas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataHistory {
    /// `taosAdapter` endpoint, e.g. `http://tdengine.match-eu-1.svc.cluster.local:6041`.
    pub url: String,
    /// Serve `/klines` from TDengine without writing bars. The global terminal
    /// service is read-only; per-symbol fast services own the writer.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default = "default_history_database")]
    pub database: String,
    /// TDengine vgroups allocated when the writer creates the database.
    #[serde(default = "default_history_vgroups")]
    pub vgroups: u32,
    /// TDengine replica count. Production uses 3; the lab uses 1.
    #[serde(default = "default_history_replica")]
    pub replica: u32,
    /// Database KEEP in days.
    #[serde(default = "default_history_keep_days")]
    pub keep_days: u32,
    /// Create the database/stables on startup. Set false for an
    /// operator-managed schema; startup then verifies it without DDL.
    #[serde(default = "default_history_auto_create")]
    pub auto_create: bool,
    #[serde(default = "default_history_seal_lag_ms")]
    pub seal_lag_ms: u64,
    /// Narrow API-server CIDR for Lease writes; empty keeps the lab fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_api_cidr: Option<String>,
    /// API-server ports for Lease writes. Unset keeps all ports for the lab
    /// CNI; production should set `[443, 6443]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_api_ports: Option<Vec<u16>>,
    /// Opt-in single-writer coordination. A non-empty prefix creates one
    /// Kubernetes Lease per symbol (`<prefix>-<symbol>`); readers take none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_prefix: Option<String>,
    /// Override the writer spool PVC name. Lets a replacement writer adopt an
    /// existing writer's spool (shared writer-specific files) instead of
    /// starting from an empty directory; defaults to `<service>-history-spool`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_claim_name: Option<String>,
}

impl Default for MarketDataHistory {
    fn default() -> Self {
        Self {
            url: String::new(),
            read_only: false,
            database: default_history_database(),
            vgroups: default_history_vgroups(),
            replica: default_history_replica(),
            keep_days: default_history_keep_days(),
            auto_create: default_history_auto_create(),
            seal_lag_ms: default_history_seal_lag_ms(),
            lease_api_cidr: None,
            lease_api_ports: None,
            lease_prefix: None,
            spool_claim_name: None,
        }
    }
}

fn default_history_vgroups() -> u32 {
    1
}

fn default_history_replica() -> u32 {
    1
}

fn default_history_keep_days() -> u32 {
    3_650
}

fn default_history_auto_create() -> bool {
    true
}

fn default_history_database() -> String {
    "market_bars".to_string()
}

fn default_history_seal_lag_ms() -> u64 {
    2_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataAutoscaling {
    #[serde(default = "default_market_data_min_replicas")]
    pub min_replicas: u16,
    /// Upper bound; `0` derives it from `spec.replicas`.
    #[serde(default)]
    pub max_replicas: u16,
    #[serde(default = "default_market_data_target_cpu")]
    pub target_cpu_utilization: u16,
}

impl Default for MarketDataAutoscaling {
    fn default() -> Self {
        Self {
            min_replicas: default_market_data_min_replicas(),
            max_replicas: 0,
            target_cpu_utilization: default_market_data_target_cpu(),
        }
    }
}

impl MarketDataServiceSpec {
    /// Every symbol this service serves, in declaration order, without duplicates.
    pub fn symbol_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for group in &self.feed_groups {
            for symbol in &group.symbols {
                if !names.contains(symbol) {
                    names.push(symbol.clone());
                }
            }
        }
        for symbol in &self.symbols {
            if !names.contains(symbol) {
                names.push(symbol.clone());
            }
        }
        names
    }

    /// Feed groups, with an implicit group for `symbols` when none are declared.
    pub fn effective_feed_groups(&self) -> Vec<MarketDataFeedGroup> {
        if !self.feed_groups.is_empty() {
            return self.feed_groups.clone();
        }
        if self.symbols.is_empty() {
            return Vec::new();
        }
        vec![MarketDataFeedGroup {
            name: "default".to_string(),
            symbols: self.symbols.clone(),
            stream_base: default_stream_base(),
            channel: None,
        }]
    }

    /// Effective HPA minimum, never below one.
    pub fn min_replicas(&self) -> u16 {
        self.autoscaling.min_replicas.max(1)
    }

    /// Effective HPA maximum. `0` means the configured replica count.
    pub fn max_replicas(&self) -> u16 {
        if self.autoscaling.max_replicas == 0 {
            self.replicas.max(self.min_replicas())
        } else {
            self.autoscaling.max_replicas.max(self.min_replicas())
        }
    }

    /// The stream base for one symbol from its feed group.
    ///
    /// A group can declare several symbols. Each engine stream uses eight ids
    /// (base..base+6 plus one spare), so the group base is a stride: the first
    /// symbol keeps `streamBase`, the next uses `+8`, and so on. Without the
    /// stride two symbols in one group publish on the same NATS subjects and
    /// dynamic discovery rejects the second registration as an overlap.
    pub fn stream_base_for(&self, symbol: &str) -> u16 {
        self.effective_feed_groups()
            .into_iter()
            .find_map(|group| {
                group
                    .symbols
                    .iter()
                    .position(|name| name == symbol)
                    .map(|index| {
                        group
                            .stream_base
                            .saturating_add((index as u16).saturating_mul(8))
                    })
            })
            .unwrap_or_else(default_stream_base)
    }

    /// The Aeron channel for one symbol.
    ///
    /// A feed group may carry its own channel; otherwise the service-wide
    /// `transport.channel` applies. This is what lets one global service
    /// consume several shard multicast groups.
    pub fn channel_for(&self, symbol: &str) -> Option<String> {
        self.effective_feed_groups()
            .into_iter()
            .find(|group| group.symbols.iter().any(|name| name == symbol))
            .and_then(|group| group.channel)
            .or_else(|| self.transport.channel.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataFeedGroup {
    pub name: String,
    #[serde(default)]
    pub symbols: Vec<String>,
    #[serde(default = "default_stream_base")]
    pub stream_base: u16,
    /// Optional Aeron channel for this group. When absent the service-wide
    /// `transport.channel` is used, so single-shard services stay unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MarketDataTransportMode {
    /// One Aeron UDP multicast publication per stream; the default implementation.
    #[default]
    Multicast,
    /// Direct NATS fallback for clusters without pod multicast.
    Nats,
    /// Aeron IPC terminated by a per-pod bridge before the durable bus.
    Bridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataTransport {
    #[serde(default)]
    pub mode: MarketDataTransportMode,
    /// Aeron multicast/unicast channel, e.g. `aeron:udp?endpoint=239.1.2.10:24001|interface={pod_ip}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// NATS endpoint for the fallback profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nats_url: Option<String>,
    /// NATS subject prefix for the fallback profile.
    #[serde(default)]
    pub subject_prefix: String,
    /// NATS stream name for the fallback profile.
    #[serde(default)]
    pub stream: String,
}

impl Default for MarketDataTransport {
    fn default() -> Self {
        Self {
            mode: MarketDataTransportMode::Multicast,
            channel: None,
            nats_url: None,
            subject_prefix: String::new(),
            stream: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataWebSocket {
    #[serde(default = "default_market_data_port")]
    pub port: u16,
    #[serde(default)]
    pub ingress: String,
    #[serde(default)]
    pub tls_secret: String,
    #[serde(default = "default_market_data_connections")]
    pub max_connections: usize,
    #[serde(default = "default_market_data_streams")]
    pub max_streams_per_connection: usize,
    /// Per-connection sequenced queue capacity.
    #[serde(default = "default_market_data_queue")]
    pub queue: usize,
    /// Maximum streams on a fast single-symbol connection.
    #[serde(default = "default_market_data_fast_streams")]
    pub fast_max_streams: usize,
    /// Terminal display conflation window for latest-value streams, in milliseconds.
    #[serde(default = "default_market_data_conflation")]
    pub terminal_conflation_ms: u64,
    /// Serve only the fast single-symbol profile (`/ws/<symbol>@<stream>`).
    /// The terminal `/ws` and `/stream?streams=...` endpoints return 404.
    #[serde(default)]
    pub fast_only: bool,
    /// Serve the engine extension streams (`@sweep`, `@status`, `@lifecycle`).
    #[serde(default)]
    pub extensions: bool,
    /// Mark a symbol not ready when no frame/heartbeat arrives within this window.
    #[serde(default = "default_market_data_heartbeat")]
    pub heartbeat_timeout_secs: u64,
}

impl Default for MarketDataWebSocket {
    fn default() -> Self {
        Self {
            port: default_market_data_port(),
            ingress: String::new(),
            tls_secret: String::new(),
            max_connections: default_market_data_connections(),
            max_streams_per_connection: default_market_data_streams(),
            queue: default_market_data_queue(),
            fast_max_streams: default_market_data_fast_streams(),
            terminal_conflation_ms: default_market_data_conflation(),
            fast_only: false,
            extensions: false,
            heartbeat_timeout_secs: default_market_data_heartbeat(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataServiceStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub symbols: Vec<MarketDataSymbolStatus>,
    #[serde(default)]
    pub message: String,
    /// Image replaced by the last image/release update. The operator writes status from live
    /// observations, so this is carried forward explicitly; the rollback action swaps it with
    /// the current image to stay reversible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_image: Option<String>,
    /// Release replaced by the last image/release update. Older CRs omit it; rollback falls
    /// back to the current release in that case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_release: Option<Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MarketDataSymbolStatus {
    pub name: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub feed_lag: u64,
    #[serde(default)]
    pub last_frame_age_ms: u64,
    /// Active per-symbol stream subscriptions across the observed pod.
    #[serde(default)]
    pub subscribers: u64,
    /// Instance-wide `GAP` count; a per-symbol counter is a follow-up.
    #[serde(default)]
    pub drops: u64,
}

fn default_market_data_replicas() -> u16 {
    2
}

fn default_market_data_port() -> u16 {
    8080
}

fn default_market_data_connections() -> usize {
    4096
}

fn default_market_data_streams() -> usize {
    1024
}

fn default_market_data_queue() -> usize {
    1024
}

fn default_market_data_heartbeat() -> u64 {
    30
}

fn default_market_data_min_replicas() -> u16 {
    1
}

fn default_market_data_target_cpu() -> u16 {
    70
}

fn default_market_data_fast_streams() -> usize {
    32
}

fn default_market_data_conflation() -> u64 {
    100
}

fn default_stream_base() -> u16 {
    2001
}

// ---------------------------------------------------------------------------
// Order system
// ---------------------------------------------------------------------------

/// A stateless order-entry BFF managed by the control plane. Users are split
/// into explicit ranges; each range gets its own Deployment and Service, and
/// every shard can route to every engine target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystem {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OrderSystemSpec,
    #[serde(default)]
    pub status: OrderSystemStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemSpec {
    pub cell: String,
    /// Shared NATS URL for the options listen-key KV bucket and revocation
    /// notifications. Empty keeps the process-local single-replica store.
    #[serde(default)]
    pub nats_url: String,
    /// JetStream KV bucket for options listen keys.
    #[serde(default)]
    pub options_listen_key_bucket: String,
    /// Optional Kubernetes Secret containing the PostgreSQL projection URL
    /// under key `url` (rendered as `PROJECTION_DATABASE_URL`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub projection_database_secret: String,
    pub image: String,
    /// Replica baseline per user shard. HPA defaults to this as its maximum and
    /// always enforces a minimum of one.
    #[serde(default = "default_order_system_replicas")]
    pub replicas: u16,
    /// Horizontal Pod Autoscaler policy per user shard.
    #[serde(default)]
    pub autoscaling: OrderSystemAutoscaling,
    /// BFF listen port inside every shard.
    #[serde(default = "default_order_system_port")]
    pub port: u16,
    /// Engine/symbol targets available to every shard.
    #[serde(default)]
    pub targets: Vec<OrderSystemTarget>,
    /// Optional dynamic options target discovery. Each entry resolves the
    /// referenced `OptionLedgerService`'s active contracts into a separate
    /// `options-targets.json`; the static target list is left untouched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options_discovery: Vec<OrderSystemOptionsDiscovery>,
    /// Optional dynamic delivery target discovery. Each entry resolves the
    /// referenced `DeliveryLedgerService`'s active contracts into a separate
    /// `delivery-targets.json`; the static target list is left untouched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_discovery: Vec<OrderSystemDeliveryDiscovery>,
    /// When true, every target must carry `ledgerAddr` and `ledgerTarget`.
    /// Production cells set this so a newly added symbol cannot bypass spot
    /// enforcement by omitting the ledger pair.
    #[serde(default)]
    pub require_ledger: bool,
    /// User-ID partitions. Every shard can place orders on every target.
    #[serde(default)]
    pub shards: Vec<OrderSystemShard>,
    /// Optional Ingress base host; each shard gets `<shard>.<ingress>`.
    #[serde(default)]
    pub ingress: String,
    #[serde(default)]
    pub tls_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemOptionsDiscovery {
    /// `OptionLedgerService` name in the same cell.
    #[serde(default)]
    pub ledger_service: String,
    /// Optional pricer base URL copied into every discovered target.
    #[serde(default)]
    pub pricer_addr: String,
    /// Optional market-data base URL copied into every discovered target.
    #[serde(default)]
    pub market_data_addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemDeliveryDiscovery {
    /// `DeliveryLedgerService` name in the same cell.
    #[serde(default)]
    pub ledger_service: String,
    /// Optional explicit mark service base URL; empty derives the rendered
    /// `<service>-mark` Service URL.
    #[serde(default)]
    pub mark_addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemAutoscaling {
    #[serde(default = "default_order_system_min_replicas")]
    pub min_replicas: u16,
    /// Upper bound; `0` derives it from `spec.replicas`.
    #[serde(default)]
    pub max_replicas: u16,
    #[serde(default = "default_order_system_target_cpu")]
    pub target_cpu_utilization: u16,
}

impl Default for OrderSystemAutoscaling {
    fn default() -> Self {
        Self {
            min_replicas: 1,
            max_replicas: 0,
            target_cpu_utilization: 70,
        }
    }
}

impl OrderSystemSpec {
    pub fn min_replicas(&self) -> u16 {
        self.autoscaling.min_replicas.max(1)
    }

    pub fn max_replicas(&self) -> u16 {
        if self.autoscaling.max_replicas == 0 {
            self.replicas.max(self.min_replicas())
        } else {
            self.autoscaling.max_replicas.max(self.min_replicas())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemTarget {
    /// Trading symbol name from the catalog.
    pub symbol: String,
    /// Optional display label; defaults to the symbol name.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub product: OrderSystemProduct,
    /// Optional ledger API address (`host:port` or `http://` URI). When set,
    /// spot orders reserve funds and create a durable intent before the engine
    /// write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_addr: Option<String>,
    /// Stable ledger target id for this engine/symbol. Required when
    /// `ledger_addr` is set so a restarted BFF and the ingestor agree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_target: Option<u64>,
    /// Optional routed spot-ledger shard list. When present, user-scoped
    /// requests resolve to the shard owning the user ID; `ledger_addr` stays
    /// the primary/legacy address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ledger_shards: Vec<OrderSystemLedgerShard>,
    /// Perp-ledger API address for a perpetual target. Spot targets use
    /// `ledger_addr`; the same order system can carry both products.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perp_ledger_addr: Option<String>,
    /// Optional routed perp-ledger shard list. When present, user-scoped
    /// requests resolve to the shard owning the user ID; `perp_ledger_addr`
    /// stays the primary/legacy address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub perp_ledger_shards: Vec<OrderSystemLedgerShard>,
    /// Replicated perp instrument id. Defaults to 1 when the perp ledger is
    /// enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perp_instrument: Option<u32>,
    /// Perp-ledger engine target id. Defaults to 1 when the perp ledger is
    /// enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perp_target: Option<u64>,
    /// Index/mark service address for a perpetual target. When set, the BFF
    /// rejects risk-increasing placements on a stale/unhealthy mark or an
    /// out-of-band limit price before the ledger or engine write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perp_mark_addr: Option<String>,
    /// Options-ledger API address for an options target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_ledger_addr: Option<String>,
    /// Replicated options contract id served by the target engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_contract: Option<u32>,
    /// Options-ledger engine target id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_target: Option<u64>,
    /// Off-ledger pricer/chain read model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_pricer_addr: Option<String>,
    /// Optional market-data service for option klines/mark projections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_addr: Option<String>,
    /// Market-data symbol for a dynamically registered option contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_data_symbol: Option<String>,
    /// Underlying API code, for example `QQQ`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_underlying: Option<String>,
    /// Delivery-ledger API address for an inverse delivery target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_ledger_addr: Option<String>,
    /// Optional routed delivery-ledger shard list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_ledger_shards: Vec<OrderSystemLedgerShard>,
    /// Replicated delivery contract id served by the target engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_contract: Option<u32>,
    /// Delivery-ledger engine target id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_target: Option<u64>,
    /// Delivery mark/index service base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_mark_addr: Option<String>,
    /// Contract expiry timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_expiry_ts: Option<u64>,
    /// Last-trade timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_last_trade_ts: Option<u64>,
    /// Settlement timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_settlement_ts: Option<u64>,
    /// Quarter classification: currentQuarter or nextQuarter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_contract_type: Option<String>,
    /// Display alias, for example `BTCUSD_QUARTER`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_display_alias: Option<String>,
    /// USD multiplier per contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_multiplier: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OrderSystemProduct {
    #[default]
    Spot,
    Perpetual,
    Options,
    Delivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemShard {
    pub name: String,
    pub user_id_min: u64,
    pub user_id_max: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub shards: Vec<OrderSystemShardStatus>,
    #[serde(default)]
    pub message: String,
    /// Additive observation of the rendered HorizontalPodAutoscaler, when the
    /// operator can read it. Older operator builds/status writers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hpa: Option<OrderSystemHpaStatus>,
    /// Additive observation of the rendered PodDisruptionBudget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdb: Option<OrderSystemPdbStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemHpaStatus {
    #[serde(default)]
    pub min_replicas: u16,
    #[serde(default)]
    pub max_replicas: u16,
    #[serde(default)]
    pub current_replicas: u16,
    #[serde(default)]
    pub desired_replicas: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_cpu_utilization: Option<i32>,
    #[serde(default)]
    pub target_cpu_utilization: u16,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scale_time: Option<String>,
    #[serde(default)]
    pub message: String,
}

/// Kubernetes `IntOrString` disruption value (`1` or `"50%"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OrderSystemDisruptionValue {
    Count(u16),
    Percent(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemPdbStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_available: Option<OrderSystemDisruptionValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_unavailable: Option<OrderSystemDisruptionValue>,
    #[serde(default)]
    pub current_healthy: u16,
    #[serde(default)]
    pub desired_healthy: u16,
    #[serde(default)]
    pub expected_pods: u16,
    #[serde(default)]
    pub disruptions_allowed: u16,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemShardStatus {
    pub name: String,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
}

pub fn default_order_system_replicas() -> u16 {
    1
}

pub fn default_order_system_port() -> u16 {
    24300
}

pub fn default_order_system_min_replicas() -> u16 {
    1
}

pub fn default_order_system_target_cpu() -> u16 {
    70
}

// ---------------------------------------------------------------------------
// Ledger service
// ---------------------------------------------------------------------------

/// A Raft-replicated ledger cell managed by the control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerService {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: LedgerServiceSpec,
    #[serde(default)]
    pub status: LedgerServiceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerServiceSpec {
    pub cell: String,
    pub image: String,
    #[serde(default)]
    pub release: LedgerRelease,
    /// Voter count. One is a development cell; three is the production default;
    /// five is the optional two-failure profile. Even voter counts are rejected.
    #[serde(default = "default_ledger_replicas")]
    pub replicas: u16,
    #[serde(default = "default_ledger_storage")]
    pub storage: StorageSpec,
    #[serde(default = "default_ledger_api_port")]
    pub api_port: u16,
    /// Directory prefix under `/data`. Keep `ledger` to adopt a cell created
    /// from the old static manifest; a new cell can use its own name.
    #[serde(default = "default_ledger_instance_prefix")]
    pub instance_prefix: String,
    /// One engine target per ingestor. The dispatcher gets every target.
    #[serde(default)]
    pub targets: Vec<LedgerTarget>,
    /// User-ID ranges owned by this shard (`[fromUser, toUser)`). Empty keeps
    /// the legacy single-shard behavior (every user accepted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_ranges: Vec<UserRangeSpec>,
    #[serde(default)]
    pub workers: LedgerWorkers,
    /// Fsync the ledger WAL every N ms instead of on every append. Omitted or
    /// `0` keeps the durable every-append default; a positive value bounds the
    /// crash window to N ms and removes the per-append fsync wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_fsync_ms: Option<u64>,
    /// Optional external host for the embedded operational console. The
    /// renderer creates one Ingress when this is set.
    #[serde(default)]
    pub console_host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerRelease {
    pub wire_version: u16,
    pub snapshot_version: u16,
}

impl Default for LedgerRelease {
    fn default() -> Self {
        Self {
            wire_version: 4,
            snapshot_version: 5,
        }
    }
}

impl LedgerRelease {
    pub fn can_roll_to(&self, target: &Self) -> bool {
        self.wire_version == target.wire_version && self.snapshot_version == target.snapshot_version
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerTarget {
    /// Stable ledger target id shared by the BFF and the workers.
    pub target: u64,
    /// Engine gRPC/HTTP address; the ingestor derives the gRPC port.
    pub engine_addr: String,
    #[serde(default)]
    pub engine_id: u64,
    #[serde(default = "default_true")]
    pub start_at_tail: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerWorkers {
    #[serde(default = "default_true")]
    pub ingestor: bool,
    #[serde(default = "default_true")]
    pub dispatcher: bool,
    /// Maximum ingestor replicas per target. The Kubernetes Lease elects one
    /// active worker; the rest are hot standbys.
    #[serde(default = "default_ingestor_max_replicas")]
    pub ingestor_max_replicas: u16,
    /// HPA CPU target for each per-target ingestor Deployment.
    #[serde(default = "default_ingestor_cpu_percent")]
    pub ingestor_cpu_percent: u16,
    /// Maximum engine requests the dispatcher coalesces into one engine
    /// `Batch` (and one ledger `Batch` for the resulting binds) per target.
    /// 1 keeps the per-record path.
    #[serde(default = "default_dispatcher_batch_max")]
    pub dispatcher_batch_max: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
}

fn default_ingestor_max_replicas() -> u16 {
    3
}

fn default_ingestor_cpu_percent() -> u16 {
    70
}

fn default_dispatcher_batch_max() -> u16 {
    1
}

impl Default for LedgerWorkers {
    fn default() -> Self {
        Self {
            ingestor: true,
            dispatcher: true,
            ingestor_max_replicas: default_ingestor_max_replicas(),
            ingestor_cpu_percent: default_ingestor_cpu_percent(),
            dispatcher_batch_max: default_dispatcher_batch_max(),
            resources: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LedgerServiceStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_pod: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_image: Option<String>,
}

fn default_ledger_replicas() -> u16 {
    3
}

fn default_ledger_api_port() -> u16 {
    7100
}

fn default_ledger_instance_prefix() -> String {
    "ledger".to_string()
}

fn default_ledger_storage() -> StorageSpec {
    StorageSpec {
        class_name: "local-path".to_string(),
        size: "1Gi".to_string(),
    }
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Perpetual ledger service
// ---------------------------------------------------------------------------

/// A Raft-replicated perpetual ledger cell.
///
/// The cell owns perp collateral, positions, intents/outbox, funding and
/// insurance state for one or more perp markets. It references an existing
/// `TradingSymbol`/`SymbolShard` for the matching engine and a `LedgerService`
/// for the spot escrow account used by the collateral bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpLedgerService {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: PerpLedgerServiceSpec,
    #[serde(default)]
    pub status: PerpLedgerServiceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpLedgerServiceSpec {
    pub cell: String,
    pub image: String,
    /// Optional console host for the perp ledger's read-only `/console/` UI.
    #[serde(default)]
    pub console_host: String,
    #[serde(default)]
    pub release: PerpLedgerRelease,
    /// Voter count: 1 for the V1 lab default, 3 for a leader-aware HA cell.
    /// The client follows `ForwardToLeader`; changing this on an existing cell
    /// still requires `AddLearner`/`ChangeMembership`. Even voter counts are
    /// rejected.
    #[serde(default = "default_perp_ledger_replicas")]
    pub replicas: u16,
    #[serde(default = "default_ledger_storage")]
    pub storage: StorageSpec,
    #[serde(default = "default_perp_ledger_api_port")]
    pub api_port: u16,
    #[serde(default = "default_perp_ledger_instance_prefix")]
    pub instance_prefix: String,
    /// `LedgerService` name that holds the spot escrow account. The bridge
    /// worker resolves `<name>.<namespace>.svc.cluster.local:<apiPort>`.
    pub spot_ledger: String,
    /// Reserved spot user that holds the perp escrow balance.
    #[serde(
        default = "default_escrow_user",
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub escrow_user: u64,
    /// Collateral asset code (for example USDT).
    #[serde(default = "default_perp_asset")]
    pub asset: String,
    /// Optional NATS subject prefix for the mark/index fan-out
    /// (`<prefix>.mark.<instrument>`). Empty derives
    /// `md.<cell>.<perp-ledger-service>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mark_nats_subject_prefix: String,
    /// Fsync every append. The lab profile disables this for throughput; the
    /// production default keeps the WAL durable.
    #[serde(default = "default_true")]
    pub wal_sync: bool,
    /// Snapshot after this many applied logs.
    #[serde(default = "default_perp_snapshot_logs")]
    pub snapshot_logs: u64,
    /// Ask Raft for a snapshot on this interval when new entries were applied.
    /// 0 disables the timer; the log-count policy still applies.
    #[serde(default = "default_perp_snapshot_interval_ms")]
    pub snapshot_interval_ms: u64,
    /// Maximum received snapshot body in bytes. Raise it for a 1M-position
    /// cell; the default is 256 MiB.
    #[serde(default = "default_perp_max_snapshot_bytes")]
    pub max_snapshot_bytes: u64,
    /// Per-cell read admission and weighted query budget. Defaults match the
    /// perp-ledger binary (256 requests / 4,096 units in flight / 100,000
    /// units per second; 0 disables a dimension).
    #[serde(default)]
    pub read_budget: PerpReadBudget,
    /// Perp markets served by this cell. Each market references a
    /// `TradingSymbol` and an engine target id.
    #[serde(default)]
    pub markets: Vec<PerpMarket>,
    /// Numeric shard id (`0` is the legacy single-cell shard). Recorded on
    /// perp dispatcher binds so the shared router can resolve sequences.
    #[serde(default)]
    pub shard_id: u32,
    /// User-ID ranges owned by this shard (`[fromUser, toUser)`). Empty keeps
    /// the legacy single-shard behavior (every user accepted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_ranges: Vec<UserRangeSpec>,
    /// Spot-ledger shards the collateral bridge should route through. Empty
    /// keeps the legacy single `spotLedger` address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spot_routes: Vec<SpotLedgerRoute>,
    #[serde(default)]
    pub workers: PerpLedgerWorkers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
}

impl PerpLedgerServiceSpec {
    /// NATS subject prefix shared by the operator-rendered `perp-mark` worker
    /// and the market-data `markSources` entry.
    pub fn mark_nats_prefix(&self, cell: &str, service: &str) -> String {
        let configured = self.mark_nats_subject_prefix.trim().trim_end_matches('.');
        if !configured.is_empty() {
            return configured.to_string();
        }
        format!("md.{}.{}", dns_label(cell), dns_label(service))
    }
}

/// WebSocket/HTTP port exposed by each operator-rendered perp mark Service.
pub const PERP_MARK_PORT: u16 = 7300;

fn short_name_hash(input: &str) -> String {
    // FNV-1a keeps generated names stable across processes without a new dependency.
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:08x}")
}

/// DNS-safe name for an operator-rendered perp mark/funding/liquidator worker.
pub fn perp_worker_name(service: &str, role: &str, target: u64) -> String {
    let service = dns_label(service);
    let raw = format!("{service}-{role}-{target}");
    if raw.len() <= 63 {
        return raw;
    }
    let suffix = format!("-{role}-{target}");
    let hash = short_name_hash(&raw);
    let keep = 63usize
        .saturating_sub(suffix.len())
        .saturating_sub(hash.len() + 1)
        .min(service.len());
    format!("{}-{hash}{suffix}", &service[..keep])
}

pub fn perp_mark_service_name(service: &str, target: u64) -> String {
    perp_worker_name(service, "mark", target)
}

pub fn perp_mark_service_url(service: &str, namespace: &str, target: u64) -> String {
    format!(
        "http://{}.{}.svc.cluster.local:{PERP_MARK_PORT}",
        perp_mark_service_name(service, target),
        dns_label(namespace)
    )
}

pub fn perp_mark_nats_subject(prefix: &str, instrument: u32) -> String {
    format!("{}.mark.{instrument}", prefix.trim().trim_end_matches('.'))
}

/// Per-cell read admission and weighted query budget for a perp ledger cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpReadBudget {
    #[serde(default = "default_perp_max_inflight_reads")]
    pub max_inflight_reads: u64,
    #[serde(default = "default_perp_max_inflight_read_units")]
    pub max_inflight_read_units: u64,
    #[serde(default = "default_perp_read_units_per_sec")]
    pub read_units_per_sec: u64,
}

impl Default for PerpReadBudget {
    fn default() -> Self {
        Self {
            max_inflight_reads: default_perp_max_inflight_reads(),
            max_inflight_read_units: default_perp_max_inflight_read_units(),
            read_units_per_sec: default_perp_read_units_per_sec(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpLedgerRelease {
    pub wire_version: u16,
    pub snapshot_version: u16,
}

impl Default for PerpLedgerRelease {
    fn default() -> Self {
        Self {
            wire_version: 8,
            snapshot_version: 8,
        }
    }
}

impl PerpLedgerRelease {
    pub fn can_roll_to(&self, target: &Self) -> bool {
        self.wire_version == target.wire_version && self.snapshot_version == target.snapshot_version
    }
}

/// One perp market served by a `PerpLedgerService`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpMarket {
    /// `TradingSymbol` name. The renderer resolves its engine deployment and
    /// shard leader address from the catalog.
    pub symbol: String,
    /// Stable perp-ledger target id shared by the dispatcher, ingestor and BFF.
    #[serde(default = "default_perp_market_target")]
    pub target: u64,
    /// Replicated perp instrument id.
    #[serde(default = "default_perp_market_instrument")]
    pub instrument: u32,
    /// Stable engine id stored on bind/cursor records. Defaults to `target`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<u64>,
    #[serde(default = "default_perp_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_zero_decimal")]
    pub maker_fee: String,
    #[serde(default = "default_zero_decimal")]
    pub taker_fee: String,
    #[serde(default = "default_perp_max_position")]
    pub max_position: String,
    #[serde(default = "default_perp_max_order")]
    pub max_order: String,
    #[serde(default = "default_perp_maintenance_margin")]
    pub maintenance_margin: String,
    #[serde(default = "default_perp_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_perp_insurance_pool")]
    pub insurance_pool: u32,
    #[serde(default = "default_perp_funding_interval_ms")]
    pub funding_interval_ms: u64,
    #[serde(default = "default_perp_funding_rate_cap")]
    pub funding_rate_cap: String,
    #[serde(default = "default_zero_decimal")]
    pub interest_rate: String,
    #[serde(default = "default_zero_decimal")]
    pub liquidation_fee_rate: String,
    #[serde(default = "default_perp_max_mark_age_ms")]
    pub max_mark_age_ms: u64,
    #[serde(default = "default_perp_max_mark_deviation_bps")]
    pub max_mark_deviation_bps: u32,
    /// Optional live mark/index source settings. Empty fields derive from the
    /// symbol base/quote assets and the ledger cell.
    #[serde(default)]
    pub mark: PerpMarkConfig,
}

impl PerpMarket {
    pub fn engine_id(&self) -> u64 {
        self.engine_id.unwrap_or(self.target)
    }
}

impl Default for PerpMarket {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            target: default_perp_market_target(),
            instrument: default_perp_market_instrument(),
            engine_id: None,
            max_leverage: default_perp_max_leverage(),
            maker_fee: default_zero_decimal(),
            taker_fee: default_zero_decimal(),
            max_position: default_perp_max_position(),
            max_order: default_perp_max_order(),
            maintenance_margin: default_perp_maintenance_margin(),
            price_band_bps: default_perp_price_band_bps(),
            insurance_pool: default_perp_insurance_pool(),
            funding_interval_ms: default_perp_funding_interval_ms(),
            funding_rate_cap: default_perp_funding_rate_cap(),
            interest_rate: default_zero_decimal(),
            liquidation_fee_rate: default_zero_decimal(),
            max_mark_age_ms: default_perp_max_mark_age_ms(),
            max_mark_deviation_bps: default_perp_max_mark_deviation_bps(),
            mark: PerpMarkConfig::default(),
        }
    }
}

/// Live mark/index source configuration for one perpetual market.
///
/// The operator renders one `perp-mark` Deployment/Service per market. Empty
/// symbol fields derive from the `TradingSymbol` base/quote codes (`ETHUSDT`
/// on Binance/Bybit and `ETH_USDT` on Gate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PerpMarkConfig {
    /// Comma-order venue list. Empty defaults to `binance,bybit,gate`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub venues: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub binance_symbol: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bybit_symbol: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gate_contract: String,
    /// Minimum independent venue quorum for a healthy mark. Defaults to 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_sources: Option<usize>,
    /// Optional HTTP proxy passed through to `perp-mark --proxy`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerpLedgerWorkers {
    #[serde(default = "default_true")]
    pub dispatcher: bool,
    #[serde(default = "default_true")]
    pub ingestor: bool,
    #[serde(default = "default_true")]
    pub bridge: bool,
    /// Render one live mark/index Service and `perp-mark` worker per market.
    #[serde(default = "default_true")]
    pub mark: bool,
    /// Render one `perp-funding` worker per market.
    #[serde(default = "default_true")]
    pub funding: bool,
    /// Render one `perp-liquidator` worker per market.
    #[serde(default = "default_true")]
    pub liquidator: bool,
    #[serde(default = "default_perp_worker_poll_ms")]
    pub poll_ms: u64,
    #[serde(default = "default_perp_worker_page_limit")]
    pub page_limit: u32,
    /// Start each target at the oldest retained engine event when no cursor
    /// exists. A restarted ingestor resumes from its replicated cursor.
    #[serde(default = "default_true")]
    pub start_at_oldest: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
}

impl Default for PerpLedgerWorkers {
    fn default() -> Self {
        Self {
            dispatcher: true,
            ingestor: true,
            bridge: true,
            mark: true,
            funding: true,
            liquidator: true,
            poll_ms: default_perp_worker_poll_ms(),
            page_limit: default_perp_worker_page_limit(),
            start_at_oldest: true,
            resources: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PerpLedgerServiceStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub markets: u32,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_image: Option<String>,
}

fn default_perp_ledger_replicas() -> u16 {
    1
}

fn default_perp_snapshot_logs() -> u64 {
    100_000
}

fn default_perp_snapshot_interval_ms() -> u64 {
    30 * 60 * 1000
}

fn default_perp_max_snapshot_bytes() -> u64 {
    256 * 1024 * 1024
}

fn default_perp_max_inflight_reads() -> u64 {
    256
}

fn default_perp_max_inflight_read_units() -> u64 {
    4_096
}

fn default_perp_read_units_per_sec() -> u64 {
    100_000
}

fn default_perp_ledger_api_port() -> u16 {
    7200
}

fn default_perp_ledger_instance_prefix() -> String {
    "perp".to_string()
}

fn default_escrow_user() -> u64 {
    u64::MAX
}

/// Kubernetes' JSON number path rounds integers above 2^53, so the reserved
/// escrow user is stored as a decimal string. Accept a number too for older
/// API clients and existing manifests.
fn serialize_u64_string<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&value.to_string())
}

fn deserialize_u64_flexible<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: de::Deserializer<'de>,
{
    struct U64Visitor;
    impl Visitor<'_> for U64Visitor {
        type Value = u64;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a u64 or decimal string")
        }
        fn visit_u64<E: de::Error>(self, value: u64) -> Result<u64, E> {
            Ok(value)
        }
        fn visit_i64<E: de::Error>(self, value: i64) -> Result<u64, E> {
            u64::try_from(value).map_err(|_| E::custom("escrow user must be non-negative"))
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
            value
                .parse()
                .map_err(|_| E::custom("escrow user must be a decimal u64"))
        }
        fn visit_string<E: de::Error>(self, value: String) -> Result<u64, E> {
            self.visit_str(&value)
        }
    }
    deserializer.deserialize_any(U64Visitor)
}

fn serialize_optional_u64_string<S>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(value) => serializer.serialize_some(&value.to_string()),
        None => serializer.serialize_none(),
    }
}

fn deserialize_optional_u64_flexible<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: de::Deserializer<'de>,
{
    struct OptionalU64Visitor;
    impl<'de> Visitor<'de> for OptionalU64Visitor {
        type Value = Option<u64>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an optional u64, decimal string or max")
        }
        fn visit_none<E: de::Error>(self) -> Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Option<u64>, E> {
            Ok(None)
        }
        fn visit_some<D: de::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Option<u64>, D::Error> {
            deserialize_u64_flexible(deserializer).map(Some)
        }
        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Option<u64>, E> {
            Ok(Some(value))
        }
        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Option<u64>, E> {
            u64::try_from(value)
                .map(Some)
                .map_err(|_| E::custom("user range bound must be non-negative"))
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<Option<u64>, E> {
            let value = value.trim();
            if value.is_empty() || value.eq_ignore_ascii_case("max") || value == "*" {
                return Ok(None);
            }
            value
                .parse::<u64>()
                .map(Some)
                .map_err(|_| E::custom("user range bound must be a decimal u64 or max"))
        }
        fn visit_string<E: de::Error>(self, value: String) -> Result<Option<u64>, E> {
            self.visit_str(&value)
        }
    }
    deserializer.deserialize_any(OptionalU64Visitor)
}

/// One half-open `[fromUser, toUser)` user-ID range owned by a ledger shard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRangeSpec {
    #[serde(
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub from_user: u64,
    #[serde(
        default,
        serialize_with = "serialize_optional_u64_string",
        deserialize_with = "deserialize_optional_u64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub to_user: Option<u64>,
}

impl UserRangeSpec {
    pub fn arg(&self) -> String {
        match self.to_user {
            Some(to) => format!("{}:{to}", self.from_user),
            None => format!("{}:", self.from_user),
        }
    }
}

/// One spot-ledger shard route used by a risk-ledger bridge worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotLedgerRoute {
    pub ledger_service: String,
    #[serde(
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub from_user: u64,
    #[serde(
        default,
        serialize_with = "serialize_optional_u64_string",
        deserialize_with = "deserialize_optional_u64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub to_user: Option<u64>,
}

/// One shard endpoint in an `OrderSystemTarget` route list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderSystemLedgerShard {
    pub addr: String,
    /// Optional projector stream override; empty derives from the service
    /// hostname in the BFF.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub projection_stream: String,
    #[serde(
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub from_user: u64,
    #[serde(
        default,
        serialize_with = "serialize_optional_u64_string",
        deserialize_with = "deserialize_optional_u64_flexible",
        skip_serializing_if = "Option::is_none"
    )]
    pub to_user: Option<u64>,
}

fn default_perp_asset() -> String {
    "USDT".to_string()
}

fn default_perp_market_target() -> u64 {
    1
}

fn default_perp_market_instrument() -> u32 {
    1
}

fn default_perp_max_leverage() -> u32 {
    20
}

fn default_zero_decimal() -> String {
    "0".to_string()
}

fn default_perp_max_position() -> String {
    "1000000".to_string()
}

fn default_perp_max_order() -> String {
    "100000".to_string()
}

fn default_perp_maintenance_margin() -> String {
    "0.01".to_string()
}

fn default_perp_price_band_bps() -> u32 {
    500
}

fn default_perp_insurance_pool() -> u32 {
    1
}

fn default_perp_funding_interval_ms() -> u64 {
    8 * 60 * 60 * 1000
}

fn default_perp_funding_rate_cap() -> String {
    "0.01".to_string()
}

fn default_perp_max_mark_age_ms() -> u64 {
    5_000
}

fn default_perp_max_mark_deviation_bps() -> u32 {
    500
}

fn default_perp_worker_poll_ms() -> u64 {
    100
}

fn default_perp_worker_page_limit() -> u32 {
    128
}

// ---------------------------------------------------------------------------
// Delivery ledger service (inverse COIN-M quarterly futures)
// ---------------------------------------------------------------------------

/// A Raft-replicated delivery-futures ledger cell storing collateral,
/// positions, margin, insurance and settlement for a coin-margined contract
/// family (current + next quarter).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryLedgerService {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: DeliveryLedgerServiceSpec,
    #[serde(default)]
    pub status: DeliveryLedgerServiceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryLedgerServiceSpec {
    pub cell: String,
    pub image: String,
    /// Optional external host for the delivery ledger's read-only console.
    #[serde(default)]
    pub console_host: String,
    #[serde(default)]
    pub release: DeliveryLedgerRelease,
    /// Voter count: 1 for the lab default, odd numbers up to 9 for HA.
    #[serde(default = "default_delivery_ledger_replicas")]
    pub replicas: u16,
    #[serde(default = "default_delivery_ledger_storage")]
    pub storage: StorageSpec,
    #[serde(default = "default_delivery_ledger_api_port")]
    pub api_port: u16,
    #[serde(default = "default_delivery_ledger_instance_prefix")]
    pub instance_prefix: String,
    /// `LedgerService` name holding the spot escrow account.
    pub spot_ledger: String,
    /// Reserved spot user that holds the delivery escrow balance.
    #[serde(
        default = "default_escrow_user",
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub escrow_user: u64,
    /// Collateral/fee/settlement coin (the contracts' base asset, e.g. BTC).
    #[serde(default)]
    pub asset: String,
    /// Optional NATS subject prefix for mark/index fan-out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mark_nats_subject_prefix: String,
    #[serde(default = "default_true")]
    pub wal_sync: bool,
    #[serde(default = "default_perp_snapshot_logs")]
    pub snapshot_logs: u64,
    #[serde(default = "default_perp_snapshot_interval_ms")]
    pub snapshot_interval_ms: u64,
    #[serde(default = "default_perp_max_snapshot_bytes")]
    pub max_snapshot_bytes: u64,
    /// Per-cell read admission and weighted query budget (same knobs as perp).
    #[serde(default)]
    pub read_budget: DeliveryReadBudget,
    /// Delivery contracts served by this cell.
    #[serde(default)]
    pub contracts: Vec<DeliveryContractSpec>,
    /// Retired/superseded contracts kept as history and suppressed from
    /// quarter rematerialization. Contracts remain in `contracts` until the
    /// ledger reports `Delisted`, then the operator drains resources and
    /// removes the binding while this record remains.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_contracts: Vec<DeliveryRetiredContract>,
    /// Optional quarterly listing/rollover planner policy. Static `contracts`
    /// remain supported when absent or disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<DeliveryListingSpec>,
    /// User-ID ranges owned by this shard. Empty keeps single-shard behavior.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_ranges: Vec<UserRangeSpec>,
    /// Spot-ledger shards the collateral bridge routes through. Empty keeps
    /// the legacy single `spotLedger` address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spot_routes: Vec<SpotLedgerRoute>,
    #[serde(default)]
    pub workers: DeliveryLedgerWorkers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
}

impl DeliveryLedgerServiceSpec {
    pub fn mark_nats_prefix(&self, cell: &str, service: &str) -> String {
        let configured = self.mark_nats_subject_prefix.trim().trim_end_matches('.');
        if !configured.is_empty() {
            return configured.to_string();
        }
        format!("md.{}.{}", dns_label(cell), dns_label(service))
    }
}

/// Per-cell read budget shared with the perp ledger knobs.
pub type DeliveryReadBudget = PerpReadBudget;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryLedgerRelease {
    pub wire_version: u16,
    pub snapshot_version: u16,
}

impl Default for DeliveryLedgerRelease {
    fn default() -> Self {
        Self {
            wire_version: 1,
            snapshot_version: 1,
        }
    }
}

impl DeliveryLedgerRelease {
    pub fn can_roll_to(&self, target: &Self) -> bool {
        self.wire_version == target.wire_version && self.snapshot_version == target.snapshot_version
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryContractType {
    #[default]
    #[serde(
        alias = "CurrentQuarter",
        alias = "current_quarter",
        alias = "currentquarter"
    )]
    CurrentQuarter,
    #[serde(alias = "NextQuarter", alias = "next_quarter", alias = "nextquarter")]
    NextQuarter,
}

impl DeliveryContractType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CurrentQuarter => "currentQuarter",
            Self::NextQuarter => "nextQuarter",
        }
    }
}

/// Contract lifecycle status. Accepts PascalCase, lowercase and snake_case
/// spellings from CRs/manifests while serializing PascalCase for the ledger
/// bootstrap file (`Trading`, `CloseOnly`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum DeliveryContractStatus {
    Listed,
    #[default]
    Trading,
    CloseOnly,
    ExpiryHalt,
    Settling,
    Settled,
    Delisted,
}

impl DeliveryContractStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listed => "Listed",
            Self::Trading => "Trading",
            Self::CloseOnly => "CloseOnly",
            Self::ExpiryHalt => "ExpiryHalt",
            Self::Settling => "Settling",
            Self::Settled => "Settled",
            Self::Delisted => "Delisted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let normalized: String = value
            .trim()
            .chars()
            .filter(|ch| !matches!(ch, '_' | '-' | ' '))
            .flat_map(char::to_lowercase)
            .collect();
        match normalized.as_str() {
            "listed" => Some(Self::Listed),
            "trading" => Some(Self::Trading),
            "closeonly" => Some(Self::CloseOnly),
            "expiryhalt" | "expired" => Some(Self::ExpiryHalt),
            "settling" => Some(Self::Settling),
            "settled" => Some(Self::Settled),
            "delisted" => Some(Self::Delisted),
            _ => None,
        }
    }
}

impl<'de> serde::Deserialize<'de> for DeliveryContractStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value)
            .ok_or_else(|| de::Error::custom(format!("unknown delivery contract status {value:?}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryMarginTierSpec {
    #[serde(default = "default_delivery_tier_notional")]
    pub max_notional_base: String,
    #[serde(default = "default_delivery_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_delivery_maintenance_margin")]
    pub maintenance_margin_rate: String,
    #[serde(default = "default_zero_decimal")]
    pub maintenance_amount_base: String,
}

impl Default for DeliveryMarginTierSpec {
    fn default() -> Self {
        Self {
            max_notional_base: default_delivery_tier_notional(),
            max_leverage: default_delivery_max_leverage(),
            maintenance_margin_rate: default_delivery_maintenance_margin(),
            maintenance_amount_base: default_zero_decimal(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryMarkConfig {
    /// Fetch live index prices when true. Live fetch failures publish an
    /// unhealthy mark and never fall back to `mockIndex`.
    #[serde(default = "default_true")]
    pub live: bool,
    /// Deterministic offline index price consumed by `delivery-mark` only when
    /// `live` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mock_index: Option<String>,
}

impl Default for DeliveryMarkConfig {
    fn default() -> Self {
        Self {
            live: true,
            mock_index: None,
        }
    }
}

/// Quarterly listing/rollover policy on `DeliveryLedgerService.spec.listing`.
///
/// The operator computes the current and next quarter's last-Friday expiry
/// dates in UTC, deterministic contract/symbol ids and slugs, and materializes
/// the `TradingSymbol`/`SymbolDeployment`/`SymbolRoute` objects plus the
/// ledger's `contracts` union. Existing static `contracts` remain supported
/// when this block is absent or `enabled: false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryListingSpec {
    #[serde(default)]
    pub enabled: bool,
    /// Plan and report only; the operator materializer does not write.
    #[serde(default)]
    pub dry_run: bool,
    /// Month numbers whose last Friday is a quarterly expiry.
    #[serde(default = "default_delivery_quarter_months")]
    pub quarter_months: Vec<u32>,
    /// Supported expiry weekday (only `friday` is implemented).
    #[serde(default = "default_delivery_expiry_weekday")]
    pub expiry_weekday: String,
    /// UTC expiry/close time in `HH:MM` (for example `08:00`).
    #[serde(default = "default_delivery_expiry_time_utc")]
    pub expiry_time_utc: String,
    /// Delay after settlement before rollover promotes next quarter and lists
    /// a new next quarter.
    #[serde(default = "default_delivery_listing_delay_ms")]
    pub listing_delay_after_settlement_ms: u64,
    #[serde(default)]
    pub placement: DeliveryListingPlacement,
    #[serde(default)]
    pub contract: DeliveryListingContract,
}

impl Default for DeliveryListingSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            dry_run: false,
            quarter_months: default_delivery_quarter_months(),
            expiry_weekday: default_delivery_expiry_weekday(),
            expiry_time_utc: default_delivery_expiry_time_utc(),
            listing_delay_after_settlement_ms: default_delivery_listing_delay_ms(),
            placement: DeliveryListingPlacement::default(),
            contract: DeliveryListingContract::default(),
        }
    }
}

fn default_delivery_quarter_months() -> Vec<u32> {
    vec![3, 6, 9, 12]
}

fn default_delivery_expiry_weekday() -> String {
    "friday".to_string()
}

fn default_delivery_expiry_time_utc() -> String {
    "08:00".to_string()
}

fn default_delivery_listing_delay_ms() -> u64 {
    3_600_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryListingPlacement {
    /// Packed supervisor shard that hosts current + next quarter engines.
    #[serde(default)]
    pub shard: String,
    /// First contract/target id at `epoch_year` Q1; ids increase by quarter so
    /// retired ids/slugs are never reused.
    #[serde(default = "default_delivery_listing_first_contract_id")]
    pub first_contract_id: u32,
    /// First TradingSymbol id at `epoch_year` Q1; ids increase by quarter.
    #[serde(default = "default_delivery_listing_first_symbol_id")]
    pub first_symbol_id: u32,
    /// Quarter-id epoch year; `contractId = firstContractId + quarterOffset`.
    #[serde(default = "default_delivery_listing_epoch_year")]
    pub epoch_year: u32,
}

impl Default for DeliveryListingPlacement {
    fn default() -> Self {
        Self {
            shard: String::new(),
            first_contract_id: default_delivery_listing_first_contract_id(),
            first_symbol_id: default_delivery_listing_first_symbol_id(),
            epoch_year: default_delivery_listing_epoch_year(),
        }
    }
}

fn default_delivery_listing_first_contract_id() -> u32 {
    1
}

fn default_delivery_listing_first_symbol_id() -> u32 {
    101
}

fn default_delivery_listing_epoch_year() -> u32 {
    2026
}

/// Contract template cloned into each planned quarterly `DeliveryContractSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryListingContract {
    #[serde(default = "default_delivery_multiplier")]
    pub multiplier: String,
    #[serde(default = "default_delivery_price_tick")]
    pub price_tick: String,
    #[serde(default = "default_one")]
    pub qty_step: String,
    #[serde(default = "default_one")]
    pub min_order: String,
    #[serde(default = "default_delivery_max_order")]
    pub max_order: String,
    #[serde(default = "default_perp_max_position")]
    pub max_position: String,
    #[serde(default = "default_delivery_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_delivery_maker_fee")]
    pub maker_fee: String,
    #[serde(default = "default_delivery_taker_fee")]
    pub taker_fee: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_fee: Option<String>,
    #[serde(default = "default_delivery_liquidation_fee")]
    pub liquidation_fee: String,
    #[serde(default = "default_delivery_maintenance_margin")]
    pub maintenance_margin: String,
    #[serde(default = "default_zero_decimal")]
    pub maintenance_amount: String,
    #[serde(default)]
    pub margin_tiers: Vec<DeliveryMarginTierSpec>,
    #[serde(default = "default_perp_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_perp_insurance_pool")]
    pub insurance_pool: u32,
    #[serde(default = "default_delivery_cutoff_before_expiry_ms")]
    pub cutoff_before_expiry_ms: u64,
    #[serde(default = "default_delivery_settlement_window_ms")]
    pub settlement_window_ms: u64,
    #[serde(default = "default_delivery_min_settlement_samples")]
    pub min_settlement_samples: u32,
    #[serde(default = "default_delivery_settlement_delay_ms")]
    pub settlement_delay_ms: u64,
    #[serde(default)]
    pub settlement_sources: Vec<String>,
    #[serde(default)]
    pub delist_after_ms: u64,
    #[serde(default = "default_perp_max_mark_age_ms")]
    pub max_mark_age_ms: u64,
    #[serde(default = "default_perp_max_mark_deviation_bps")]
    pub max_mark_deviation_bps: u32,
    #[serde(default)]
    pub mark: DeliveryMarkConfig,
    #[serde(default = "default_delivery_base_decimals")]
    pub base_decimals: u8,
    #[serde(default = "default_delivery_quote_decimals")]
    pub quote_decimals: u8,
    #[serde(default = "default_delivery_listing_fee_asset_policy")]
    pub fee_asset_policy: FeeAssetPolicy,
    #[serde(default = "default_delivery_listing_stp")]
    pub stp: StpMode,
}

impl Default for DeliveryListingContract {
    fn default() -> Self {
        Self {
            multiplier: default_delivery_multiplier(),
            price_tick: default_delivery_price_tick(),
            qty_step: default_one(),
            min_order: default_one(),
            max_order: default_delivery_max_order(),
            max_position: default_perp_max_position(),
            max_leverage: default_delivery_max_leverage(),
            maker_fee: default_delivery_maker_fee(),
            taker_fee: default_delivery_taker_fee(),
            settlement_fee: None,
            liquidation_fee: default_delivery_liquidation_fee(),
            maintenance_margin: default_delivery_maintenance_margin(),
            maintenance_amount: default_zero_decimal(),
            margin_tiers: Vec::new(),
            price_band_bps: default_perp_price_band_bps(),
            insurance_pool: default_perp_insurance_pool(),
            cutoff_before_expiry_ms: default_delivery_cutoff_before_expiry_ms(),
            settlement_window_ms: default_delivery_settlement_window_ms(),
            min_settlement_samples: default_delivery_min_settlement_samples(),
            settlement_delay_ms: default_delivery_settlement_delay_ms(),
            settlement_sources: Vec::new(),
            delist_after_ms: 0,
            max_mark_age_ms: default_perp_max_mark_age_ms(),
            max_mark_deviation_bps: default_perp_max_mark_deviation_bps(),
            mark: DeliveryMarkConfig {
                live: false,
                mock_index: Some("60000".to_string()),
            },
            base_decimals: default_delivery_base_decimals(),
            quote_decimals: default_delivery_quote_decimals(),
            fee_asset_policy: default_delivery_listing_fee_asset_policy(),
            stp: default_delivery_listing_stp(),
        }
    }
}

fn default_delivery_settlement_delay_ms() -> u64 {
    5_000
}

fn default_delivery_base_decimals() -> u8 {
    8
}

fn default_delivery_quote_decimals() -> u8 {
    2
}

fn default_delivery_listing_fee_asset_policy() -> FeeAssetPolicy {
    FeeAssetPolicy::Quote
}

fn default_delivery_listing_stp() -> StpMode {
    StpMode::CancelResting
}

/// One inverse delivery contract served by a `DeliveryLedgerService`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryContractSpec {
    /// `TradingSymbol` name for the matching engine.
    pub symbol: String,
    /// Stable delivery-ledger target id shared by dispatcher, ingestor and BFF.
    #[serde(default = "default_perp_market_target")]
    pub target: u64,
    /// Replicated delivery contract id.
    #[serde(default = "default_perp_market_instrument")]
    pub contract: u32,
    /// Optional engine node id recorded on binds. Defaults to `target`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<u64>,
    #[serde(default)]
    pub contract_type: DeliveryContractType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_alias: Option<String>,
    #[serde(default = "default_delivery_multiplier")]
    pub multiplier: String,
    #[serde(default = "default_delivery_price_tick")]
    pub price_tick: String,
    #[serde(default = "default_one")]
    pub qty_step: String,
    #[serde(default = "default_one")]
    pub min_order: String,
    #[serde(default = "default_delivery_max_order")]
    pub max_order: String,
    #[serde(default = "default_perp_max_position")]
    pub max_position: String,
    #[serde(default = "default_delivery_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_delivery_maker_fee")]
    pub maker_fee: String,
    #[serde(default = "default_delivery_taker_fee")]
    pub taker_fee: String,
    /// Defaults to `taker_fee` when absent/empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_fee: Option<String>,
    #[serde(default = "default_delivery_liquidation_fee")]
    pub liquidation_fee: String,
    #[serde(default = "default_delivery_maintenance_margin")]
    pub maintenance_margin: String,
    #[serde(default = "default_zero_decimal")]
    pub maintenance_amount: String,
    #[serde(default)]
    pub margin_tiers: Vec<DeliveryMarginTierSpec>,
    #[serde(default = "default_perp_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_perp_insurance_pool")]
    pub insurance_pool: u32,
    pub expiry_ts: u64,
    /// Defaults to `expiry_ts` when zero.
    #[serde(default)]
    pub last_trade_ts: u64,
    /// Defaults to `expiry_ts + 5000` when zero.
    #[serde(default)]
    pub settlement_ts: u64,
    #[serde(default = "default_delivery_cutoff_before_expiry_ms")]
    pub cutoff_before_expiry_ms: u64,
    #[serde(default = "default_delivery_settlement_window_ms")]
    pub settlement_window_ms: u64,
    #[serde(default = "default_delivery_min_settlement_samples")]
    pub min_settlement_samples: u32,
    #[serde(default)]
    pub settlement_sources: Vec<String>,
    #[serde(default)]
    pub delist_after_ms: u64,
    #[serde(default)]
    pub status: DeliveryContractStatus,
    #[serde(default = "default_perp_max_mark_age_ms")]
    pub max_mark_age_ms: u64,
    #[serde(default = "default_perp_max_mark_deviation_bps")]
    pub max_mark_deviation_bps: u32,
    #[serde(default)]
    pub mark: DeliveryMarkConfig,
    /// Administrative close requested by the manager through the public
    /// contract-close endpoint. The expiry worker submits the atomic
    /// `AdminCloseContract` path instead of waiting for the expiry calendar.
    #[serde(default, skip_serializing_if = "is_false")]
    pub admin_close: bool,
    /// Optional explicit settlement price for the administrative close.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub admin_close_price: String,
}

/// Historical record of one retired delivery contract. Retained in
/// `DeliveryLedgerService.spec.retiredContracts` after cleanup so the planner
/// never reuses its id/slug and audit/history stays visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryRetiredContract {
    pub contract: u32,
    #[serde(default)]
    pub symbol: String,
    /// When the retirement/close was requested or materialized (Unix ms).
    #[serde(default)]
    pub retired_at_ms: u64,
}

impl DeliveryContractSpec {
    pub fn engine_id(&self) -> u64 {
        self.engine_id.unwrap_or(self.target)
    }

    pub fn effective_last_trade_ts(&self) -> u64 {
        if self.last_trade_ts == 0 {
            self.expiry_ts
        } else {
            self.last_trade_ts
        }
    }

    pub fn effective_settlement_ts(&self) -> u64 {
        if self.settlement_ts == 0 {
            self.expiry_ts.saturating_add(5_000)
        } else {
            self.settlement_ts
        }
    }

    pub fn effective_settlement_fee(&self) -> String {
        self.settlement_fee
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| self.taker_fee.clone())
    }

    /// Resolved margin tiers: an explicit list or the single default tier
    /// derived from `maxLeverage`/`maintenanceMargin`/`maintenanceAmount`.
    pub fn effective_margin_tiers(&self) -> Vec<DeliveryMarginTierSpec> {
        if self.margin_tiers.is_empty() {
            vec![DeliveryMarginTierSpec {
                max_notional_base: default_delivery_tier_notional(),
                max_leverage: self.max_leverage,
                maintenance_margin_rate: self.maintenance_margin.clone(),
                maintenance_amount_base: self.maintenance_amount.clone(),
            }]
        } else {
            self.margin_tiers.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryLedgerWorkers {
    #[serde(default = "default_true")]
    pub dispatcher: bool,
    #[serde(default = "default_true")]
    pub ingestor: bool,
    #[serde(default = "default_true")]
    pub bridge: bool,
    #[serde(default = "default_true")]
    pub mark: bool,
    #[serde(default = "default_true")]
    pub expiry: bool,
    #[serde(default = "default_true")]
    pub liquidator: bool,
    #[serde(default = "default_delivery_worker_poll_ms")]
    pub poll_ms: u64,
    #[serde(default = "default_delivery_page_limit")]
    pub page_limit: u32,
    /// Start each target at the oldest retained engine event when no cursor
    /// exists so a new or rotated contract cannot miss fills dispatched
    /// before the ingestor's first tick. A restarted ingestor resumes from its
    /// replicated cursor.
    #[serde(default = "default_true")]
    pub start_at_oldest: bool,
    #[serde(default = "default_delivery_expiry_interval_ms")]
    pub expiry_interval_ms: u64,
    #[serde(default = "default_option_expiry_max_positions")]
    pub expiry_max_positions: u32,
    #[serde(default = "default_delivery_liquidator_interval_ms")]
    pub liquidator_interval_ms: u64,
    #[serde(default = "default_delivery_max_decisions")]
    pub max_decisions: u32,
    #[serde(default = "default_delivery_mark_interval_ms")]
    pub mark_interval_ms: u64,
    #[serde(default = "default_delivery_mark_checkpoint_ms")]
    pub mark_checkpoint_ms: u64,
    #[serde(default = "default_delivery_reconcile_ms")]
    pub reconcile_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_resources: Option<Resources>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
}

impl Default for DeliveryLedgerWorkers {
    fn default() -> Self {
        Self {
            dispatcher: true,
            ingestor: true,
            bridge: true,
            mark: true,
            expiry: true,
            liquidator: true,
            poll_ms: default_delivery_worker_poll_ms(),
            page_limit: default_delivery_page_limit(),
            start_at_oldest: true,
            expiry_interval_ms: default_delivery_expiry_interval_ms(),
            expiry_max_positions: default_option_expiry_max_positions(),
            liquidator_interval_ms: default_delivery_liquidator_interval_ms(),
            max_decisions: default_delivery_max_decisions(),
            mark_interval_ms: default_delivery_mark_interval_ms(),
            mark_checkpoint_ms: default_delivery_mark_checkpoint_ms(),
            reconcile_ms: default_delivery_reconcile_ms(),
            supervisor_resources: None,
            resources: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryLedgerServiceStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub contracts: u32,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_image: Option<String>,
}

fn default_delivery_ledger_replicas() -> u16 {
    1
}

fn default_delivery_ledger_storage() -> StorageSpec {
    StorageSpec {
        class_name: "local-path".to_string(),
        size: "1Gi".to_string(),
    }
}

fn default_delivery_ledger_api_port() -> u16 {
    7500
}

fn default_delivery_ledger_instance_prefix() -> String {
    "delivery".to_string()
}

fn default_delivery_multiplier() -> String {
    "100".to_string()
}

fn default_delivery_price_tick() -> String {
    "0.1".to_string()
}

fn default_delivery_max_order() -> String {
    "1000000".to_string()
}

fn default_delivery_max_leverage() -> u32 {
    20
}

fn default_delivery_maker_fee() -> String {
    "0.0002".to_string()
}

fn default_delivery_taker_fee() -> String {
    "0.0005".to_string()
}

fn default_delivery_liquidation_fee() -> String {
    "0.01".to_string()
}

fn default_delivery_maintenance_margin() -> String {
    "0.01".to_string()
}

fn default_delivery_tier_notional() -> String {
    "1000000".to_string()
}

fn default_delivery_cutoff_before_expiry_ms() -> u64 {
    600_000
}

fn default_delivery_settlement_window_ms() -> u64 {
    1_800_000
}

fn default_delivery_min_settlement_samples() -> u32 {
    1_800
}

fn default_delivery_worker_poll_ms() -> u64 {
    100
}

fn default_delivery_page_limit() -> u32 {
    128
}

fn default_delivery_expiry_interval_ms() -> u64 {
    5_000
}

fn default_delivery_liquidator_interval_ms() -> u64 {
    2_000
}

fn default_delivery_mark_interval_ms() -> u64 {
    1_000
}

fn default_delivery_mark_checkpoint_ms() -> u64 {
    2_000
}

fn default_delivery_reconcile_ms() -> u64 {
    10_000
}

fn default_delivery_max_decisions() -> u32 {
    32
}

/// WebSocket/HTTP port exposed by the per-cell delivery mark worker.
pub const DELIVERY_MARK_PORT: u16 = 7505;

// ---------------------------------------------------------------------------
// Trading terminal
// ---------------------------------------------------------------------------

/// A stateless React trading terminal (SPA behind nginx), rendered as a
/// Deployment/Service/Ingress/HPA by the operator. The terminal is a client of
/// the market-data WebSocket service and the order-system BFF; it never talks
/// to an engine directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingTerminal {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: TradingTerminalSpec,
    #[serde(default)]
    pub status: TradingTerminalStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingTerminalSpec {
    pub cell: String,
    /// Digest-pinned (or tagged) terminal image.
    pub image: String,
    #[serde(default = "default_trading_terminal_replicas")]
    pub replicas: u16,
    /// Horizontal Pod Autoscaler policy. Enabled by default with a minimum of one replica.
    #[serde(default)]
    pub autoscaling: TradingTerminalAutoscaling,
    /// Container port inside the terminal pod.
    #[serde(default = "default_trading_terminal_port")]
    pub port: u16,
    /// Optional Ingress host; empty means no Ingress is rendered.
    #[serde(default)]
    pub ingress: String,
    #[serde(default)]
    pub tls_secret: String,
    /// Market-data WebSocket service upstream, proxied same-origin at `/md/*`.
    #[serde(default = "default_trading_terminal_md_upstream")]
    pub md_upstream: String,
    /// Order-system BFF upstream, proxied same-origin at `/api/v1/*` and the other product prefixes.
    #[serde(default = "default_trading_terminal_desk_upstream")]
    pub desk_upstream: String,
    /// DNS resolver for the nginx variable `proxy_pass`. Empty resolves from `/etc/resolv.conf`.
    #[serde(default)]
    pub dns_upstream: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
    /// Image replaced by the last image update; reserved for a future rollback action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_image: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingTerminalAutoscaling {
    #[serde(default = "default_trading_terminal_min_replicas")]
    pub min_replicas: u16,
    /// Upper bound; `0` derives it from `spec.replicas`.
    #[serde(default)]
    pub max_replicas: u16,
    #[serde(default = "default_trading_terminal_target_cpu")]
    pub target_cpu_utilization: u16,
}

impl Default for TradingTerminalAutoscaling {
    fn default() -> Self {
        Self {
            min_replicas: default_trading_terminal_min_replicas(),
            max_replicas: 0,
            target_cpu_utilization: default_trading_terminal_target_cpu(),
        }
    }
}

impl TradingTerminalSpec {
    /// Effective HPA minimum, never below one.
    pub fn min_replicas(&self) -> u16 {
        self.autoscaling.min_replicas.max(1)
    }

    /// Effective HPA maximum. `0` means the configured replica count.
    pub fn max_replicas(&self) -> u16 {
        if self.autoscaling.max_replicas == 0 {
            self.replicas.max(self.min_replicas())
        } else {
            self.autoscaling.max_replicas.max(self.min_replicas())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradingTerminalStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub message: String,
}

impl Default for TradingTerminalStatus {
    fn default() -> Self {
        Self {
            phase: Phase::Pending,
            conditions: Vec::new(),
            replicas: 0,
            ready_replicas: 0,
            url: String::new(),
            message: String::new(),
        }
    }
}

pub fn default_trading_terminal_replicas() -> u16 {
    1
}

pub fn default_trading_terminal_port() -> u16 {
    8080
}

pub fn default_trading_terminal_md_upstream() -> String {
    "http://global-marketdata.match-eu-1.svc.cluster.local:24804".to_string()
}

pub fn default_trading_terminal_desk_upstream() -> String {
    "http://orders.match-eu-1.svc.cluster.local:24300".to_string()
}

pub fn default_trading_terminal_min_replicas() -> u16 {
    1
}

pub fn default_trading_terminal_target_cpu() -> u16 {
    70
}

// ---------------------------------------------------------------------------
// Operation, Backup, ClusterTemplate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum OperationKind {
    AddSymbol,
    RemoveSymbol,
    MigrateSymbol,
    Scale,
    Upgrade,
    Snapshot,
    Backup,
    TransferLeader,
    Pause,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub name: String,
    pub spec: OperationSpec,
    #[serde(default)]
    pub status: OperationStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationSpec {
    pub shard_ref: String,
    pub kind: OperationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_image: Option<String>,
    #[serde(default)]
    pub strategy: UpgradeStrategy,
    #[serde(default)]
    pub idempotency_key: String,
    #[serde(default)]
    pub requested_by: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OperationStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub completed_steps: u16,
    #[serde(default)]
    pub total_steps: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub name: String,
    pub spec: BackupSpec,
    #[serde(default)]
    pub status: BackupStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSpec {
    pub shard_ref: String,
    #[serde(default)]
    pub mode: BackupMode,
    #[serde(default)]
    pub volume_group_snapshot_class: String,
    pub destination: String,
    #[serde(default)]
    pub quiesce: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BackupMode {
    #[default]
    VolumeGroup,
    Volume,
    Logical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BackupStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_group_snapshot: Option<String>,
    #[serde(default)]
    pub processes: Vec<BackupProcessStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupProcessStatus {
    pub name: String,
    #[serde(default)]
    pub snapshot_index: u64,
    #[serde(default)]
    pub last_log_index: u64,
    #[serde(default)]
    pub last_purged: u64,
    #[serde(default)]
    pub log_state_sha256: String,
    #[serde(default)]
    pub snapshot_sha256: String,
    #[serde(default)]
    pub wal_bytes: u64,
    #[serde(default)]
    pub s3_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_tested_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterTemplate {
    pub name: String,
    pub spec: TemplateSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateSpec {
    #[serde(default = "default_replicas")]
    pub replicas: u8,
    #[serde(default)]
    pub packing: Packing,
    pub image: String,
    #[serde(default)]
    pub storage: StorageSpec,
    #[serde(default)]
    pub default_process_resources: Resources,
    #[serde(default)]
    pub raft: RaftSettings,
    #[serde(default)]
    pub network: NetworkSettings,
}

impl Default for TemplateSpec {
    fn default() -> Self {
        Self {
            replicas: default_replicas(),
            packing: Packing::default(),
            image: crate::DEFAULT_IMAGE.to_string(),
            storage: StorageSpec::default(),
            default_process_resources: Resources::default(),
            raft: RaftSettings::default(),
            network: NetworkSettings::default(),
        }
    }
}

/// Built-in template used by the GUI when no template CR is present.
pub fn default_template() -> ClusterTemplate {
    ClusterTemplate {
        name: "prod-fx-packed".to_string(),
        spec: TemplateSpec::default(),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Sanitize a string into a DNS-1123 label (max 63 chars).
pub fn dns_label(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_dash = false;
    for ch in input.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.truncate(63);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "x".to_string() } else { out }
}

/// Kubernetes port names are capped at 15 characters, lowercase alphanumeric or `-`.
pub fn port_name(prefix: &str, slot: u16) -> String {
    let name = format!("{prefix}-{slot}");
    name.chars().take(15).collect()
}

/// Parse the `endpoint=host:port` of an Aeron channel such as
/// `aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1`.
pub fn aeron_channel_endpoint(channel: &str) -> Option<(String, u16)> {
    let endpoint = channel.split('|').next()?.split("endpoint=").nth(1)?;
    let (host, port) = endpoint.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

/// One named `key=value` parameter from an Aeron channel's URI parameters.
pub fn aeron_channel_param<'a>(channel: &'a str, key: &str) -> Option<&'a str> {
    let query = channel.split_once('?')?.1;
    query
        .split('|')
        .chain(query.split('&'))
        .filter_map(|part| part.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

/// Whether the endpoint is an IPv4 multicast address (224.0.0.0/4).
pub fn is_multicast_ipv4(host: &str) -> bool {
    let Ok(address) = host.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    address.is_multicast()
}

/// Stable fingerprint of the symbol configuration the operator applies through
/// `ConfigureSymbol`. It is a non-cryptographic FNV-1a hash of the canonical JSON so the
/// manager, the operator and `/read symbol_config` comparisons in tests agree without pulling
/// in a hashing dependency.
pub fn config_fingerprint(spec: &TradingSymbolSpec) -> String {
    // Market hours are an order-system admission/display policy, not engine
    // symbol configuration. Editing the calendar must not schedule a
    // ConfigureSymbol write or change the engine's config hash.
    fingerprint(&spec.engine_config())
}

/// Non-cryptographic FNV-1a fingerprint of any serializable value.
///
/// Used for stable, cheap change detection (symbol configs, rendered ConfigMaps) without a
/// hashing dependency.
pub fn fingerprint<T: Serialize + ?Sized>(value: &T) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Desired configuration hash for a deployment: an explicit `spec.configHash` wins, otherwise
/// the fingerprint of the bound symbol spec.
pub fn desired_config_hash(deployment: &SymbolDeployment, symbol: &TradingSymbol) -> String {
    if deployment.spec.config_hash.is_empty() {
        config_fingerprint(&symbol.spec)
    } else {
        deployment.spec.config_hash.clone()
    }
}

// ---------------------------------------------------------------------------
// Options reference data and ledger cells
// ---------------------------------------------------------------------------

/// One options underlying/index identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionUnderlying {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OptionUnderlyingSpec,
    #[serde(default)]
    pub status: PhaseStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionUnderlyingSpec {
    /// Base/index code, e.g. `QQQ`.
    pub code: String,
    /// Premium/settlement asset, e.g. `USD`.
    #[serde(default = "default_option_quote")]
    pub quote: String,
    #[serde(default = "default_option_quote")]
    pub settlement: String,
    #[serde(default)]
    pub index_sources: Vec<String>,
    #[serde(default)]
    pub description: String,
}

fn default_option_quote() -> String {
    "USD".to_string()
}

/// One expiry calendar entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionExpiry {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OptionExpirySpec,
    #[serde(default)]
    pub status: PhaseStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionExpirySpec {
    pub expiry_ts: u64,
    pub last_trade_ts: u64,
    pub settlement_ts: u64,
    /// Session open. `0` means trade immediately after listing.
    #[serde(default)]
    pub open_ts: u64,
    /// Close-only lead time before `lastTradeTs`.
    #[serde(default = "default_option_cutoff_ms")]
    pub cutoff_ms: u64,
    #[serde(default)]
    pub settlement_delay_ms: u64,
    #[serde(default)]
    pub delist_after_ms: u64,
    /// Settlement source URLs returning `{price,tsMs}`.
    #[serde(default)]
    pub settlement_sources: Vec<String>,
    /// Optional static settlement price for a lab/demo cell.
    #[serde(default)]
    pub settlement_price: String,
    #[serde(default = "default_option_min_sources")]
    pub min_sources: usize,
    #[serde(default = "default_option_quorum_bps")]
    pub quorum_bps: f64,
    #[serde(default = "default_option_source_age_ms")]
    pub max_source_age_ms: u64,
    #[serde(default = "default_true")]
    pub auto_exercise: bool,
    /// Administrative chain close requested by the manager. The expiry
    /// worker uses the atomic `AdminCloseContract` path instead of the normal
    /// expiry calendar: it expires orders, settles positions and delists the
    /// ledger contract before the operator removes bindings/workers.
    #[serde(default, skip_serializing_if = "is_false")]
    pub admin_close: bool,
    /// Optional explicit underlying settlement price for an administrative
    /// close. Empty uses the contract expiry fallback or the ledger's fresh
    /// replicated risk checkpoint.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub admin_close_price: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_option_cutoff_ms() -> u64 {
    300_000
}

fn default_option_min_sources() -> usize {
    2
}

fn default_option_quorum_bps() -> f64 {
    50.0
}

fn default_option_source_age_ms() -> u64 {
    5_000
}

/// One strike/series contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionSeries {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OptionSeriesSpec,
    #[serde(default)]
    pub status: PhaseStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionSeriesSpec {
    /// `OptionUnderlying` name.
    pub underlying: String,
    /// `OptionExpiry` name.
    pub expiry: String,
    /// `TradingSymbol` name for the dedicated engine.
    pub symbol: String,
    /// Strike price in the quote asset per share.
    pub strike: String,
    /// `call` or `put`.
    pub right: String,
    #[serde(default = "default_option_multiplier")]
    pub multiplier: String,
    pub price_tick: String,
    #[serde(default = "default_option_qty_step")]
    pub qty_step: String,
    #[serde(default = "default_option_min_order")]
    pub min_order: String,
    #[serde(default = "default_option_max_order")]
    pub max_order: String,
    #[serde(default = "default_option_max_position")]
    pub max_position: String,
    #[serde(default = "default_option_max_order")]
    pub max_exercise: String,
    #[serde(default = "default_zero")]
    pub maker_fee: String,
    #[serde(default = "default_zero")]
    pub taker_fee: String,
    #[serde(default = "default_zero")]
    pub exercise_fee: String,
    #[serde(default = "default_zero")]
    pub settlement_fee: String,
    #[serde(default = "default_option_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_option_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_option_insurance_pool")]
    pub insurance_pool: u32,
    #[serde(default)]
    pub exercise_style: String,
    #[serde(default)]
    pub settlement_style: String,
    #[serde(default = "default_generation")]
    pub generation: u32,
}

fn default_option_multiplier() -> String {
    "100".to_string()
}
fn default_option_qty_step() -> String {
    "1".to_string()
}
fn default_option_min_order() -> String {
    "1".to_string()
}
fn default_option_max_order() -> String {
    "1000".to_string()
}
fn default_option_max_position() -> String {
    "10000".to_string()
}
fn default_option_price_band_bps() -> u32 {
    500
}
fn default_option_max_leverage() -> u32 {
    5
}
fn default_option_insurance_pool() -> u32 {
    1
}

/// Canonical public option symbol: `QQQ-261225-500-C` / `QQQ-261225-500-P`.
///
/// The CR/engine name stays a lowercase Kubernetes-safe identifier; this is
/// the Binance-compatible label the BFF and terminal already expose.
pub fn option_display_symbol(
    underlying: &str,
    expiry_ts: u64,
    strike: &str,
    right: &str,
) -> String {
    format!(
        "{}-{}-{}-{}",
        option_underlying_base(underlying),
        option_yymmdd(expiry_ts),
        option_strike_text(strike),
        option_right_code(right)
    )
}

/// Canonical public delivery label: `BTC-USD-261225`, using the contract's
/// expiry date in UTC while the CR/engine symbol stays lowercase.
pub fn delivery_display_symbol(base: &str, quote: &str, expiry_ts: u64) -> String {
    format!(
        "{}-{}-{}",
        base.trim().to_ascii_uppercase(),
        quote.trim().to_ascii_uppercase(),
        option_yymmdd(expiry_ts)
    )
}

/// `QQQUSD`, `qqq/usd` and `QQQ` all reduce to `QQQ`.
fn option_underlying_base(value: &str) -> String {
    let compact: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    for suffix in ["USDT", "USDC", "USD"] {
        if compact.len() > suffix.len() && compact.ends_with(suffix) {
            return compact[..compact.len() - suffix.len()].to_string();
        }
    }
    compact
}

/// Keep the decimal exact while dropping insignificant trailing zeros.
fn option_strike_text(value: &str) -> String {
    let text = value.trim();
    match text.split_once('.') {
        Some((whole, fraction)) => {
            let fraction = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{fraction}")
            }
        }
        None => text.to_string(),
    }
}

fn option_right_code(value: &str) -> &'static str {
    let value = value.trim();
    if value.eq_ignore_ascii_case("put") || value.eq_ignore_ascii_case("p") {
        "P"
    } else {
        "C"
    }
}

/// Unix milliseconds to `YYMMDD` in UTC.
fn option_yymmdd(ts_ms: u64) -> String {
    let (year, month, day) = civil_from_days((ts_ms / 86_400_000) as i64);
    format!("{:02}{:02}{:02}", year % 100, month, day)
}

/// Howard Hinnant's days-from-civil inverse, valid for the Unix epoch range.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

/// Per-underlying options margin policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionsRiskPolicy {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OptionsRiskPolicySpec,
    #[serde(default)]
    pub status: PhaseStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionsRiskPolicySpec {
    /// `OptionUnderlying` name.
    pub underlying: String,
    #[serde(default = "default_option_standard_leverage")]
    pub max_leverage_standard: u32,
    #[serde(default = "default_option_mm_leverage")]
    pub max_leverage_market_maker: u32,
    #[serde(default = "default_option_im_floor")]
    pub im_floor_rate: String,
    #[serde(default = "default_option_mm_floor")]
    pub mm_floor_rate: String,
    #[serde(default = "default_one")]
    pub im_buffer: String,
    #[serde(default = "default_one")]
    pub mm_buffer: String,
    #[serde(default = "default_zero")]
    pub max_short_notional_per_account: String,
    #[serde(default = "default_zero")]
    pub max_short_contracts_per_contract: String,
    #[serde(default = "default_zero")]
    pub max_open_interest_per_contract: String,
    #[serde(default = "default_option_close_only_health")]
    pub close_only_health: String,
    #[serde(default = "default_option_liquidation_health")]
    pub liquidation_health: String,
    #[serde(default = "default_zero")]
    pub liquidation_penalty: String,
    #[serde(default = "default_option_risk_age_ms")]
    pub max_risk_age_ms: u64,
}

fn default_option_standard_leverage() -> u32 {
    5
}
fn default_option_mm_leverage() -> u32 {
    8
}
fn default_option_im_floor() -> String {
    "0.05".to_string()
}
fn default_option_mm_floor() -> String {
    "0.03".to_string()
}
fn default_option_close_only_health() -> String {
    "1.25".to_string()
}
fn default_option_liquidation_health() -> String {
    "1.00".to_string()
}
fn default_option_risk_age_ms() -> u64 {
    5_000
}
fn default_one() -> String {
    "1".to_string()
}

fn default_zero() -> String {
    "0".to_string()
}

fn default_engine_id() -> u64 {
    1
}

/// One contract binding in an options ledger cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionContractBinding {
    pub contract: u32,
    /// Replicated options-ledger target id.
    pub target: u64,
    /// `OptionSeries` name.
    pub series: String,
    /// Engine Raft node id for the single-target dispatcher/ingestor.
    #[serde(default = "default_engine_id")]
    pub engine_id: u64,
}

/// Options ledger Raft cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionLedgerService {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: OptionLedgerServiceSpec,
    #[serde(default)]
    pub status: OptionLedgerServiceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionLedgerServiceSpec {
    pub cell: String,
    pub image: String,
    /// Optional console host for the options ledger's read-only `/console/` UI.
    #[serde(default)]
    pub console_host: String,
    #[serde(default)]
    pub release: OptionLedgerRelease,
    #[serde(default = "default_option_ledger_replicas")]
    pub replicas: u16,
    #[serde(default = "default_ledger_storage")]
    pub storage: StorageSpec,
    #[serde(default = "default_option_ledger_api_port")]
    pub api_port: u16,
    #[serde(default = "default_option_ledger_instance_prefix")]
    pub instance_prefix: String,
    /// `LedgerService` name that holds the spot escrow account.
    pub spot_ledger: String,
    #[serde(
        default = "default_escrow_user",
        serialize_with = "serialize_u64_string",
        deserialize_with = "deserialize_u64_flexible"
    )]
    pub escrow_user: u64,
    #[serde(default = "default_option_asset")]
    pub asset: String,
    #[serde(default = "default_true")]
    pub wal_sync: bool,
    #[serde(default = "default_perp_snapshot_logs")]
    pub snapshot_logs: u64,
    #[serde(default = "default_perp_snapshot_interval_ms")]
    pub snapshot_interval_ms: u64,
    #[serde(default = "default_perp_max_snapshot_bytes")]
    pub max_snapshot_bytes: u64,
    /// `OptionsRiskPolicy` name published by the ledger bootstrap.
    #[serde(default)]
    pub risk_policy: String,
    /// Contract bindings. Each contract has one dedicated engine shard.
    #[serde(default)]
    pub contracts: Vec<OptionContractBinding>,
    /// Spot-ledger shards the collateral bridge should route through. Empty
    /// keeps the legacy single `spotLedger` address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spot_routes: Vec<SpotLedgerRoute>,
    /// Optional daily/weekly chain planner. Disabled by default so an existing
    /// cell renders exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<OptionListingSpec>,
    #[serde(default)]
    pub workers: OptionLedgerWorkers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionLedgerRelease {
    pub wire_version: u16,
    pub snapshot_version: u16,
}

impl Default for OptionLedgerRelease {
    fn default() -> Self {
        Self {
            wire_version: 2,
            snapshot_version: 2,
        }
    }
}

impl OptionLedgerRelease {
    pub fn can_roll_to(&self, target: &Self) -> bool {
        self.wire_version == target.wire_version && self.snapshot_version == target.snapshot_version
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OptionWorkerMode {
    /// Legacy compatibility mode: one Deployment per expiry/risk process.
    /// Kept for isolation/diagnostics; not the default for a new cell.
    PerContract,
    /// One combined supervisor pod for expiry/risk children and the
    /// dispatcher/ingestor/bridge singletons. A batched child drives every
    /// contract in the cell, so a chain rotation changes one ConfigMap entry
    /// instead of adding two processes per contract.
    #[default]
    Supervisor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionLedgerWorkers {
    #[serde(default = "default_true")]
    pub ingestor: bool,
    #[serde(default = "default_true")]
    pub dispatcher: bool,
    #[serde(default = "default_true")]
    pub bridge: bool,
    #[serde(default = "default_true")]
    pub expiry: bool,
    #[serde(default = "default_true")]
    pub risk: bool,
    #[serde(default = "default_option_page_limit")]
    pub page_limit: usize,
    #[serde(default = "default_option_poll_ms")]
    pub poll_ms: u64,
    #[serde(default = "default_option_risk_interval_ms")]
    pub risk_interval_ms: u64,
    #[serde(default = "default_option_risk_max_decisions")]
    pub risk_max_decisions: usize,
    #[serde(default = "default_option_expiry_max_positions")]
    pub expiry_max_positions: u32,
    #[serde(default)]
    pub risk_execution_bps: u32,
    /// Contracts driven by one batched risk/expiry process. `0` (default)
    /// keeps one process per worker type for the whole cell; a positive value
    /// shards a very large chain into bounded worker batches.
    #[serde(default)]
    pub contracts_per_worker: usize,
    /// Supervisor child starts/stops per reconcile tick. A catalog revision
    /// that rewrites many worker specs rolls in bounded batches instead of
    /// restarting every child at once.
    #[serde(default = "default_option_rollout_batch")]
    pub rollout_batch: usize,
    /// Worker placement: one Deployment per contract (legacy) or one combined
    /// supervisor pod hosting expiry/risk children plus dispatcher/ingestor/bridge.
    #[serde(default)]
    pub mode: OptionWorkerMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_resources: Option<Resources>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
}

impl Default for OptionLedgerWorkers {
    fn default() -> Self {
        Self {
            ingestor: true,
            dispatcher: true,
            bridge: true,
            expiry: true,
            risk: true,
            page_limit: 128,
            // Idle worker/long-poll cadence. Engine event long-polls still
            // return as soon as the event log advances, so this bounds idle
            // polling rather than fill delivery.
            poll_ms: 1_000,
            // One risk scan per two marks; the replicated mark/checkpoint
            // cadence is 1s and the ledger re-validates every decision.
            risk_interval_ms: 2_000,
            risk_max_decisions: 32,
            expiry_max_positions: 1_000,
            risk_execution_bps: 0,
            contracts_per_worker: 0,
            rollout_batch: default_option_rollout_batch(),
            mode: OptionWorkerMode::PerContract,
            supervisor_resources: None,
            resources: None,
        }
    }
}

fn default_option_page_limit() -> usize {
    128
}
fn default_option_poll_ms() -> u64 {
    1_000
}
fn default_option_risk_interval_ms() -> u64 {
    2_000
}
fn default_option_risk_max_decisions() -> usize {
    32
}

fn default_option_expiry_max_positions() -> u32 {
    1_000
}
fn default_option_rollout_batch() -> usize {
    8
}
fn default_option_ledger_replicas() -> u16 {
    3
}
fn default_option_ledger_api_port() -> u16 {
    7400
}
fn default_option_ledger_instance_prefix() -> String {
    "options".to_string()
}
fn default_option_asset() -> String {
    "USD".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptionLedgerServiceStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub replicas: u16,
    #[serde(default)]
    pub ready_replicas: u16,
    #[serde(default)]
    pub contracts: u32,
    /// Number of derived MarketDataRegistration objects currently present.
    #[serde(default)]
    pub registered_contracts: u32,
    /// Every contract is registered and its market-data symbol reports ready.
    #[serde(default)]
    pub discovery_ready: bool,
    /// Per-contract listing/expiry phase.
    #[serde(default)]
    pub listings: Vec<OptionListingStatus>,
    /// Compact chain summary written by the listing planner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<OptionChainStatus>,
    /// Snapshot of the per-expiry clone template. The operator records this
    /// while the template `SymbolShard` exists so future date shards can still
    /// be cloned after an expired template shard itself is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_shard: Option<OptionShardTemplate>,
    #[serde(default)]
    pub previous_image: Option<String>,
    #[serde(default)]
    pub previous_release: Option<OptionLedgerRelease>,
    #[serde(default)]
    pub message: String,
}

/// Immutable copy of the supervisor shard spec used as the per-expiry clone
/// template on an `OptionLedgerService` status. Keeping it in status lets
/// retirement delete an expired template `SymbolShard` without breaking future
/// daily-chain materialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptionShardTemplate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub spec: ShardSpec,
}

/// Minimal phase/status wrapper for reference-data CRDs.
/// One contract's listing/expiry phase in an options ledger status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingStatus {
    pub contract: u32,
    pub target: u64,
    pub series: String,
    pub phase: Phase,
    pub expiry_ts: u64,
    pub message: String,
}

impl Default for OptionListingStatus {
    fn default() -> Self {
        Self {
            contract: 0,
            target: 0,
            series: String::new(),
            phase: Phase::Pending,
            expiry_ts: 0,
            message: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PhaseStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub message: String,
}

/// Daily/weekly chain planner policy on `OptionLedgerService.spec.listing`.
/// Every field is additive; a cell without this block renders exactly as
/// before and the planner is inert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingSpec {
    #[serde(default)]
    pub enabled: bool,
    /// Plan and report only; no object is written.
    #[serde(default)]
    pub dry_run: bool,
    /// `daily` or `weekly`. Weekly dates expire on `expiryWeekday`, rolling
    /// back to the previous trading day when that weekday is a holiday.
    #[serde(default = "default_listing_cadence")]
    pub cadence: String,
    /// Weekday for `cadence: weekly` (`Mon`..`Fri`). Defaults to Friday.
    #[serde(default = "default_listing_expiry_weekday")]
    pub expiry_weekday: String,
    /// Session timezone. `UTC` and `America/New_York` are supported.
    #[serde(default = "default_listing_timezone")]
    pub timezone: String,
    /// `OptionUnderlying.name` (lowercase CR name, e.g. `qqq`).
    #[serde(default)]
    pub underlying: String,
    #[serde(default)]
    pub session: OptionListingSession,
    #[serde(default)]
    pub calendar: OptionListingCalendar,
    #[serde(default)]
    pub strike: OptionListingStrike,
    #[serde(default)]
    pub contract: OptionListingContract,
    #[serde(default)]
    pub settlement: OptionListingSettlement,
    #[serde(default)]
    pub placement: OptionListingPlacement,
    #[serde(default)]
    pub retention: OptionListingRetention,
    /// Generated date suffixes (`YYMMDD`) the operator retired. The planner
    /// suppresses these dates so an early-closed chain or a clock race cannot
    /// rematerialize them. Empty for cells that never retired a date.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_dates: Vec<String>,
}

fn default_listing_cadence() -> String {
    "daily".to_string()
}

fn default_listing_expiry_weekday() -> String {
    "friday".to_string()
}

fn default_listing_timezone() -> String {
    "America/New_York".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingSession {
    #[serde(default = "default_listing_open_time")]
    pub open_time: String,
    #[serde(default = "default_listing_expiry_time")]
    pub expiry_time: String,
    #[serde(default = "default_option_cutoff_ms")]
    pub cutoff_ms: u64,
    #[serde(default = "default_listing_settlement_delay_ms")]
    pub settlement_delay_ms: u64,
    #[serde(default = "default_listing_delist_after_ms")]
    pub delist_after_ms: u64,
    /// Trading days between the listing time and the expiry date.
    #[serde(default = "default_listing_lead_days")]
    pub listing_lead_trading_days: u32,
    #[serde(default = "default_listing_delay_ms")]
    pub listing_delay_ms: u64,
    #[serde(default = "default_listing_live_expiries")]
    pub live_expiries: u32,
}

impl Default for OptionListingSession {
    fn default() -> Self {
        Self {
            open_time: default_listing_open_time(),
            expiry_time: default_listing_expiry_time(),
            cutoff_ms: default_option_cutoff_ms(),
            settlement_delay_ms: default_listing_settlement_delay_ms(),
            delist_after_ms: default_listing_delist_after_ms(),
            listing_lead_trading_days: default_listing_lead_days(),
            listing_delay_ms: default_listing_delay_ms(),
            live_expiries: default_listing_live_expiries(),
        }
    }
}

fn default_listing_open_time() -> String {
    "09:30".to_string()
}
fn default_listing_expiry_time() -> String {
    "16:00".to_string()
}
fn default_listing_settlement_delay_ms() -> u64 {
    60_000
}
fn default_listing_delist_after_ms() -> u64 {
    86_400_000
}
fn default_listing_lead_days() -> u32 {
    1
}
fn default_listing_delay_ms() -> u64 {
    3_600_000
}
fn default_listing_live_expiries() -> u32 {
    2
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingCalendar {
    /// Exchange trading weekdays (`Mon`…`Sun`).
    #[serde(default = "default_listing_weekdays")]
    pub weekdays: Vec<String>,
    /// Full-day holidays as `YYYY-MM-DD`.
    #[serde(default)]
    pub holidays: Vec<String>,
    #[serde(default)]
    pub early_closes: Vec<OptionEarlyClose>,
}

impl Default for OptionListingCalendar {
    fn default() -> Self {
        Self {
            weekdays: default_listing_weekdays(),
            holidays: Vec::new(),
            early_closes: Vec::new(),
        }
    }
}

fn default_listing_weekdays() -> Vec<String> {
    ["Mon", "Tue", "Wed", "Thu", "Fri"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionEarlyClose {
    pub date: String,
    pub close_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingStrike {
    /// `live_index`, `previous_close` or `fixed`.
    #[serde(default = "default_listing_anchor")]
    pub anchor: String,
    #[serde(default)]
    pub fixed_anchor: String,
    /// Closing-price JSON endpoint for `anchor: previous_close`. Accepts a
    /// `{ "close": "..." }` object, an array of kline arrays (Binance shape),
    /// or an array of objects; the last row wins.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous_close_url: String,
    #[serde(default = "default_listing_anchor_age_ms")]
    pub max_anchor_age_ms: u64,
    #[serde(default = "default_listing_spacing")]
    pub spacing: String,
    #[serde(default = "default_listing_each_side")]
    pub each_side: u32,
    /// Never generate fewer than this many strikes. The default is 20 so a
    /// daily chain is liquid enough to bracket the live index.
    #[serde(default = "default_listing_min_strikes")]
    pub min_strikes: u32,
    #[serde(default = "default_listing_max_strikes")]
    pub max_strikes: u32,
}

impl Default for OptionListingStrike {
    fn default() -> Self {
        Self {
            anchor: default_listing_anchor(),
            fixed_anchor: String::new(),
            previous_close_url: String::new(),
            max_anchor_age_ms: default_listing_anchor_age_ms(),
            spacing: default_listing_spacing(),
            each_side: default_listing_each_side(),
            min_strikes: default_listing_min_strikes(),
            max_strikes: default_listing_max_strikes(),
        }
    }
}

fn default_listing_anchor() -> String {
    "live_index".to_string()
}
fn default_listing_anchor_age_ms() -> u64 {
    300_000
}
fn default_listing_spacing() -> String {
    "10".to_string()
}
fn default_listing_each_side() -> u32 {
    10
}
fn default_listing_min_strikes() -> u32 {
    20
}
fn default_listing_max_strikes() -> u32 {
    41
}

/// Terms copied into every generated `OptionSeries`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingContract {
    #[serde(default = "default_option_multiplier")]
    pub multiplier: String,
    #[serde(default = "default_listing_price_tick")]
    pub price_tick: String,
    #[serde(default = "default_option_qty_step")]
    pub qty_step: String,
    #[serde(default = "default_option_min_order")]
    pub min_order: String,
    #[serde(default = "default_listing_max_order")]
    pub max_order: String,
    #[serde(default = "default_listing_max_position")]
    pub max_position: String,
    #[serde(default = "default_listing_max_exercise")]
    pub max_exercise: String,
    #[serde(default = "default_option_max_leverage")]
    pub max_leverage: u32,
    #[serde(default = "default_zero")]
    pub maker_fee: String,
    #[serde(default = "default_listing_taker_fee")]
    pub taker_fee: String,
    #[serde(default = "default_zero")]
    pub exercise_fee: String,
    #[serde(default = "default_zero")]
    pub settlement_fee: String,
    #[serde(default = "default_option_price_band_bps")]
    pub price_band_bps: u32,
    #[serde(default = "default_option_insurance_pool")]
    pub insurance_pool: u32,
    #[serde(default = "default_listing_exercise_style")]
    pub exercise_style: String,
    #[serde(default = "default_listing_settlement_style")]
    pub settlement_style: String,
    /// Base asset metadata copied into the generated `TradingSymbol`.
    #[serde(default = "default_listing_base_class")]
    pub base_class: String,
    #[serde(default = "default_listing_base_decimals")]
    pub base_decimals: u8,
    #[serde(default = "default_listing_quote_class")]
    pub quote_class: String,
    #[serde(default = "default_listing_quote_decimals")]
    pub quote_decimals: u8,
    /// `received`, `quote` or `base`.
    #[serde(default = "default_listing_fee_asset_policy")]
    pub fee_asset_policy: String,
    /// `off`, `cancel_resting`, `cancel_aggressor` or `cancel_both`.
    #[serde(default = "default_listing_stp")]
    pub stp: String,
}

impl Default for OptionListingContract {
    fn default() -> Self {
        Self {
            multiplier: default_option_multiplier(),
            price_tick: default_listing_price_tick(),
            qty_step: default_option_qty_step(),
            min_order: default_option_min_order(),
            max_order: default_listing_max_order(),
            max_position: default_listing_max_position(),
            max_exercise: default_listing_max_exercise(),
            max_leverage: default_option_max_leverage(),
            maker_fee: default_zero(),
            taker_fee: default_listing_taker_fee(),
            exercise_fee: default_zero(),
            settlement_fee: default_zero(),
            price_band_bps: default_option_price_band_bps(),
            insurance_pool: default_option_insurance_pool(),
            exercise_style: default_listing_exercise_style(),
            settlement_style: default_listing_settlement_style(),
            base_class: default_listing_base_class(),
            base_decimals: default_listing_base_decimals(),
            quote_class: default_listing_quote_class(),
            quote_decimals: default_listing_quote_decimals(),
            fee_asset_policy: default_listing_fee_asset_policy(),
            stp: default_listing_stp(),
        }
    }
}

fn default_listing_price_tick() -> String {
    "0.01".to_string()
}
fn default_listing_max_order() -> String {
    "100".to_string()
}
fn default_listing_max_position() -> String {
    "1000".to_string()
}
fn default_listing_max_exercise() -> String {
    "1000".to_string()
}
fn default_listing_taker_fee() -> String {
    "0.0003".to_string()
}
fn default_listing_exercise_style() -> String {
    "european".to_string()
}
fn default_listing_settlement_style() -> String {
    "cash".to_string()
}
fn default_listing_base_class() -> String {
    "etf".to_string()
}
fn default_listing_base_decimals() -> u8 {
    2
}
fn default_listing_quote_class() -> String {
    "fiat".to_string()
}
fn default_listing_quote_decimals() -> u8 {
    2
}
fn default_listing_fee_asset_policy() -> String {
    "quote".to_string()
}
fn default_listing_stp() -> String {
    "cancel_resting".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingSettlement {
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default = "default_option_min_sources")]
    pub min_sources: usize,
    #[serde(default = "default_listing_quorum_bps")]
    pub quorum_bps: u32,
    #[serde(default = "default_listing_source_age_ms")]
    pub max_source_age_ms: u64,
    #[serde(default = "default_listing_overdue_ms")]
    pub overdue_ms: u64,
    #[serde(default)]
    pub fallback_price: String,
}

impl Default for OptionListingSettlement {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            min_sources: default_option_min_sources(),
            quorum_bps: default_listing_quorum_bps(),
            max_source_age_ms: default_listing_source_age_ms(),
            overdue_ms: default_listing_overdue_ms(),
            fallback_price: String::new(),
        }
    }
}

fn default_listing_quorum_bps() -> u32 {
    50
}

fn default_listing_source_age_ms() -> u64 {
    300_000
}
fn default_listing_overdue_ms() -> u64 {
    300_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingPlacement {
    /// Supervisor shard that hosts the static chain and the target/prefix for
    /// generated dates. With `shardPerExpiry` a generated shard is named
    /// `<shard>-<YYMMDD>`.
    #[serde(default)]
    pub shard: String,
    /// Optional supervisor shard cloned for each generated expiry date.
    /// Defaults to `shard`. Set this when the static chain has its own
    /// `<target>-<YYMMDD>` shard name (for example `quick-options-261225`)
    /// while generated names keep the plain `shard` prefix.
    #[serde(default)]
    pub template_shard: String,
    /// Create one supervisor shard per expiry date so each chain gets its own
    /// pods and children instead of sharing one packed shard. The shard is
    /// generated from the template named by [`Self::template_shard_name`].
    #[serde(default)]
    pub shard_per_expiry: bool,
    /// Memory request applied to cloned per-expiry shards (for example
    /// `"384Mi"` on the 12 GB OrbStack lab). Empty keeps the template shard's
    /// `defaultProcessResources.requests.memory`; limits are always inherited.
    #[serde(default)]
    pub shard_memory_request: String,
    /// Per-underlying base id. Zero disables planning with a conflict.
    #[serde(default)]
    pub first_contract_id: u32,
    #[serde(default = "default_contract_id_block")]
    pub contract_id_block: u32,
}

impl OptionListingPlacement {
    /// Supervisor shard cloned for generated dates: `templateShard` when set,
    /// otherwise the `shard` prefix itself.
    pub fn template_shard_name(&self) -> &str {
        if self.template_shard.trim().is_empty() {
            &self.shard
        } else {
            &self.template_shard
        }
    }
}

impl Default for OptionListingPlacement {
    fn default() -> Self {
        Self {
            shard: String::new(),
            template_shard: String::new(),
            shard_per_expiry: false,
            shard_memory_request: String::new(),
            first_contract_id: 0,
            contract_id_block: default_contract_id_block(),
        }
    }
}

fn default_contract_id_block() -> u32 {
    4096
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionListingRetention {
    #[serde(default = "default_listing_keep_days")]
    pub keep_expired_days: u32,
    #[serde(default = "default_listing_keep_days")]
    pub keep_data_days: u32,
}

impl Default for OptionListingRetention {
    fn default() -> Self {
        Self {
            keep_expired_days: default_listing_keep_days(),
            keep_data_days: default_listing_keep_days(),
        }
    }
}

fn default_listing_keep_days() -> u32 {
    7
}

/// Compact chain summary on `OptionLedgerService.status.chain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptionChainStatus {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub next_listing_at_ms: u64,
    #[serde(default)]
    pub expiries: Vec<OptionChainExpiry>,
    #[serde(default)]
    pub ready_contracts: u32,
    #[serde(default)]
    pub total_contracts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptionChainExpiry {
    #[serde(default)]
    pub expiry: String,
    #[serde(default)]
    pub expiry_ts: u64,
    #[serde(default)]
    pub contracts: u32,
    #[serde(default)]
    pub ready: u32,
    #[serde(default)]
    pub phase: Phase,
    /// Monotonic per-family chain revision (#53c). It increments only when
    /// this expiry's generated set, readiness or phase changes, so a terminal
    /// can re-read one family instead of the whole cell.
    #[serde(default)]
    pub revision: u64,
}

/// Derive the contract lifecycle phase from the expiry calendar. The ledger
/// remains authoritative for risk; this is the control-plane listing status
/// used by the manager, alerts and the terminal's contract header.
pub fn option_expiry_phase(spec: &OptionExpirySpec, now_ms: u64) -> (Phase, String) {
    let close_only_at = spec.last_trade_ts.saturating_sub(spec.cutoff_ms);
    let settled_at = spec.settlement_ts.saturating_add(spec.settlement_delay_ms);
    let delisted_at = settled_at.saturating_add(spec.delist_after_ms);
    if spec.delist_after_ms > 0 && now_ms >= delisted_at {
        (
            Phase::Delisted,
            format!("delisted at {delisted_at}; settlement {settled_at}"),
        )
    } else if now_ms >= settled_at {
        (
            Phase::Settled,
            format!("settled at {settled_at}; settlement price is final"),
        )
    } else if now_ms >= spec.expiry_ts {
        (
            Phase::Settling,
            format!(
                "expiry reached at {}; settlement worker running",
                spec.expiry_ts
            ),
        )
    } else if now_ms >= spec.last_trade_ts {
        (
            Phase::Expired,
            format!(
                "last trade passed at {}; awaiting expiry",
                spec.last_trade_ts
            ),
        )
    } else if spec.open_ts > 0 && now_ms < spec.open_ts {
        (
            Phase::Listed,
            format!(
                "listed; opens at {} (last trade {})",
                spec.open_ts, spec.last_trade_ts
            ),
        )
    } else if now_ms >= close_only_at {
        (
            Phase::CloseOnly,
            format!(
                "close-only from {close_only_at}; last trade {}",
                spec.last_trade_ts
            ),
        )
    } else {
        (
            Phase::Trading,
            format!(
                "trading until {close_only_at}; last trade {}",
                spec.last_trade_ts
            ),
        )
    }
}

// ---------------------------------------------------------------------------
// LiveContract read model (#53a)
// ---------------------------------------------------------------------------

/// Product a [`LiveContract`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiveProduct {
    #[default]
    Spot,
    Perp,
    Option,
    Delivery,
}

impl LiveProduct {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Perp => "perp",
            Self::Option => "option",
            Self::Delivery => "delivery",
        }
    }
}

/// Normalized lifecycle phase from the contract billboard design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiveContractPhase {
    #[default]
    Announced,
    Initializing,
    FeedPending,
    Ready,
    Trading,
    CloseOnly,
    Expired,
    Settling,
    Settled,
    Delisted,
    Failed,
}

impl LiveContractPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Announced => "announced",
            Self::Initializing => "initializing",
            Self::FeedPending => "feed_pending",
            Self::Ready => "ready",
            Self::Trading => "trading",
            Self::CloseOnly => "close_only",
            Self::Expired => "expired",
            Self::Settling => "settling",
            Self::Settled => "settled",
            Self::Delisted => "delisted",
            Self::Failed => "failed",
        }
    }
}

/// One operator-written read model per live contract.
///
/// `spec` is the immutable identity/terms/reference block; `status` is the
/// mutable projection. Consumers watch this object instead of joining the
/// product-specific CRDs and ledger status themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveContract {
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    pub spec: LiveContractSpec,
    #[serde(default)]
    pub status: LiveContractStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractSpec {
    #[serde(default = "default_live_contract_schema")]
    pub schema: u32,
    pub cell: String,
    pub product: LiveProduct,
    pub contract_id: String,
    pub symbol: String,
    pub symbol_id: u32,
    #[serde(default)]
    pub family: String,
    #[serde(default = "default_generation")]
    pub generation: u32,
    #[serde(default)]
    /// Hash of canonicalized `terms`; the operator's projection uses it as the
    /// terms-changed gate before patching the spec.
    pub contract_hash: String,
    pub terms: LiveContractTerms,
    pub engine: LiveContractEngine,
    pub feed: LiveContractFeed,
    /// Options bind their OptionLedgerService/target/contract here. Spot and
    /// perpetual targets leave this `None`: their ledger binding is still
    /// per LedgerService/PerpLedgerService and is reserved for a later slice
    /// (#53f), not a LiveContract gate today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<LiveContractLedger>,
    pub grouping: LiveContractGrouping,
    #[serde(default)]
    pub source: LiveContractSource,
    #[serde(default)]
    pub created_at_ms: u64,
}

fn default_live_contract_schema() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractTerms {
    #[serde(default)]
    pub asset_class: String,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub quote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement: Option<String>,
    #[serde(default)]
    pub tick: String,
    #[serde(default)]
    pub lot: String,
    /// Display/acceptance precision for price: the billboard's canonical
    /// symbol-level accuracy (e.g. 2 for a BTC/USDT perp with tick 0.01).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_decimals: Option<u8>,
    /// Display/acceptance precision for base/contract volume, derived from the
    /// lot step (e.g. 4 for a 0.0001 BTC lot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity_decimals: Option<u8>,
    #[serde(default)]
    pub min_order: String,
    #[serde(default)]
    pub max_order: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strike: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exercise_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_style: Option<String>,
    /// Delivery contract type (`currentQuarter`/`nextQuarter`), additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_type: Option<String>,
    /// Delivery display alias (for example `BTCUSD_QUARTER`), additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_ts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trade_ts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_ts: Option<u64>,
    /// Delivery close-only cutoff before expiry, additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_before_expiry_ms: Option<u64>,
    /// Delivery rolling settlement window length, additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_window_ms: Option<u64>,
    /// Delivery settlement fee rate (base coin), additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_fee: Option<String>,
    #[serde(default)]
    pub fee: LiveContractFee,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_band_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_leverage: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_margin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fee_asset_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractFee {
    #[serde(default)]
    pub maker: String,
    #[serde(default)]
    pub taker: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractEngine {
    #[serde(default)]
    pub engine_id: String,
    /// Numeric Raft node/member id of the engine process.
    #[serde(default)]
    pub raft_id: u64,
    #[serde(default)]
    pub shard: String,
    #[serde(default)]
    pub packing: String,
    #[serde(default)]
    pub http_addr: String,
    #[serde(default)]
    pub grpc_addr: String,
    #[serde(default)]
    pub members: Vec<LiveContractEngineMember>,
    #[serde(default)]
    pub symbol_id: u32,
    #[serde(default)]
    pub release: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractEngineMember {
    #[serde(default)]
    pub pod: String,
    /// Numeric Raft id of this member.
    #[serde(default)]
    pub raft_id: u64,
    #[serde(default)]
    pub http_addr: String,
    #[serde(default)]
    pub raft_addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractFeed {
    #[serde(default)]
    pub registration: String,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub subject_prefix: String,
    /// Aeron multicast channel/IPC path for a multicast feed.
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub stream_base: u16,
    #[serde(default)]
    pub wire_version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractLedger {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub target: u64,
    #[serde(default)]
    pub contract: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractGrouping {
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub underlying: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_ts: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractSource {
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub observed_generation: u32,
    #[serde(default)]
    pub projected_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractStatus {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub observed_revision: u64,
    #[serde(default)]
    pub phase: LiveContractPhase,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub close_only: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub engine_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
    #[serde(default)]
    pub feed_ready: bool,
    /// Reserved (#53f): a future history-writer acknowledgement. The current
    /// projection leaves this `false`; history readiness is still checked by
    /// the operator's own chains/status, not by a LiveContract consumer.
    #[serde(default)]
    pub history_ready: bool,
    #[serde(default)]
    pub feed_observed_at_ms: u64,
    /// Reserved (#53f): a future ledger applied-sequence projection. The
    /// current projection leaves this `None`; product ledgers own their
    /// applied sequence and no LiveContract consumer gates on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_applied_seq: Option<u64>,
    #[serde(default)]
    pub contract_applied: bool,
    #[serde(default)]
    pub chain_revision: u64,
    /// Compact per-family group projection (#53c). Present for options so a
    /// reader can gate a chain refresh on one family revision; spot/perp
    /// contracts have no group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<LiveContractGroup>,
    /// Options family supervisor shard status (None for dedicated shards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_shard: Option<LiveContractFamilyShard>,
    /// Reserved (#53f): a future replicated risk-checkpoint projection. The
    /// current projection leaves this `None`; the options ledger and pricer
    /// remain authoritative for risk epochs/marks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<LiveContractRisk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement: Option<LiveContractSettlement>,
    /// Retirement tombstone. Once set it is immutable until the object is
    /// pruned after `retention_until_ms` (#53d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tombstone: Option<LiveContractTombstone>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// One option family's chain/phase projection.
///
/// It is duplicated on every contract in the family (bounded to one small
/// block per object) so a reader that already watches its contracts needs no
/// second list. A standalone per-family object remains an option only if a
/// consumer needs a dedicated watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractGroup {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub underlying: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_ts: Option<u64>,
    #[serde(default)]
    pub phase: LiveContractPhase,
    #[serde(default)]
    pub close_only: bool,
    #[serde(default)]
    pub chain_revision: u64,
    #[serde(default)]
    pub contracts: u32,
    #[serde(default)]
    pub ready_contracts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractFamilyShard {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub replicas: u8,
    #[serde(default)]
    pub children: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractRisk {
    #[serde(default)]
    pub policy_epoch: u64,
    #[serde(default)]
    pub checkpoint_epoch: u64,
    #[serde(default)]
    pub checkpoint_ts_ms: u64,
    #[serde(default)]
    pub underlying_price: String,
    #[serde(default)]
    pub healthy: bool,
    #[serde(default)]
    pub max_age_ms: u64,
}

/// Retirement marker retained until the read model is safe to delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractTombstone {
    #[serde(default)]
    pub retired_at_ms: u64,
    #[serde(default)]
    pub retention_until_ms: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LiveContractSettlement {
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub ts_ms: u64,
    /// Replicated settlement epoch; a later epoch does not replace the
    /// immutable record.
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub quorum_bps: u32,
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub ledger_seq: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_group_stream_bases_stride_per_symbol() {
        let spec: MarketDataServiceSpec = serde_json::from_value(serde_json::json!({
            "cell": "eu-1",
            "image": "matchengine-marketdata:test",
            "feedGroups": [{
                "name": "spot",
                "streamBase": 2001,
                "symbols": ["eurusd", "gbpusd", "usdjpy"]
            }]
        }))
        .unwrap();
        assert_eq!(spec.stream_base_for("eurusd"), 2001);
        assert_eq!(spec.stream_base_for("gbpusd"), 2009);
        assert_eq!(spec.stream_base_for("usdjpy"), 2017);
        assert_eq!(spec.stream_base_for("unknown"), 2001);
    }

    #[test]
    fn dns_labels_are_safe() {
        assert_eq!(dns_label("EUR/USD"), "eur-usd");
        assert_eq!(dns_label("--weird--"), "weird");
        assert_eq!(dns_label(""), "x");
        assert_eq!(dns_label("a".repeat(100).as_str()).len(), 63);
    }

    #[test]
    fn raft_port_is_http_plus_1000() {
        let placement = Placement {
            slot: 0,
            http_port: 21001,
        };
        assert_eq!(placement.raft_port(), 22001);
        let placement = Placement {
            slot: 19,
            http_port: 21020,
        };
        assert_eq!(placement.raft_port(), 22020);
    }

    #[test]
    fn wal_fsync_maps_to_env_values() {
        assert_eq!(WalFsync::every().env_value().as_deref(), Some("0"));
        assert_eq!(WalFsync::none().env_value(), None);
        assert_eq!(WalFsync::interval(100).env_value().as_deref(), Some("100"));
    }

    #[test]
    fn option_expiry_phase_reports_listed_before_open() {
        let spec = OptionExpirySpec {
            expiry_ts: 1_000_000,
            last_trade_ts: 900_000,
            settlement_ts: 1_100_000,
            open_ts: 100_000,
            cutoff_ms: 50_000,
            settlement_delay_ms: 20_000,
            delist_after_ms: 0,
            settlement_sources: Vec::new(),
            settlement_price: "0".to_string(),
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            auto_exercise: true,
            admin_close: false,
            admin_close_price: String::new(),
        };
        assert_eq!(option_expiry_phase(&spec, 50_000).0, Phase::Listed);
        assert_eq!(option_expiry_phase(&spec, 150_000).0, Phase::Trading);
    }

    #[test]
    fn option_expiry_phase_follows_the_listing_calendar() {
        let spec = OptionExpirySpec {
            expiry_ts: 1_000_000,
            last_trade_ts: 900_000,
            settlement_ts: 1_100_000,
            open_ts: 0,
            cutoff_ms: 50_000,
            settlement_delay_ms: 20_000,
            delist_after_ms: 100_000,
            settlement_sources: Vec::new(),
            settlement_price: "0".to_string(),
            min_sources: 1,
            quorum_bps: 50.0,
            max_source_age_ms: 5_000,
            auto_exercise: true,
            admin_close: false,
            admin_close_price: String::new(),
        };
        assert_eq!(Phase::Trading, option_expiry_phase(&spec, 800_000).0);
        assert_eq!(Phase::CloseOnly, option_expiry_phase(&spec, 860_000).0);
        assert_eq!(Phase::Expired, option_expiry_phase(&spec, 950_000).0);
        assert_eq!(Phase::Settling, option_expiry_phase(&spec, 1_050_000).0);
        assert_eq!(Phase::Settled, option_expiry_phase(&spec, 1_125_000).0);
        assert_eq!(Phase::Delisted, option_expiry_phase(&spec, 1_230_000).0);

        // Exact boundaries: close-only starts at last trade minus cutoff,
        // expiry at last trade, settling at expiry, settled after the delay
        // and delisted after the retention window.
        assert_eq!(Phase::Trading, option_expiry_phase(&spec, 849_999).0);
        assert_eq!(Phase::CloseOnly, option_expiry_phase(&spec, 850_000).0);
        assert_eq!(Phase::CloseOnly, option_expiry_phase(&spec, 899_999).0);
        assert_eq!(Phase::Expired, option_expiry_phase(&spec, 900_000).0);
        assert_eq!(Phase::Expired, option_expiry_phase(&spec, 999_999).0);
        assert_eq!(Phase::Settling, option_expiry_phase(&spec, 1_000_000).0);
        assert_eq!(Phase::Settling, option_expiry_phase(&spec, 1_119_999).0);
        assert_eq!(Phase::Settled, option_expiry_phase(&spec, 1_120_000).0);
        assert_eq!(Phase::Settled, option_expiry_phase(&spec, 1_219_999).0);
        assert_eq!(Phase::Delisted, option_expiry_phase(&spec, 1_220_000).0);

        // `delist_after_ms = 0` keeps the contract settled indefinitely.
        let mut retained = spec.clone();
        retained.delist_after_ms = 0;
        assert_eq!(Phase::Settled, option_expiry_phase(&retained, 2_000_000).0);
    }

    #[test]
    fn option_display_symbol_follows_the_canonical_convention() {
        assert_eq!(
            "QQQ-261225-500-C",
            option_display_symbol("QQQ", 1_798_156_800_000, "500", "call")
        );
        assert_eq!(
            "QQQ-261224-500-P",
            option_display_symbol("qqq/usd", 1_798_070_400_000, "500.00", "put")
        );
        assert_eq!(
            "QQQ-261225-500.5-C",
            option_display_symbol("QQQUSD", 1_798_156_800_000, "500.50", "C")
        );
        assert_eq!(
            "QQQ-261225-400-P",
            option_display_symbol("QQQ", 1_798_156_800_000, " 400 ", "P")
        );
    }

    #[test]
    fn delivery_display_symbol_uses_the_expiry_date_suffix() {
        assert_eq!(
            "BTC-USD-261225",
            delivery_display_symbol("btc", "usd", 1_798_185_600_000)
        );
        assert_eq!(
            "ETH-USD-270326",
            delivery_display_symbol("ETH", "USD", 1_806_048_000_000)
        );
    }

    #[test]
    fn options_contract_alerts_cover_close_only_and_unsettled() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("deploy/prometheus/prometheus.yaml");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut alerts_yaml = None;
        for document in serde_yaml::Deserializer::from_str(&text) {
            let value = serde_yaml::Value::deserialize(document).unwrap();
            if value["kind"].as_str() == Some("ConfigMap")
                && value["metadata"]["name"].as_str() == Some("prometheus-rules")
                && let Some(raw) = value["data"]["alerts.yaml"].as_str()
            {
                alerts_yaml = Some(raw.to_string());
            }
        }
        let alerts_yaml = alerts_yaml.expect("prometheus-rules ConfigMap");
        let config: serde_yaml::Value = serde_yaml::from_str(&alerts_yaml).unwrap();
        let rules = config["groups"]
            .as_sequence()
            .expect("prometheus rule groups")
            .iter()
            .flat_map(|group| group["rules"].as_sequence().cloned().unwrap_or_default())
            .collect::<Vec<_>>();
        let find = |name: &str| {
            rules
                .iter()
                .find(|rule| rule["alert"].as_str() == Some(name))
                .unwrap_or_else(|| panic!("missing alert {name}"))
        };
        let close_only = find("OptionsContractCloseOnly");
        assert!(
            close_only["expr"]
                .as_str()
                .is_some_and(|expr| expr.contains("options_contracts_close_only"))
        );
        let unsettled = find("OptionsContractUnsettled");
        assert!(
            unsettled["expr"]
                .as_str()
                .is_some_and(|expr| expr.contains("options_contracts_expired")
                    && expr.contains("options_contracts_settled"))
        );
        assert_eq!(
            some_severity(unsettled),
            Some("critical"),
            "an expired contract must page"
        );
    }

    fn some_severity(rule: &serde_yaml::Value) -> Option<&str> {
        rule["labels"]["severity"].as_str()
    }

    #[test]
    fn port_names_fit_kubernetes_limit() {
        assert_eq!(port_name("http", 0), "http-0");
        assert_eq!(port_name("raft", 19), "raft-19");
        assert!(port_name("very-long-prefix", 3).len() <= 15);
    }

    #[test]
    fn delivery_models_use_lab_defaults_and_accept_status_spellings() {
        let contract: DeliveryContractSpec = serde_json::from_value(serde_json::json!({
            "symbol": "btcusd-261225",
            "expiryTs": 1798185600000_u64
        }))
        .unwrap();
        assert_eq!(contract.target, 1);
        assert_eq!(contract.contract, 1);
        assert_eq!(contract.contract_type, DeliveryContractType::CurrentQuarter);
        assert_eq!(contract.multiplier, "100");
        assert_eq!(contract.price_tick, "0.1");
        assert_eq!(contract.qty_step, "1");
        assert_eq!(contract.min_order, "1");
        assert_eq!(contract.max_order, "1000000");
        assert_eq!(contract.max_position, "1000000");
        assert_eq!(contract.max_leverage, 20);
        assert_eq!(contract.maker_fee, "0.0002");
        assert_eq!(contract.taker_fee, "0.0005");
        assert_eq!(contract.effective_settlement_fee(), "0.0005");
        assert_eq!(contract.liquidation_fee, "0.01");
        assert_eq!(contract.maintenance_margin, "0.01");
        assert_eq!(contract.maintenance_amount, "0");
        assert_eq!(contract.price_band_bps, 500);
        assert_eq!(contract.insurance_pool, 1);
        assert_eq!(contract.effective_last_trade_ts(), 1798185600000);
        assert_eq!(contract.effective_settlement_ts(), 1798185605000);
        assert_eq!(contract.cutoff_before_expiry_ms, 600000);
        assert_eq!(contract.settlement_window_ms, 1800000);
        assert_eq!(contract.min_settlement_samples, 1800);
        assert_eq!(contract.status, DeliveryContractStatus::Trading);
        assert_eq!(contract.max_mark_age_ms, 5000);
        assert_eq!(contract.max_mark_deviation_bps, 500);
        assert!(contract.mark.live);
        assert_eq!(contract.mark.mock_index, None);
        let tiers = contract.effective_margin_tiers();
        assert_eq!(tiers.len(), 1);
        assert_eq!(tiers[0].max_notional_base, "1000000");
        assert_eq!(tiers[0].max_leverage, 20);
        assert_eq!(tiers[0].maintenance_margin_rate, "0.01");

        for spelling in ["Trading", "trading", "TRADING"] {
            let status: DeliveryContractStatus =
                serde_json::from_value(serde_json::json!(spelling)).unwrap();
            assert_eq!(status, DeliveryContractStatus::Trading);
        }
        let status: DeliveryContractStatus =
            serde_json::from_value(serde_json::json!("close_only")).unwrap();
        assert_eq!(status, DeliveryContractStatus::CloseOnly);
        assert_eq!(
            serde_json::to_value(DeliveryContractStatus::ExpiryHalt).unwrap(),
            serde_json::json!("ExpiryHalt")
        );
        let contract_type: DeliveryContractType =
            serde_json::from_value(serde_json::json!("CurrentQuarter")).unwrap();
        assert_eq!(contract_type, DeliveryContractType::CurrentQuarter);

        let service: DeliveryLedgerService = serde_json::from_value(serde_json::json!({
            "name": "delivery-btc",
            "spec": {
                "cell": "eu-1",
                "image": "matchengine-delivery-ledger:test",
                "spotLedger": "ledger-ha",
                "asset": "BTC",
                "escrowUser": "18446744073709551615"
            }
        }))
        .unwrap();
        assert_eq!(service.spec.release.wire_version, 1);
        assert_eq!(service.spec.release.snapshot_version, 1);
        assert_eq!(service.spec.replicas, 1);
        assert_eq!(service.spec.storage.class_name, "local-path");
        assert_eq!(service.spec.storage.size, "1Gi");
        assert_eq!(service.spec.api_port, 7500);
        assert_eq!(service.spec.instance_prefix, "delivery");
        assert_eq!(service.spec.escrow_user, u64::MAX);
        assert!(service.spec.wal_sync);
        assert_eq!(service.spec.snapshot_logs, 100_000);
        assert_eq!(service.spec.snapshot_interval_ms, 1_800_000);
        assert_eq!(service.spec.max_snapshot_bytes, 268_435_456);
        assert_eq!(service.spec.read_budget.max_inflight_reads, 256);
        assert_eq!(service.spec.read_budget.max_inflight_read_units, 4096);
        assert_eq!(service.spec.read_budget.read_units_per_sec, 100_000);
        assert!(!service.spec.paused);
        let workers = &service.spec.workers;
        assert!(
            workers.dispatcher
                && workers.ingestor
                && workers.bridge
                && workers.mark
                && workers.expiry
                && workers.liquidator
        );
        assert_eq!(workers.poll_ms, 100);
        assert_eq!(workers.page_limit, 128);
        assert_eq!(workers.expiry_interval_ms, 5_000);
        assert_eq!(workers.expiry_max_positions, 1_000);
        assert_eq!(workers.liquidator_interval_ms, 2_000);
        assert_eq!(workers.max_decisions, 32);
        assert_eq!(workers.mark_interval_ms, 1_000);
        assert_eq!(workers.mark_checkpoint_ms, 2_000);
        assert_eq!(workers.reconcile_ms, 10_000);
        let encoded = serde_json::to_value(&service.spec).unwrap();
        assert_eq!(encoded["escrowUser"], "18446744073709551615");
        assert!(
            service
                .spec
                .release
                .can_roll_to(&DeliveryLedgerRelease::default())
        );
    }
}
