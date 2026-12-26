//! Option outbox dispatcher: the sole engine writer for option intents.
//!
//! It claims a bounded pending `Submit`/`Cancel`/`Amend` page through the ledger's
//! replicated `ClaimOutbox` lease, rebuilds each engine request from the stored
//! `OrderIntent::engine_order`, coalesces records by target into an engine
//! `Batch`, and commits the resulting bind/reject/cancel commands in one ledger
//! `Batch`. The deterministic client keys make duplicate dispatch safe even
//! when a lease expires mid-write.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::Future;
use futures::StreamExt;
use matchengine_ledger_kit::grpc_client::GrpcClientProfile;
use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::order_book::RejectReason;
use matchengine_raft::store::MatchEngineRequest;
use matchengine_raft::store::MatchEngineResponse;
use matchengine_service::Backoff;
use matchengine_service::FailureLog;
use tokio::time::sleep;
use tonic::transport::Channel;
use tracing::info;
use tracing::warn;

use crate::client::ClientError;
use crate::client::OptionLedgerClient;
use crate::types::ContractStatus;
use crate::types::OptionCommand;
use crate::types::OptionContractSpec;
use crate::types::OrderId;
use crate::types::OrderIntent;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const WORKER_LOG_INTERVAL: Duration = Duration::from_secs(30);
const WORKER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineTarget {
    pub http_addr: String,
    pub engine_id: u64,
}

#[derive(Debug)]
pub enum DispatchError {
    Config(String),
    Unknown(String),
    Definite(String),
    Ledger(ClientError),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "config: {message}"),
            Self::Unknown(message) => write!(f, "unknown: {message}"),
            Self::Definite(message) => write!(f, "definite: {message}"),
            Self::Ledger(error) => write!(f, "ledger: {error}"),
        }
    }
}

impl std::error::Error for DispatchError {}

impl From<ClientError> for DispatchError {
    fn from(error: ClientError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    pub rejected: u64,
    pub amended: u64,
    /// Orders terminalized in the ledger because their target was removed and
    /// the contract is expired/retired (no engine write).
    pub expired: u64,
    pub failures: u64,
    pub batches: u64,
    /// Idle `AwaitPending` calls (local reads).
    pub await_waits: u64,
    /// Waits that returned a claimable preview page.
    pub await_ready: u64,
    /// Waits that reached their deadline with no work.
    pub await_timeouts: u64,
    /// Waits that failed; an `Unimplemented` also disables the watch.
    pub await_errors: u64,
}

pub struct TargetClient {
    target: EngineTarget,
    grpc_addr: String,
    client: MatchEngineApiClient<Channel>,
    write_failures: FailureLog,
}

impl TargetClient {
    pub fn new(target: EngineTarget) -> Result<Self, DispatchError> {
        let grpc_addr = raft_addr_from_http(&target.http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(DispatchError::Config)?;
        Ok(Self {
            target,
            grpc_addr,
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
            write_failures: FailureLog::new(WORKER_LOG_INTERVAL),
        })
    }

    pub async fn write(
        &mut self,
        request: &MatchEngineRequest,
    ) -> Result<EngineWriteResult, DispatchError> {
        let payload = postcard::to_allocvec(request)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        for _ in 0..3 {
            let mut client = self.client.clone();
            match tokio::time::timeout(
                RPC_TIMEOUT,
                client.write(WriteCommand {
                    request: payload.clone(),
                }),
            )
            .await
            {
                Ok(Ok(response)) => {
                    return decode_engine_write_result(&response.into_inner().response)
                        .map_err(|error| DispatchError::Unknown(error.to_string()));
                }
                Ok(Err(status)) => {
                    if let Some(addr) = leader_addr(&status) {
                        self.set_http_addr(addr)?;
                        continue;
                    }
                    if matches!(
                        status.code(),
                        tonic::Code::Unavailable
                            | tonic::Code::FailedPrecondition
                            | tonic::Code::DeadlineExceeded
                    ) {
                        continue;
                    }
                    return Err(if status.code() == tonic::Code::InvalidArgument {
                        DispatchError::Definite(status.message().to_string())
                    } else {
                        DispatchError::Unknown(status.message().to_string())
                    });
                }
                Err(_) => return Err(DispatchError::Unknown("engine write timed out".to_string())),
            }
        }
        Err(DispatchError::Unknown(format!(
            "engine target {} did not accept the write",
            self.grpc_addr
        )))
    }

    fn set_http_addr(&mut self, http_addr: String) -> Result<(), DispatchError> {
        let grpc_addr = raft_addr_from_http(&http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = GrpcClientProfile::default()
            .with_request_timeout(RPC_TIMEOUT)
            .endpoint(&grpc_addr)
            .map_err(DispatchError::Config)?;
        self.target.http_addr = http_addr;
        self.grpc_addr = grpc_addr;
        self.client = MatchEngineApiClient::new(endpoint.connect_lazy())
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        Ok(())
    }

    pub fn engine_id(&self) -> u64 {
        self.target.engine_id
    }
}

fn leader_addr(status: &tonic::Status) -> Option<String> {
    status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

/// Matches the engine's `MatchEngineRequest::Batch` edge cap.
const MAX_ENGINE_BATCH: usize = 128;
/// Bounded fan-out when resolving contract specs for a claimed page.
const PREPARE_CONTRACT_CONCURRENCY: usize = 16;
/// Bounded fan-out for independent option engine targets in one claimed page.
const OPTION_DISPATCH_CONCURRENCY: usize = 16;
const DEFAULT_LEASE_MS: u64 = 30_000;

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Stable-ish default worker id for a dispatcher process. The hostname makes
/// replicas distinct; the pid keeps two local processes apart across restarts.
pub fn default_worker_id() -> u64 {
    let hostname = std::env::var("HOSTNAME").unwrap_or_default();
    let seed = format!("{hostname}:{}", std::process::id());
    let hash = blake3::hash(seed.as_bytes());
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8-byte hash")).max(1)
}

#[derive(Clone)]
struct Prepared {
    record: OutboxRecord,
    intent: OrderIntent,
    target: TargetId,
    request: MatchEngineRequest,
}

/// Writes one target's coalesced engine batch and returns aligned responses.
/// Runs without borrowing the dispatcher so independent targets can write
/// concurrently. A failed write returns zero responses plus a failure count,
/// leaving the replicated outbox lease to drive a retry.
async fn dispatch_engine_group(
    target: TargetId,
    client: &mut TargetClient,
    prepared: &[Prepared],
) -> (Vec<(usize, MatchEngineResponse)>, u64) {
    if prepared.is_empty() {
        return (Vec::new(), 0);
    }
    let requests: Vec<MatchEngineRequest> =
        prepared.iter().map(|item| item.request.clone()).collect();
    let response = if requests.len() == 1 {
        client.write(&requests[0]).await
    } else {
        client.write(&MatchEngineRequest::Batch { requests }).await
    };
    let result = match response {
        Ok(result) => {
            if let Some(recovered) = client.write_failures.succeed() {
                info!(
                    target,
                    attempts = recovered.attempts,
                    elapsed_ms = recovered.elapsed_ms,
                    suppressed = recovered.suppressed,
                    "option engine dispatch recovered"
                );
            }
            result
        }
        Err(error) => {
            // The lease expires and another tick retries; deterministic engine
            // keys make a duplicate write safe.
            if let Some(notice) = client.write_failures.fail() {
                warn!(
                    target,
                    ?error,
                    attempts = notice.attempts,
                    elapsed_ms = notice.elapsed_ms,
                    suppressed = notice.suppressed,
                    "batched option engine dispatch failed; retrying with backoff"
                );
            }
            return (Vec::new(), 1);
        }
    };
    let responses = if prepared.len() == 1 {
        vec![result.response]
    } else {
        result.response.batch
    };
    if responses.len() != prepared.len() {
        // A batch-level rejection or malformed page. Retry each record
        // individually so one bad row cannot hold the whole group.
        warn!(
            target,
            expected = prepared.len(),
            got = responses.len(),
            "option engine batch returned an unexpected response count"
        );
        let mut out = Vec::new();
        let mut failures = 0u64;
        for (index, item) in prepared.iter().enumerate() {
            let response = match client.write(&item.request).await {
                Ok(result) => {
                    if let Some(recovered) = client.write_failures.succeed() {
                        info!(
                            target,
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "option engine dispatch recovered"
                        );
                    }
                    result.response
                }
                Err(error) => {
                    failures = failures.saturating_add(1);
                    if let Some(notice) = client.write_failures.fail() {
                        warn!(
                            target,
                            ?error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "per-record option engine dispatch failed"
                        );
                    }
                    continue;
                }
            };
            out.push((index, response));
        }
        return (out, failures);
    }
    (responses.into_iter().enumerate().collect(), 0)
}

pub struct OptionDispatcher {
    ledger: OptionLedgerClient,
    targets: HashMap<TargetId, TargetClient>,
    page_limit: usize,
    idle: Duration,
    /// Idle watch for a claimable page. Zero keeps the fixed `idle` poll and
    /// commits a replicated claim every tick.
    await_pending: Duration,
    worker: u64,
    lease_ms: u64,
    claim_failures: FailureLog,
    claim_backoff: Backoff,
    prepare_failures: FailureLog,
    ledger_failures: FailureLog,
    /// Immutable contract -> engine target mappings resolved on first use.
    contract_targets: HashMap<u32, TargetId>,
    stats: DispatchStats,
}

impl OptionDispatcher {
    pub fn new(
        ledger: OptionLedgerClient,
        targets: HashMap<TargetId, EngineTarget>,
        page_limit: usize,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        Ok(Self {
            ledger,
            targets: clients,
            page_limit: page_limit.clamp(1, 4096),
            idle,
            await_pending: Duration::from_millis(1_000),
            worker: default_worker_id(),
            lease_ms: DEFAULT_LEASE_MS,
            claim_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            claim_backoff: Backoff::new(
                idle.max(Duration::from_millis(25)),
                WORKER_RECONNECT_BACKOFF_MAX,
            ),
            prepare_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            contract_targets: HashMap::new(),
            stats: DispatchStats::default(),
        })
    }

    /// Sets the replicated lease owner and length. A claimant renews its own
    /// lease on every tick.
    pub fn with_lease(mut self, worker: u64, lease_ms: u64) -> Self {
        self.worker = worker.max(1);
        self.lease_ms = lease_ms.clamp(1_000, 300_000);
        self
    }

    /// Enables the idle `AwaitPending` watch. Zero restores the fixed poll;
    /// the server caps a single wait at 5 s.
    pub fn with_await_pending(mut self, wait: Duration) -> Self {
        self.await_pending = wait.min(Duration::from_millis(5_000));
        self
    }

    /// Replaces the target set from a reloaded target file. In-flight ticks
    /// finish against the old map; the next claim uses the new one. The ledger
    /// cursor is keyed by `(target, engine_id)`, so a new contract gets a fresh
    /// cursor.
    pub fn set_targets(
        &mut self,
        targets: HashMap<TargetId, EngineTarget>,
    ) -> Result<(), DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        self.targets = clients;
        Ok(())
    }

    pub fn targets(&self) -> impl Iterator<Item = TargetId> + '_ {
        self.targets.keys().copied()
    }

    /// Current `target -> engine` mapping, used by the reload loop to skip a
    /// phase/revision-only file change (#53c).
    pub fn target_configs(&self) -> std::collections::BTreeMap<TargetId, EngineTarget> {
        self.targets
            .iter()
            .map(|(target, client)| (*target, client.target.clone()))
            .collect()
    }

    pub fn await_pending(&self) -> Duration {
        self.await_pending
    }

    pub fn worker(&self) -> u64 {
        self.worker
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
    }

    pub async fn tick(&mut self) {
        let now_ms = unix_ms();
        let target_filter: Vec<TargetId> = self.targets.keys().copied().collect();
        let records = match self.claimable_page(&target_filter, now_ms).await {
            Ok(records) => records,
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                // Older option ledgers expose only the pending page. Keep the
                // single dispatcher usable during a mixed-version rollout.
                match self.ledger.pending_outbox(self.page_limit).await {
                    Ok(records) => records,
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.claim_failures.fail() {
                            warn!(
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "option dispatcher could not read pending outbox; retrying with backoff"
                            );
                        }
                        sleep(self.claim_backoff.next_delay()).await;
                        return;
                    }
                }
            }
            Err(error) => {
                self.stats.failures += 1;
                if let Some(notice) = self.claim_failures.fail() {
                    warn!(
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "option dispatcher could not claim outbox; retrying with backoff"
                    );
                }
                sleep(self.claim_backoff.next_delay()).await;
                return;
            }
        };
        self.claim_backoff.reset();
        if let Some(recovered) = self.claim_failures.succeed() {
            info!(
                attempts = recovered.attempts,
                elapsed_ms = recovered.elapsed_ms,
                suppressed = recovered.suppressed,
                "option dispatcher outbox claim recovered"
            );
        }
        if records.is_empty() {
            // AwaitPending already waited the idle interval; sleeping again
            // would leave a blind window that delays a newly committed intent.
            if self.await_pending.is_zero() {
                sleep(self.idle).await;
            }
            return;
        }
        self.stats.scanned += records.len() as u64;

        // Read every claimed intent in one batched RPC, then prepare each
        // record once and group by engine target. One engine batch can only
        // address one target, so the page is coalesced per target and each
        // chunk is capped at the engine's 128-request limit.
        let mut order_ids = Vec::new();
        let mut seen = HashSet::new();
        for record in &records {
            if seen.insert(record.order_id) {
                order_ids.push(record.order_id);
            }
        }
        let views = match self.ledger.orders(&order_ids).await {
            Ok(views) if views.len() == order_ids.len() => views,
            Ok(views) => {
                self.stats.failures += 1;
                warn!(
                    expected = order_ids.len(),
                    got = views.len(),
                    "option dispatcher batched order read returned an unexpected count"
                );
                sleep(self.idle).await;
                return;
            }
            Err(error) => {
                self.stats.failures += 1;
                if let Some(notice) = self.prepare_failures.fail() {
                    warn!(
                        %error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "option dispatcher could not read claimed orders; retrying with backoff"
                    );
                }
                sleep(self.claim_backoff.next_delay()).await;
                return;
            }
        };
        if let Some(recovered) = self.prepare_failures.succeed() {
            info!(
                attempts = recovered.attempts,
                elapsed_ms = recovered.elapsed_ms,
                suppressed = recovered.suppressed,
                "option dispatcher order read recovered"
            );
        }
        let order_views: HashMap<OrderId, Option<OrderView>> =
            order_ids.into_iter().zip(views).collect();
        let contract_ids: Vec<u32> = order_views
            .values()
            .flatten()
            .map(|view| view.order.contract)
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|contract| !self.contract_targets.contains_key(contract))
            .collect();
        for chunk in contract_ids.chunks(PREPARE_CONTRACT_CONCURRENCY) {
            let ledger = &self.ledger;
            let reads = chunk
                .iter()
                .copied()
                .map(|contract| async move { (contract, ledger.contract(contract).await) });
            for (contract, result) in futures::future::join_all(reads).await {
                match result {
                    Ok(Some(spec)) => {
                        self.contract_targets.insert(contract, spec.target);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if let Some(notice) = self.prepare_failures.fail() {
                            warn!(
                                %error,
                                contract,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "option dispatcher could not read a contract"
                            );
                        }
                    }
                }
            }
        }
        let mut groups: HashMap<TargetId, Vec<Prepared>> = HashMap::new();
        let mut missing_target_commands = HashMap::new();
        for record in records {
            let view = order_views.get(&record.order_id).cloned().flatten();
            match self.prepare(record, view) {
                Ok(Some(prepared)) => {
                    if self.targets.contains_key(&prepared.target) {
                        groups.entry(prepared.target).or_default().push(prepared);
                    } else {
                        // The target/engine is gone; only expired or retired
                        // contracts may be settled by the dispatcher. Fetch the
                        // live spec on this rare cleanup path.
                        let eligible = match self.ledger.contract(prepared.intent.contract).await {
                            Ok(Some(spec)) => contract_cleanup_eligible(&spec, now_ms),
                            Ok(None) => false,
                            Err(error) => {
                                if let Some(notice) = self.prepare_failures.fail() {
                                    warn!(
                                        %error,
                                        attempts = notice.attempts,
                                        elapsed_ms = notice.elapsed_ms,
                                        suppressed = notice.suppressed,
                                        "option dispatcher could not read a contract"
                                    );
                                }
                                false
                            }
                        };
                        if eligible {
                            let command = missing_target_command(&prepared);
                            let order_id = prepared.intent.id;
                            match missing_target_commands.get_mut(&order_id) {
                                Some((existing, priority)) => {
                                    let new_priority = cleanup_priority(&command);
                                    if new_priority > *priority {
                                        *existing = command;
                                        *priority = new_priority;
                                    }
                                }
                                None => {
                                    let priority = cleanup_priority(&command);
                                    missing_target_commands.insert(order_id, (command, priority));
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    self.stats.failures += 1;
                    if let Some(notice) = self.prepare_failures.fail() {
                        warn!(
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "option dispatcher could not prepare a record"
                        );
                    }
                }
            }
        }
        if !missing_target_commands.is_empty() {
            let mut commands = Vec::with_capacity(missing_target_commands.len());
            for (command, _) in missing_target_commands.into_values() {
                match &command {
                    OptionCommand::CancelOptionOrder { .. } => self.stats.cancelled += 1,
                    OptionCommand::RejectOptionOrder { .. } => self.stats.rejected += 1,
                    OptionCommand::ExpireOptionOrder { .. } => self.stats.expired += 1,
                    _ => {}
                }
                commands.push(command);
            }
            self.submit_commands(commands).await;
        }
        if groups.is_empty() {
            return;
        }
        // One engine target per group; distinct targets are independent engine
        // clusters and must not serialize behind each other. Move each client
        // out of the map so groups can write concurrently with bounded
        // fan-out, then commit every group's ledger commands in one batch.
        let mut work = Vec::with_capacity(groups.len());
        for (target, prepared) in groups {
            let Some(client) = self.targets.remove(&target) else {
                self.stats.failures = self.stats.failures.saturating_add(1);
                warn!(target, "no engine configured for a prepared option record");
                continue;
            };
            let mut chunks = Vec::new();
            for chunk in prepared.chunks(MAX_ENGINE_BATCH) {
                if chunk.len() > 1 {
                    self.stats.batches = self.stats.batches.saturating_add(1);
                }
                chunks.push(chunk.to_vec());
            }
            work.push((target, client, chunks));
        }
        let results = futures::stream::iter(work.into_iter().map(
            |(target, mut client, chunks)| async move {
                let mut groups = Vec::with_capacity(chunks.len());
                for prepared in chunks {
                    let outcome = dispatch_engine_group(target, &mut client, &prepared).await;
                    groups.push((prepared, outcome));
                }
                (target, client, groups)
            },
        ))
        .buffer_unordered(OPTION_DISPATCH_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

        let mut commands = Vec::new();
        for (target, client, groups) in results {
            let engine_id = client.engine_id();
            self.targets.insert(target, client);
            for (prepared, (responses, failures)) in groups {
                self.stats.failures = self.stats.failures.saturating_add(failures);
                for (index, response) in responses {
                    let Some(item) = prepared.get(index) else {
                        continue;
                    };
                    let applied = apply_response(item, &response, engine_id, &mut commands);
                    self.stats.submitted += applied.submitted;
                    self.stats.rejected += applied.rejected;
                    self.stats.cancelled += applied.cancelled;
                    self.stats.amended += applied.amended;
                }
            }
        }
        self.submit_commands(commands).await;
    }

    /// Waits for a claimable page before committing the replicated lease.
    /// An idle dispatcher therefore performs local `AwaitPending` reads only;
    /// it writes `ClaimOutbox` only when the preview page is non-empty.
    async fn claimable_page(
        &mut self,
        targets: &[TargetId],
        now_ms: u64,
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        if !self.await_pending.is_zero() {
            let wait_ms = self.await_pending.as_millis().min(5_000) as u64;
            self.stats.await_waits += 1;
            match self
                .ledger
                .await_pending(
                    self.worker,
                    now_ms,
                    wait_ms,
                    self.page_limit as u32,
                    targets,
                )
                .await
            {
                Ok(records) if records.is_empty() => {
                    self.stats.await_timeouts += 1;
                    return Ok(Vec::new());
                }
                Ok(_) => self.stats.await_ready += 1,
                Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                    self.stats.await_errors += 1;
                    self.await_pending = Duration::ZERO;
                    warn!("option ledger has no AwaitPending RPC; falling back to idle polling");
                }
                Err(error) => {
                    self.stats.await_errors += 1;
                    return Err(error);
                }
            }
        }
        self.ledger
            .claim_outbox(
                self.worker,
                now_ms,
                self.lease_ms,
                self.page_limit as u32,
                targets,
            )
            .await
    }

    fn prepare(
        &self,
        record: OutboxRecord,
        view: Option<OrderView>,
    ) -> Result<Option<Prepared>, DispatchError> {
        let Some(view) = view else {
            return Ok(None);
        };
        let amend_outbox = view.amend;
        let intent = view.order;
        match record.kind {
            OutboxKind::Submit => {
                if intent.state != OrderState::PendingSubmit {
                    return Ok(None);
                }
            }
            OutboxKind::Cancel => {
                if intent.state.is_terminal() || !intent.cancel_pending {
                    return Ok(None);
                }
                // A cancel queued behind an engine-accepted amend waits for
                // its sequence binding unless the amend was acknowledged. Once
                // acked, the cancel can address the amended sequence/terms
                // even if the ordered `Amended` event never arrives.
                if intent.pending_amend.is_some()
                    && !matches!(amend_outbox, Some(OutboxState::Done) | None)
                {
                    return Ok(None);
                }
            }
            OutboxKind::Amend => {
                // A cancel may arrive while the amend write is already in
                // flight. Let the amend finish first; the next tick can then
                // dispatch the queued cancel against the acknowledged terms.
                if intent.state.is_terminal() || intent.pending_amend.is_none() {
                    return Ok(None);
                }
            }
        }
        let target = self
            .contract_targets
            .get(&intent.contract)
            .copied()
            .ok_or_else(|| {
                DispatchError::Config(format!("contract {} is not configured", intent.contract))
            })?;
        let request = batch_request(&intent, record.kind).ok_or_else(|| {
            DispatchError::Config(format!(
                "record {} {:?} has no engine request",
                record.order_id, record.kind
            ))
        })?;
        Ok(Some(Prepared {
            record,
            intent,
            target,
            request,
        }))
    }

    async fn submit_commands(&mut self, commands: Vec<crate::types::OptionCommand>) {
        match commands.len() {
            0 => {}
            1 => {
                if let Some(command) = commands.into_iter().next() {
                    match self.ledger.submit(&command).await {
                        Ok(_) => self.note_ledger_success(),
                        Err(error) => {
                            self.stats.failures += 1;
                            if let Some(notice) = self.ledger_failures.fail() {
                                warn!(
                                    %error,
                                    attempts = notice.attempts,
                                    elapsed_ms = notice.elapsed_ms,
                                    suppressed = notice.suppressed,
                                    "option ledger dispatch command failed; retrying"
                                );
                            }
                        }
                    }
                }
            }
            _ => {
                let count = commands.len();
                let fallback = commands.clone();
                // `SubmitBatch` lets the server's writer coalesce these
                // commands into one Raft entry. Do not submit an
                // `OptionCommand::Batch` here: the writer already wraps each
                // queued command in its own batch entry, so a client batch
                // would be nested and rejected as `InvalidBatch`.
                match self.ledger.submit_batch(&commands).await {
                    Ok(responses) if responses.len() == count => {
                        self.note_ledger_success();
                        for (command, item) in fallback.into_iter().zip(responses) {
                            if !item.is_ok() {
                                self.stats.failures += 1;
                                // A sub-command can be rejected because a
                                // concurrent retry already applied it; a
                                // per-command retry resolves the idempotent
                                // cases without losing the rest of the page.
                                let _ = self.ledger.submit(&command).await;
                            }
                        }
                    }
                    Ok(_) => {
                        self.stats.failures += 1;
                        warn!("option ledger dispatch batch returned an unexpected response count");
                    }
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "option ledger dispatch batch failed; retrying individually"
                            );
                        }
                        for command in fallback {
                            let _ = self.ledger.submit(&command).await;
                        }
                    }
                }
            }
        }
    }

    fn note_ledger_success(&mut self) {
        if let Some(recovered) = self.ledger_failures.succeed() {
            info!(
                attempts = recovered.attempts,
                elapsed_ms = recovered.elapsed_ms,
                suppressed = recovered.suppressed,
                "option ledger dispatch recovered"
            );
        }
    }
}

#[derive(Default)]
struct Applied {
    submitted: u64,
    rejected: u64,
    cancelled: u64,
    amended: u64,
}

fn apply_response(
    item: &Prepared,
    response: &MatchEngineResponse,
    engine_id: u64,
    commands: &mut Vec<crate::types::OptionCommand>,
) -> Applied {
    let mut applied = Applied::default();
    match item.record.kind {
        OutboxKind::Submit => {
            if response.error.is_some() || place_rejected(response) {
                commands.push(crate::types::OptionCommand::RejectOptionOrder {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            } else if let Some(sequence) = response.sequence {
                commands.push(crate::types::OptionCommand::BindOptionOrder {
                    order_id: item.intent.id,
                    engine_id,
                    engine_sequence: sequence,
                });
                if let Some(terminal) = terminal_without_fill(response, sequence) {
                    match terminal {
                        OrderState::Cancelled => {
                            commands.push(crate::types::OptionCommand::CancelOptionOrder {
                                order_id: item.intent.id,
                            });
                        }
                        OrderState::Expired => {
                            commands.push(crate::types::OptionCommand::ExpireOptionOrder {
                                order_id: item.intent.id,
                            });
                        }
                        _ => {}
                    }
                }
                applied.submitted = 1;
            } else {
                commands.push(crate::types::OptionCommand::RejectOptionOrder {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            }
        }
        OutboxKind::Cancel => {
            if (response.error.is_none() && !has_rejected(response))
                || cancel_order_missing(response)
            {
                // A cancel that the engine no longer knows (typically
                // `order_not_found` after a fill/cancel/expiry) is terminal:
                // settle the ledger order and release its hold instead of
                // re-claiming the outbox record forever.
                commands.push(crate::types::OptionCommand::CancelOptionOrder {
                    order_id: item.intent.id,
                });
                applied.cancelled = 1;
            } else if response.error.is_some() || has_rejected(response) {
                // The engine refused the cancel for another reason (for
                // example an amended sequence mismatch). Keep the order open,
                // clear `cancel_pending` and retire the outbox record instead
                // of re-sending the cancel forever.
                commands.push(crate::types::OptionCommand::RejectCancelIntent {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            }
        }
        OutboxKind::Amend => {
            if response.error.is_some() || has_rejected(response) {
                commands.push(crate::types::OptionCommand::RejectAmend {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            } else {
                // Do not confirm or bind the new sequence from the dispatcher:
                // the ingestor confirms the pending terms and binds the new
                // sequence when the replicated Amended event arrives, after
                // any fill ordered before it has applied against the old terms.
                // Close the engine-write outbox record now; otherwise the next
                // tick re-sends the amend. Record the amended engine sequence
                // from the engine response when present so a cancel queued
                // behind this amend can address the new order identity.
                match response
                    .events
                    .iter()
                    .find(|event| event.kind == MatchEventKind::Amended)
                {
                    Some(event) => {
                        commands.push(crate::types::OptionCommand::AckAmendDispatchAt {
                            order_id: item.intent.id,
                            engine_sequence: event.order_sequence,
                        });
                    }
                    None => {
                        commands.push(crate::types::OptionCommand::AckAmendDispatch {
                            order_id: item.intent.id,
                        });
                    }
                }
                applied.amended = 1;
            }
        }
    }
    applied
}

fn contract_cleanup_eligible(spec: &OptionContractSpec, now_ms: u64) -> bool {
    matches!(
        spec.status,
        ContractStatus::ExpiryHalt
            | ContractStatus::Settling
            | ContractStatus::Settled
            | ContractStatus::Delisted
    ) || now_ms >= spec.last_trade_ts
}

/// Terminal ledger command for an intent whose engine target was removed.
fn missing_target_command(item: &Prepared) -> OptionCommand {
    let order_id = item.intent.id;
    match item.record.kind {
        OutboxKind::Cancel => OptionCommand::CancelOptionOrder { order_id },
        OutboxKind::Submit if item.intent.cancel_pending => {
            OptionCommand::CancelOptionOrder { order_id }
        }
        OutboxKind::Submit => OptionCommand::RejectOptionOrder { order_id },
        OutboxKind::Amend if item.intent.cancel_pending => {
            OptionCommand::CancelOptionOrder { order_id }
        }
        OutboxKind::Amend => OptionCommand::ExpireOptionOrder { order_id },
    }
}

fn cleanup_priority(command: &OptionCommand) -> u8 {
    match command {
        OptionCommand::CancelOptionOrder { .. } => 2,
        OptionCommand::ExpireOptionOrder { .. } => 1,
        _ => 0,
    }
}

fn batch_request(intent: &OrderIntent, kind: OutboxKind) -> Option<MatchEngineRequest> {
    match kind {
        OutboxKind::Submit => {
            let mut order = intent.engine_order;
            // The engine uses owner identity for self-trade prevention. The
            // ledger user is authoritative; never trust an omitted/foreign
            // owner id from the submitted engine order.
            order.owner_id = Some(intent.user);
            Some(MatchEngineRequest::Place {
                order,
                client_order_id: Some(format!("options-intent:{}", intent.id)),
            })
        }
        OutboxKind::Cancel => {
            let mut order = intent.engine_order;
            order.owner_id = Some(intent.user);
            order.sequence = intent.engine_sequence.unwrap_or(0);
            order.price = intent
                .pending_amend
                .map_or(intent.price, |pending| pending.new_price);
            Some(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(format!(
                    "options-cancel:{}:{}",
                    intent.id,
                    intent.engine_sequence.unwrap_or(0)
                )),
            })
        }
        OutboxKind::Amend => {
            let pending = intent.pending_amend?;
            let mut order = intent.engine_order;
            order.owner_id = Some(intent.user);
            order.sequence = intent.engine_sequence.unwrap_or(0);
            order.price = intent.price;
            Some(MatchEngineRequest::Amend {
                order,
                price: Some(pending.new_price),
                volume: Some(pending.new_volume),
                client_request_id: Some(format!(
                    "options-amend:{}:{}:{}:{}",
                    intent.id,
                    intent.engine_sequence.unwrap_or(0),
                    pending.new_price,
                    pending.new_volume
                )),
            })
        }
    }
}

fn has_rejected(response: &MatchEngineResponse) -> bool {
    response
        .events
        .iter()
        .any(|event| event.kind == MatchEventKind::Rejected)
}

/// A cancel whose engine order no longer exists is already effectively
/// cancelled. The engine publishes `Rejected(OrderNotFound)` instead of a
/// `Cancelled` event, so the dispatcher must settle the ledger intent rather
/// than retrying the same cancel forever.
fn cancel_order_missing(response: &MatchEngineResponse) -> bool {
    response.events.iter().any(|event| {
        event.kind == MatchEventKind::Rejected && event.reason == Some(RejectReason::OrderNotFound)
    })
}

fn place_rejected(response: &MatchEngineResponse) -> bool {
    response.sequence.is_some_and(|sequence| {
        response
            .events
            .iter()
            .any(|event| event.kind == MatchEventKind::Rejected && event.order_sequence == sequence)
    })
}

fn terminal_without_fill(response: &MatchEngineResponse, sequence: u64) -> Option<OrderState> {
    let mut terminal = None;
    let mut filled = false;
    for event in &response.events {
        if event.order_sequence != sequence {
            continue;
        }
        match event.kind {
            MatchEventKind::Fill => filled = true,
            MatchEventKind::Cancelled => terminal = Some(OrderState::Cancelled),
            MatchEventKind::Expired => terminal = Some(OrderState::Expired),
            _ => {}
        }
    }
    if filled { None } else { terminal }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OptionCommand;
    use matchengine_raft::match_result::MatchEvent;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::Order;
    use matchengine_raft::order_book::OrderSide;

    fn rejected(reason: RejectReason) -> MatchEngineResponse {
        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.sequence = 7;
        let event = MatchEvent::for_rejected(1, 0, &order, reason);
        MatchEngineResponse::applied(7, &[event])
    }

    #[test]
    fn cancel_order_not_found_settles_the_intent() {
        assert!(cancel_order_missing(&rejected(RejectReason::OrderNotFound)));
    }

    #[test]
    fn other_rejections_are_not_order_not_found() {
        assert!(!cancel_order_missing(&rejected(RejectReason::InvalidOrder)));
    }

    fn test_spec() -> crate::types::OptionContractSpec {
        crate::types::OptionContractSpec {
            contract_id: 1,
            target: 1,
            symbol_id: 1,
            underlying_id: crate::types::asset_id("QQQ"),
            contract_multiplier: Fixed::from_units(100),
            quote_asset: crate::types::asset_id("USD"),
            settlement_asset: crate::types::asset_id("USD"),
            premium_asset: crate::types::asset_id("USD"),
            expiry_ts: 2_000,
            last_trade_ts: 1_500,
            settlement_ts: 3_000,
            strike: Fixed::from_units(500),
            right: crate::types::OptionRight::Call,
            exercise_style: crate::types::ExerciseStyle::European,
            settlement_style: crate::types::SettlementStyle::Cash,
            price_tick: Fixed::from_units(1),
            qty_step: Fixed::from_units(1),
            min_order: Fixed::from_units(1),
            max_order: Fixed::from_units(1_000),
            max_position: Fixed::from_units(1_000),
            max_exercise: Fixed::from_units(1_000),
            status: crate::types::ContractStatus::Trading,
            auto_exercise: true,
            price_band_bps: 500,
            max_leverage: 5,
            margin_tiers: Vec::new(),
            maker_fee_rate: Fixed::ZERO,
            taker_fee_rate: Fixed::ZERO,
            exercise_fee_rate: Fixed::ZERO,
            settlement_fee_rate: Fixed::ZERO,
            insurance_pool: 1,
        }
    }

    fn test_view(
        amend: Option<crate::types::OutboxState>,
        pending_amend: Option<crate::types::PendingAmend>,
        engine_sequence: u64,
        cancel_pending: bool,
    ) -> OrderView {
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(2),
            0,
        );
        engine_order.symbol_id = 1;
        OrderView {
            order: OrderIntent {
                id: 9,
                client_key: 9,
                user: 7,
                contract: 1,
                side: crate::types::OrderSide::Buy,
                price: Fixed::from_units(100),
                volume: Fixed::from_units(2),
                filled_volume: Fixed::ZERO,
                reduce_only: false,
                margin_mode: crate::types::MarginMode::Standard,
                requested_leverage: 5,
                risk_epoch: 0,
                im_per_contract: Fixed::ZERO,
                mm_per_contract: Fixed::ZERO,
                max_initial_margin: Fixed::ZERO,
                hold_id: 9,
                hold_asset: crate::types::asset_id("USD"),
                hold_amount: Fixed::from_units(20_000),
                state: OrderState::Open,
                cancel_pending,
                pending_amend,
                engine_id: Some(1),
                engine_sequence: Some(engine_sequence),
                engine_order,
                created_seq: 1,
                updated_seq: 2,
            },
            submit: crate::types::OutboxState::Done,
            cancel: Some(crate::types::OutboxState::Pending),
            amend,
            client_order_id: None,
        }
    }

    fn test_dispatcher() -> OptionDispatcher {
        let ledger = OptionLedgerClient::connect_lazy_uri("127.0.0.1:1").unwrap();
        OptionDispatcher::new(ledger, HashMap::new(), 128, Duration::from_millis(10)).unwrap()
    }

    #[tokio::test]
    async fn cancel_dispatches_after_amend_ack_using_pending_terms() {
        let pending = crate::types::PendingAmend {
            new_price: Fixed::from_units(98),
            new_volume: Fixed::from_units(1),
            target_hold: Fixed::from_units(9_800),
            previous_price: Fixed::from_units(100),
            previous_volume: Fixed::from_units(2),
            previous_hold: Fixed::from_units(20_000),
            delta_hold: Fixed::ZERO,
        };
        let view = test_view(
            Some(crate::types::OutboxState::Done),
            Some(pending),
            2,
            true,
        );
        let record = OutboxRecord {
            order_id: 9,
            kind: OutboxKind::Cancel,
            state: crate::types::OutboxState::Pending,
            attempts: 1,
            seq: 3,
        };
        let mut dispatcher = test_dispatcher();
        dispatcher.contract_targets.insert(1, test_spec().target);
        let prepared = dispatcher
            .prepare(record, Some(view))
            .unwrap()
            .expect("an acknowledged pending amend must not block the queued cancel");
        match prepared.request {
            MatchEngineRequest::Cancel { order, .. } => {
                assert_eq!(order.sequence, 2);
                assert_eq!(order.price, Fixed::from_units(98));
            }
            other => panic!("expected cancel request, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn amend_dispatches_while_cancel_is_queued() {
        let pending = crate::types::PendingAmend {
            new_price: Fixed::from_units(98),
            new_volume: Fixed::from_units(1),
            target_hold: Fixed::from_units(9_800),
            previous_price: Fixed::from_units(100),
            previous_volume: Fixed::from_units(2),
            previous_hold: Fixed::from_units(20_000),
            delta_hold: Fixed::ZERO,
        };
        let view = test_view(
            Some(crate::types::OutboxState::Pending),
            Some(pending),
            1,
            true,
        );
        let record = OutboxRecord {
            order_id: 9,
            kind: OutboxKind::Amend,
            state: crate::types::OutboxState::Pending,
            attempts: 1,
            seq: 2,
        };
        let mut dispatcher = test_dispatcher();
        dispatcher.contract_targets.insert(1, test_spec().target);
        let prepared = dispatcher
            .prepare(record, Some(view))
            .unwrap()
            .expect("an in-flight amend must finish before the queued cancel");
        match prepared.request {
            MatchEngineRequest::Amend { price, volume, .. } => {
                assert_eq!(price, Some(Fixed::from_units(98)));
                assert_eq!(volume, Some(Fixed::from_units(1)));
            }
            other => panic!("expected amend request, got {other:?}"),
        }
    }

    #[test]
    fn amend_response_records_the_new_engine_sequence() {
        let pending = crate::types::PendingAmend {
            new_price: Fixed::from_units(98),
            new_volume: Fixed::from_units(1),
            target_hold: Fixed::from_units(9_800),
            previous_price: Fixed::from_units(100),
            previous_volume: Fixed::from_units(2),
            previous_hold: Fixed::from_units(20_000),
            delta_hold: Fixed::ZERO,
        };
        let view = test_view(
            Some(crate::types::OutboxState::Pending),
            Some(pending),
            1,
            false,
        );
        let prepared = Prepared {
            record: OutboxRecord {
                order_id: 9,
                kind: OutboxKind::Amend,
                state: crate::types::OutboxState::Pending,
                attempts: 1,
                seq: 2,
            },
            intent: view.order,
            target: 1,
            request: MatchEngineRequest::Place {
                order: Order::new(
                    OrderSide::Buy,
                    Fixed::from_units(98),
                    Fixed::from_units(1),
                    2,
                ),
                client_order_id: None,
            },
        };
        let mut amended = Order::new(
            OrderSide::Buy,
            Fixed::from_units(98),
            Fixed::from_units(1),
            2,
        );
        amended.symbol_id = 1;
        let amendment = matchengine_raft::order_book::Amendment {
            market_seq: 2,
            order: amended,
            previous_sequence: 1,
            previous_price: Fixed::from_units(100),
            previous_volume: Fixed::from_units(2),
        };
        let event = MatchEvent::for_amended(1, 0, &amendment);
        let response = MatchEngineResponse::applied(2, &[event]);
        let mut commands = Vec::new();
        let applied = apply_response(&prepared, &response, 1, &mut commands);
        assert_eq!(applied.amended, 1);
        assert!(matches!(
            commands.as_slice(),
            [OptionCommand::AckAmendDispatchAt {
                order_id: 9,
                engine_sequence: 2
            }]
        ));
    }
}
