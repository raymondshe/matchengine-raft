//! Kubernetes `Lease` coordination for multi-replica writers.
//!
//! The Lease is advisory: it only gates the holder's writes (event-page reads
//! and cursor writes for the ledger ingestor; flushes and `bar_state` writes
//! for the market-data history writer). The durable state written under the
//! Lease is what makes takeover safe, so a brief overlap between an expired
//! holder and a new holder is idempotent.
//!
//! Two forms of time are deliberately separate. `renewTime` is a Kubernetes
//! RFC3339 timestamp written to the Lease; expiry is decided from that value
//! and the Lease's `leaseDurationSeconds`, never from an engine event or bar
//! timestamp.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use reqwest::Client;
use reqwest::Method;
use reqwest::StatusCode;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

pub use crate::lifecycle::now_ms;

const SERVICE_ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
const LEASE_API_PATH: &str = "/apis/coordination.k8s.io/v1/namespaces";
/// Maximum simultaneous per-symbol Lease renewals. One slow API-server call
/// must not delay every later symbol in the manager.
const MAX_CONCURRENT_RENEWALS: usize = 128;

type RenewalResult = (
    usize,
    String,
    Arc<AtomicBool>,
    Result<io::Result<bool>, tokio::time::error::Elapsed>,
);

/// Which service wording the Lease client uses in errors and log lines.
///
/// The two consumers predate the shared client and their operators/documentation
/// refer to the ledger ingestor worker and the history writer respectively, so
/// the shared implementation keeps both message forms intact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeaseProfile {
    /// Ledger ingestor worker (`ledger/src/bin/ingestor.rs`).
    #[default]
    Worker,
    /// Market-data historical-bars writer.
    Writer,
}

impl LeaseProfile {
    fn label(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor",
            Self::Writer => "history",
        }
    }

    fn held(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor lease held by another worker; paused",
            Self::Writer => "history lease held by another writer; symbol paused",
        }
    }

    fn lost(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor lease lost; paused",
            Self::Writer => "history lease lost; writer paused",
        }
    }

    fn renewal_failed(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor lease renewal failed; paused",
            Self::Writer => "history lease renewal failed; writer paused",
        }
    }

    fn renewal_retrying(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor lease renewal failed; holding lease until ttl",
            Self::Writer => "history lease renewal failed; holding lease until ttl",
        }
    }

    fn renewal_recovered(self) -> &'static str {
        match self {
            Self::Worker => "ledger ingestor lease renewal recovered",
            Self::Writer => "history lease renewal recovered",
        }
    }

    fn releasing(self) -> &'static str {
        match self {
            Self::Worker => "releasing ledger ingestor lease",
            Self::Writer => "releasing history lease",
        }
    }
}

/// Runtime configuration. `endpoint` and the file paths exist so tests and
/// out-of-cluster development can point at a mock API; production uses the
/// in-cluster service account and `KUBERNETES_SERVICE_HOST`.
#[derive(Clone, Debug)]
pub struct LeaseConfig {
    pub name: String,
    pub namespace: String,
    /// Stable identity of this writer (pod name in the Deployment).
    pub identity: String,
    pub ttl_secs: u64,
    pub renew_ms: u64,
    pub endpoint: Option<String>,
    pub token_file: Option<String>,
    pub ca_file: Option<String>,
    pub profile: LeaseProfile,
}

impl LeaseConfig {
    /// Reads namespace/identity from the environment or the mounted service
    /// account. An explicit `identity` is required so two writers never share
    /// one by accident.
    pub fn from_env(
        name: impl Into<String>,
        identity: impl Into<String>,
        ttl_secs: u64,
        renew_ms: u64,
    ) -> io::Result<Self> {
        let namespace = std::env::var("KUBERNETES_NAMESPACE")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                read_trimmed(&format!("{SERVICE_ACCOUNT_DIR}/namespace"))
                    .ok()
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| "default".to_string());
        Ok(Self {
            name: name.into(),
            namespace,
            identity: identity.into(),
            ttl_secs: ttl_secs.max(5),
            renew_ms: renew_ms.max(1_000),
            endpoint: None,
            token_file: None,
            ca_file: None,
            profile: LeaseProfile::Worker,
        })
    }

    pub fn with_profile(mut self, profile: LeaseProfile) -> Self {
        self.profile = profile;
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_duration_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acquire_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_transitions: Option<i32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LeaseMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default, rename = "resourceVersion")]
    pub resource_version: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LeaseResource {
    #[serde(default)]
    pub api_version: String,
    #[serde(default, rename = "kind")]
    pub kind: String,
    #[serde(default)]
    pub metadata: LeaseMeta,
    #[serde(default)]
    pub spec: LeaseSpec,
}

/// True when `identity` may take the Lease at `now_ms`. A live holder always
/// wins; a missing holder, an absent duration or an expired renew time do not.
pub fn can_take_over(spec: &LeaseSpec, identity: &str, now_ms: u64) -> bool {
    match spec.holder_identity.as_deref() {
        None | Some("") => true,
        Some(holder) if holder == identity => true,
        Some(_) => {
            let ttl_ms = spec
                .lease_duration_seconds
                .unwrap_or(0)
                .max(0)
                .saturating_mul(1_000) as u64;
            if ttl_ms == 0 {
                return true;
            }
            let renewed = spec
                .renew_time
                .as_deref()
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);
            now_ms.saturating_sub(renewed) >= ttl_ms
        }
    }
}

/// Minimal Kubernetes API client for one named Lease.
#[derive(Clone)]
pub struct LeaseClient {
    http: Client,
    resource_url: String,
    collection_url: String,
    token: Option<String>,
    identity: String,
    ttl_secs: u64,
    profile: LeaseProfile,
}

impl LeaseClient {
    pub fn new(config: LeaseConfig) -> io::Result<Self> {
        let profile = config.profile;
        let label = profile.label();
        let base = match config.endpoint.as_deref() {
            Some(endpoint) if !endpoint.is_empty() => endpoint.trim_end_matches('/').to_string(),
            Some(_) => return Err(io::Error::other(format!("empty {label} lease endpoint"))),
            None => {
                let host = std::env::var("KUBERNETES_SERVICE_HOST").map_err(|_| {
                    io::Error::other(format!("{label} lease requires in-cluster Kubernetes"))
                })?;
                let port =
                    std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".to_string());
                format!("https://{host}:{port}")
            }
        };
        let token_path = config
            .token_file
            .unwrap_or_else(|| format!("{SERVICE_ACCOUNT_DIR}/token"));
        let token = match read_trimmed(&token_path) {
            Ok(token) if !token.is_empty() => Some(token),
            Ok(_) => None,
            // A mock/out-of-cluster endpoint may be unauthenticated.
            Err(_) if config.endpoint.is_some() => None,
            Err(error) => {
                return Err(io::Error::other(format!(
                    "{label} lease service account token: {error}"
                )));
            }
        };
        let mut builder = Client::builder().timeout(Duration::from_secs(10));
        if base.starts_with("https://") {
            let ca_path = config
                .ca_file
                .unwrap_or_else(|| format!("{SERVICE_ACCOUNT_DIR}/ca.crt"));
            if let Ok(pem) = std::fs::read(&ca_path)
                && let Ok(certificate) = reqwest::Certificate::from_pem(&pem)
            {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let http = builder
            .build()
            .map_err(|error| io::Error::other(format!("{label} lease HTTP client: {error}")))?;
        let namespace = config.namespace;
        let name = config.name;
        let collection_url = format!("{base}{LEASE_API_PATH}/{namespace}/leases");
        let resource_url = format!("{collection_url}/{name}");
        Ok(Self {
            http,
            resource_url,
            collection_url,
            token,
            identity: config.identity,
            ttl_secs: config.ttl_secs.max(5),
            profile,
        })
    }

    fn request(&self, method: Method, url: &str) -> reqwest::RequestBuilder {
        let mut request = self.http.request(method, url);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        request
    }

    async fn read(&self) -> io::Result<Option<LeaseResource>> {
        let label = self.profile.label();
        let response = self
            .request(Method::GET, &self.resource_url)
            .send()
            .await
            .map_err(|error| io::Error::other(format!("{label} lease read: {error}")))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let (status, body) = response_text(response, self.profile).await?;
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "{label} lease read {status}: {}",
                truncate(&body)
            )));
        }
        if body.trim().is_empty() {
            return Ok(None);
        }
        let lease = serde_json::from_str(&body)
            .map_err(|error| io::Error::other(format!("{label} lease decode: {error}")))?;
        Ok(Some(lease))
    }

    /// Returns `None` on a 409 conflict so the caller can retry its read/modify
    /// /write cycle; other errors are fatal for this acquisition attempt.
    async fn write(&self, method: Method, url: &str, lease: &LeaseResource) -> io::Result<bool> {
        let label = self.profile.label();
        let response = self
            .request(method, url)
            .json(lease)
            .send()
            .await
            .map_err(|error| io::Error::other(format!("{label} lease write: {error}")))?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            return Ok(false);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(io::Error::other(format!(
                "{label} lease write {status}: {}",
                truncate(&body)
            )));
        }
        Ok(true)
    }

    fn blank_lease(&self) -> LeaseResource {
        LeaseResource {
            api_version: "coordination.k8s.io/v1".to_string(),
            kind: "Lease".to_string(),
            metadata: LeaseMeta {
                name: self
                    .resource_url
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                ..LeaseMeta::default()
            },
            spec: LeaseSpec::default(),
        }
    }

    /// Acquires the Lease, or renews it if this writer already owns it. A
    /// live holder belonging to someone else returns `false` without writing.
    pub async fn acquire(&self) -> io::Result<bool> {
        for _ in 0..3 {
            match self.read().await? {
                None => {
                    let mut lease = self.blank_lease();
                    lease.spec.lease_duration_seconds = Some(self.ttl_secs as i64);
                    if self
                        .write(Method::POST, &self.collection_url, &lease)
                        .await?
                    {
                        // Fill in identity with a follow-up update. A create
                        // with no holder is safe: expiry treats it as free.
                        if let Some(created) = self.read().await? {
                            return self.take(&created).await;
                        }
                        return Ok(true);
                    }
                }
                Some(lease) => {
                    if lease.spec.holder_identity.as_deref() == Some(self.identity.as_str()) {
                        let mut next = lease;
                        next.spec.renew_time = Some(format_rfc3339_ms(now_ms()));
                        next.spec.lease_duration_seconds = Some(self.ttl_secs as i64);
                        if self.write(Method::PUT, &self.resource_url, &next).await? {
                            return Ok(true);
                        }
                        continue;
                    }
                    if !can_take_over(&lease.spec, &self.identity, now_ms()) {
                        return Ok(false);
                    }
                    return self.take(&lease).await;
                }
            }
        }
        Ok(false)
    }

    async fn take(&self, lease: &LeaseResource) -> io::Result<bool> {
        let mut next = lease.clone();
        let now = format_rfc3339_ms(now_ms());
        next.spec.holder_identity = Some(self.identity.clone());
        next.spec.lease_duration_seconds = Some(self.ttl_secs as i64);
        next.spec.acquire_time = Some(now.clone());
        next.spec.renew_time = Some(now);
        next.spec.lease_transitions = Some(lease.spec.lease_transitions.unwrap_or(0) + 1);
        self.write(Method::PUT, &self.resource_url, &next).await
    }

    /// Drops the holder on a clean shutdown so a replacement need not wait for
    /// the TTL. A failed release is harmless: the next writer waits for expiry.
    pub async fn release(&self) {
        let Ok(Some(mut lease)) = self.read().await else {
            return;
        };
        if lease.spec.holder_identity.as_deref() != Some(self.identity.as_str()) {
            return;
        }
        lease.spec.holder_identity = None;
        lease.spec.renew_time = Some(format_rfc3339_ms(now_ms()));
        let _ = self.write(Method::PUT, &self.resource_url, &lease).await;
    }
}

/// DNS-1123-safe suffix for a per-symbol Lease name.
pub fn lease_symbol(symbol: &str) -> String {
    symbol.to_ascii_lowercase().replace('_', "-")
}

struct LeaseSlot {
    symbol: String,
    client: LeaseClient,
    flag: Arc<AtomicBool>,
    /// Last successful acquire/renew. Transient API failures only pause the
    /// writer once the Lease may actually have expired from this timestamp.
    last_ok: Instant,
    failing: bool,
}

/// One Lease per symbol. A process that serves several symbols owns each one
/// independently: losing `eurusd` pauses only that symbol's writes, while its
/// other symbols keep their writers. The writer reads the shared flag before
/// every flush and every bar-state write; the renew task is its only writer.
pub struct LeaseManager {
    flags: HashMap<String, Arc<AtomicBool>>,
    handle: LeaseHandle,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    /// Monotonic counter bumped whenever an owned Lease's renewal becomes
    /// uncertain (failure, timeout or holder loss) or ownership is (re)acquired.
    /// Writers use it to trigger a durable fence recheck before their next write.
    uncertain: Arc<AtomicU64>,
}

enum LeaseCommand {
    /// Acquire one symbol's Lease and add it to the renewal set.
    Add {
        symbol: String,
        reply: oneshot::Sender<io::Result<Arc<AtomicBool>>>,
    },
    /// Release one symbol's Lease and stop renewing it.
    Release {
        symbol: String,
        reply: oneshot::Sender<()>,
    },
    /// Query whether this process currently owns one symbol's Lease.
    Owns {
        symbol: String,
        reply: oneshot::Sender<bool>,
    },
}

/// A cloneable control handle for symbols discovered after startup.
#[derive(Clone)]
pub struct LeaseHandle {
    commands: mpsc::Sender<LeaseCommand>,
    profile: LeaseProfile,
}

impl LeaseHandle {
    /// Acquires a Lease for one dynamically discovered symbol.
    pub async fn add_symbol(&self, symbol: &str) -> io::Result<Arc<AtomicBool>> {
        let (reply, result) = oneshot::channel();
        self.commands
            .send(LeaseCommand::Add {
                symbol: symbol.to_string(),
                reply,
            })
            .await
            .map_err(|_| {
                io::Error::other(format!("{} lease manager stopped", self.profile.label()))
            })?;
        result.await.map_err(|_| {
            io::Error::other(format!("{} lease manager stopped", self.profile.label()))
        })?
    }

    /// Releases one symbol's Lease after its final flush.
    pub async fn release_symbol(&self, symbol: &str) {
        let (reply, result) = oneshot::channel();
        if self
            .commands
            .send(LeaseCommand::Release {
                symbol: symbol.to_string(),
                reply,
            })
            .await
            .is_ok()
        {
            let _ = result.await;
        }
    }

    /// Whether this process currently holds one symbol's Lease. Unknown
    /// symbols and a stopped manager report `false`.
    pub async fn owns(&self, symbol: &str) -> bool {
        let (reply, result) = oneshot::channel();
        if self
            .commands
            .send(LeaseCommand::Owns {
                symbol: symbol.to_string(),
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        result.await.unwrap_or(false)
    }
}

impl LeaseManager {
    /// Acquires a Lease for every symbol and starts the renewal loop. A Lease
    /// currently held by a live writer leaves that symbol paused; it is picked
    /// up on a later renewal once the old holder expires or releases it.
    pub async fn acquire_all(
        config: &LeaseConfig,
        symbols: &[String],
        mut stop: watch::Receiver<bool>,
    ) -> io::Result<Self> {
        let mut clients = Vec::with_capacity(symbols.len());
        let mut flags = HashMap::with_capacity(symbols.len());
        for symbol in symbols {
            let mut symbol_config = config.clone();
            symbol_config.name = format!("{}-{}", config.name, lease_symbol(symbol));
            let client = LeaseClient::new(symbol_config)?;
            let acquired = client.acquire().await?;
            if !acquired {
                tracing::warn!(%symbol, "{}", config.profile.held());
            }
            let flag = Arc::new(AtomicBool::new(acquired));
            flags.insert(symbol.clone(), flag.clone());
            clients.push(LeaseSlot {
                symbol: symbol.clone(),
                client,
                flag,
                last_ok: Instant::now(),
                failing: false,
            });
        }
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let renew_ms = config.renew_ms;
        let base_config = config.clone();
        let profile = config.profile;
        let ttl = Duration::from_secs(config.ttl_secs.max(5));
        let (command_tx, mut command_rx) = mpsc::channel::<LeaseCommand>(64);
        let uncertain = Arc::new(AtomicU64::new(0));
        let task_uncertain = uncertain.clone();
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(renew_ms.max(1_000)));
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            tick.tick().await; // consume the immediate tick
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let timeout = Duration::from_millis((renew_ms / 2).clamp(500, 2_000));
                        let mut renewals: JoinSet<RenewalResult> = JoinSet::new();
                        let snapshot: Vec<_> = clients
                            .iter()
                            .enumerate()
                            .map(|(index, slot)| {
                                (index, slot.symbol.clone(), slot.client.clone(), slot.flag.clone())
                            })
                            .collect();
                        for (index, symbol, client, flag) in snapshot {
                            if renewals.len() >= MAX_CONCURRENT_RENEWALS {
                                drain_renewals(
                                    &mut renewals,
                                    &mut clients,
                                    profile,
                                    ttl,
                                    &task_uncertain,
                                )
                                .await;
                            }
                            renewals.spawn(async move {
                                let outcome =
                                    tokio::time::timeout(timeout, client.acquire()).await;
                                (index, symbol, flag, outcome)
                            });
                        }
                        drain_renewals(&mut renewals, &mut clients, profile, ttl, &task_uncertain)
                            .await;
                    }
                    command = command_rx.recv() => {
                        match command {
                            Some(LeaseCommand::Add { symbol, reply }) => {
                                let mut symbol_config = base_config.clone();
                                symbol_config.name = format!(
                                    "{}-{}",
                                    base_config.name,
                                    lease_symbol(&symbol)
                                );
                                let result = async {
                                    let client = LeaseClient::new(symbol_config)?;
                                    let acquired = client.acquire().await?;
                                    if !acquired {
                                        tracing::warn!(%symbol, "{}", base_config.profile.held());
                                    }
                                    let flag = Arc::new(AtomicBool::new(acquired));
                                    clients.push(LeaseSlot {
                                        symbol: symbol.clone(),
                                        client,
                                        flag: flag.clone(),
                                        last_ok: Instant::now(),
                                        failing: false,
                                    });
                                    Ok(flag)
                                }.await;
                                let _ = reply.send(result);
                            }
                            Some(LeaseCommand::Release { symbol, reply }) => {
                                if let Some(index) = clients
                                    .iter()
                                    .position(|slot| slot.symbol == symbol)
                                {
                                    let slot = clients.remove(index);
                                    if slot.flag.load(Ordering::Acquire) {
                                        tracing::info!(%symbol, "{}", base_config.profile.releasing());
                                        slot.client.release().await;
                                    }
                                }
                                let _ = reply.send(());
                            }
                            Some(LeaseCommand::Owns { symbol, reply }) => {
                                let owned = clients
                                    .iter()
                                    .find(|slot| slot.symbol == symbol)
                                    .is_some_and(|slot| slot.flag.load(Ordering::Acquire));
                                let _ = reply.send(owned);
                            }
                            None => break,
                        }
                    }
                    result = stop_rx.changed() => {
                        if result.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = stop.changed() => {
                        if *stop.borrow_and_update() {
                            break;
                        }
                    }
                }
            }
            for slot in &clients {
                if slot.flag.load(Ordering::Acquire) {
                    tracing::info!(symbol = %slot.symbol, "{}", profile.releasing());
                    slot.client.release().await;
                }
            }
        });
        Ok(Self {
            flags,
            handle: LeaseHandle {
                commands: command_tx,
                profile,
            },
            stop: stop_tx,
            task,
            uncertain,
        })
    }

    pub fn owns(&self, symbol: &str) -> Arc<AtomicBool> {
        self.flags
            .get(symbol)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)))
    }

    pub fn any_owned(&self) -> bool {
        self.flags.values().any(|flag| flag.load(Ordering::Acquire))
    }

    /// Counter bumped on renewal failure, timeout, holder loss or renewed
    /// ownership. Consumers recheck their durable fence when it advances.
    pub fn uncertain_generation(&self) -> Arc<AtomicU64> {
        self.uncertain.clone()
    }

    /// Cloneable control handle for late symbol registration.
    pub fn handle(&self) -> LeaseHandle {
        self.handle.clone()
    }

    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_renewal_outcome(
    flag: &Arc<AtomicBool>,
    symbol: &str,
    profile: LeaseProfile,
    last_ok: &mut Instant,
    failing: &mut bool,
    outcome: Result<io::Result<bool>, tokio::time::error::Elapsed>,
    now: Instant,
    ttl: Duration,
    uncertain: &AtomicU64,
) {
    match outcome {
        Ok(Ok(true)) => {
            *last_ok = now;
            let was_owned = flag.swap(true, Ordering::AcqRel);
            if !was_owned {
                uncertain.fetch_add(1, Ordering::Release);
            }
            if *failing {
                *failing = false;
                tracing::info!(%symbol, "{}", profile.renewal_recovered());
            }
        }
        Ok(Ok(false)) => {
            *failing = false;
            if flag.swap(false, Ordering::AcqRel) {
                uncertain.fetch_add(1, Ordering::Release);
                tracing::warn!(%symbol, "{}", profile.lost());
            }
        }
        outcome @ (Ok(Err(_)) | Err(_)) => {
            let expired = now.saturating_duration_since(*last_ok) >= ttl;
            if !flag.load(Ordering::Acquire) {
                *failing = false;
                return;
            }
            if expired {
                let was_failing = *failing;
                *failing = false;
                if flag.swap(false, Ordering::AcqRel) {
                    if !was_failing {
                        uncertain.fetch_add(1, Ordering::Release);
                    }
                    match &outcome {
                        Ok(Err(error)) => {
                            tracing::warn!(%symbol, %error, "{}", profile.renewal_failed())
                        }
                        Err(_) => {
                            tracing::warn!(%symbol, "{} renew timed out", profile.renewal_failed())
                        }
                        Ok(Ok(_)) => {}
                    }
                }
            } else if !*failing {
                *failing = true;
                uncertain.fetch_add(1, Ordering::Release);
                match &outcome {
                    Ok(Err(error)) => {
                        tracing::warn!(%symbol, %error, "{}", profile.renewal_retrying())
                    }
                    Err(_) => {
                        tracing::warn!(%symbol, "{} renew timed out", profile.renewal_retrying())
                    }
                    Ok(Ok(_)) => {}
                }
            } else {
                tracing::debug!(%symbol, "lease renewal still failing; holding until ttl");
            }
        }
    }
}

async fn drain_renewals(
    renewals: &mut JoinSet<RenewalResult>,
    slots: &mut [LeaseSlot],
    profile: LeaseProfile,
    ttl: Duration,
    uncertain: &AtomicU64,
) {
    while let Some(result) = renewals.join_next().await {
        match result {
            Ok((index, symbol, flag, outcome)) => {
                if let Some(slot) = slots.get_mut(index) {
                    apply_renewal_outcome(
                        &slot.flag,
                        &slot.symbol,
                        profile,
                        &mut slot.last_ok,
                        &mut slot.failing,
                        outcome,
                        Instant::now(),
                        ttl,
                        uncertain,
                    );
                } else {
                    // A release can only run between ticks, so a missing slot
                    // means the task finished after its symbol was removed.
                    tracing::debug!(%symbol, "lease renewal completed for removed symbol");
                    let _ = flag;
                }
            }
            Err(error) => {
                uncertain.fetch_add(1, Ordering::Release);
                tracing::warn!(%error, "{} renewal task failed", profile.renewal_failed());
            }
        }
    }
}

fn read_trimmed(path: &str) -> io::Result<String> {
    std::fs::read_to_string(path).map(|value| value.trim().to_string())
}

fn truncate(text: &str) -> String {
    text.chars().take(200).collect()
}

async fn response_text(
    response: reqwest::Response,
    profile: LeaseProfile,
) -> io::Result<(StatusCode, String)> {
    let status = response.status();
    let body = response.text().await.map_err(|error| {
        io::Error::other(format!("{} lease response: {error}", profile.label()))
    })?;
    Ok((status, body))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let shifted = if month > 2 {
        month as i64 - 3
    } else {
        month as i64 + 9
    };
    let doy = (153 * shifted + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

/// Parses the RFC3339 subset emitted by Kubernetes, including fractional
/// seconds and numeric offsets, into epoch milliseconds.
fn parse_rfc3339_ms(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> { value.get(range)?.parse().ok() };
    let year = number(0..4)? as i64;
    let month = number(5..7)? as u32;
    let day = number(8..10)? as u32;
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = number(11..13)? as i64;
    let minute = number(14..16)? as i64;
    let second = number(17..19)? as i64;
    if !(1..=12).contains(&month) || day == 0 || day > 31 || hour > 23 || minute > 59 || second > 60
    {
        return None;
    }
    let mut index = 19;
    let mut millis = 0u64;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let digits = &value[start..index];
        if digits.is_empty() || digits.len() > 9 {
            return None;
        }
        let fraction: u64 = digits.parse().ok()?;
        millis = match digits.len() {
            0 => 0,
            1 => fraction * 100,
            2 => fraction * 10,
            3 => fraction,
            n => fraction / 10u64.pow((n - 3) as u32),
        };
    }
    let offset_ms: i64 = match bytes.get(index) {
        Some(b'Z') if index + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            if index + 6 != bytes.len()
                || bytes[index + 3] != b':'
                || !bytes[index + 1..index + 3].iter().all(u8::is_ascii_digit)
                || !bytes[index + 4..index + 6].iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            let hours = number(index + 1..index + 3)? as i64;
            let minutes = number(index + 4..index + 6)? as i64;
            let offset = (hours * 3_600 + minutes * 60) * 1_000;
            if *sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    let total = seconds
        .saturating_mul(1_000)
        .saturating_add(millis as i64)
        .saturating_sub(offset_ms);
    Some(total.max(0) as u64)
}

fn format_rfc3339_ms(millis: u64) -> String {
    // Kubernetes decodes metav1.Time with the layout
    // `2006-01-02T15:04:05.000000Z07:00`: exactly six fractional digits are
    // required. Emit milliseconds padded to microseconds.
    let seconds = (millis / 1_000) as i64;
    let days = seconds.div_euclid(86_400);
    let within = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        within / 3_600,
        (within % 3_600) / 60,
        within % 60,
        (millis % 1_000) * 1_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_helpers_round_trip() {
        let text = format_rfc3339_ms(1_795_536_123_456);
        assert_eq!(text, "2026-11-24T16:02:03.456000Z");
        assert_eq!(parse_rfc3339_ms(&text), Some(1_795_536_123_456));
        assert_eq!(
            parse_rfc3339_ms("2026-11-24T17:02:03.456+01:00"),
            Some(1_795_536_123_456)
        );
        assert_eq!(parse_rfc3339_ms("not-a-time"), None);
    }

    #[test]
    fn rfc3339_edge_cases() {
        assert_eq!(parse_rfc3339_ms(""), None);
        assert_eq!(parse_rfc3339_ms("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-00T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T24:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00"), None);
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00.123456789Z"),
            Some(1_767_225_600_123)
        );
        assert_eq!(parse_rfc3339_ms("2026-01-01T00:00:00.1234567890Z"), None);
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T01:00:00-01:00"),
            Some(1_767_232_800_000),
            "a negative offset moves the instant forward in UTC"
        );
        assert_eq!(
            parse_rfc3339_ms(&format_rfc3339_ms(0)),
            Some(0),
            "epoch formats and parses"
        );
    }

    #[test]
    fn takeover_respects_live_holder_and_expiry() {
        let mut spec = LeaseSpec {
            holder_identity: Some("old".to_string()),
            lease_duration_seconds: Some(15),
            renew_time: Some(format_rfc3339_ms(1_000_000)),
            ..LeaseSpec::default()
        };
        assert!(!can_take_over(&spec, "new", 1_000_000 + 14_999));
        assert!(can_take_over(&spec, "new", 1_000_000 + 15_000));
        assert!(can_take_over(&spec, "old", 1_000_000));
        spec.renew_time = None;
        assert!(can_take_over(&spec, "new", 1_000_000));
        spec.holder_identity = None;
        assert!(can_take_over(&spec, "new", 1_000_000));
    }

    #[test]
    fn takeover_uses_advisory_clock_and_absent_duration() {
        let mut spec = LeaseSpec {
            holder_identity: Some("old".to_string()),
            lease_duration_seconds: None,
            renew_time: Some(format_rfc3339_ms(5_000)),
            ..LeaseSpec::default()
        };
        assert!(can_take_over(&spec, "new", 5_000), "absent TTL is expired");
        spec.lease_duration_seconds = Some(0);
        assert!(can_take_over(&spec, "new", 5_000), "zero TTL is expired");
        spec.lease_duration_seconds = Some(10);
        // A clock that moved backwards must not make a freshly renewed Lease
        // look expired; saturating_sub keeps the elapsed time at zero.
        assert!(!can_take_over(&spec, "new", 4_000));
        // An empty holder is treated as free.
        spec.holder_identity = Some(String::new());
        assert!(can_take_over(&spec, "new", 5_000));
    }

    #[test]
    fn lease_symbol_is_dns_safe() {
        assert_eq!(lease_symbol("BTC_USDT"), "btc-usdt");
        assert_eq!(lease_symbol("eurusd"), "eurusd");
    }

    async fn mock_api() -> (
        String,
        JoinHandle<()>,
        Arc<std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store: Arc<std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let task_store = store.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let store = task_store.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    use tokio::io::AsyncWriteExt;
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4_096];
                    let header_end = loop {
                        let Ok(size) = stream.read(&mut chunk).await else {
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
                    let length = header
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.eq_ignore_ascii_case("content-length") {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    while buffer.len() < header_end + length {
                        let Ok(size) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if size == 0 {
                            break;
                        }
                        buffer.extend_from_slice(&chunk[..size]);
                    }
                    let request = header.lines().next().unwrap_or_default();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, body) = if request.starts_with("GET ") {
                        match store.lock().unwrap().get(&path).cloned() {
                            Some(value) => ("200 OK", value.to_string()),
                            None => ("404 Not Found", "{}".to_string()),
                        }
                    } else if request.starts_with("POST ") || request.starts_with("PUT ") {
                        let mut value: serde_json::Value =
                            serde_json::from_slice(&buffer[header_end..]).unwrap_or_default();
                        // Kubernetes creates a named resource by POSTing to its
                        // collection; subsequent reads use the resource path.
                        let target = if request.starts_with("POST ") && path.ends_with("/leases") {
                            format!(
                                "{path}/{}",
                                value["metadata"]["name"].as_str().unwrap_or_default()
                            )
                        } else {
                            path
                        };
                        let version = store
                            .lock()
                            .unwrap()
                            .get(&target)
                            .and_then(|v| v["metadata"]["resourceVersion"].as_str())
                            .unwrap_or("0")
                            .parse::<u64>()
                            .unwrap_or(0)
                            + 1;
                        value["metadata"]["resourceVersion"] =
                            serde_json::Value::String(version.to_string());
                        store.lock().unwrap().insert(target, value.clone());
                        ("201 Created", value.to_string())
                    } else {
                        ("405 Method Not Allowed", "{}".to_string())
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle, store)
    }

    fn test_config(endpoint: &str, identity: &str, profile: LeaseProfile) -> LeaseConfig {
        LeaseConfig {
            name: "historical-bars".to_string(),
            namespace: "test".to_string(),
            identity: identity.to_string(),
            ttl_secs: 15,
            renew_ms: 1_000,
            endpoint: Some(endpoint.to_string()),
            token_file: Some("/nonexistent-token".to_string()),
            ca_file: None,
            profile,
        }
    }

    fn test_client(endpoint: &str, identity: &str) -> LeaseClient {
        LeaseClient::new(test_config(endpoint, identity, LeaseProfile::Writer)).unwrap()
    }

    fn current(
        store: &Arc<std::sync::Mutex<std::collections::HashMap<String, serde_json::Value>>>,
        name: &str,
    ) -> serde_json::Value {
        let path = format!("/apis/coordination.k8s.io/v1/namespaces/test/leases/{name}");
        store
            .lock()
            .unwrap()
            .get(&path)
            .cloned()
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn acquire_renew_release_and_takeover() {
        let (endpoint, handle, store) = mock_api().await;
        let writer = test_client(&endpoint, "writer-a");
        assert!(writer.acquire().await.unwrap());
        assert_eq!(
            current(&store, "historical-bars")["spec"]["holderIdentity"],
            "writer-a"
        );

        let other = test_client(&endpoint, "writer-b");
        assert!(!other.acquire().await.unwrap());
        assert!(writer.acquire().await.unwrap()); // renewing its own Lease
        assert_eq!(
            current(&store, "historical-bars")["spec"]["holderIdentity"],
            "writer-a"
        );

        writer.release().await;
        assert!(other.acquire().await.unwrap());
        assert_eq!(
            current(&store, "historical-bars")["spec"]["holderIdentity"],
            "writer-b"
        );
        handle.abort();
    }

    #[tokio::test]
    async fn manager_leases_are_independent_per_symbol() {
        let (endpoint, handle, store) = mock_api().await;
        let config = test_config(&endpoint, "pod-a", LeaseProfile::Writer);
        let (_stop, stop_rx) = watch::channel(false);
        let manager = LeaseManager::acquire_all(
            &config,
            &["eurusd".to_string(), "btc_usdt".to_string()],
            stop_rx,
        )
        .await
        .unwrap();
        assert!(manager.owns("eurusd").load(Ordering::Acquire));
        assert!(manager.owns("btc_usdt").load(Ordering::Acquire));
        assert_eq!(0, manager.uncertain_generation().load(Ordering::Acquire));
        assert_eq!(
            current(&store, "historical-bars-eurusd")["spec"]["holderIdentity"],
            "pod-a"
        );
        assert_eq!(
            current(&store, "historical-bars-btc-usdt")["spec"]["holderIdentity"],
            "pod-a"
        );

        // A competing writer is refused on one symbol while it can still take
        // the other; losing one symbol never freezes the second.
        let mut eurusd_only = config.clone();
        eurusd_only.name = "historical-bars-eurusd".to_string();
        eurusd_only.identity = "pod-b".to_string();
        let other = LeaseClient::new(eurusd_only).unwrap();
        assert!(!other.acquire().await.unwrap());
        manager.shutdown().await;
        assert!(current(&store, "historical-bars-eurusd")["spec"]["holderIdentity"].is_null());
        assert!(other.acquire().await.unwrap());
        assert_eq!(
            current(&store, "historical-bars-eurusd")["spec"]["holderIdentity"],
            "pod-b"
        );
        handle.abort();
    }

    #[tokio::test]
    async fn dynamic_symbol_adds_and_releases_its_lease() {
        let (endpoint, handle, store) = mock_api().await;
        let config = test_config(&endpoint, "pod-a", LeaseProfile::Writer);
        let (stop_tx, stop_rx) = watch::channel(false);
        let manager = LeaseManager::acquire_all(&config, &[], stop_rx)
            .await
            .unwrap();
        let control = manager.handle();
        let flag = control.add_symbol("dynusd").await.unwrap();
        assert!(flag.load(Ordering::Acquire));
        assert!(control.owns("dynusd").await);
        assert!(!control.owns("unknown").await);
        assert_eq!(
            current(&store, "historical-bars-dynusd")["spec"]["holderIdentity"],
            "pod-a"
        );

        control.release_symbol("dynusd").await;
        assert!(!control.owns("dynusd").await);
        assert!(current(&store, "historical-bars-dynusd")["spec"]["holderIdentity"].is_null());
        stop_tx.send(true).unwrap();
        manager.shutdown().await;

        // A replacement writer can acquire the released symbol.
        let mut replacement = config.clone();
        replacement.identity = "pod-b".to_string();
        let (stop_tx, stop_rx) = watch::channel(false);
        let manager = LeaseManager::acquire_all(&replacement, &["dynusd".to_string()], stop_rx)
            .await
            .unwrap();
        assert!(manager.owns("dynusd").load(Ordering::Acquire));
        stop_tx.send(true).unwrap();
        manager.shutdown().await;
        handle.abort();
    }

    #[tokio::test]
    async fn renewal_loop_reacquires_after_holder_releases() {
        let (endpoint, handle, store) = mock_api().await;
        let config = test_config(&endpoint, "pod-a", LeaseProfile::Writer);
        let (stop_tx, stop_rx) = watch::channel(false);
        let manager = LeaseManager::acquire_all(&config, &["eurusd".to_string()], stop_rx)
            .await
            .unwrap();
        assert!(manager.owns("eurusd").load(Ordering::Acquire));

        // Simulate another writer taking over the Lease while the renewal loop
        // is running; the next tick must drop the owned flag.
        let path = "/apis/coordination.k8s.io/v1/namespaces/test/leases/historical-bars-eurusd";
        {
            let mut value = store.lock().unwrap().get(path).cloned().unwrap();
            value["spec"]["holderIdentity"] = serde_json::Value::String("pod-b".to_string());
            // A far-future renewal makes the Lease look live to pod-a.
            value["spec"]["renewTime"] =
                serde_json::Value::String("9999-01-01T00:00:00.000000Z".to_string());
            store.lock().unwrap().insert(path.to_string(), value);
        }
        // The test config uses the minimal 1 s renewal interval; wait for a tick.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while manager.owns("eurusd").load(Ordering::Acquire) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "renewal loop did not observe the new holder"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop_tx.send(true).unwrap();
        manager.shutdown().await;
        handle.abort();
    }

    #[test]
    fn transient_renewal_error_holds_lease_until_ttl() {
        let flag = Arc::new(AtomicBool::new(true));
        let base = Instant::now();
        let mut last_ok = base;
        let mut failing = false;
        let uncertain = AtomicU64::new(0);
        let ttl = Duration::from_secs(15);
        apply_renewal_outcome(
            &flag,
            "eurusd",
            LeaseProfile::Writer,
            &mut last_ok,
            &mut failing,
            Ok(Err(io::Error::other("api unavailable"))),
            base + Duration::from_secs(10),
            ttl,
            &uncertain,
        );
        assert!(flag.load(Ordering::Acquire));
        assert!(failing);
        assert_eq!(1, uncertain.load(Ordering::Acquire));
        apply_renewal_outcome(
            &flag,
            "eurusd",
            LeaseProfile::Writer,
            &mut last_ok,
            &mut failing,
            Ok(Err(io::Error::other("api unavailable"))),
            base + Duration::from_secs(15),
            ttl,
            &uncertain,
        );
        assert!(!flag.load(Ordering::Acquire));
        assert!(!failing);
        assert_eq!(1, uncertain.load(Ordering::Acquire));
    }

    #[test]
    fn renewal_success_and_holder_loss_update_ownership() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut last_ok = Instant::now() - Duration::from_secs(30);
        let mut failing = true;
        let uncertain = AtomicU64::new(0);
        let now = Instant::now();
        apply_renewal_outcome(
            &flag,
            "eurusd",
            LeaseProfile::Writer,
            &mut last_ok,
            &mut failing,
            Ok(Ok(true)),
            now,
            Duration::from_secs(15),
            &uncertain,
        );
        assert!(flag.load(Ordering::Acquire));
        assert!(!failing);
        assert_eq!(last_ok, now);
        assert_eq!(1, uncertain.load(Ordering::Acquire));
        apply_renewal_outcome(
            &flag,
            "eurusd",
            LeaseProfile::Writer,
            &mut last_ok,
            &mut failing,
            Ok(Ok(false)),
            now,
            Duration::from_secs(15),
            &uncertain,
        );
        assert!(!flag.load(Ordering::Acquire));
        assert!(!failing);
        assert_eq!(2, uncertain.load(Ordering::Acquire));
    }

    #[test]
    fn renewal_failure_uncertainty_bumps_once_per_failing_episode() {
        let flag = Arc::new(AtomicBool::new(true));
        let base = Instant::now();
        let mut last_ok = base;
        let mut failing = false;
        let uncertain = AtomicU64::new(0);
        let ttl = Duration::from_secs(15);
        let mut apply = |outcome, at, failing: &mut bool| {
            apply_renewal_outcome(
                &flag,
                "eurusd",
                LeaseProfile::Writer,
                &mut last_ok,
                failing,
                outcome,
                base + at,
                ttl,
                &uncertain,
            );
        };
        apply(
            Ok(Err(io::Error::other("api unavailable"))),
            Duration::from_secs(1),
            &mut failing,
        );
        apply(
            Ok(Err(io::Error::other("api unavailable"))),
            Duration::from_secs(2),
            &mut failing,
        );
        assert_eq!(1, uncertain.load(Ordering::Acquire));
        apply(Ok(Ok(true)), Duration::from_secs(3), &mut failing);
        assert!(!failing);
        assert_eq!(1, uncertain.load(Ordering::Acquire));
        apply(
            Ok(Err(io::Error::other("api unavailable"))),
            Duration::from_secs(4),
            &mut failing,
        );
        assert_eq!(2, uncertain.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn renewal_timeout_is_transient_until_ttl_and_updates_drained_slot() {
        let elapsed_error =
            tokio::time::timeout(Duration::from_millis(0), std::future::pending::<()>())
                .await
                .unwrap_err();
        let (endpoint, handle, _store) = mock_api().await;
        let config = test_config(&endpoint, "pod-a", LeaseProfile::Writer);
        let mut slots = vec![LeaseSlot {
            symbol: "eurusd".to_string(),
            client: LeaseClient::new(config).unwrap(),
            flag: Arc::new(AtomicBool::new(true)),
            last_ok: Instant::now(),
            failing: false,
        }];
        let last_ok = slots[0].last_ok;
        let uncertain = AtomicU64::new(0);
        let mut renewals = JoinSet::new();
        let flag = slots[0].flag.clone();
        renewals.spawn(async move { (0, "eurusd".to_string(), flag, Err(elapsed_error)) });
        drain_renewals(
            &mut renewals,
            &mut slots,
            LeaseProfile::Writer,
            Duration::from_secs(15),
            &uncertain,
        )
        .await;
        assert!(slots[0].flag.load(Ordering::Acquire));
        assert!(slots[0].failing);
        assert_eq!(slots[0].last_ok, last_ok);
        assert_eq!(1, uncertain.load(Ordering::Acquire));

        // The second failed tick beyond the TTL clears ownership.
        let elapsed_error =
            tokio::time::timeout(Duration::from_millis(0), std::future::pending::<()>())
                .await
                .unwrap_err();
        slots[0].last_ok = Instant::now() - Duration::from_secs(16);
        let mut renewals = JoinSet::new();
        let flag = slots[0].flag.clone();
        renewals.spawn(async move { (0, "eurusd".to_string(), flag, Err(elapsed_error)) });
        drain_renewals(
            &mut renewals,
            &mut slots,
            LeaseProfile::Writer,
            Duration::from_secs(15),
            &uncertain,
        )
        .await;
        assert!(!slots[0].flag.load(Ordering::Acquire));
        assert!(!slots[0].failing);
        assert_eq!(1, uncertain.load(Ordering::Acquire));
        handle.abort();
    }
}
